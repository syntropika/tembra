//! Only the owning object's invocations change its WIT state, from methods and from tasks.
use crate::wit_state_fixture::{Counter, Wire, contract};
use crate::{Code, Context, Error, Host, Orb, Reference, Result, Service, State, TaskScope};
use futures::{FutureExt, channel::oneshot, executor::LocalPool, future::LocalBoxFuture};
use serde_json::json;
use std::{cell::RefCell, rc::Rc};
use tembra_contracts::Ty;

type Kept = Rc<RefCell<Vec<State<Counter>>>>;

/// A task of a counter object, which gets the object's state handle.
type Task = fn(State<Counter>, TaskScope) -> LocalBoxFuture<'static, Result<()>>;

/// A counter at `count` with no items.
fn counter(count: u32) -> Counter {
    Counter {
        count,
        items: Vec::new(),
    }
}

/// A counter service whose create declares `initial`, keeps each handle and runs `task`.
fn service(initial: u32, kept: &Kept, task: Option<Task>) -> Service<State<Counter>> {
    let kept = kept.clone();
    Service::new("counter", move |declaration| {
        let state = declaration.state(counter(initial))?;
        kept.borrow_mut().push(state.clone());
        if let Some(task) = task {
            let handle = state.clone();
            declaration.task(move |scope| task(handle, scope))?;
        }
        Ok(state)
    })
    .state::<Counter>(contract(Ty::U32, 1))
    .method("bump", |_, context, (): ()| async move {
        let state = context.state::<Counter>()?;
        Ok(state.update(&context, |value| value.count += 1)?.count)
    })
}

/// Acquire the counter `key` and wait until it is live.
fn acquire(pool: &mut LocalPool, host: &Host, key: &str) -> Rc<Reference> {
    acquire_named(pool, host, "counter", key)
}

/// Acquire the object `key` of the service `name` and wait until it is live.
fn acquire_named(pool: &mut LocalPool, host: &Host, name: &str, key: &str) -> Rc<Reference> {
    let reference = Rc::new(host.get(name, vec![key.into()], "host").unwrap());
    pool.run_until(reference.ready()).unwrap();
    reference
}

/// Run `update` with a context of `host` that runs no object's invocation.
fn from_root(
    pool: &mut LocalPool,
    host: &Host,
    update: impl FnOnce(Context) -> Result<()> + 'static,
) -> Result<()> {
    pool.run_until(host.root("host", move |context| {
        async move { update(context) }.boxed_local()
    }))
}

thread_local! {
    static TASK: RefCell<Option<oneshot::Sender<Result<u32>>>> = const { RefCell::new(None) };
}

/// Report one task outcome to the test that waits for it.
fn report(result: Result<u32>) {
    if let Some(send) = TASK.with(|task| task.borrow_mut().take()) {
        let _ = send.send(result);
    }
}

/// Wait for the outcome that the next task reports.
fn expect_task() -> oneshot::Receiver<Result<u32>> {
    let (send, receive) = oneshot::channel();
    TASK.with(|task| *task.borrow_mut() = Some(send));
    receive
}

