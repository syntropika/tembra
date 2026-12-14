//! Mandatory receiving windows precede application work and return capacity before replies.
use super::*;

#[test]
fn the_greeting_announces_the_configured_receiving_window() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let mut limits = options();
    limits.max_pending = 3;
    limits.max_frame = 2048;
    let frames = Rc::new(RefCell::new(Vec::<Value>::new()));
    let sent = frames.clone();
    let connection = serve(host.clone(), limits, move |bytes| {
        sent.borrow_mut()
            .push(serde_json::from_slice(&bytes).unwrap());
        Ok(())
    });
    assert!(frames.borrow().is_empty());
    connection
        .receive(br#"{"op":"hello","payload":{"version":2,"maxFrame":1048576}}"#)
        .unwrap();
    assert_eq!(
        *frames.borrow(),
        vec![json!({
            "event": "ready", "payload": { "version": 2, "maxPending": 3, "maxFrame": 2048 }
        })]
    );
    request(&connection, 1, "describe", Value::Null);
    pool.run_until_stalled();
    assert_eq!(response(&frames, 1)["ok"], json!([]));
    connection.close();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn requests_without_a_greeting_and_repeated_greetings_close_the_connection() {
    for repeated in [false, true] {
        let mut pool = LocalPool::new();
        let host = Host::new(pool.spawner());
        let connection = serve(host.clone(), options(), |_| Ok(()));
        if repeated {
            connection
                .receive(br#"{"op":"hello","payload":{"version":2,"maxFrame":1048576}}"#)
                .unwrap();
        }
        let frame: &[u8] = if repeated {
            br#"{"op":"hello","payload":{"version":2,"maxFrame":1048576}}"#
        } else {
            br#"{"id":1,"op":"describe"}"#
        };
        assert_eq!(connection.receive(frame).unwrap_err().reason, "rpc_request");
        assert!(connection.is_closed());
        assert_eq!(host.kernel().diagnostics().calls, 0);
        pool.run_until(host.close()).unwrap();
    }
}

#[test]
fn a_zero_receiving_window_is_refused_before_any_application_work() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let mut limits = options();
    limits.max_pending = 0;
    let connection = serve(host.clone(), limits, |_| {
        panic!("an invalid window must not be sent")
    });
    assert!(
        connection
            .receive(br#"{"op":"hello","payload":{"version":2,"maxFrame":1048576}}"#)
            .is_err()
    );
    assert!(connection.is_closed());
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_synchronous_reply_can_immediately_admit_the_next_request_in_a_full_window() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let mut limits = options();
    limits.max_pending = 1;
    let link = Rc::new(RefCell::new(None::<std::rc::Weak<Connection>>));
    let incoming = link.clone();
    let frames = Rc::new(RefCell::new(Vec::<Value>::new()));
    let sent = frames.clone();
    let connection = Rc::new(serve(host.clone(), limits, move |bytes| {
        let frame: Value = serde_json::from_slice(&bytes).unwrap();
        let first = frame["id"] == 1;
        sent.borrow_mut().push(frame);
        if first {
            request(
                &incoming.borrow().as_ref().unwrap().upgrade().unwrap(),
                2,
                "describe",
                Value::Null,
            );
        }
        Ok(())
    }));
    *link.borrow_mut() = Some(Rc::downgrade(&connection));
    connection
        .receive(br#"{"op":"hello","payload":{"version":2,"maxFrame":1048576}}"#)
        .unwrap();
    request(&connection, 1, "describe", Value::Null);
    pool.run_until_stalled();
    assert_eq!(response(&frames, 1)["ok"], json!([]));
    assert_eq!(response(&frames, 2)["ok"], json!([]));
    assert!(response(&frames, 2).get("error").is_none());
    connection.close();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn legacy_and_mismatched_greetings_close_before_application_work() {
    for frame in [
        br#"{"op":"hello"}"#.as_slice(),
        br#"{"op":"hello","payload":{"version":1,"maxFrame":65536}}"#.as_slice(),
    ] {
        let mut pool = LocalPool::new();
        let host = Host::new(pool.spawner());
        let connection = serve(host.clone(), options(), |_| panic!("incompatible peer"));
        let error = connection.receive(frame).unwrap_err();
        assert_eq!(error.code, Code::Invalid);
        assert!(error.message.contains("protocol version"));
        assert!(connection.is_closed());
        pool.run_until(host.close()).unwrap();
    }
}

#[test]
fn the_rust_client_queues_before_ready_and_releases_unsent_cancellations() {
    use futures::poll;
    use tembra::rpc::{Client, ClientOptions};

    let mut pool = LocalPool::new();
    let sent = Rc::new(RefCell::new(Vec::<Value>::new()));
    let output = sent.clone();
    let client = Client::new(
        ClientOptions {
            max_queued: 2,
            ..ClientOptions::default()
        },
        move |frame| {
            output
                .borrow_mut()
                .push(serde_json::from_slice(&frame).unwrap());
            Ok(())
        },
    )
    .unwrap();
    client.start().unwrap();
    pool.run_until(async {
        let mut first = Box::pin(client.request("describe", json!("first")));
        let mut cancelled = Box::pin(client.request("describe", json!("cancelled")));
        assert!(poll!(&mut first).is_pending());
        assert!(poll!(&mut cancelled).is_pending());
        let mut waiting_for_credit = Box::pin(client.request("describe", json!("outside queue")));
        assert!(poll!(&mut waiting_for_credit).is_pending());
        drop(waiting_for_credit);
        drop(cancelled);
        let mut last = Box::pin(client.request("describe", json!("last")));
        assert!(poll!(&mut last).is_pending());
        assert_eq!(sent.borrow().len(), 1);
        client
            .receive(
                br#"{"event":"ready","payload":{"version":2,"maxPending":1,"maxFrame":65536}}"#,
            )
            .unwrap();
        assert_eq!(sent.borrow()[1]["payload"], "first");
        assert_eq!(sent.borrow().len(), 2);
        client.receive(br#"{"id":1,"ok":true}"#).unwrap();
        assert_eq!(sent.borrow()[2]["payload"], "last");
        client.receive(br#"{"id":2,"ok":true}"#).unwrap();
        assert_eq!(first.await.unwrap(), true);
        assert_eq!(last.await.unwrap(), true);
    });
}

#[test]
fn large_calls_wait_for_byte_credit_and_keep_submission_order() {
    use futures::poll;
    use tembra::rpc::{Client, ClientOptions};

    let mut pool = LocalPool::new();
    let sent = Rc::new(RefCell::new(Vec::<Value>::new()));
    let output = sent.clone();
    let client = Client::new(
        ClientOptions {
            max_frame: 1024 * 1024,
            max_pending: 64,
            max_queued_bytes: 512 * 1024,
            ..ClientOptions::default()
        },
        move |frame| {
            output
                .borrow_mut()
                .push(serde_json::from_slice(&frame).unwrap());
            Ok(())
        },
    )
    .unwrap();
    client.start().unwrap();
    client
        .receive(
            br#"{"event":"ready","payload":{"version":2,"maxPending":128,"maxFrame":1048576}}"#,
        )
        .unwrap();

    pool.run_until(async {
        let mut active: Vec<_> = (0..64)
            .map(|index| Box::pin(client.request("call", json!({"index":index}))))
            .collect();
        for call in &mut active {
            assert!(poll!(call).is_pending());
        }
        let mut queued = Box::pin(client.request("call", json!({"index":64})));
        assert!(poll!(&mut queued).is_pending());
        let mut large = Box::pin(client.request(
            "call",
            json!({
                "index":65, "text":"x".repeat(513 * 1024)
            }),
        ));
        assert!(poll!(&mut large).is_pending());
        let mut later = Box::pin(client.request("call", json!({"index":66})));
        assert!(poll!(&mut later).is_pending());
        let error = client
            .request("call", json!("x".repeat(1024 * 1024)))
            .await
            .unwrap_err();
        assert_eq!(
            (error.code, error.reason.as_str()),
            (Code::Exhausted, "frame_size")
        );
        assert_eq!(sent.borrow().len(), 65);

        for (reply, index) in [(1, 64), (2, 65), (3, 66)] {
            client
                .receive(&serde_json::to_vec(&json!({"id":reply,"ok":true})).unwrap())
                .unwrap();
            assert_eq!(sent.borrow().last().unwrap()["payload"]["index"], index);
            assert_eq!(sent.borrow().last().unwrap()["id"], index + 1);
        }
        assert_eq!(
            sent.borrow()[66]["payload"]["text"].as_str().unwrap().len(),
            513 * 1024
        );
        for id in 4..=67 {
            client
                .receive(&serde_json::to_vec(&json!({"id":id,"ok":true})).unwrap())
                .unwrap();
        }
        for call in active.into_iter().chain([queued, large, later]) {
            assert!(call.await.unwrap().as_bool().unwrap());
        }
    });
}

#[test]
fn release_and_cancel_use_reserved_writes_with_a_full_call_window_and_queue() {
    use futures::poll;
    use std::cell::Cell;
    use tembra::rpc::{Client, ClientOptions};

    let mut pool = LocalPool::new();
    let ordinary = Rc::new(RefCell::new(Vec::<Value>::new()));
    let controls = Rc::new(RefCell::new(Vec::<Value>::new()));
    let writes = Rc::new(Cell::new(0));
    let use_write = writes.clone();
    let ordinary_send = ordinary.clone();
    let control_send = controls.clone();
    let client = Client::with_control_sender(
        ClientOptions {
            max_pending: 1,
            max_queued: 1,
            ..ClientOptions::default()
        },
        move |frame| {
            assert_eq!(use_write.replace(1), 0, "ordinary transport is full");
            ordinary_send
                .borrow_mut()
                .push(serde_json::from_slice(&frame).unwrap());
            Ok(())
        },
        move |frame| {
            control_send
                .borrow_mut()
                .push(serde_json::from_slice(&frame).unwrap());
            Ok(())
        },
    )
    .unwrap();
    client.start().unwrap();
    client
        .receive(br#"{"event":"ready","payload":{"version":2,"maxPending":1,"maxFrame":65536}}"#)
        .unwrap();

    pool.run_until(async {
        let mut active = Box::pin(client.request("call", json!("active")));
        let mut queued = Box::pin(client.request("call", json!("queued")));
        let mut blocked =
            Box::pin(client.request("call", json!("cancel while waiting for credit")));
        let mut next = Box::pin(client.request("call", json!("next")));
        assert!(poll!(&mut active).is_pending());
        assert!(poll!(&mut queued).is_pending());
        assert!(poll!(&mut blocked).is_pending());
        assert!(poll!(&mut next).is_pending());
        drop(blocked);
        assert_eq!(controls.borrow().len(), 1);
        assert_eq!(ordinary.borrow().len(), 1);

        drop(active);
        let mut release = Box::pin(client.request("release", json!({"reference":7})));
        assert!(poll!(&mut release).is_pending());
        assert_eq!(
            controls.borrow()[1],
            json!({"op":"cancel","payload":{"id":1}})
        );
        assert_eq!(
            controls.borrow()[2],
            json!({"id":2,"op":"release","payload":{"reference":7}})
        );
        client.receive(br#"{"id":2,"ok":null}"#).unwrap();
        assert!(release.await.unwrap().is_null());
        assert_eq!(ordinary.borrow().len(), 1);

        writes.set(0);
        client.receive(br#"{"id":1,"ok":true}"#).unwrap();
        assert_eq!(ordinary.borrow()[1]["payload"], "queued");
        writes.set(0);
        client.receive(br#"{"id":3,"ok":true}"#).unwrap();
        assert_eq!(ordinary.borrow()[2]["payload"], "next");
        client.receive(br#"{"id":4,"ok":true}"#).unwrap();
        assert_eq!(queued.await.unwrap(), true);
        assert_eq!(next.await.unwrap(), true);
    });
}
