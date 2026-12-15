use super::*;
use crate::Limits;
use futures::{executor::LocalPool, future::pending, poll};
use tembra::{Host, Orb, Service, core::Code};

#[tokio::test(start_paused = true)]
async fn default_and_propagated_deadlines_drop_pending_callbacks() {
    let timeout = Duration::from_millis(Limits::default().timeout_ms);
    assert_eq!(timeout, Duration::from_secs(30));

    for (propagated, budget) in [(false, timeout), (true, Duration::from_secs(2))] {
        let started = tokio::time::Instant::now();
        let supplied = propagated.then(|| (started + budget).into_std());
        let before = Instant::now();
        let at = callback_deadline(timeout, supplied).unwrap();
        if let Some(supplied) = supplied {
            assert_eq!(at, supplied);
        } else {
            assert!((before + timeout..=Instant::now() + timeout).contains(&at));
        }
        let (live, ended) = oneshot::channel::<()>();
        let mut call = std::pin::pin!(within(at, async move {
            let _live = live;
            pending::<()>().await;
        }));
        assert!(poll!(&mut call).is_pending());
        tokio::time::advance(budget - Duration::from_millis(10)).await;
        assert!(poll!(&mut call).is_pending());
        tokio::time::advance(Duration::from_millis(20)).await;
        assert_eq!(call.await, None);
        assert!(ended.await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn remote_stream_credit_wait_outlives_the_default_callback_budget() {
    let budget = Duration::from_millis(Limits::default().timeout_ms);
    let deadline = callback_deadline(budget, None).unwrap();
    let (remote, opening) = tokio::sync::watch::channel(false);
    let (credit, read) = oneshot::channel::<()>();
    let mut producer = std::pin::pin!(within_callback(deadline, Some(opening), read));
    assert!(poll!(&mut producer).is_pending());
    let _admission = RemoteStreamAdmission::hold(remote);
    assert!(poll!(&mut producer).is_pending());
    tokio::time::advance(budget + Duration::from_secs(1)).await;
    assert!(poll!(&mut producer).is_pending());
    credit.send(()).unwrap();
    assert_eq!(producer.await, Some(Ok(())));
}

#[tokio::test(start_paused = true)]
async fn remote_publication_racing_the_timer_preserves_a_completed_producer() {
    let budget = Duration::from_secs(1);
    let deadline = tokio::time::Instant::now() + budget;
    let (remote, opening) = tokio::sync::watch::channel(false);
    let (resume, ready) = oneshot::channel::<()>();
    let mut producer = std::pin::pin!(within_callback(
        deadline.into_std(),
        Some(opening),
        async move {
            ready.await.unwrap();
            RemoteStreamAdmission::hold(remote)
        },
    ));
    assert!(poll!(&mut producer).is_pending());
    tokio::time::advance(budget + Duration::from_secs(1)).await;
    resume.send(()).unwrap();
    assert!(producer.await.is_some());
}

#[tokio::test(start_paused = true)]
async fn expired_dispatches_refuse_entry_and_discard_late_results() {
    let at = tokio::time::Instant::now() + Duration::from_secs(1);
    let late = within(at.into_std(), async {
        tokio::time::advance(Duration::from_secs(2)).await;
        7
    });
    assert_eq!(late.await, None);

    let skipped = within(at.into_std(), async {
        panic!("expired callback was polled")
    });
    assert_eq!(skipped.await, None);
}

#[test]
fn factory_readiness_waits_for_the_permit_and_a_caller_can_cancel() {
    let engine = Engine::new(Limits::default()).unwrap();
    let io = crate::io::SourceIo::new(
        &engine.providers,
        &[],
        &crate::Grants::default(),
        &crate::Cli::default(),
    )
    .unwrap();
    let session = Session::spawn(
        &engine,
        "readiness".into(),
        io,
        |commands, _, _| async move {
            while commands.recv().is_ok() {}
            Vec::new()
        },
    )
    .unwrap();
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let held = pool.run_until(session.reserve_factory()).unwrap();
    let (waiting, queued) = oneshot::channel();
    let waiting = Cell::new(Some(waiting));
    host.install(vec![Orb::new("readiness", 1).service(
        Service::new("readiness::test", |_| Ok(())).before_create(move || {
            let session = session.clone();
            let waiting = waiting.take();
            async move {
                let mut permit = std::pin::pin!(session.reserve_factory());
                assert!(poll!(&mut permit).is_pending());
                waiting.unwrap().send(()).unwrap();
                permit.await
            }
        }),
    )])
    .unwrap();
    let reference = Rc::new(
        host.get("readiness::test", vec!["main".into()], "caller")
            .unwrap(),
    );
    pool.run_until(queued).unwrap();

    pool.run_until(host.root("caller", move |context| {
        async move {
            let waiting =
                context.get("readiness::test", vec!["main".into()], Default::default())?;
            let mut ready = std::pin::pin!(waiting.ready_with_context(&context));
            assert!(poll!(&mut ready).is_pending());
            context.cancel()?;
            assert_eq!(ready.await.unwrap_err().code, Code::Cancelled);
            Ok(())
        }
        .boxed_local()
    }))
    .unwrap();

    pool.run_until(async {
        let mut ready = std::pin::pin!(reference.ready());
        assert!(poll!(&mut ready).is_pending());
        drop(held);
        ready.await.unwrap();
    });
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn factory_readiness_preserves_the_failure_code() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![Orb::new("readiness", 1).service(
        Service::<()>::new_async("readiness::test", |_| async {
            Err(tembra::Error::invalid("factory_test", "factory refused"))
        }),
    )])
    .unwrap();
    let reference = host
        .get("readiness::test", vec!["main".into()], "caller")
        .unwrap();
    pool.run_until(host.settled());
    let error = pool.run_until(reference.ready()).unwrap_err();
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Invalid, "factory_test")
    );
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn cancellation_bypasses_a_full_callback_event_queue_and_settles() {
    let engine = Engine::new(Limits::default()).unwrap();
    let io = crate::io::SourceIo::new(
        &engine.providers,
        &[],
        &crate::Grants::default(),
        &crate::Cli::default(),
    )
    .unwrap();
    let scope = io.scope().clone();
    let (fill, start) = oneshot::channel();
    let (full, saturated) = oneshot::channel();
    let session = Session::spawn(
        &engine,
        "saturated".into(),
        io,
        |commands, _, _| async move {
            let command = commands.recv().unwrap();
            start.await.unwrap();
            let ended = scope.cancelled();
            // Fill the ordinary budget with two maximum-size packets.
            for _ in 0..2 {
                let (reply, _) = oneshot::channel();
                command
                    .events
                    .try_send(Event::Host {
                        id: request_id(),
                        packet: " ".repeat(Limits::default().packet_bytes),
                        asynchronous: true,
                        coded: false,
                        reply,
                    })
                    .unwrap();
            }
            let (reply, _) = oneshot::channel();
            assert!(matches!(
                command.events.try_send(Event::Host {
                    id: request_id(),
                    packet: String::new(),
                    asynchronous: true,
                    coded: false,
                    reply,
                }),
                Err(EventSendError::Full(_))
            ));
            full.send(()).unwrap();
            ended.await;
            command
                .events
                .send(Event::Done(Err("callback stopped".into())))
                .await
                .unwrap();
            while commands.recv().is_ok() {}
            Vec::new()
        },
    )
    .unwrap();
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let called = session.clone();
    pool.run_until(host.root("caller", move |context| {
        async move {
            let signal = context.signal();
            let permit = called.admit(Some(&signal), None).await?;
            let mut dispatch = std::pin::pin!(called.dispatch(
                permit,
                Operation::Start,
                Some(&signal),
                Value::Null,
                Carrier::None,
                async |_, _, _| Ok(Reply::from(Value::Null)),
            ));
            assert!(poll!(&mut dispatch).is_pending());
            fill.send(()).unwrap();
            saturated.await.unwrap();
            context.cancel()?;
            let error = dispatch.await.unwrap_err();
            assert_eq!(
                (error.code, error.reason.as_str()),
                (Code::Cancelled, "root")
            );
            let permit = called.reserve_factory().await?;
            assert!(!called.0.busy.get());
            assert!(!called.scope().active());
            drop(permit);
            Ok(())
        }
        .boxed_local()
    }))
    .unwrap();
    drop(session);
    pool.run_until(host.close()).unwrap();
    assert_eq!(engine.instances(), 0);
}

#[test]
fn dispatch_preserves_a_confirmed_value_after_cancellation() {
    let engine = Engine::new(Limits::default()).unwrap();
    let io = crate::io::SourceIo::new(
        &engine.providers,
        &[],
        &crate::Grants::default(),
        &crate::Cli::default(),
    )
    .unwrap();
    let session = Session::spawn(
        &engine,
        "confirmed".into(),
        io,
        |commands, _, _| async move {
            let command = commands.recv().unwrap();
            let (reply, received) = oneshot::channel();
            command
                .events
                .send(Event::Host {
                    id: request_id(),
                    packet: String::new(),
                    asynchronous: false,
                    coded: false,
                    reply,
                })
                .await
                .unwrap();
            let value = received.await.unwrap().unwrap();
            command.events.send(Event::Done(Ok(value))).await.unwrap();
            while commands.recv().is_ok() {}
            Vec::new()
        },
    )
    .unwrap();
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let called = session.clone();
    let result = pool
        .run_until(host.root("caller", move |context| {
            async move {
                let signal = context.signal();
                let permit = called.admit(Some(&signal), None).await?;
                called
                    .dispatch(
                        permit,
                        Operation::Start,
                        Some(&signal),
                        Value::Null,
                        Carrier::None,
                        async |_, _, _| {
                            context.cancel()?;
                            Ok(Reply::from(Value::Bool(signal.is_cancelled())))
                        },
                    )
                    .await
            }
            .boxed_local()
        }))
        .unwrap();
    assert_eq!(result, Value::Bool(true));
    drop(session);
    pool.run_until(host.close()).unwrap();
}

#[test]
fn quarantine_keeps_its_first_cause_after_mutex_poisoning() {
    let poison = Mutex::new(None);
    let _ = std::panic::catch_unwind(|| {
        let _held = poison.lock().unwrap();
        panic!("poison quarantine state");
    });
    quarantine(&poison, "the first worker failure");
    quarantine(&poison, "a later failure");
    let error = quarantine_error(&poison).unwrap();
    assert_eq!(
        (error.code, error.reason.as_str(), error.message.as_str()),
        (
            Code::Unavailable,
            "wasm_executor_quarantined",
            "the first worker failure"
        ),
    );
}
