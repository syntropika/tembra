//! A local Rust caller for the same receiving windows and byte stream protocol.
use super::{
    Code, DEFAULT_MAX_STREAMS, Error, MAX_ID, Result, Sender, VERSION, encode, invalid, positive,
    size_error,
};
use futures::{channel::oneshot, task::AtomicWaker};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

mod requests;
mod stream;
use requests::Window;
pub use stream::RemoteByteStream;
use stream::StreamState;

const CONTROL_WRITES: usize = 16;

type Streams = BTreeMap<u64, std::rc::Weak<StreamState>>;

/// The Rust caller's receiving frame and outgoing request queue limits.
pub struct ClientOptions {
    /// Maximum frame size before negotiation.
    pub max_frame: usize,
    /// Maximum active ordinary requests and, separately, active releases.
    pub max_pending: usize,
    /// Maximum pending or open stream results (default 32). Zero refuses all stream calls.
    pub max_streams: usize,
    /// Maximum ordinary requests, including stream calls, admitted to the queue (default 1,024).
    pub max_queued: usize,
    /// Encoded byte budget of the ordinary queue (default eight times the default frame size).
    /// An empty queue can admit one frame larger than this budget.
    pub max_queued_bytes: usize,
}

impl Default for ClientOptions {
    /// Use the Rust RPC server frame size and the standard client queue depth.
    fn default() -> Self {
        Self {
            max_frame: 65_536,
            max_pending: 64,
            max_streams: DEFAULT_MAX_STREAMS,
            max_queued: 1024,
            max_queued_bytes: 8 * 65_536,
        }
    }
}

/// A Rust RPC caller on an externally owned ordered byte transport.
pub struct Client(Rc<Peer>);

struct Peer {
    options: ClientOptions,
    send: Sender,
    send_control: Sender,
    control_writes: Cell<usize>,
    started: Cell<bool>,
    ready: Cell<bool>,
    frame: Cell<usize>,
    cause: RefCell<Option<Error>>,
    changed: AtomicWaker,
    next_local: Cell<u64>,
    next_wire: Cell<u64>,
    ordinary: RefCell<Window>,
    releases: RefCell<Window>,
    streams: RefCell<Streams>,
}

enum Response {
    Value(Value),
    Acquired(requests::Acquired),
    Stream(RemoteByteStream),
}

impl Client {
    /// Attach an ordered sender that can accept control frames during ordinary saturation.
    /// Use [Self::with_control_sender] when the embedding buffers the two kinds separately.
    /// Call [Self::start] once the transport can receive replies.
    pub fn new(
        options: ClientOptions,
        send: impl Fn(Vec<u8>) -> Result<()> + 'static,
    ) -> Result<Self> {
        let send: Sender = Rc::new(send);
        Self::attach(options, send.clone(), send)
    }

    /// Attach ordered senders with separate bounded output capacity.
    /// Reserve transport storage for releases, cancellation, negotiation and stream credit.
    /// Both senders must preserve the order in which the client enters them.
    pub fn with_control_sender(
        options: ClientOptions,
        send: impl Fn(Vec<u8>) -> Result<()> + 'static,
        send_control: impl Fn(Vec<u8>) -> Result<()> + 'static,
    ) -> Result<Self> {
        Self::attach(options, Rc::new(send), Rc::new(send_control))
    }

    /// Initialize both windows before transport callbacks can run.
    fn attach(options: ClientOptions, send: Sender, send_control: Sender) -> Result<Self> {
        if options.max_frame == 0 || options.max_frame as u64 > MAX_ID || options.max_pending == 0 {
            return Err(invalid("RPC limits must be positive safe integers"));
        }
        let ordinary = Window::new(
            options.max_queued,
            options.max_queued_bytes,
            options.max_streams,
        );
        let releases = Window::new(usize::MAX, options.max_frame, 0);
        Ok(Self(Rc::new(Peer {
            frame: Cell::new(options.max_frame),
            options,
            send,
            send_control,
            control_writes: Cell::new(0),
            started: Cell::new(false),
            ready: Cell::new(false),
            cause: RefCell::new(None),
            changed: AtomicWaker::new(),
            next_local: Cell::new(0),
            next_wire: Cell::new(0),
            ordinary: RefCell::new(ordinary),
            releases: RefCell::new(releases),
            streams: RefCell::new(BTreeMap::new()),
        })))
    }

    /// Announce this client's receiving limit before sending any ordinary request.
    pub fn start(&self) -> Result<()> {
        if self.0.started.replace(true) {
            return Err(invalid("RPC client already started"));
        }
        self.0.control(json!({"op":"hello","payload":{
            "version": VERSION, "maxFrame": self.0.options.max_frame
        }}))
    }

    /// Receive one complete frame. A malformed frame closes the client.
    pub fn receive(&self, frame: &[u8]) -> Result<()> {
        self.0.check()?;
        let result = self.0.receive(frame);
        if let Err(error) = &result {
            self.close_with(error.clone());
        }
        result
    }

    /// Submit a data operation or release. Dropping the future cancels the request.
    pub async fn request(&self, op: &str, payload: Value) -> Result<Value> {
        if !matches!(op, "describe" | "get" | "call" | "release") {
            return Err(invalid("invalid RPC data operation"));
        }
        if op == "call" && payload.get("capabilities").is_some() {
            return Err(invalid("checked byte stream calls use call_stream"));
        }
        match self.0.request(op, payload, false).await? {
            Response::Value(value) => Ok(value),
            Response::Acquired(acquired) => Ok(acquired.take()),
            Response::Stream(_) => unreachable!("ordinary result"),
        }
    }

