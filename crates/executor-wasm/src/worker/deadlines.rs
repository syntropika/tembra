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

    let waiting = reference.clone();
    pool.run_until(host.root("caller", move |context| {
        async move {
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