#[test]
fn a_task_update_reaches_native_and_portable_observers() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept = Kept::default();
    let reported = expect_task();
    host.install(vec![Orb::new("counter", 1).service(service(
        1,
        &kept,
        Some(|state, scope| {
            async move {
                for _ in 0..2 {
                    let state = state.clone();
                    scope
                        .root(move |context| {
                            async move {
                                    Ok(state.update(&context, |value| value.count += 1)?.count)
                                }
                                .boxed_local()
                        })
                        .await?;
                }
                let count = scope
                    .root(|context| {
                        async move {
                            Ok(context
                                .state::<Counter>()?
                                .update(&context, |value| value.items.push(7))?
                                .count)
                        }
                        .boxed_local()
                    })
                    .await;
                report(count);
                Ok(())
            }
            .boxed_local()
        }),
    ))])
    .unwrap();
    let reference = Rc::new(host.get("counter", vec!["main".into()], "host").unwrap());
    let seen = Rc::new(RefCell::new(Vec::new()));
    pool.run_until(reference.ready()).unwrap();
    let observation = reference
        .state::<Counter>()
        .unwrap()
        .subscribe({
            let seen = seen.clone();
            move |value| {
                seen.borrow_mut().push(value.count);
                Ok(())
            }
        })
        .unwrap();
    assert_eq!(pool.run_until(reported).unwrap().unwrap(), 3);
    assert_eq!(seen.borrow().first(), Some(&1));
    assert_eq!(seen.borrow().last(), Some(&3));
    let (snapshot, portable) = reference.state_snapshot().unwrap();
    assert_eq!(snapshot.revision, 3);
    assert_eq!(portable["count"], json!(3));
    assert_eq!(portable["items"], json!([7]));
    drop(observation);
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_create_initial_value_is_retained_through_reload_over_a_new_initial() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept = Kept::default();
    host.install(vec![
        Orb::new("counter", 1).service(service(4, &kept, None)),
    ])
    .unwrap();
    let reference = acquire(&mut pool, &host, "main");
    assert_eq!(
        reference.state::<Counter>().unwrap().value().unwrap().count,
        4
    );
    let called = reference.clone();
    pool.run_until(host.root("host", move |context| {
        async move { called.call::<_, u32>(&context, "bump", ()).await }.boxed_local()
    }))
    .unwrap();
    pool.run_until(host.reload(
        vec![Orb::new("counter", 1).service(service(40, &kept, None))],
        5000,
    ))
    .unwrap();
    assert_eq!(
        reference.state::<Counter>().unwrap().value().unwrap().count,
        5
    );
    let handles = kept.borrow().clone();
    assert_eq!(handles.len(), 2);
    assert_eq!(handles[1].read().unwrap().count, 5);
    assert_eq!(handles[1].snapshot().unwrap().revision, 1);
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_handle_refuses_the_context_of_another_object_and_host() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept = Kept::default();
    let target = kept.clone();
    host.install(vec![Orb::new("counter", 1).service(
        service(1, &kept, None).method("foreign", move |_, context, (): ()| {
            let state = target.borrow()[0].clone();
            async move { state.update(&context, |value| value.count = 2).map(|_| ()) }
        }),
    )])
    .unwrap();
    let first = acquire(&mut pool, &host, "first");
    let second = acquire(&mut pool, &host, "second");
    let state = kept.borrow()[0].clone();
    let called = second.clone();
    let foreign = pool
        .run_until(host.root("host", move |context| {
            async move { called.call::<_, ()>(&context, "foreign", ()).await }.boxed_local()
        }))
        .unwrap_err();
    assert_eq!(
        (foreign.code, foreign.reason.as_str()),
        (Code::Forbidden, "state_owner")
    );
    let handle = state.clone();
    let root = from_root(&mut pool, &host, move |context| {
        handle.update(&context, |value| value.count = 2).map(|_| ())
    })
    .unwrap_err();
    assert_eq!(
        (root.code, root.reason.as_str()),
        (Code::Forbidden, "state_owner")
    );
    let mut other_pool = LocalPool::new();
    let other = Host::new(other_pool.spawner());
    let handle = state.clone();
    let hosted = from_root(&mut other_pool, &other, move |context| {
        handle.update(&context, |value| value.count = 2).map(|_| ())
    })
    .unwrap_err();
    assert_eq!(
        (hosted.code, hosted.reason.as_str()),
        (Code::Forbidden, "state_owner")
    );
    let outside = from_root(&mut pool, &host, |context| {
        context.state::<Counter>().map(|_| ())
    })
    .unwrap_err();
    assert_eq!(
        (outside.code, outside.reason.as_str()),
        (Code::Forbidden, "state_owner")
    );
    assert_eq!(state.read().unwrap().count, 1);
    assert_eq!(state.snapshot().unwrap().revision, 0);
    first.release().unwrap();
    second.release().unwrap();
    other_pool.run_until(other.close()).unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_handle_answers_gone_after_the_object_is_removed() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept = Kept::default();
    host.install(vec![
        Orb::new("counter", 1).service(service(1, &kept, None)),
    ])
    .unwrap();
    let reference = acquire(&mut pool, &host, "main");
    let state = kept.borrow()[0].clone();
    reference.release().unwrap();
    pool.run_until_stalled();
    let gone = state.read().unwrap_err();
    assert_eq!((gone.code, gone.reason.as_str()), (Code::Gone, "state"));
    assert_eq!(state.snapshot().unwrap_err().code, Code::Gone);
    assert_eq!(state.readable().value().unwrap_err().code, Code::Gone);
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_cancelled_task_context_refuses_the_update_and_keeps_the_value() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept = Kept::default();
    let reported = expect_task();
    host.install(vec![Orb::new("counter", 1).service(service(
        1,
        &kept,
        Some(|state, scope| {
            async move {
                let result = scope
                    .root(move |context| {
                        async move {
                            context.cancel()?;
                            Ok(state.update(&context, |value| value.count = 2)?.count)
                        }
                        .boxed_local()
                    })
                    .await;
                report(result);
                Ok(())
            }
            .boxed_local()
        }),
    ))])
    .unwrap();
    let reference = acquire(&mut pool, &host, "main");
    assert_eq!(
        pool.run_until(reported).unwrap().unwrap_err().code,
        Code::Cancelled
    );
    let state = reference.state::<Counter>().unwrap();
    assert_eq!(state.value().unwrap().count, 1);
    assert_eq!(reference.state_snapshot().unwrap().0.revision, 0);
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_validate_refusal_from_a_task_keeps_the_previous_value() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept = Kept::default();
    let reported = expect_task();
    host.install(vec![Orb::new("counter", 1).service(service(
        1,
        &kept,
        Some(|state, scope| {
            async move {
                let result = scope
                    .root(move |context| {
                        async move { Ok(state.update(&context, |value| value.count = 9)?.count) }
                            .boxed_local()
                    })
                    .await;
                report(result);
                Ok(())
            }
            .boxed_local()
        }),
    ))])
    .unwrap();
    let reference = acquire(&mut pool, &host, "main");
    let refused = pool.run_until(reported).unwrap().unwrap_err();
    assert_eq!(
        (refused.code, refused.reason.as_str()),
        (Code::Invalid, "state_validation")
    );
    assert_eq!(
        reference.state::<Counter>().unwrap().value().unwrap().count,
        1
    );
    assert_eq!(reference.state_snapshot().unwrap().0.revision, 0);
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_stateful_factory_that_declares_no_state_fails_the_object() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![Orb::new("counter", 1).service(
        Service::new("counter", |_| Ok(())).state::<Counter>(contract(Ty::U32, 1)),
    )])
    .unwrap();
    let failed = host
        .get("counter", vec!["main".into()], "host")
        .err()
        .unwrap();
    assert_eq!(
        (failed.code, failed.reason.as_str()),
        (Code::Invalid, "state")
    );
    pool.run_until(host.close()).unwrap();
}

