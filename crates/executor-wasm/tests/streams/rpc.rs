//! RPC owns the receiving root while the same compiled dispatch owns its Store.
use super::*;
use serde_json::{Value, json};
use std::future::Future;
use tembra::rpc::{Client, ClientOptions, Connection, Options, RemoteByteStream, serve};

#[path = "../../../tembra/tests/support/rpc-streams.rs"]
mod native;

struct Rpc {
    server: Rc<Connection>,
    client: Rc<Client>,
    terminal: Rc<Cell<bool>>,
}

impl Rpc {
    /// Connect both Rust peers with one ordinary slot and one streaming slot.
    fn new(fixture: &mut Fixture) -> Self {
        fixture
            .host
            .install(vec![native::orb(Rc::default())])
            .unwrap();
        let terminal = Rc::new(Cell::new(false));
        let ended = terminal.clone();
        let link = Rc::new(RefCell::new(std::rc::Weak::<Client>::new()));
        let target = link.clone();
        let mut options = Options::new("reader".into(), |_, _| true);
        options.max_pending = 1;
        options.max_streams = 1;
        let server = Rc::new(serve(fixture.host.clone(), options, move |bytes| {
            if bytes[0] != 0xff
                && serde_json::from_slice::<Value>(&bytes).unwrap()["event"] == "stream-end"
            {
                ended.set(true);
            }
            target.borrow().upgrade().unwrap().receive(&bytes)
        }));
        let target = Rc::downgrade(&server);
        let client = Rc::new(
            Client::new(ClientOptions::default(), move |bytes| {
                target.upgrade().unwrap().receive(&bytes)
            })
            .unwrap(),
        );
        *link.borrow_mut() = Rc::downgrade(&client);
        client.start().unwrap();
        Self {
            server,
            client,
            terminal,
        }
    }

    /// Acquire a checked reference to the requested revision.
    fn get(&self, fixture: &mut Fixture, service: &str) -> Value {
        run(
            fixture,
            self.client.request(
                "get",
                json!({
                    "service": service, "key": ["main"], "resources": 1,
                }),
            ),
        )
        .unwrap()
    }

    /// Open a stream without waiting for the first chunk.
    fn open(
        &self,
        fixture: &mut Fixture,
        reference: &Value,
        method: &str,
        input: Value,
    ) -> RemoteByteStream {
        run(
            fixture,
            self.client.call_stream(json!({
                "reference": reference["reference"],
                "method": method,
                "input": input.to_string(),
                "capabilities": {"signature": reference["signature"]},
            })),
        )
        .unwrap()
    }

    /// Revoke the connection before checking host shutdown.
    fn close(self) {
        self.client.close();
        self.server.close();
    }
}

/// Bound a test wait so a stalled RPC request reports a regression.
fn run<T>(fixture: &mut Fixture, task: impl Future<Output = T>) -> T {
    fixture.pool.run_until(async {
        let timeout = futures_timer::Delay::new(Duration::from_secs(5));
        match futures::future::select(std::pin::pin!(task), timeout).await {
            futures::future::Either::Left((value, _)) => value,
            futures::future::Either::Right(_) => panic!("RPC operation did not settle"),
        }
    })
}

#[test]
#[ignore = "requires TEMBRA_WASM_STREAM_PRODUCER"]
fn a_backpressured_rpc_producer_refuses_its_revision_and_leaves_other_work_runnable() {
    engines(|bytes, interpreted| {
        let mut fixture = install(bytes, interpreted, 30_000);
        let rpc = Rpc::new(&mut fixture);
        let provider = rpc.get(&mut fixture, SERVICE);
        let other = rpc.get(&mut fixture, "stream-stats");
        let mut stream = rpc.open(
            &mut fixture,
            &provider,
            "frames",
            json!([32, 16_384, CLEAN]),
        );
        assert!(run(&mut fixture, stream.next()).unwrap().is_ok());
        let ping = || {
            rpc.client.request(
                "call",
                json!({
                    "reference": provider["reference"], "method": "ping", "arguments": [41],
                }),
            )
        };
        let counts = rpc.client.request(
            "call",
            json!({
                "reference": other["reference"], "method": "counts", "arguments": [],
            }),
        );
        let (busy, counts) = run(&mut fixture, async { futures::join!(ping(), counts) });
        let error = busy.unwrap_err();
        assert_eq!(
            (error.code, error.reason.as_str()),
            (core::Code::Unavailable, "wasm_executor_busy")
        );
        assert_eq!(counts.unwrap()["started"], 0);
        run(&mut fixture, async {
            while let Some(chunk) = stream.next().await {
                chunk.unwrap();
            }
        });
        assert_eq!(run(&mut fixture, ping()).unwrap(), 42);
        rpc.close();
        fixture.close();
    });
}

#[test]
#[ignore = "requires TEMBRA_WASM_STREAM_PRODUCER"]
fn rpc_credit_can_arrive_after_the_store_callback_budget() {
    engines(|bytes, interpreted| {
        let budget = Duration::from_secs(1);
        let mut fixture = install(bytes, interpreted, budget.as_millis() as u64);
        let rpc = Rpc::new(&mut fixture);
        let provider = rpc.get(&mut fixture, SERVICE);
        let mut stream = rpc.open(
            &mut fixture,
            &provider,
            "frames",
            json!([4, PIPE_BYTES, CLEAN]),
        );
        run(&mut fixture, futures_timer::Delay::new(budget));
        assert!(!rpc.terminal.get());
        let bytes = run(&mut fixture, async {
            let mut bytes = 0;
            while let Some(chunk) = stream.next().await {
                bytes += chunk.unwrap().len();
            }
            bytes
        });
        assert_eq!(bytes, 4 * PIPE_BYTES);
        assert_eq!(fixture.ping().unwrap(), 42);
        assert!(fixture.host.errors().is_empty());
        rpc.close();
        fixture.close();
    });
}

#[test]
#[ignore = "requires TEMBRA_WASM_STREAM_PRODUCER"]
fn a_trapped_rpc_producer_releases_its_slot_between_pulls() {
    engines(|bytes, interpreted| {
        let mut fixture = install(bytes, interpreted, 30_000);
        let rpc = Rpc::new(&mut fixture);
        let provider = rpc.get(&mut fixture, SERVICE);
        let native = rpc.get(&mut fixture, native::SERVICE);
        let mut trapped = rpc.open(
            &mut fixture,
            &provider,
            "frames",
            json!([2, PIPE_BYTES, TRAP_HOLDING]),
        );
        assert!(run(&mut fixture, trapped.next()).unwrap().is_ok());
        fixture.wait(|_| rpc.terminal.get());
        let mut replacement = rpc.open(&mut fixture, &native, "read-file", json!([0, null, null]));
        assert!(run(&mut fixture, replacement.next()).is_none());
        let error = run(&mut fixture, trapped.next()).unwrap().unwrap_err();
        assert_eq!(error.code, core::Code::Unavailable);
        assert!(error.message.contains("trap"));
        assert!(run(&mut fixture, trapped.next()).is_none());
        assert_eq!(fixture.host.errors(), vec![error]);
        rpc.close();
        fixture.close();
    });
}