    /// Invoke a checked WIT call once request and stream capacity are available.
    /// Dropping the future cancels the request, including while it waits for a slot.
    /// The payload uses the captured WIT call envelope, including its signature and input text.
    pub async fn call_stream(&self, payload: Value) -> Result<RemoteByteStream> {
        match self.0.request("call", payload, true).await? {
            Response::Stream(stream) => Ok(stream),
            Response::Value(_) | Response::Acquired(_) => unreachable!("stream result"),
        }
    }

    /// Close both request windows and all stream ends with the original transport cause.
    pub fn close_with(&self, error: Error) {
        self.0.close(error);
    }

    /// Release pending requests and stream reads after the embedding closes the channel.
    pub fn close(&self) {
        self.close_with(gone())
    }

    /// Wait for a terminal error so the embedding can close its transport.
    /// One transport task may wait at a time.
    pub async fn closed(&self) -> Error {
        futures::future::poll_fn(|cx| {
            self.0.changed.register(cx.waker());
            match self.0.cause.borrow().clone() {
                Some(error) => std::task::Poll::Ready(error),
                None => std::task::Poll::Pending,
            }
        })
        .await
    }
}

impl Drop for Client {
    /// Wake outstanding consumers when the embedding drops its client.
    fn drop(&mut self) {
        self.close();
    }
}

impl Peer {
    /// Receive negotiation before any results, then route stream and request frames independently.
    fn receive(self: &Rc<Self>, bytes: &[u8]) -> Result<()> {
        if bytes.len() > self.frame.get() {
            return Err(size_error());
        }
        if bytes.first() == Some(&super::streams::CHUNK_TAG) {
            return self.receive_chunk(bytes);
        }
        let frame: Value = serde_json::from_slice(bytes).map_err(invalid)?;
        if !frame.is_object() {
            return Err(invalid("expected an RPC envelope"));
        }
        if !self.ready.get() {
            let payload = &frame["payload"];
            if !self.started.get()
                || frame["event"] != "ready"
                || frame.get("id").is_some()
                || payload["version"].as_u64() != Some(VERSION)
            {
                return Err(invalid(
                    "the server must announce the RPC version and window",
                ));
            }
            let frame = positive(&payload["maxFrame"])
                .ok_or_else(|| invalid("invalid peer frame limit"))?;
            let pending = positive(&payload["maxPending"])
                .ok_or_else(|| invalid("invalid peer request limit"))?;
            self.frame.set(frame.min(self.options.max_frame));
            let limit = pending.min(self.options.max_pending);
            self.ordinary.borrow_mut().limit = limit;
            self.releases.borrow_mut().limit = limit;
            self.ready.set(true);
            self.drain(true);
            self.drain(false);
            return Ok(());
        }
        match frame.get("event").and_then(Value::as_str) {
            Some("stream-end") => self.receive_end(&frame["payload"]),
            Some("state") => Ok(()),
            Some(_) => Err(invalid("unexpected RPC event")),
            None => self.reply(frame),
        }
    }

    /// Send control work without spending a request slot.
    fn control(&self, value: Value) -> Result<()> {
        self.check()?;
        let result = encode(&value, self.frame.get()).and_then(|frame| self.send(frame, true));
        if let Err(error) = &result {
            self.close(error.clone());
        }
        result
    }

    /// Pass a prepared frame to the embedding and retain its first delivery failure.
    fn send(&self, frame: Vec<u8>, control: bool) -> Result<()> {
        let result = if control {
            let writes = self.control_writes.get();
            if writes >= CONTROL_WRITES {
                Err(Error::new(
                    Code::Exhausted,
                    "pending_requests",
                    "control write reserve is full",
                ))
            } else {
                self.control_writes.set(writes + 1);
                let result = (self.send_control)(frame);
                self.control_writes.set(writes);
                result
            }
        } else {
            (self.send)(frame)
        };
        if let Err(error) = &result {
            self.close(error.clone());
        }
        result
    }

    /// Fail queued work and reads once, keeping the terminal cause for later operations.
    fn close(&self, error: Error) {
        if self.cause.borrow().is_some() {
            return;
        }
        *self.cause.borrow_mut() = Some(error.clone());
        self.ordinary.borrow_mut().close(&error);
        self.releases.borrow_mut().close(&error);
        let streams = std::mem::take(&mut *self.streams.borrow_mut());
        for stream in streams.values().filter_map(std::rc::Weak::upgrade) {
            stream.finish(Some(error.clone()));
        }
        self.changed.wake();
    }

    /// Read the first connection failure before admitting more work.
    fn check(&self) -> Result<()> {
        self.cause.borrow().clone().map_or(Ok(()), Err)
    }

    /// Select the queue without conflating ordinary and release capacity.
    fn window(&self, release: bool) -> &RefCell<Window> {
        if release {
            &self.releases
        } else {
            &self.ordinary
        }
    }
}

/// Decode the transport's portable error fields.
fn wire_error(value: &Value) -> Result<Error> {
    let code = value["code"]
        .as_str()
        .and_then(Code::parse)
        .ok_or_else(|| invalid("invalid RPC error code"))?;
    let reason = value["reason"]
        .as_str()
        .ok_or_else(|| invalid("invalid RPC error reason"))?;
    let message = value["message"]
        .as_str()
        .ok_or_else(|| invalid("invalid RPC error message"))?;
    Ok(Error::new(code, reason, message))
}

/// Validate IDs in the shared JavaScript safe integer range.
fn wire_id(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .filter(|id| *id > 0 && *id <= MAX_ID)
        .ok_or_else(|| invalid("invalid RPC id"))
}

/// Report orderly disconnect as a connection failure to outstanding consumers.
fn gone() -> Error {
    Error::new(Code::Gone, "connection", "connection is closed")
}
