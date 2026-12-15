use super::*;

#[test]
fn out_of_order_ids_compact_the_bounded_history() {
    let mut ids = RequestIds::default();
    let limit = RequestIds::MAX_RANGES as u64;
    for id in (1..=limit).map(|id| id * 2) {
        ids.insert(id).unwrap();
    }
    let next_sparse = (limit + 1) * 2;
    let error = ids.insert(next_sparse).unwrap_err();
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Exhausted, "request_ids")
    );
    for id in (1..=limit).map(|id| id * 2 - 1) {
        ids.insert(id).unwrap();
    }
    assert_eq!(ids.0, BTreeMap::from([(1, limit * 2)]));
    assert_eq!(ids.insert(limit).unwrap_err().code, Code::Invalid);
    ids.insert(next_sparse).unwrap();
}

use crate::host::TEST_CLOCK;
use crate::{Orb, Service};
use futures::{executor::LocalPool, future::poll_fn, task::AtomicWaker};
use std::task::{Context as Task, Poll};
use tembra_contracts::{
    Entry, Function, FunctionKind, Interface, Item, Kind, Model, PreparedContract, Ty,
};

#[derive(Default)]
struct Carrier {
    blocked: Cell<bool>,
    waiting: Cell<bool>,
    wake: AtomicWaker,
    frames: RefCell<Vec<Value>>,
}

impl Carrier {
    fn connect(self: &Rc<Self>, host: &Host, admit_while_blocked: bool) -> Connection {
        let wait = self.clone();
        let write = self.clone();
        let connection = serve_with_backpressure(
            host.clone(),
            Options::new("reader".into(), |_, _| true),
            move |kind, bytes| {
                let wait = wait.clone();
                poll_fn(move |cx| {
                    wait.wake.register(cx.waker());
                    if kind == FrameKind::Ordinary
                        && (bytes != 0 || !admit_while_blocked)
                        && wait.blocked.get()
                    {
                        wait.waiting.set(true);
                        Poll::Pending
                    } else {
                        Poll::Ready(Ok(()))
                    }
                })
            },
            move |_, frame| {
                write
                    .frames
                    .borrow_mut()
                    .push(serde_json::from_slice(&frame).unwrap());
                Ok(())
            },
        );
        receive(
            &connection,
            json!({"op":"hello","payload":{"version":2,"maxFrame":65536}}),
        );
        connection
    }

    fn unblock(&self) {
        self.blocked.set(false);
        self.wake.wake();
    }

    fn reply(&self) -> Value {
        self.frames.borrow_mut().pop().unwrap()
    }
}

fn receive(connection: &Connection, message: Value) {
    connection
        .receive(&serde_json::to_vec(&message).unwrap())
        .unwrap();
}

struct ResetClock;

impl Drop for ResetClock {
    fn drop(&mut self) {
        TEST_CLOCK.set(None);
    }
}

#[test]
fn queued_and_entered_requests_preserve_the_first_cause() {
    let _reset = ResetClock;
    let start = Instant::now();
    for queued in [true, false] {
        for cancel_at in [9, 11] {
            TEST_CLOCK.set(Some(start));
            let mut pool = LocalPool::new();
            let host = Host::new(pool.spawner());
            let carrier = Rc::new(Carrier::default());
            let entered = Rc::new(Cell::new(false));
            let observed = entered.clone();
            let (finish, settling) = oneshot::channel::<()>();
            let settling = Cell::new(Some(settling));
            host.install(vec![Orb::new("timed", 1).service(
                Service::new("timed", |_| Ok(())).method("run", move |_, _, (): ()| {
                    let settling = settling.take().unwrap();
                    observed.set(true);
                    async move {
                        settling.await.unwrap();
                        Err::<u32, _>(Error::invalid("callback", "callback stopped"))
                    }
                }),
            )])
            .unwrap();
            let connection = carrier.connect(&host, false);
            receive(
                &connection,
                json!({"id":1,"op":"get","payload":{"service":"timed","key":["main"]}}),
            );
            pool.run_until_stalled();
            let reference = carrier.reply()["ok"]["reference"].clone();
            carrier.blocked.set(queued);
            receive(
                &connection,
                json!({"id":2,"op":"call","payload":{
                    "reference":reference,"method":"run","arguments":[],"timeoutMs":10
                }}),
            );
            pool.run_until_stalled();
            assert_eq!(entered.get(), !queued);
            assert_eq!(carrier.waiting.get(), queued);
            TEST_CLOCK.set(Some(start + Duration::from_millis(cancel_at)));
            receive(&connection, json!({"op":"cancel","payload":{"id":2}}));
            if queued {
                TEST_CLOCK.set(Some(start + Duration::from_millis(12)));
            }
            carrier.unblock();
            finish.send(()).unwrap();
            pool.run_until_stalled();
            let reply = carrier.reply();
            let expected = match (cancel_at, queued) {
                (9, true) => ("cancelled", "request"),
                (9, false) => ("cancelled", "root"),
                _ => ("expired", "deadline"),
            };
            assert_eq!(reply["id"], 2);
            assert_eq!(reply["error"]["code"], expected.0);
            assert_eq!(reply["error"]["reason"], expected.1);
            assert_eq!(entered.get(), !queued);
            connection.close();
            pool.run_until(host.close()).unwrap();
        }
    }
}

