use futures::{FutureExt, executor::LocalPool};
use std::{cell::Cell, rc::Rc};
use tembra::{Error, Host, Orb, Service, core::Code};

#[test]
fn inspecting_an_orb_exposes_service_signatures_without_installing_or_executing_it() {
    const SERVICE: &str = "example:metadata/descriptor@1.0.0";
    const SIGNATURE: &str = "expected-descriptor-signature";
    let mut executor = LocalPool::new();
    let host = Host::new(executor.spawner());
    let orb_factories = Rc::new(Cell::new(0));
    let service_factories = Rc::new(Cell::new(0));
    let callbacks = Rc::new(Cell::new(0));
    let orb = Orb::new("native-metadata", 7)
        .create({
            let factories = orb_factories.clone();
            move |_| {
                factories.set(factories.get() + 1);
                Ok(())
            }
        })
        .service(
            Service::new(SERVICE, {
                let factories = service_factories.clone();
                move |_| {
                    factories.set(factories.get() + 1);
                    Ok(())
                }
            })
            .signature(Some(SIGNATURE.into()))
            .method("describe", {
                let callbacks = callbacks.clone();
                move |_, _, (): ()| {
                    callbacks.set(callbacks.get() + 1);
                    async { Ok("descriptor values require a call") }
                }
            }),
        );

    let declaration: &tembra::core::Orb = orb.declaration();
    assert!(std::ptr::eq(declaration, orb.declaration()));
    assert_eq!(declaration.name, "native-metadata");
    assert_eq!(declaration.api_version, 7);
    let descriptor = declaration
        .services
        .iter()
        .find(|service| service.name == SERVICE)
        .expect("the required descriptor service is declared");
    assert_eq!(descriptor.signature.as_deref(), Some(SIGNATURE));
    assert!(descriptor.methods.contains("describe"));
    executor.run_until_stalled();
    assert!(host.kernel().installed_orbs().is_empty());
    assert_eq!(orb_factories.get(), 0);
    assert_eq!(service_factories.get(), 0);
    assert_eq!(callbacks.get(), 0);
    drop(orb);
    executor.run_until(host.close()).unwrap();
}

#[test]
fn native_typed_values_validation_and_cleanup() {
    let mut executor = LocalPool::new();
    let host = Host::new(executor.spawner());
    let closed = Rc::new(Cell::new(0));
    let retained = closed.clone();
    let service = Service::new("counter", move |self_| {
        let closed = retained.clone();
        let connection = self_.resource(
            "connection",
            1,
            || Ok(()),
            move |_, _| {
                async move {
                    closed.set(closed.get() + 1);
                    Ok(())
                }
                .boxed_local()
            },
        )?;
        Ok((
            self_.internal_state(0_i32, 1, |value| {
                if (0..=100).contains(value) {
                    Ok(())
                } else {
                    Err(Error::invalid("range", "outside allowed range"))
                }
            })?,
            connection,
        ))
    })
    .method("set", |environment, context, (value,): (i32,)| async move {
        Ok(*environment.0.update(&context, |_| Ok(value))?)
    });
    host.install(vec![Orb::new("counter", 1).service(service)])
        .unwrap();
    let reference = Rc::new(host.get("counter", vec!["main".into()], "host").unwrap());
    executor
        .run_until(host.root("host", {
            let reference = reference.clone();
            move |context| {
                async move {
                    assert_eq!(
                        reference.call::<_, i32>(&context, "set", (42_i32,)).await?,
                        42
                    );
                    assert_eq!(
                        reference
                            .call::<_, i32>(&context, "set", (101_i32,))
                            .await
                            .unwrap_err()
                            .reason,
                        "range"
                    );
                    Ok(())
                }
                .boxed_local()
            }
        }))
        .unwrap();
    reference.release().unwrap();
    executor.run_until(host.close()).unwrap();
    assert_eq!(closed.get(), 1);
    assert_eq!(host.kernel().diagnostics().objects, 0);
}

