//! `session::orb(..)` in a native host: the create sets the initial state, a task updates it
//! through the handle, and the accessors answer typed errors outside a call of the owner.
use futures::{FutureExt, channel::oneshot, executor::LocalPool};
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc};
use tembra::{Host, Reference, State};
use tembra_orb_native_fixture::session::{self, tracker::Progress};

const TRACKER: &str = "calculator::example:session/tracker@1.0.0";
const WATCHER: &str = "calculator::example:session/watcher@1.0.0";

/// What the tests keep of the inputs: the state handle the create declared and what happened.
#[derive(Default)]
struct Kept {
    state: Rc<RefCell<Option<State<Progress>>>>,
    seen: Rc<RefCell<Vec<String>>>,
}

/// The Orb whose sessions start at `start` and whose task sets `steps` once `gate` is ready.
fn orb(
    kept: &Kept,
    start: u32,
    steps: Vec<u32>,
    gate: Option<oneshot::Receiver<()>>,
) -> tembra::Orb {
    session::orb(session::Inputs {
        start,
        steps,
        gate: RefCell::new(gate.map(|gate| gate.map(|_| ()).boxed_local())),
        kept: kept.state.clone(),
        seen: kept.seen.clone(),
    })
    .unwrap()
}

/// A host on a local executor with `orb` installed.
fn hosting(orb: tembra::Orb) -> (LocalPool, Host) {
    let pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![orb]).unwrap();
    (pool, host)
}

/// A reference to the `main` object of the service `name` of `alice`, once it is ready.
fn ready(pool: &mut LocalPool, host: &Host, name: &str) -> Rc<Reference> {
    let reference = Rc::new(host.get(name, vec!["main".into()], "alice").unwrap());
    pool.run_until(reference.ready()).unwrap();
    reference
}

/// Call `method` portably in a root of `alice`.
fn call(
    pool: &mut LocalPool,
    host: &Host,
    reference: &Rc<Reference>,
    method: &'static str,
    arguments: Value,
) -> Value {
    let called = reference.clone();
    pool.run_until(host.root("alice", move |context| {
        async move {
            called
                .call_portable::<_, Value>(&context, method, arguments)
                .await
        }
        .boxed_local()
    }))
    .unwrap_or_else(|error| panic!("{method}: {error}"))
}

/// The progress the kernel keeps for the object of `reference`.
fn done(reference: &Reference) -> u32 {
    reference.state::<Progress>().unwrap().value().unwrap().done
}

