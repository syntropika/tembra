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
        assert_eq!(
            client
                .request("describe", Value::Null)
                .await
                .unwrap_err()
                .reason,
            "pending_requests"
        );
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