#[test]
fn another_services_state_type_and_internal_state_are_refused() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let refusals = Rc::new(RefCell::new(Vec::<Error>::new()));
    let record = |refusals: &Rc<RefCell<Vec<Error>>>, error: Error| {
        refusals.borrow_mut().push(error.clone());
        error
    };
    let wire = {
        let refusals = refusals.clone();
        Service::new("wire", move |declaration| {
            declaration
                .state(Wire(json!({"count":0,"items":[]})))
                .map_err(|error| record(&refusals, error))
        })
        .state::<Counter>(contract(Ty::U32, 1))
    };
    let internal = {
        let refusals = refusals.clone();
        Service::new("internal", move |declaration| {
            declaration
                .internal_state(0_u32, 1, |_| Ok(()))
                .map_err(|error| record(&refusals, error))
        })
        .state::<Counter>(contract(Ty::U32, 1))
    };
    let plain = {
        let refusals = refusals.clone();
        Service::new("plain", move |declaration| {
            declaration
                .state(counter(0))
                .map_err(|error| record(&refusals, error))
        })
    };
    let typed = Service::new("typed", |declaration| declaration.state(counter(0)))
        .state::<Counter>(contract(Ty::U32, 1))
        .method("wire", |_, context, (): ()| async move {
            context.state::<Wire>().map(|_| ())
        });
    let root = refusals.clone();
    host.install(vec![
        Orb::new("refusals", 1)
            .create(move |declaration| {
                let refused = declaration.state(counter(0)).err().unwrap();
                root.borrow_mut().push(refused);
                Ok(())
            })
            .service(wire)
            .service(internal)
            .service(plain)
            .service(typed),
    ])
    .unwrap();
    for name in ["wire", "internal", "plain"] {
        assert!(host.get(name, vec!["main".into()], "host").is_err());
    }
    let typed = acquire_named(&mut pool, &host, "typed", "main");
    let called = typed.clone();
    let wrong = pool
        .run_until(host.root("host", move |context| {
            async move { called.call::<_, ()>(&context, "wire", ()).await }.boxed_local()
        }))
        .unwrap_err();
    let reasons = refusals
        .borrow()
        .iter()
        .map(|error| (error.code, error.reason.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        reasons,
        [
            (Code::Invalid, "state".to_owned()),
            (Code::Invalid, "state_type".to_owned()),
            (Code::Invalid, "state_type".to_owned()),
            (Code::Invalid, "state".to_owned()),
        ]
    );
    assert_eq!(
        (wrong.code, wrong.reason.as_str()),
        (Code::Invalid, "state_type")
    );
    typed.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_value_of_another_rust_type_reads_through_its_canonical_form() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept = Kept::default();
    host.install(vec![
        Orb::new("counter", 1).service(service(3, &kept, None)),
    ])
    .unwrap();
    let reference = acquire(&mut pool, &host, "main");
    let wire = reference.state::<Wire>().unwrap();
    let first = wire.value().unwrap();
    assert_eq!(first.0, json!({"count":3,"items":[]}));
    assert!(Rc::ptr_eq(&first, &wire.value().unwrap()));
    let native = reference.state::<Counter>().unwrap().value().unwrap();
    assert!(Rc::ptr_eq(&native, &kept.borrow()[0].read().unwrap()));
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_handle_refuses_another_orbs_invocation_on_the_same_host() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept = Kept::default();
    let target = kept.clone();
    host.install(vec![
        Orb::new("owner", 1).service(service(1, &kept, None)),
        Orb::new("other", 1).service(Service::new("other", |_| Ok(())).method(
            "change",
            move |_, context, (): ()| {
                let state = target.borrow()[0].clone();
                async move {
                    state.update(&context, |_| unreachable!("foreign change ran"))?;
                    Ok(())
                }
            },
        )),
    ])
    .unwrap();
    let owner = acquire(&mut pool, &host, "main");
    let other = acquire_named(&mut pool, &host, "other", "main");
    let called = other.clone();
    let error = pool
        .run_until(host.root("host", move |context| {
            async move { called.call::<_, ()>(&context, "change", ()).await }.boxed_local()
        }))
        .unwrap_err();
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Forbidden, "state_owner")
    );
    assert_eq!(owner.state_snapshot().unwrap().0.revision, 0);
    other.release().unwrap();
    owner.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_hand_written_codec_cannot_declare_or_publish_a_wrong_field() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let service = Service::new("counter", |declaration| {
        let initial = if declaration.address()?.key == ["invalid"] {
            Counter::WRONG_FIELD
        } else {
            1
        };
        declaration.state(counter(initial))
    })
    .state::<Counter>(contract(Ty::U32, 1))
    .method("malformed", |state, context, (): ()| async move {
        state.update(&context, |value| value.count = Counter::WRONG_FIELD)?;
        Ok(())
    });
    host.install(vec![Orb::new("counter", 1).service(service)])
        .unwrap();
    let error = host
        .get("counter", vec!["invalid".into()], "host")
        .err()
        .unwrap();
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Invalid, "state")
    );

    let reference = acquire(&mut pool, &host, "main");
    let seen = Rc::new(RefCell::new(Vec::new()));
    let observation = reference
        .state::<Counter>()
        .unwrap()
        .subscribe({
            let seen = seen.clone();
            move |value| {
                seen.borrow_mut().push(value.count);
                Ok(())
            }
        })
        .unwrap();
    let called = reference.clone();
    let error = pool
        .run_until(host.root("host", move |context| {
            async move { called.call::<_, ()>(&context, "malformed", ()).await }.boxed_local()
        }))
        .unwrap_err();
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Invalid, "state")
    );
    assert_eq!(*seen.borrow(), [1]);
    assert_eq!(reference.state_snapshot().unwrap().0.revision, 0);

    drop(observation);
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}