#[test]
fn native_resources_open_through_the_engine_and_failed_activation_can_retry() {
    let mut executor = LocalPool::new();
    let host = Host::new(executor.spawner());
    let opens = Rc::new(Cell::new(0));
    let closes = Rc::new(Cell::new(0));
    let attempts = Rc::new(Cell::new(0));
    let service = Service::new("native.resources", {
        let (opens, closes, attempts) = (opens.clone(), closes.clone(), attempts.clone());
        move |declaration| {
            let (opened, closed) = (opens.clone(), closes.clone());
            let base = declaration.resource(
                "base",
                1,
                move || {
                    opened.set(opened.get() + 1);
                    Ok(42_u32)
                },
                move |_, _| {
                    async move {
                        closed.set(closed.get() + 1);
                        Ok(())
                    }
                    .boxed_local()
                },
            )?;
            assert!(base.value().is_err(), "factories only declare resources");
            let attempt = attempts.clone();
            declaration.resource_async(
                "dependent",
                1,
                &[base.key()],
                move |_| {
                    async move {
                        let value = *base.value()?;
                        attempt.set(attempt.get() + 1);
                        if attempt.get() == 1 {
                            return Err(Error::invalid("open_once", "retryable opener failure"));
                        }
                        Ok(value)
                    }
                    .boxed_local()
                },
                |_, _| async { Ok(()) }.boxed_local(),
            )
        }
    })
    .method("read", |environment, _, (): ()| async move {
        Ok(*environment.value()?)
    });
    host.install(vec![Orb::new("native.resources", 1).service(service)])
        .unwrap();
    let first = host
        .get("native.resources", vec!["main".into()], "host")
        .unwrap();
    assert_eq!(
        executor.run_until(first.ready()).unwrap_err().reason,
        "open_once"
    );
    executor.run_until_stalled();
    assert_eq!(closes.get(), 1);
    assert_eq!(host.kernel().diagnostics().objects, 0);
    let next = Rc::new(
        host.get("native.resources", vec!["main".into()], "host")
            .unwrap(),
    );
    executor.run_until(next.ready()).unwrap();
    let value = executor
        .run_until(host.root("host", {
            let next = next.clone();
            move |context| {
                async move { next.call::<_, u32>(&context, "read", ()).await }.boxed_local()
            }
        }))
        .unwrap();
    assert_eq!(value, 42);
    first.release().unwrap();
    next.release().unwrap();
    executor.run_until(host.close()).unwrap();
    assert_eq!(opens.get(), 2);
    assert_eq!(closes.get(), 2);
    assert!(host.errors().is_empty());
}

#[test]
fn native_shutdown_signals_openers_but_waits_for_physical_settlement() {
    use futures::channel::oneshot;
    use std::{cell::RefCell, future::Future, task::Poll};
    let mut executor = LocalPool::new();
    let host = Host::new(executor.spawner());
    let cancelled = Rc::new(Cell::new(false));
    let (send, receive) = oneshot::channel();
    let receive = Rc::new(RefCell::new(Some(receive)));
    host.install(vec![Orb::new("pending", 1).service(Service::new(
        "pending",
        {
            let cancelled = cancelled.clone();
            move |declaration| {
                let cancelled = cancelled.clone();
                let receive = receive.borrow_mut().take().unwrap();
                declaration.resource_async(
                    "pending",
                    1,
                    &[],
                    move |context| {
                        async move {
                            let signal = context.signal();
                            signal.cancelled().await;
                            cancelled.set(true);
                            receive.await.unwrap();
                            signal.check()?;
                            Ok(())
                        }
                        .boxed_local()
                    },
                    |_, _| async { Ok(()) }.boxed_local(),
                )
            }
        },
    ))])
    .unwrap();
    let reference = host.get("pending", vec!["main".into()], "host").unwrap();
    executor.run_until_stalled();
    let mut closing = Box::pin(host.close());
    executor.run_until(futures::future::poll_fn(|context| {
        assert!(closing.as_mut().poll(context).is_pending());
        Poll::Ready(())
    }));
    executor.run_until_stalled();
    assert!(cancelled.get());
    assert_eq!(host.kernel().diagnostics().resources, 1);
    send.send(()).unwrap();
    executor.run_until(closing).unwrap();
    assert_eq!(host.kernel().diagnostics().resources, 0);
    assert_eq!(host.kernel().diagnostics().objects, 0);
    drop(reference);
}

