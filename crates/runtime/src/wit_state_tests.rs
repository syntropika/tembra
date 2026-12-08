//! Guarded patches retain the runtime's one validation and adoption path.
use crate::wit_state_fixture::{Wire, checks, contract, reset_checks};
use crate::{Code, Host, Orb, Reference, Result, Service, State};
use futures::{FutureExt, executor::LocalPool};
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc};
use tembra_contracts::Ty;

/// Keep the root fields unless their explicit change cases replace them.
fn patch() -> Value {
    json!({"count":{"tag":"keep"},"items":{"tag":"keep"}})
}

/// Execute one local patch call through a real admitted invocation.
fn call(
    pool: &mut LocalPool,
    host: &Host,
    reference: &Rc<Reference>,
    method: &'static str,
    revision: u64,
    patch: Value,
) -> Result<Value> {
    let reference = reference.clone();
    pool.run_until(host.root("host", move |context| {
        async move { reference.call(&context, method, (revision, patch)).await }.boxed_local()
    }))
}

/// Apply a wire patch through the handle, as the component adapter does.
fn apply(
    state: &State<Wire>,
    context: &crate::Context,
    revision: u64,
    patch: Value,
) -> Result<Value> {
    let applied = state.replace_at(context, revision, |value| {
        Ok(Wire(state.contract().patch_candidate(&value.0, patch)?))
    })?;
    Ok(applied.0.clone())
}

#[test]
fn guarded_patches_validate_once_and_keep_retained_snapshots_immutable() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept: Rc<RefCell<Option<State<Wire>>>> = Rc::default();
    let service = Service::new("counter", {
        let kept = kept.clone();
        move |declaration| {
            let state = declaration.state(Wire(json!({"count":0,"items":[1,2,3]})))?;
            *kept.borrow_mut() = Some(state.clone());
            Ok(state)
        }
    })
    .state::<Wire>(contract(Ty::U32, 1))
    .method(
        "patch",
        |state, context, (revision, patch): (u64, Value)| async move {
            apply(&state, &context, revision, patch)
        },
    )
    .method(
        "cancel",
        |state, context, (revision, patch): (u64, Value)| async move {
            context.cancel()?;
            assert_eq!(
                apply(&state, &context, revision, patch).unwrap_err().code,
                Code::Cancelled
            );
            Ok(Value::Null)
        },
    );
    host.install(vec![Orb::new("patch", 1).service(service)])
        .unwrap();
    let reference = Rc::new(host.get("counter", vec!["main".into()], "host").unwrap());
    pool.run_until(reference.ready()).unwrap();
    let state = kept.borrow().clone().unwrap();
    let old = state.read().unwrap();
    reset_checks();
    let mut valid = patch();
    valid["items"] = json!({"tag":"update","val":[{"index":1,"value":7}]});
    assert_eq!(
        call(&mut pool, &host, &reference, "patch", 0, valid).unwrap(),
        json!({"count":0,"items":[1,7,3]})
    );
    assert_eq!(checks(), 1);
    assert_eq!(old.0, json!({"count":0,"items":[1,2,3]}));
    let committed = state.read().unwrap();
    for (revision, change) in [
        (0, patch()),
        (1, Value::Null),
        (
            1,
            json!({"count":{"tag":"keep"},"items":{"tag":"update","val":[{"index":3,"value":1}]}}),
        ),
        (
            1,
            json!({"count":{"tag":"keep"},"items":{"tag":"update","val":[{"index":0,"value":1},{"index":0,"value":2}]}}),
        ),
        (
            1,
            json!({"count":{"tag":"set","val":"not u32"},"items":{"tag":"keep"}}),
        ),
    ] {
        assert!(call(&mut pool, &host, &reference, "patch", revision, change).is_err());
        assert_eq!(checks(), 1);
        assert!(Rc::ptr_eq(&state.read().unwrap(), &committed));
        assert_eq!(state.snapshot().unwrap().revision, 1);
    }
    let mut refused = patch();
    refused["count"] = json!({"tag":"set","val":9});
    assert_eq!(
        call(&mut pool, &host, &reference, "patch", 1, refused)
            .unwrap_err()
            .reason,
        "state_validation"
    );
    assert_eq!(checks(), 2);
    assert!(Rc::ptr_eq(&state.read().unwrap(), &committed));
    assert_eq!(
        call(&mut pool, &host, &reference, "cancel", 1, Value::Null).unwrap(),
        Value::Null
    );
    assert_eq!(checks(), 2);
    assert!(Rc::ptr_eq(&state.read().unwrap(), &committed));
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn guarded_patches_require_wit_state_and_its_own_invocation() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept: Rc<RefCell<Option<State<Wire>>>> = Rc::default();
    let typed = Service::new("typed", {
        let kept = kept.clone();
        move |declaration| {
            let state = declaration.state(Wire(json!({"count":0,"items":[1]})))?;
            *kept.borrow_mut() = Some(state.clone());
            Ok(state)
        }
    })
    .state::<Wire>(contract(Ty::U32, 1))
    .method("read", |state, _, (): ()| async move {
        Ok(state.read()?.0.clone())
    });
    let untyped = Service::new("untyped", |declaration| {
        declaration.internal_state(json!({"items":"invalid typed shape"}), 1, |_| Ok(()))
    })
    .method(
        "foreign",
        move |_, context, (revision, patch): (u64, Value)| {
            let state = kept.borrow().clone().unwrap();
            async move { apply(&state, &context, revision, patch) }
        },
    );
    host.install(vec![Orb::new("guards", 1).service(typed).service(untyped)])
        .unwrap();
    let typed = Rc::new(host.get("typed", vec!["main".into()], "host").unwrap());
    let untyped = Rc::new(host.get("untyped", vec!["main".into()], "host").unwrap());
    pool.run_until(typed.ready()).unwrap();
    pool.run_until(untyped.ready()).unwrap();
    let foreign = call(&mut pool, &host, &untyped, "foreign", 0, patch()).unwrap_err();
    assert_eq!(foreign.code, Code::Forbidden);
    assert_eq!(foreign.reason, "state_owner");
    assert_eq!(
        typed.state::<Wire>().unwrap().value().unwrap().0,
        json!({"count":0,"items":[1]})
    );
    assert_eq!(untyped.state::<Wire>().err().unwrap().reason, "state");
    assert_eq!(untyped.state_snapshot().unwrap_err().reason, "state");
    typed.release().unwrap();
    untyped.release().unwrap();
    pool.run_until(host.close()).unwrap();
}
