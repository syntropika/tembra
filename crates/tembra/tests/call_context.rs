//! A native method reads the address of the object running its call, and writes a record for the
//! host's log observer, attributed to its Orb by the host. Without an observer the record is
//! dropped, a later observer replaces an earlier one, and a root, which runs no call, has neither.
//! The host releases its observer when it closes.
use futures::{FutureExt, executor::LocalPool};
use std::{cell::RefCell, rc::Rc};
use tembra::{Host, LogRecord, Orb, Service};

/// The records an observer saw.
type Records = Rc<RefCell<Vec<LogRecord>>>;

/// An observer that keeps the records it sees in `records`.
fn keep(records: &Records) -> impl Fn(&LogRecord) + 'static {
    let records = records.clone();
    move |record| records.borrow_mut().push(record.clone())
}

/// A journal whose `write` logs its text and answers the key and principal of its object.
fn journal() -> Orb {
    Orb::new("notes", 1).service(Service::new("notes::journal", |_| Ok(())).method(
        "write",
        |_, context, (text,): (String,)| async move {
            context.log("info", text)?;
            let address = context.address()?;
            Ok((address.key, address.principal))
        },
    ))
}

/// Install the journal in a host `observe` sets up, and write `text` to the object `room/7` of
/// `alice`.
fn write(observe: impl FnOnce(&Host), text: &str) -> (Vec<String>, String) {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    observe(&host);
    host.install(vec![journal()]).unwrap();
    let key = vec!["room".to_owned(), "7".to_owned()];
    let reference = Rc::new(host.get("notes::journal", key, "alice").unwrap());
    let called = reference.clone();
    let text = text.to_owned();
    let written = pool
        .run_until(host.root("alice", move |context| {
            async move {
                // A root runs no call: no object answers it and no Orb writes from it.
                assert_eq!(context.address().unwrap_err().reason, "context");
                assert_eq!(context.log("info", "lost").unwrap_err().reason, "context");
                called
                    .call::<_, (Vec<String>, String)>(&context, "write", (text,))
                    .await
            }
            .boxed_local()
        }))
        .unwrap();
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
    written
}

/// The records an observer saw, as `(orb, level, message)`.
fn logged(records: &Records) -> Vec<(String, String, String)> {
    records
        .borrow()
        .iter()
        .map(|record| {
            (
                record.orb.clone(),
                record.level.clone(),
                record.message.clone(),
            )
        })
        .collect()
}

#[test]
fn a_call_reads_its_object_and_logs_for_the_observer() {
    let records = Records::default();
    let (key, principal) = write(|host| host.on_log(keep(&records)), "hello");
    assert_eq!(
        (key.join("/"), principal.as_str()),
        ("room/7".to_owned(), "alice")
    );
    assert_eq!(
        logged(&records),
        [("notes".to_owned(), "info".to_owned(), "hello".to_owned())]
    );
}

#[test]
fn without_an_observer_a_record_is_dropped() {
    let (key, _) = write(|_| {}, "unheard");
    assert_eq!(key.join("/"), "room/7");
}

#[test]
fn a_later_observer_replaces_the_earlier_one() {
    let (earlier, later) = (Records::default(), Records::default());
    write(
        |host| {
            host.on_log(keep(&earlier));
            host.on_log(keep(&later));
        },
        "once",
    );
    assert!(earlier.borrow().is_empty(), "{:?}", earlier.borrow());
    assert_eq!(
        logged(&later),
        [("notes".to_owned(), "info".to_owned(), "once".to_owned())]
    );
}

/// The host releases its observer when it closes, as it releases its other callbacks, so an
/// observer that holds the host does not keep it alive.
#[test]
fn closing_the_host_releases_its_observer() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let holder = Rc::new(host.clone());
    let held = Rc::downgrade(&holder);
    host.on_log(move |_| {
        let _host: &Host = &holder;
    });
    pool.run_until(host.close()).unwrap();
    assert!(
        held.upgrade().is_none(),
        "the host kept its observer after it closed"
    );
}

#[test]
fn a_native_result_after_the_deadline_keeps_the_first_cause() {
    use futures::channel::oneshot;
    use std::{
        cell::Cell,
        time::{Duration, Instant},
    };
    use tembra::core::Code;

    for cancel in [false, true] {
        let (entered, started) = oneshot::channel();
        let entered = Cell::new(Some(entered));
        let (release, resume) = oneshot::channel();
        let resume = Cell::new(Some(resume));
        let mut pool = LocalPool::new();
        let host = Host::new(pool.spawner());
        let (open, opening) = oneshot::channel::<()>();
        let opening = Cell::new(Some(opening));
        host.install(vec![
            Orb::new("late", 1)
                .service(Service::<()>::new_async("late::loading", move |_| {
                    let opening = opening.take().unwrap();
                    async move {
                        opening.await.unwrap();
                        Ok(())
                    }
                }))
                .service(Service::new("late::test", |_| Ok(())).method(
                    "finish",
                    move |_, _, (): ()| {
                        let resume = resume.take().unwrap();
                        entered.take().unwrap().send(()).unwrap();
                        async move {
                            resume.await.unwrap();
                            Ok(42_u32)
                        }
                    },
                )),
        ])
        .unwrap();
        let reference = Rc::new(
            host.get("late::test", vec!["main".into()], "caller")
                .unwrap(),
        );
        let called = reference.clone();
        let observing = host.clone();
        let loading = host
            .get("late::loading", vec!["main".into()], "caller")
            .unwrap();
        let error = pool
            .run_until(host.root("caller", move |root| {
                async move {
                    let at = Instant::now() + Duration::from_millis(100);
                    let caller = root.with_deadline(at)?;
                    let finish = async move {
                        started.await.unwrap();
                        if cancel {
                            root.cancel().unwrap();
                        }
                        // Wait on a separate root so early cancellation does not release the callback.
                        observing
                            .root("caller", move |watcher| {
                                async move {
                                    let expiry = watcher.with_deadline(at)?;
                                    assert_eq!(
                                        loading.ready_with_context(&expiry).await.unwrap_err().code,
                                        Code::Expired
                                    );
                                    open.send(()).unwrap();
                                    loading.release()?;
                                    Ok(())
                                }
                                .boxed_local()
                            })
                            .await
                            .unwrap();
                        release.send(()).unwrap();
                    };
                    let (result, ()) =
                        futures::join!(called.call::<_, u32>(&caller, "finish", ()), finish);
                    result
                }
                .boxed_local()
            }))
            .unwrap_err();
        let expected = if cancel {
            (Code::Cancelled, "root")
        } else {
            (Code::Expired, "deadline")
        };
        assert_eq!((error.code, error.reason.as_str()), expected);
        reference.release().unwrap();
        pool.run_until(host.close()).unwrap();
    }
}
