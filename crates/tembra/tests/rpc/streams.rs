//! Bounded pull delivery and physical ownership over reentrant Rust RPC transports.
use super::*;
use futures::{StreamExt, poll};
use std::task::Poll;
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
    acquired: Value,
}

impl Pair {
    fn new(max_streams: usize) -> Self {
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
        limits.max_pending = 1;
        limits.max_streams = max_streams;
        limits.max_frame = FRAME * 2;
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
        let client = Rc::new(
            Client::new(ClientOptions::default(), move |bytes| {
                assert!(bytes.len() <= FRAME);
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
            acquired,
        }
    }

    fn request_stream(
        &mut self,
        length: u32,
        fail: Option<u32>,
        pause: Option<u32>,
    ) -> tembra::Result<RemoteByteStream> {
        self.pool.run_until(self.client.call_stream(json!({
            "reference": self.acquired["reference"], "method": "read-file",
            "input": json!([length, fail, pause]).to_string(),
            "capabilities": {"signature": self.acquired["signature"]},
        })))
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
fn dropping_a_partial_stream_releases_its_producer_and_concurrent_slot() {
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