struct EmptyStream;

impl crate::portable::ByteSource for EmptyStream {
    fn poll_next(&mut self, _: &mut Task<'_>) -> Poll<Option<Result<Vec<u8>>>> {
        Poll::Ready(None)
    }

    fn close(&mut self) {}

    fn poll_closed(&mut self, _: &mut Task<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn stream_header_capacity_spends_the_producers_default_opening_deadline() {
    let _reset = ResetClock;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(30);
    TEST_CLOCK.set(Some(start));
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let binding = "test:opening/streams@1.0.0";
    let contract = PreparedContract::new(Model {
        world: "provider".into(),
        package: Some("test:opening@1.0.0".into()),
        types: vec![Kind::Stream(Some(Ty::U8))],
        imports: vec![],
        exports: vec![Entry {
            key: binding.into(),
            item: Item::Interface(Interface {
                contract: Some(binding.into()),
                name: Some("streams".into()),
                resources: BTreeMap::new(),
                explicit: true,
                functions: vec![Function {
                    name: "open".into(),
                    kind: FunctionKind::AsyncFreestanding,
                    params: vec![],
                    result: Some(Ty::Ref(0)),
                }],
            }),
        }],
    })
    .unwrap();
    let signature = contract
        .service_signatures()
        .unwrap()
        .remove(binding)
        .unwrap();
    let service = format!("streams::{binding}");
    host.install(vec![
        Orb::new("streams", 1).service(
            Service::new(&service, |_| Ok(()))
                .signature(Some(signature))
                .contract(binding, &contract.encode())
                .payload_method("open", move |_, context, _| async move {
                    assert!(context.deadline()?.is_none());
                    let context = context.with_callback_deadline(deadline)?;
                    assert_eq!(context.deadline()?, Some(deadline));
                    let mut head = Payload::data(Value::Null);
                    let index = head.attach_stream(ByteStream::new(EmptyStream));
                    head.map_value(|_| Ok(json!(index)))
                }),
        ),
    ])
    .unwrap();
    let carrier = Rc::new(Carrier::default());
    let connection = carrier.connect(&host, true);
    receive(
        &connection,
        json!({"id":1,"op":"get","payload":{
            "service":service,"key":["main"],"resources":1
        }}),
    );
    pool.run_until_stalled();
    let claim = carrier.reply()["ok"].clone();
    assert!(claim["signature"].is_string());
    carrier.blocked.set(true);
    receive(
        &connection,
        json!({"id":2,"op":"call","payload":{
            "reference":claim["reference"],"method":"open","input":"[]",
            "capabilities":{"signature":claim["signature"]}
        }}),
    );
    pool.run_until_stalled();
    assert!(carrier.waiting.get());
    assert_eq!(carrier.frames.borrow().len(), 1);
    TEST_CLOCK.set(Some(deadline + Duration::from_millis(1)));
    carrier.unblock();
    pool.run_until_stalled();
    let reply = carrier.reply();
    assert_eq!(reply["id"], 2);
    assert_eq!(reply["error"]["code"], "expired");
    assert_eq!(reply["error"]["reason"], "deadline");
    assert_eq!(carrier.frames.borrow().len(), 1);
    connection.close();
    pool.run_until(host.close()).unwrap();
}