/// A root resource whose open fails: the call waiting on the Orb's activation receives the
/// opener's error, the resources that opened close, and the Orb activates again on the next get.
#[test]
fn a_failed_root_open_answers_the_waiting_call_with_the_openers_error() {
    let mut executor = LocalPool::new();
    let host = Host::new(executor.spawner());
    let closes = Rc::new(Cell::new(0));
    let attempts = Rc::new(Cell::new(0));
    let orb = Orb::new("native.root", 1)
        .create({
            let (closes, attempts) = (closes.clone(), attempts.clone());
            move |self_| {
                let closed = closes.clone();
                self_.resource(
                    "a",
                    1,
                    || Ok(1_u32),
                    move |_, _| {
                        closed.set(closed.get() + 1);
                        async { Ok(()) }.boxed_local()
                    },
                )?;
                let attempt = attempts.clone();
                self_.resource(
                    "c",
                    1,
                    move || {
                        attempt.set(attempt.get() + 1);
                        if attempt.get() == 1 {
                            return Err(Error::invalid("down", "the store is down"));
                        }
                        Ok(2_u32)
                    },
                    |_, _| async { Ok(()) }.boxed_local(),
                )?;
                Ok(())
            }
        })
        .service(
            Service::new("native.root", |_| Ok(()))
                .method("read", |_, _, (): ()| async { Ok(7_u32) }),
        );
    host.install(vec![orb]).unwrap();
    let first = host
        .get("native.root", vec!["main".into()], "alice")
        .unwrap();
    let error = executor.run_until(first.ready()).unwrap_err();
    assert_eq!(
        (error.code, error.reason.as_str(), error.message.as_str()),
        (tembra::core::Code::Invalid, "down", "the store is down"),
        "{error}"
    );
    executor.run_until_stalled();
    assert_eq!(closes.get(), 1);
    assert!(host.errors().is_empty(), "{:?}", host.errors());
    let next = host
        .get("native.root", vec!["main".into()], "alice")
        .unwrap();
    executor.run_until(next.ready()).unwrap();
    assert_eq!(attempts.get(), 2);
    next.release().unwrap();
    executor.run_until(host.close()).unwrap();
    assert_eq!(closes.get(), 2);
}

/// The root of `provider` declares a resource whose opener fails once the test says so; an object
/// of `provider` waits on that activation, and so does an object of `client`, whose resource
/// depends on the provider's. The provider's object fails as its root did, with the opener's
/// error; the client's object, another Orb's scope that only depends on a resource of the failed
/// scope, is closed without that error: `cancelled/scope_closed`.
#[test]
fn a_failed_open_is_told_to_the_orbs_own_waiters_not_to_another_orbs_dependents() {
    use futures::channel::oneshot;
    use std::cell::RefCell;
    let mut executor = LocalPool::new();
    let host = Host::new(executor.spawner());
    let (fail, failing) = oneshot::channel::<()>();
    let failing = Rc::new(RefCell::new(Some(failing)));
    let base: Rc<RefCell<Option<tembra::ResourceKey>>> = Rc::default();
    let shared = base.clone();
    let provider = Orb::new("provider", 1)
        .create(move |declaration| {
            let failing = failing.borrow_mut().take().expect("one create");
            let resource = declaration.resource_async(
                "base",
                1,
                &[],
                move |_| {
                    async move {
                        let _ = failing.await;
                        Err::<(), _>(Error::invalid("base", "the base did not open"))
                    }
                    .boxed_local()
                },
                |_, _| async { Ok(()) }.boxed_local(),
            )?;
            *shared.borrow_mut() = Some(resource.key());
            Ok(())
        })
        .service(
            Service::new("provider", |_| Ok(())).method("ping", |_, _, (): ()| async { Ok(1_u32) }),
        );
    let client = Orb::new("client", 1).service(
        Service::new("client", move |declaration| {
            let key = base
                .borrow()
                .clone()
                .expect("the provider declared its base");
            declaration.resource_async(
                "link",
                1,
                &[key],
                |_| async { Ok(()) }.boxed_local(),
                |_, _| async { Ok(()) }.boxed_local(),
            )?;
            Ok(())
        })
        .method("ping", |_, _, (): ()| async { Ok(2_u32) }),
    );
    host.install(vec![provider, client]).unwrap();
    executor.run_until_stalled();
    let own = host.get("provider", vec!["main".into()], "alice").unwrap();
    let other = host.get("client", vec!["main".into()], "alice").unwrap();
    // Both wait on their activations as the base fails.
    let waiting = futures::future::join(own.ready(), other.ready());
    executor.run_until_stalled();
    fail.send(()).unwrap();
    let (refused, closed) = executor.run_until(waiting);
    let refused = refused.unwrap_err();
    assert_eq!(
        (
            refused.code,
            refused.reason.as_str(),
            refused.message.as_str()
        ),
        (Code::Invalid, "base", "the base did not open"),
        "{refused}"
    );
    let closed = closed.unwrap_err();
    assert_eq!(
        (closed.code, closed.reason.as_str()),
        (Code::Cancelled, "scope_closed"),
        "{closed}"
    );
    executor.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}
