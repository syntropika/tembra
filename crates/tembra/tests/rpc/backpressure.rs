//! A bounded carrier keeps output and continues to receive controls while the peer stops reading.
use super::*;
use futures::future::poll_fn;
use std::{
    collections::BTreeMap,
    future::Future,
    task::{Poll, Waker},
};
use tembra::rpc::{FrameKind, classify_request, serve_with_backpressure};

#[derive(Default)]
struct Carrier {
    ordinary: RefCell<Option<Value>>,
    control: RefCell<Vec<Value>>,
    waiting: RefCell<Vec<Waker>>,
    ready_replies: Cell<usize>,
}

impl Carrier {
    fn ready(
        self: Rc<Self>,
        lane: FrameKind,
        bytes: usize,
    ) -> impl Future<Output = tembra::Result<()>> {
        if lane == FrameKind::Ordinary && bytes > 0 {
            self.ready_replies.set(self.ready_replies.get() + 1);
        }
        poll_fn(move |cx| {
            if lane == FrameKind::Control || self.ordinary.borrow().is_none() {
                Poll::Ready(Ok(()))
            } else {
                self.waiting.borrow_mut().push(cx.waker().clone());
                Poll::Pending
            }
        })
    }

    fn write(&self, lane: FrameKind, frame: Vec<u8>) -> tembra::Result<()> {
        let frame = serde_json::from_slice(&frame).unwrap();
        match lane {
            FrameKind::Ordinary => assert!(self.ordinary.replace(Some(frame)).is_none()),
            FrameKind::Control => self.control.borrow_mut().push(frame),
        }
        Ok(())
    }

    fn read(&self) -> Value {
        let frame = self.ordinary.take().unwrap();
        for waker in self.waiting.take() {
            waker.wake();
        }
        frame
    }
}

