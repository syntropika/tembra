//! Bounded pull delivery and physical ownership over reentrant Rust RPC transports.
use super::*;
use futures::{StreamExt, poll};
use std::task::Poll;
use std::time::{Duration, Instant};
use tembra::{
    contracts::Contract,
    rpc::{Client, ClientOptions, RemoteByteStream},
};

#[path = "../support/rpc-streams.rs"]
mod fixture;

const FRAME: usize = 65_536;
const TOTAL: u32 = 16 * 1024 * 1024;

struct Pair {
    pool: LocalPool,
    host: Host,
    server: Rc<Connection>,
    client: Rc<Client>,
    stats: Rc<fixture::Stats>,
    chunks: Rc<Cell<usize>>,
    state_events: Rc<Cell<usize>>,
    sent: Frames,
    acquired: Value,
}

impl Pair {
    fn new(max_streams: usize) -> Self {
        Self::with_options(ClientOptions::default(), |limits| {
            limits.max_pending = 1;
            limits.max_streams = max_streams;
        })
    }

    fn with_options(client_options: ClientOptions, configure: impl FnOnce(&mut Options)) -> Self {
        let mut pool = LocalPool::new();
        let host = Host::new(pool.spawner());
        let stats = Rc::new(fixture::Stats::default());
        host.install(vec![
            fixture::orb(stats.clone()),
            Orb::new("counter", 1).service(
                Service::new("counter", |declaration| {
                    fixtures::state(&declaration, 0, "")
                })
                .state::<fixtures::Counter>(fixtures::contract())
                .method("set", |state, ctx, (value,): (i32,)| async move {
                    state.update(&ctx, |next| *next = fixtures::Counter::new(value, ""))?;
                    Ok(value)
                }),
            ),
        ])
        .unwrap();
        let chunks = Rc::new(Cell::new(0));
        let sent = chunks.clone();
        let state_events = Rc::new(Cell::new(0));
        let observed = state_events.clone();
        let client_link = Rc::new(RefCell::new(std::rc::Weak::<Client>::new()));
        let target = client_link.clone();
        let mut limits = options();
        limits.max_frame = FRAME * 2;
        configure(&mut limits);
        let server = Rc::new(serve(host.clone(), limits, move |bytes| {
            assert!(bytes.len() <= FRAME);
            if bytes.first() == Some(&0xff) {
                sent.set(sent.get() + 1);
            } else if serde_json::from_slice::<Value>(&bytes).unwrap()["event"] == "state" {
                observed.set(observed.get() + 1);
            }
            target.borrow().upgrade().unwrap().receive(&bytes)
        }));
        let target = Rc::downgrade(&server);
        let sent = Frames::default();
        let outgoing = sent.clone();
        let client = Rc::new(
            Client::new(client_options, move |bytes| {
                assert!(bytes.len() <= FRAME);
                outgoing
                    .borrow_mut()
                    .push(serde_json::from_slice(&bytes).unwrap());
                target.upgrade().unwrap().receive(&bytes)
            })
            .unwrap(),
        );
        *client_link.borrow_mut() = Rc::downgrade(&client);
        client.start().unwrap();
        let acquired = pool
            .run_until(client.request(
                "get",
                json!({
                    "service": fixture::SERVICE, "key": ["main"], "resources": 1,
                }),
            ))
            .unwrap();
        Self {
            pool,
            host,
            server,
            client,
            stats,
            chunks,
            state_events,
            sent,
            acquired,
        }
    }

    fn request_stream(
        &mut self,
        length: u32,
        fail: Option<u32>,
        pause: Option<u32>,
    ) -> tembra::Result<RemoteByteStream> {
        let payload = self.stream_payload(length, fail, pause);
        self.pool.run_until(self.client.call_stream(payload))
    }

    fn stream_payload(&self, length: u32, fail: Option<u32>, pause: Option<u32>) -> Value {
        json!({
            "reference": self.acquired["reference"], "method": "read-file",
            "input": json!([length, fail, pause]).to_string(),
            "capabilities": {"signature": self.acquired["signature"]},
        })
    }

    fn check_cleanup(&mut self) {
        self.server.close();
        self.client.close();
        self.pool.run_until(self.host.close()).unwrap();
        let diagnostics = self.host.kernel().diagnostics();
        assert_eq!(
            (diagnostics.calls, diagnostics.roots, diagnostics.references),
            (0, 0, 0)
        );
        assert_eq!(self.stats.started.get(), self.stats.stopped.get());
    }
}