#[test]
fn the_create_sets_the_initial_state_from_its_inputs() {
    let kept = Kept::default();
    let (mut pool, host) = hosting(orb(&kept, 7, Vec::new(), None));
    let tracker = ready(&mut pool, &host, TRACKER);
    assert_eq!(done(&tracker), 7);
    assert_eq!(
        call(&mut pool, &host, &tracker, "done", json!([])),
        json!({"tag": "ok", "val": 7})
    );
    assert_eq!(
        call(&mut pool, &host, &tracker, "add", json!([2])),
        json!({"tag": "ok", "val": 9})
    );
    assert_eq!(
        kept.state.borrow().as_ref().unwrap().read().unwrap().done,
        9
    );
    tracker.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

#[test]
fn a_task_updates_the_state_and_observers_see_each_revision() {
    let kept = Kept::default();
    let (open, gate) = oneshot::channel();
    let (mut pool, host) = hosting(orb(&kept, 1, vec![2, 3, 4], Some(gate)));
    let tracker = ready(&mut pool, &host, TRACKER);
    let observed = Rc::new(RefCell::new(Vec::new()));
    let sink = observed.clone();
    let _observation = tracker
        .state::<Progress>()
        .unwrap()
        .subscribe(move |progress| {
            sink.borrow_mut().push(progress.done);
            Ok(())
        })
        .unwrap();
    open.send(()).unwrap();
    pool.run_until_stalled();
    assert_eq!(*observed.borrow(), [1, 2, 3, 4]);
    assert_eq!(done(&tracker), 4);
    tracker.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

#[test]
fn a_handle_kept_after_the_object_goes_answers_gone() {
    let kept = Kept::default();
    let (mut pool, host) = hosting(orb(&kept, 5, Vec::new(), None));
    let tracker = ready(&mut pool, &host, TRACKER);
    let state = kept.state.borrow().clone().unwrap();
    assert_eq!(state.read().unwrap().done, 5);
    tracker.release().unwrap();
    pool.run_until(host.close()).unwrap();
    let error = state.read().err().unwrap();
    assert_eq!(
        (error.code.as_str(), error.reason.as_str()),
        ("gone", "state")
    );
    assert_eq!(state.snapshot().unwrap_err().reason, "state");
}

#[test]
fn a_task_update_that_validate_refuses_keeps_the_value() {
    let kept = Kept::default();
    let (open, gate) = oneshot::channel();
    let (mut pool, host) = hosting(orb(&kept, 1, vec![50, 101, 60], Some(gate)));
    let tracker = ready(&mut pool, &host, TRACKER);
    open.send(()).unwrap();
    pool.run_until_stalled();
    let task: Vec<String> = kept
        .seen
        .borrow()
        .iter()
        .filter(|seen| seen.starts_with("task"))
        .cloned()
        .collect();
    assert_eq!(
        task,
        [
            "task: read Some(Outside), set 50",
            "task: read Some(Outside), refused 101: state_validation",
            "task: read Some(Outside), set 60",
        ]
    );
    assert_eq!(done(&tracker), 60);
    tracker.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

#[test]
fn reload_keeps_the_value_that_the_create_set() {
    let kept = Kept::default();
    let (mut pool, host) = hosting(orb(&kept, 3, Vec::new(), None));
    let tracker = ready(&mut pool, &host, TRACKER);
    pool.run_until_stalled();
    assert_eq!(
        call(&mut pool, &host, &tracker, "add", json!([4])),
        json!({"tag": "ok", "val": 7})
    );
    // The create runs again with another start, and the kernel keeps the retained value.
    pool.run_until(host.reload(vec![orb(&kept, 40, Vec::new(), None)], 5000))
        .unwrap();
    assert_eq!(done(&tracker), 7);
    assert_eq!(
        call(&mut pool, &host, &tracker, "done", json!([])),
        json!({"tag": "ok", "val": 7})
    );
    tracker.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

#[test]
fn state_accessors_outside_the_owner_answer_outside() {
    let kept = Kept::default();
    let (mut pool, host) = hosting(orb(&kept, 2, vec![3], None));
    let tracker = ready(&mut pool, &host, TRACKER);
    pool.run_until_stalled();
    let watcher = ready(&mut pool, &host, WATCHER);
    assert_eq!(
        call(&mut pool, &host, &watcher, "peek", json!([])),
        json!("read Some(Outside), update Some(Outside), with Some(Outside)")
    );
    assert_eq!(
        *kept.seen.borrow(),
        [
            "create: read Some(Outside), with Some(Outside)",
            "task: read Some(Outside), set 3",
        ]
    );
    // Outside every call, as in a future the host polls itself.
    assert_eq!(Progress::read().err(), Some(tembra::StateError::Outside));
    assert_eq!(done(&tracker), 3);
    tracker.release().unwrap();
    watcher.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

#[test]
fn resource_with_outside_a_call_and_reentrant_with_answer_typed_errors() {
    let kept = Kept::default();
    let (mut pool, host) = hosting(orb(&kept, 0, Vec::new(), None));
    let tracker = ready(&mut pool, &host, TRACKER);
    assert_eq!(
        call(&mut pool, &host, &tracker, "nested", json!([])),
        json!({"tag": "ok", "val": "1: Some(Busy)"})
    );
    assert_eq!(
        call(&mut pool, &host, &tracker, "nested", json!([])),
        json!({"tag": "ok", "val": "2: Some(Busy)"})
    );
    assert_eq!(
        session::tracker::Tally::with(|tally| tally.count).unwrap_err(),
        tembra::ResourceError::Outside
    );
    tracker.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}