#[test]
fn ready_replies_survive_saturation_and_cancel_reaches_a_running_call() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let (release, released) = oneshot::channel::<()>();
    let released = released.shared();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let observed = calls.clone();
    let cancelled = Rc::new(Cell::new(false));
    let noticed = cancelled.clone();
    host.install(vec![Orb::new("held", 1).service(
        Service::new("held", |_| Ok(())).method("run", move |_, ctx, (index,): (u64,)| {
            let (released, observed, noticed) =
                (released.clone(), observed.clone(), noticed.clone());
            async move {
                observed.borrow_mut().push(index);
                if index == 3 {
                    assert!(ctx.deadline()?.is_some());
                    ctx.signal().cancelled().await;
                    noticed.set(true);
                    ctx.check()?;
                } else if index <= 2 {
                    released.await.unwrap();
                }
                Ok(index)
            }
        }),
    )])
    .unwrap();
    let carrier = Rc::new(Carrier::default());
    let wait = carrier.clone();
    let write = carrier.clone();
    let mut limits = options();
    limits.max_pending = 4;
    let connection = serve_with_backpressure(
        host.clone(),
        limits,
        move |lane, bytes| wait.clone().ready(lane, bytes),
        move |lane, frame| write.write(lane, frame),
    );
    connection
        .receive(br#"{"op":"hello","payload":{"version":2,"maxFrame":65536}}"#)
        .unwrap();
    pool.run_until_stalled();
    assert_eq!(carrier.control.borrow()[0]["event"], "ready");
    get(&connection, 1, "held");
    pool.run_until_stalled();
    let reference = carrier.read()["ok"]["reference"].as_u64().unwrap();
    for index in [1, 2] {
        call(&connection, index + 1, reference, "run", json!([index]));
    }
    // Allow ample time for the test to deliver cancellation through the reserved lane.
    connection
        .receive(
            &serde_json::to_vec(&json!({
                "op":"call", "id":4,
                "payload":{"reference":reference,"method":"run","arguments":[3],"timeoutMs":60_000}
            }))
            .unwrap(),
        )
        .unwrap();
    pool.run_until_stalled();
    assert_eq!(*calls.borrow(), [1, 2, 3]);
    release.send(()).unwrap();
    pool.run_until_stalled();
    assert_eq!(carrier.ready_replies.get(), 3);
    assert!(carrier.ordinary.borrow().is_some());

    // Zero remaining time refuses this call before provider entry when admission resumes.
    connection
        .receive(
            &serde_json::to_vec(&json!({
                "op":"call", "id":5,
                "payload":{"reference":reference,"method":"run","arguments":[4],"timeoutMs":0}
            }))
            .unwrap(),
        )
        .unwrap();
    let cancel =
        serde_json::to_vec(&json!({"op":"cancel","payload":{"id":4,"padding":"x".repeat(8192)}}))
            .unwrap();
    assert_eq!(
        classify_request(&cancel, connection.frame_limit()).unwrap(),
        FrameKind::Control
    );
    connection.receive(&cancel).unwrap();
    pool.run_until_stalled();
    assert!(cancelled.get());
    assert_eq!(*calls.borrow(), [1, 2, 3]);

    let mut replies = BTreeMap::new();
    for _ in 0..4 {
        let reply = carrier.read();
        replies.insert(reply["id"].as_u64().unwrap(), reply);
        pool.run_until_stalled();
    }
    assert_eq!(replies[&2]["ok"], 1);
    assert_eq!(replies[&3]["ok"], 2);
    assert_eq!(replies[&4]["error"]["code"], "cancelled");
    assert_eq!(replies[&5]["error"]["code"], "expired");
    assert_eq!(replies[&5]["error"]["reason"], "deadline");
    assert_eq!(*calls.borrow(), [1, 2, 3]);
    call(&connection, 6, reference, "run", json!([4]));
    pool.run_until_stalled();
    assert_eq!(carrier.read()["ok"], 4);
    assert!(!connection.is_closed());
    connection.close();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn buffered_receiver_call_survives_a_later_release() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let closed = Rc::new(Cell::new(0));
    host.install(vec![resources::provider(closed.clone())])
        .unwrap();
    let carrier = Rc::new(Carrier::default());
    let wait = carrier.clone();
    let write = carrier.clone();
    let connection = serve_with_backpressure(
        host.clone(),
        options(),
        move |lane, bytes| wait.clone().ready(lane, bytes),
        move |lane, frame| write.write(lane, frame),
    );
    connection
        .receive(br#"{"op":"hello","payload":{"version":2,"maxFrame":65536}}"#)
        .unwrap();
    request(
        &connection,
        1,
        "get",
        json!({"service":"codec","key":["main"],"resources":1}),
    );
    pool.run_until_stalled();
    let acquired = carrier.read()["ok"].clone();
    request(
        &connection,
        2,
        "call",
        json!({"reference":acquired["reference"],"method":"open","input":"[]","capabilities":{"signature":acquired["signature"]}}),
    );
    pool.run_until_stalled();
    let descriptor = carrier.read()["ok"]["owned"][0].clone();
    connection
        .receive(br#"{"op":"accept","payload":{"id":2}}"#)
        .unwrap();

    request(&connection, 3, "describe", Value::Null);
    pool.run_until_stalled();
    assert_eq!(carrier.ordinary.borrow().as_ref().unwrap()["id"], 3);
    let read = json!({
        "reference": descriptor["reference"],
        "method": "[method]handle.read",
        "input": "[]",
        "capabilities": {"signature":acquired["signature"],"receiver":descriptor},
    });
    request(&connection, 4, "call", read.clone());
    request(
        &connection,
        5,
        "release",
        json!({"reference":descriptor["reference"],"resource":descriptor}),
    );
    request(&connection, 6, "call", read);
    pool.run_until_stalled();
    assert_eq!(
        carrier.control.borrow().last().unwrap(),
        &json!({"id":5,"ok":null})
    );
    assert_eq!(carrier.ready_replies.get(), 3);

    carrier.read();
    let mut replies = BTreeMap::new();
    for _ in 0..2 {
        pool.run_until_stalled();
        let reply = carrier.read();
        replies.insert(reply["id"].as_u64().unwrap(), reply);
    }
    let earlier = &replies[&4];
    assert_eq!(earlier["ok"]["output"], "7", "{earlier}");
    assert_eq!(replies[&6]["error"]["code"], "forbidden");
    assert_eq!(replies[&6]["error"]["reason"], "method");
    assert_eq!(closed.get(), 1);
    connection.close();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn malformed_and_oversized_controls_fail_with_typed_protocol_errors() {
    for (frame, limit, code, reason) in [
        (
            br#"{"op":"cancel","payload":{"id":"3"}}"#.as_slice(),
            65536,
            Code::Invalid,
            "rpc_request",
        ),
        (
            br#"{"op":"cancel","id":null,"payload":{"id":3}}"#,
            65536,
            Code::Invalid,
            "rpc_request",
        ),
        (
            br#"{"op":"pull","payload":{"id":3,"bytes":65536}}"#,
            65536,
            Code::Invalid,
            "rpc_request",
        ),
        (
            br#"{"op":"cancel","payload":{"id":3}}"#,
            16,
            Code::Exhausted,
            "frame_size",
        ),
    ] {
        let mut pool = LocalPool::new();
        let host = Host::new(pool.spawner());
        let mut limits = options();
        let negotiated = limit.max(512);
        limits.max_frame = negotiated;
        let connection = serve(host.clone(), limits, |_| Ok(()));
        connection
            .receive(br#"{"op":"hello","payload":{"version":2,"maxFrame":65536}}"#)
            .unwrap();
        let padded;
        let frame = if limit < negotiated {
            padded = [frame, &vec![b' '; negotiated]].concat();
            &padded
        } else {
            frame
        };
        let error = classify_request(frame, connection.frame_limit()).unwrap_err();
        assert_eq!((error.code, error.reason.as_str()), (code, reason));
        let error = connection.receive(frame).unwrap_err();
        assert_eq!((error.code, error.reason.as_str()), (code, reason));
        assert!(connection.is_closed());
        pool.run_until(host.close()).unwrap();
    }
}