#[test]
fn opening_a_stream_propagates_the_negotiated_deadline_to_its_descendants() {
    let mut pair = Pair::new(1);
    let mut payload = pair.stream_payload(1, None, None);
    let budget = Duration::from_secs(10);
    payload["timeoutMs"] = json!(budget.as_millis());
    let started = Instant::now();
    let mut stream = pair
        .pool
        .run_until(pair.client.call_stream(payload))
        .unwrap();
    let deadline = pair.stats.opening_deadline.get().unwrap();
    assert!((started + budget..=Instant::now() + budget).contains(&deadline));
    assert_eq!(pair.stats.descendant_deadline.get(), Some(deadline));
    assert_eq!(
        pair.pool.run_until(stream.next()).unwrap().unwrap(),
        vec![0]
    );
    assert!(pair.pool.run_until(stream.next()).is_none());
    pair.check_cleanup();
}

#[test]
fn a_large_stream_uses_one_credit_per_chunk_and_releases_the_request_window() {
    let mut pair = Pair::new(1);
    let mut stream = pair.request_stream(TOTAL, None, None).unwrap();
    pair.pool.run_until_stalled();
    assert_eq!(pair.chunks.get(), 0);
    assert_eq!(pair.stats.read.get(), 0);
    let mut offset = 0;
    pair.pool.run_until(async {
        let counter = pair
            .client
            .request(
                "get",
                json!({
                    "service": "counter", "key": ["main"],
                }),
            )
            .await
            .unwrap();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            assert!(chunk.len() <= FRAME - 9);
            assert!(
                chunk
                    .iter()
                    .enumerate()
                    .all(|(index, byte)| *byte == ((index + offset) % 251) as u8)
            );
            offset += chunk.len();
            if offset < FRAME {
                assert!(
                    pair.client
                        .request("describe", Value::Null)
                        .await
                        .unwrap()
                        .is_array()
                );
                assert_eq!(pair.client.request("call", json!({
                    "reference": counter["reference"], "method": "set", "arguments": [7],
                })).await.unwrap(), 7);
                assert_eq!(pair.state_events.get(), 1);
                assert_eq!(pair.chunks.get(), 1);
            }
        }
    });
    assert_eq!(offset, TOTAL as usize);
    assert_eq!(pair.stats.stopped.get(), 1);
    pair.check_cleanup();
}

#[test]
fn the_server_refuses_a_peer_above_its_stream_limit_and_recovers_after_cancellation() {
    let mut pair = Pair::new(1);
    let mut stream = pair
        .request_stream(TOTAL, None, Some(fixture::CHUNK))
        .unwrap();
    let error = pair.request_stream(1, None, None).err().unwrap();
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Exhausted, "streams")
    );
    assert_eq!(pair.stats.started.get(), 1);
    for _ in 0..2 {
        assert!(pair.pool.run_until(stream.next()).unwrap().is_ok());
    }
    pair.pool.run_until(async {
        assert!(poll!(stream.next()).is_pending());
    });
    pair.pool.run_until_stalled();
    drop(stream);
    pair.pool.run_until_stalled();
    assert_eq!(pair.stats.stopped.get(), 1);
    let mut replacement = pair.request_stream(0, None, None).unwrap();
    assert!(pair.pool.run_until(replacement.next()).is_none());
    pair.check_cleanup();
}

#[test]
fn dropping_an_open_stream_while_it_waits_for_credit_returns_the_slot() {
    let mut pair = Pair::new(1);
    let mut expired = pair.stream_payload(TOTAL, None, None);
    expired["timeoutMs"] = json!(0);
    let error = pair
        .pool
        .run_until(pair.client.call_stream(expired))
        .err()
        .unwrap();
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Expired, "deadline")
    );
    assert_eq!(pair.stats.started.get(), 0);

    let mut payload = pair.stream_payload(TOTAL, None, None);
    payload["timeoutMs"] = json!(60_000);
    let stream = pair
        .pool
        .run_until(pair.client.call_stream(payload))
        .unwrap();
    pair.pool.run_until_stalled();
    assert_eq!(
        (
            pair.stats.started.get(),
            pair.stats.read.get(),
            pair.stats.stopped.get()
        ),
        (1, 0, 0)
    );

    drop(stream);
    pair.pool.run_until_stalled();
    assert_eq!(pair.chunks.get(), 0);
    assert_eq!(pair.stats.stopped.get(), 1);
    let mut replacement = pair.request_stream(1, None, None).unwrap();
    assert_eq!(
        pair.pool.run_until(replacement.next()).unwrap().unwrap(),
        vec![0]
    );
    assert!(pair.pool.run_until(replacement.next()).is_none());
    pair.check_cleanup();
}

#[test]
fn forty_concurrent_stream_calls_use_the_default_slots_in_call_order() {
    let mut pair = Pair::with_options(ClientOptions::default(), |_| {});
    let client = pair.client.clone();
    let mut calls: Vec<_> = (1..=40)
        .map(|length| Box::pin(client.call_stream(pair.stream_payload(length, None, None))))
        .collect();
    pair.pool.run_until(async {
        for call in &mut calls {
            assert!(poll!(call).is_pending());
        }
    });
    assert_eq!(pair.sent.borrow().len(), 34); // Greeting, acquisition and 32 calls.
    let opened = pair
        .pool
        .run_until(futures::future::join_all(calls.drain(..32)));
    assert_eq!(pair.stats.started.get(), 32);
    assert!(
        pair.pool
            .run_until(pair.client.request("describe", Value::Null))
            .unwrap()
            .is_array()
    );
    let mut opened: Vec<_> = opened.into_iter().map(Result::unwrap).collect();
    for (index, call) in calls.into_iter().enumerate() {
        let mut first = opened.pop().unwrap();
        if index % 2 == 0 {
            assert!(pair.pool.run_until(first.next()).unwrap().is_ok());
            assert!(pair.pool.run_until(first.next()).is_none());
        } else {
            let sent = pair.sent.borrow().len();
            drop(first);
            assert_eq!(pair.sent.borrow().len(), sent + 1); // Only cancel leaves before settlement.
        }
        let mut next = pair.pool.run_until(call).unwrap();
        assert_eq!(pair.stats.started.get(), 33 + index as u32);
        assert_eq!(
            pair.pool.run_until(next.next()).unwrap().unwrap().len(),
            33 + index
        );
        opened.insert(0, next);
    }
    for mut stream in opened {
        while let Some(chunk) = pair.pool.run_until(stream.next()) {
            chunk.unwrap();
        }
    }
    assert_eq!(pair.stats.stopped.get(), 40);
    pair.check_cleanup();
}

#[test]
fn dropping_a_queued_stream_call_returns_both_queue_budgets_without_sending() {
    let mut pair = Pair::with_options(
        ClientOptions {
            max_streams: 1,
            max_queued: 1,
            max_queued_bytes: 256,
            ..ClientOptions::default()
        },
        |_| {},
    );
    let mut first = pair.request_stream(0, None, None).unwrap();
    let client = pair.client.clone();
    let mut oversized = pair.stream_payload(0, None, None);
    oversized["padding"] = json!("x".repeat(256));
    let mut cancelled = Box::pin(client.call_stream(oversized));
    let mut blocked = Box::pin(client.call_stream(pair.stream_payload(2, None, None)));
    pair.pool.run_until(async {
        assert!(poll!(&mut cancelled).is_pending());
        assert!(poll!(&mut blocked).is_pending());
    });
    drop(blocked);
    assert!(
        pair.pool
            .run_until(client.request("describe", Value::Null))
            .unwrap()
            .is_array()
    );
    drop(cancelled);
    assert_eq!(pair.sent.borrow().len(), 4);
    let mut next = Box::pin(client.call_stream(pair.stream_payload(3, None, None)));
    pair.pool
        .run_until(async { assert!(poll!(&mut next).is_pending()) });
    assert!(pair.pool.run_until(first.next()).is_none());
    let mut next = pair.pool.run_until(next).unwrap();
    assert_eq!(pair.pool.run_until(next.next()).unwrap().unwrap().len(), 3);
    assert!(pair.pool.run_until(next.next()).is_none());
    assert_eq!(pair.stats.started.get(), 2);
    assert_eq!(
        pair.sent
            .borrow()
            .iter()
            .filter(|frame| frame["op"] == "call")
            .map(|frame| frame["id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [2, 4]
    );
    pair.check_cleanup();
}

#[test]
fn closing_rejects_stream_calls_waiting_for_a_slot_with_the_transport_cause() {
    let mut pair = Pair::with_options(
        ClientOptions {
            max_streams: 1,
            ..ClientOptions::default()
        },
        |_| {},
    );
    let mut first = pair.request_stream(0, None, None).unwrap();
    let mut queued = Box::pin(pair.client.call_stream(pair.stream_payload(0, None, None)));
    pair.pool
        .run_until(async { assert!(poll!(&mut queued).is_pending()) });
    let cause = Error::new(Code::Unavailable, "relay", "relay disconnected");
    pair.client.close_with(cause.clone());
    assert_eq!(pair.pool.run_until(queued).err(), Some(cause.clone()));
    assert_eq!(pair.pool.run_until(first.next()), Some(Err(cause)));
    assert_eq!(pair.sent.borrow().len(), 3);
    assert_eq!(pair.stats.started.get(), 1);
    pair.check_cleanup();
}

#[test]
fn a_producer_failure_after_data_preserves_the_typed_error() {
    let mut pair = Pair::new(1);
    let mut stream = pair
        .request_stream(TOTAL, Some(fixture::CHUNK), None)
        .unwrap();
    for _ in 0..2 {
        assert!(pair.pool.run_until(stream.next()).unwrap().is_ok());
    }
    let error = pair.pool.run_until(stream.next()).unwrap().unwrap_err();
    assert_eq!(
        (error.code, error.reason.as_str(), error.message.as_str()),
        (Code::Unavailable, "file_read", "fixture read failed")
    );
    assert!(pair.pool.run_until(stream.next()).is_none());
    pair.check_cleanup();
}

#[test]
fn a_panicking_producer_ends_the_read_and_releases_its_slot() {
    let mut pair = Pair::new(1);
    let mut stream = pair
        .request_stream(TOTAL, Some(fixture::PANIC_AFTER_CHUNK), None)
        .unwrap();
    for _ in 0..2 {
        assert!(pair.pool.run_until(stream.next()).unwrap().is_ok());
    }
    let mut read = std::pin::pin!(stream.next());
    pair.pool
        .run_until(async { assert!(poll!(read.as_mut()).is_pending()) });
    pair.pool.run_until_stalled();
    let Poll::Ready(Some(Err(error))) = pair.pool.run_until(async { poll!(read.as_mut()) }) else {
        panic!("panicking producer did not publish a terminal failure");
    };
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Unavailable, "callback")
    );
    assert_eq!(pair.stats.stopped.get(), 1);
    let mut next = pair.request_stream(0, None, None).unwrap();
    assert!(pair.pool.run_until(next.next()).is_none());
    pair.check_cleanup();
}

#[test]
fn a_stream_frame_before_its_result_fails_the_pending_call() {
    for binary in [false, true] {
        let client = Client::new(ClientOptions::default(), |_| Ok(())).unwrap();
        client.start().unwrap();
        client
            .receive(
                br#"{"event":"ready","payload":{"version":2,"maxFrame":65536,"maxPending":1}}"#,
            )
            .unwrap();
        let mut call = std::pin::pin!(client.call_stream(json!({})));
        let mut pool = LocalPool::new();
        pool.run_until(async { assert!(poll!(call.as_mut()).is_pending()) });
        let frame = if binary {
            [0xff, 1, 0, 0, 0, 0, 0, 0, 0, 42].to_vec()
        } else {
            br#"{"event":"stream-end","payload":{"id":1}}"#.to_vec()
        };
        let error = client.receive(&frame).unwrap_err();
        assert_eq!(error.code, Code::Invalid);
        assert_eq!(pool.run_until(call).err(), Some(error));
    }
}

#[test]
fn a_settled_stream_id_cannot_be_reused_after_late_controls() {
    let mut pair = Pair::new(1);
    let mut stream = pair.request_stream(0, None, None).unwrap();
    assert!(pair.pool.run_until(stream.next()).is_none());
    pair.server
        .receive(br#"{"op":"pull","payload":{"id":2,"bytes":1}}"#)
        .unwrap();
    pair.server
        .receive(br#"{"op":"cancel","payload":{"id":2}}"#)
        .unwrap();
    assert!(!pair.server.is_closed());
    let error = pair
        .server
        .receive(br#"{"id":2,"op":"describe"}"#)
        .unwrap_err();
    assert_eq!(error.code, Code::Invalid);
    assert!(pair.server.is_closed());
    pair.check_cleanup();
}

#[test]
fn transport_loss_wakes_a_quiet_read_and_settles_the_producer() {
    let mut pair = Pair::new(1);
    let mut stream = pair.request_stream(TOTAL, None, Some(0)).unwrap();
    pair.pool.run_until(async {
        assert!(poll!(stream.next()).is_pending());
    });
    pair.pool.run_until_stalled();
    let cause = Error::new(Code::Unavailable, "relay", "relay disconnected");
    pair.server.close_with(cause.clone());
    pair.client.close_with(cause.clone());
    assert_eq!(
        pair.pool.run_until(stream.next()).unwrap().unwrap_err(),
        cause
    );
    pair.check_cleanup();
}

#[test]
fn credit_over_the_window_and_duplicate_credit_close_only_the_connection() {
    for duplicate in [false, true] {
        let mut pair = Pair::new(1);
        let _stream = pair.request_stream(TOTAL, None, Some(0)).unwrap();
        let pull = |bytes| {
            serde_json::to_vec(&json!({"op":"pull","payload":{"id":2,"bytes":bytes}})).unwrap()
        };
        if duplicate {
            pair.server.receive(&pull(FRAME - 9)).unwrap();
        }
        let error = pair
            .server
            .receive(&pull(if duplicate { 1 } else { FRAME }))
            .unwrap_err();
        assert_eq!(error.code, Code::Invalid);
        assert!(pair.server.is_closed());
        pair.check_cleanup();
    }
}

#[test]
fn an_unchecked_call_to_a_stream_method_is_refused_before_execution() {
    let mut pair = Pair::new(1);
    let error = pair.pool.run_until(pair.client.request("call", json!({
        "reference": pair.acquired["reference"], "method":"read-file","arguments":[1,null,null],
    }))).unwrap_err();
    assert_eq!(
        (error.code, error.reason.as_str()),
        (Code::Unsupported, "stream")
    );
    assert_eq!(pair.stats.started.get(), 0);
    pair.check_cleanup();
}

#[test]
fn unsent_stream_calls_leave_no_gaps_in_the_servers_request_history() {
    for max_streams in [0, 1] {
        let mut pair = Pair::with_options(
            ClientOptions {
                max_streams,
                ..ClientOptions::default()
            },
            |_| {},
        );
        let mut open = (max_streams == 1).then(|| pair.request_stream(0, None, None).unwrap());
        for _ in 0..4097 {
            let client = &pair.client;
            let payload = pair.stream_payload(1, None, None);
            pair.pool.run_until(async {
                if max_streams == 0 {
                    assert_eq!(
                        client.call_stream(payload).await.err().unwrap().reason,
                        "streams"
                    );
                } else {
                    let mut queued = Box::pin(client.call_stream(payload));
                    assert!(poll!(&mut queued).is_pending());
                    drop(queued);
                }
                assert!(
                    client
                        .request("describe", Value::Null)
                        .await
                        .unwrap()
                        .is_array()
                );
            });
        }
        if let Some(stream) = open.as_mut() {
            assert!(pair.pool.run_until(stream.next()).is_none());
        }
        assert!(!pair.server.is_closed());
        let frames = pair.sent.borrow();
        let ids = frames
            .iter()
            .filter_map(|frame| frame["id"].as_u64())
            .collect::<Vec<_>>();
        assert_eq!(ids, (1..=ids.len() as u64).collect::<Vec<_>>());
        drop(frames);
        pair.check_cleanup();
    }
}

#[test]
fn a_reentrant_ordinary_request_reserves_capacity_without_spending_the_stream_queue() {
    use futures::future::LocalBoxFuture;

    let mut pool = LocalPool::new();
    let sent = Frames::default();
    let output = sent.clone();
    let link = Rc::new(RefCell::new(std::rc::Weak::<Client>::new()));
    let incoming = link.clone();
    let reentrant = Rc::new(RefCell::new(
        None::<LocalBoxFuture<'static, tembra::Result<Value>>>,
    ));
    let next = reentrant.clone();
    let client = Rc::new(
        Client::new(
            ClientOptions {
                max_streams: 1,
                max_pending: 2,
                max_queued: 1,
                ..ClientOptions::default()
            },
            move |frame| {
                let frame: Value = serde_json::from_slice(&frame).unwrap();
                let outer = frame["payload"] == "outer";
                output.borrow_mut().push(frame);
                if outer {
                    let client = incoming.borrow().upgrade().unwrap();
                    // Both requests must be admitted, even though one is dropped before delivery.
                    {
                        let mut cancelled =
                            Box::pin(client.request("describe", json!("cancelled")));
                        assert!((&mut cancelled).now_or_never().is_none());
                    }
                    let mut retained =
                        async move { client.request("describe", json!("retained")).await }
                            .boxed_local();
                    assert!((&mut retained).now_or_never().is_none());
                    *next.borrow_mut() = Some(retained);
                    assert_eq!(output.borrow().len(), 3);
                }
                Ok(())
            },
        )
        .unwrap(),
    );
    *link.borrow_mut() = Rc::downgrade(&client);
    client.start().unwrap();
    client
        .receive(br#"{"event":"ready","payload":{"version":2,"maxFrame":65536,"maxPending":2}}"#)
        .unwrap();
    pool.run_until(async {
        let mut opened = Box::pin(client.call_stream(json!({})));
        assert!(poll!(&mut opened).is_pending());
        client.receive(br#"{"id":1,"ok":{"stream":1}}"#).unwrap();
        let stream = opened.await.unwrap();

        let mut waiting = Box::pin(client.call_stream(json!({})));
        assert!(poll!(&mut waiting).is_pending());
        let mut outer = Box::pin(client.request("describe", json!("outer")));
        assert!(poll!(&mut outer).is_pending());
        assert_eq!(sent.borrow().len(), 4);
        assert_eq!(sent.borrow()[3]["payload"], "retained");
        assert_eq!(sent.borrow()[3]["id"], 3);
        client.receive(br#"{"id":3,"ok":true}"#).unwrap();
        client.receive(br#"{"id":2,"ok":true}"#).unwrap();
        let retained = reentrant.borrow_mut().take().unwrap();
        assert_eq!(retained.await.unwrap(), true);
        assert_eq!(outer.await.unwrap(), true);

        client
            .receive(br#"{"event":"stream-end","payload":{"id":1}}"#)
            .unwrap();
        client.receive(br#"{"id":4,"ok":{"stream":4}}"#).unwrap();
        drop(waiting.await.unwrap());
        drop(stream);
    });
}

#[test]
fn a_late_stream_head_is_validated_and_keeps_its_slot_until_terminal() {
    for valid in [false, true] {
        let mut pool = LocalPool::new();
        let sent = Frames::default();
        let output = sent.clone();
        let client = Client::new(
            ClientOptions {
                max_streams: 1,
                ..ClientOptions::default()
            },
            move |bytes| {
                output
                    .borrow_mut()
                    .push(serde_json::from_slice(&bytes).unwrap());
                Ok(())
            },
        )
        .unwrap();
        client.start().unwrap();
        client
            .receive(
                br#"{"event":"ready","payload":{"version":2,"maxFrame":65536,"maxPending":2}}"#,
            )
            .unwrap();
        pool.run_until(async {
            let mut first = Box::pin(client.call_stream(json!({})));
            let mut queued = Box::pin(client.call_stream(json!({})));
            assert!(poll!(&mut first).is_pending());
            assert!(poll!(&mut queued).is_pending());
            drop(first);
            if valid {
                client.receive(br#"{"id":1,"ok":{"stream":1}}"#).unwrap();
                assert!(sent.borrow().iter().all(|frame| frame["id"] != 2));
                client
                    .receive(br#"{"event":"stream-end","payload":{"id":1}}"#)
                    .unwrap();
                assert_eq!(sent.borrow().last().unwrap()["id"], 2);
                client.receive(br#"{"id":2,"ok":{"stream":2}}"#).unwrap();
                drop(queued.await.unwrap());
            } else {
                let error = client.receive(br#"{"id":1,"ok":null}"#).unwrap_err();
                assert_eq!(error.code, Code::Invalid);
                assert_eq!(queued.await.err(), Some(error));
                assert!(sent.borrow().iter().all(|frame| frame["id"] != 2));
            }
        });
    }
}
