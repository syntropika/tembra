//! RPC over application-owned byte channels.
//!
//! The embedding authenticates the peer, fixes its principal and supplies a bounded byte sender.
//! There is no socket, reconnect policy or second lifecycle engine here. See [`serve`].
use crate::{Code, Context, Error, Host, Observation, Reference, Result};
use futures::{FutureExt, channel::oneshot, future::Shared};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    future::Future,
    io::Write,
    rc::{Rc, Weak},
};

mod client;
mod delivery;
mod requests;
pub(crate) mod resources;
mod streams;
mod transport;
pub use client::{Client, ClientOptions, RemoteByteStream};
use requests::{PreparedCall, RequestIds};
use resources::{Capabilities, Target};
use transport::Output;
pub use transport::{FrameKind, classify_request};

const VERSION: u64 = 2;
const MAX_ID: u64 = 9_007_199_254_740_991;
const DEFAULT_MAX_STREAMS: usize = 32;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Op {
    Hello,
    Describe,
    Get,
    Release,
    Call,
    Cancel,
    Accept,
    Pull,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct Request {
    #[serde(default, deserialize_with = "transport::present_id")]
    id: Option<u64>,
    op: Op,
    #[serde(default)]
    payload: Value,
}

type Sender = Rc<dyn Fn(Vec<u8>) -> Result<()>>;
type Policy = Rc<dyn Fn(&str, Option<&[String]>) -> bool>;

/// Per-connection authority and admission limits, fixed when [`serve`] consumes these options.
/// Frame limits bound encoded buffers, not application values or transport-owned memory.
pub struct Options {
    principal: String,
    allow: Policy,
    /// Maximum incoming or outgoing encoded frame bytes (default 65,536).
    /// A limit smaller than a structured error frame can make refusal close the connection.
    pub max_frame: usize,
    /// Maximum concurrently pending requests, including physically unsettled calls (default 64).
    pub max_pending: usize,
    /// Maximum acquired remote claims (default 32).
    pub max_references: usize,
    /// Maximum pending or open stream results (default 32). Zero refuses all streams.
    pub max_streams: usize,
}

impl Options {
    /// Fix a trusted principal and an explicit catalog/acquisition policy.
    /// `allow(service, None)` decides catalog visibility; `Some(key)` decides acquisition.
    /// Catalog visibility grants no key access. Method views still use the host's access policy.
    pub fn new(
        principal: String,
        allow: impl Fn(&str, Option<&[String]>) -> bool + 'static,
    ) -> Self {
        Self {
            principal,
            allow: Rc::new(allow),
            max_frame: 65_536,
            max_pending: 64,
            max_references: 32,
            max_streams: DEFAULT_MAX_STREAMS,
        }
    }
}

struct Claim {
    target: Target,
    resources: bool,
    delivery: Option<u64>,
    methods: BTreeSet<String>,
    observation: Option<Observation>,
    active: bool,
    sending: bool,
    pending: Option<Vec<u8>>,
}

struct Inner {
    host: Host,
    output: Output,
    options: Options,
    closed: Cell<bool>,
    peer_frame: Cell<Option<usize>>,
    closed_waker: futures::task::AtomicWaker,
    cause: RefCell<Option<Error>>,
    next: Cell<u64>,
    claims: RefCell<BTreeMap<u64, Claim>>,
    request_ids: RefCell<RequestIds>,
    requests: RefCell<BTreeMap<u64, bool>>,
    admission_tail: RefCell<Option<Shared<oneshot::Receiver<()>>>>,
    releases: Cell<usize>,
    calls: RefCell<BTreeMap<u64, Context>>,
    streams: RefCell<BTreeMap<u64, Rc<streams::Credit>>>,
}

/// One byte channel's claims, calls and observations. Dropping it closes that channel.
/// This handle is local to the host's executor and is not `Send`.
pub struct Connection(Rc<Inner>);

/// Serve the existing SDK RPC vocabulary over an externally owned byte channel.
///
/// The client greets with its protocol version and receiving frame limit. The server answers
/// with a `ready` event containing its own limits. Both directions use the smaller frame size.
///
/// The sender must accept the entire frame synchronously or return a structured error. It must
/// never block the host executor. Use [serve_with_backpressure] for a buffered carrier whose
/// capacity can run out. The sender must bound queued **and in-flight** bytes itself. A sender
/// error closes the logical connection, without retrying the frame. Returning `Ok(())` transfers
/// delivery responsibility to the embedding; it does not acknowledge peer receipt.
///
/// The embedding must monitor [`Connection::closed`] alongside input/output and close its actual
/// transport even when neither stream produces more traffic. Transport failure should call
/// [`Connection::close_with`]. Closing cancels calls and releases claims, but managed physical
/// callbacks retain their kernel pins until actual settlement. External effects are not undone.
///
/// ```
/// use futures::executor::LocalPool;
/// use tembra_runtime::{Host, rpc::{serve, Options}};
/// let mut executor = LocalPool::new();
/// let host = Host::new(executor.spawner());
/// let channel = serve(host.clone(), Options::new("reader".into(), |_, _| false), |_| Ok(()));
/// channel.close();
/// executor.run_until(channel.closed());
/// assert!(channel.is_closed());
/// assert!(channel.close_cause().is_none());
/// executor.run_until(host.close()).unwrap();
/// ```
pub fn serve(
    host: Host,
    options: Options,
    send: impl Fn(Vec<u8>) -> Result<()> + 'static,
) -> Connection {
    attach(
        host,
        options,
        Output::new(None, move |_, frame| send(frame)),
    )
}

/// Serve a buffered carrier with independently available ordinary and control capacity.
///
/// `ready(kind, bytes)` waits until the carrier can accept the specified frame. A zero
/// byte count probes for ordinary admission without reserving output. Implement readiness
/// for concurrent waiters and wake them when capacity changes. A successful wait for a
/// nonzero length is followed by `send` in the same executor turn. The carrier guarantees that
/// this send fits, retains the frame until written, and accounts for queued and in-flight bytes.
/// Reserve space for control frames up to the effective frame limit.
///
/// Incoming ordinary work within the negotiated window waits for capacity before dispatch.
/// Replies release request credit at handoff. A peer exceeding the announced window gets a
/// typed terminal error. Monitor [Connection::closed] and call [Connection::close_with] on
/// transport failure to stop all outstanding waits.
pub fn serve_with_backpressure<F>(
    host: Host,
    options: Options,
    ready: impl Fn(FrameKind, usize) -> F + 'static,
    send: impl Fn(FrameKind, Vec<u8>) -> Result<()> + 'static,
) -> Connection
where
    F: Future<Output = Result<()>> + 'static,
{
    attach(
        host,
        options,
        Output::new(
            Some(Rc::new(move |kind, bytes| ready(kind, bytes).boxed_local())),
            send,
        ),
    )
}

/// Initialize both flow-control paths before accepting a peer frame.
fn attach(host: Host, options: Options, output: Output) -> Connection {
    Connection(Rc::new(Inner {
        host,
        output,
        options,
        closed: Cell::new(false),
        peer_frame: Cell::new(None),
        closed_waker: futures::task::AtomicWaker::new(),
        cause: RefCell::new(None),
        next: Cell::new(0),
        claims: RefCell::new(BTreeMap::new()),
        request_ids: RefCell::default(),
        requests: RefCell::new(BTreeMap::new()),
        admission_tail: RefCell::default(),
        releases: Cell::new(0),
        calls: RefCell::new(BTreeMap::new()),
        streams: RefCell::new(BTreeMap::new()),
    }))
}

fn invalid(message: impl ToString) -> Error {
    Error::invalid("rpc_request", message.to_string())
}

fn size_error() -> Error {
    Error::new(Code::Exhausted, "frame_size", "encoded frame exceeds limit")
}

impl Connection {
    /// Admit one complete incoming JSON frame. Responses run on the host's executor.
    ///
    /// # Errors
    /// Malformed envelopes, reused IDs or oversized input close this connection and
    /// return its cause. Payload errors and exhausted admission return structured request errors.
    /// No malformed frame affects another connection. Receiving after close returns `gone/connection`.
    pub fn receive(&self, bytes: &[u8]) -> Result<()> {
        if self.is_closed() {
            return Err(Error::new(Code::Gone, "connection", "connection is closed"));
        }
        let result = self.receive_open(bytes);
        if let Err(error) = &result {
            self.close_with(error.clone());
        }
        result
    }

    fn receive_open(&self, bytes: &[u8]) -> Result<()> {
        let inner = &self.0;
        let (mut request, _) = Request::decode(bytes, inner.send_limit())?;
        if matches!(request.op, Op::Hello) {
            if inner.options.max_pending == 0
                || inner.options.max_pending as u64 > MAX_ID
                || inner.options.max_frame == 0
                || inner.options.max_frame as u64 > MAX_ID
            {
                return Err(invalid("RPC limits must be positive safe integers"));
            }
            if inner.peer_frame.get().is_some() {
                return Err(invalid("invalid or repeated RPC greeting"));
            }
            let limit = request
                .payload
                .get("maxFrame")
                .and_then(positive)
                .ok_or_else(|| invalid("invalid peer frame limit"))?;
            inner.peer_frame.set(Some(limit));
            let frame = inner.encode(&json!({"event": "ready", "payload": {
                "version": VERSION,
                "maxPending": inner.options.max_pending,
                "maxFrame": inner.options.max_frame,
            }}))?;
            if inner.output.wait.is_some() {
                let (announced, waiting) = oneshot::channel();
                *inner.admission_tail.borrow_mut() = Some(waiting.shared());
                return inner.send_control(frame, move |_| drop(announced));
            }
            return inner.send_control(frame, |_| {});
        }
        if inner.peer_frame.get().is_none() {
            return Err(invalid("an RPC greeting is required"));
        }
        if matches!(request.op, Op::Pull) {
            return inner.pull(request.payload);
        }
        if matches!(request.op, Op::Cancel | Op::Accept) {
            let id = request
                .payload
                .get("id")
                .and_then(Value::as_u64)
                .filter(|id| *id > 0 && *id <= MAX_ID)
                .ok_or_else(|| invalid("invalid cancellation id"))?;
            if matches!(request.op, Op::Accept) {
                inner.accept(id);
                return Ok(());
            }
            inner.abandon(id);
            if let Some(cancelled) = inner.requests.borrow_mut().get_mut(&id) {
                *cancelled = true;
            }
            let context = inner.calls.borrow().get(&id).cloned();
            if let Some(context) = context {
                let _ = context.cancel();
            }
            return Ok(());
        }
        let id = request.id.expect("validated request ID");
        inner.request_ids.borrow_mut().insert(id)?;
        // Release revokes authority in frame order and cannot be blocked by pending callbacks.
        if matches!(request.op, Op::Release) {
            if inner.output.wait.is_some() && inner.releases.get() >= inner.options.max_pending {
                return Err(pending_error());
            }
            let reply = inner.encode_reply(id, inner.release(request.payload))?;
            inner.releases.set(inner.releases.get() + 1);
            return inner.send_control(reply, |state| state.releases.set(state.releases.get() - 1));
        }
        if inner.output.wait.is_some() {
            if inner.requests.borrow().len() >= inner.options.max_pending {
                return Err(pending_error());
            }
            inner.requests.borrow_mut().insert(id, false);
            let prepared = inner.prepare_request(&mut request);
            return inner.admit_buffered(id, request, prepared);
        }
        // Reserve receivers and revoke moves in frame order, before any executor can reorder work.
        let prepared = inner.prepare_request(&mut request);
        if inner.requests.borrow().len() >= inner.options.max_pending {
            let reply = inner.encode_reply(id, Err(pending_error()))?;
            return (inner.output.send)(FrameKind::Ordinary, reply);
        }
        inner.requests.borrow_mut().insert(id, false);
        inner.spawn_request(id, request, prepared)
    }

    /// Cancel calls and release remote claims once. This does not wait for physical settlement.
    pub fn close(&self) {
        self.0.close(None);
    }

    /// Close with a terminal transport or policy cause. The first close and its cause win.
    pub fn close_with(&self, cause: Error) {
        self.0.close(Some(cause));
    }

    /// Wait for logical closure without requiring another incoming or outgoing frame.
    /// One embedding task may wait at a time; later polls replace the registered waker.
    /// Already closed connections complete immediately. This does not await callback settlement.
    pub async fn closed(&self) {
        futures::future::poll_fn(|cx| {
            self.0.closed_waker.register(cx.waker());
            if self.is_closed() {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await
    }

    /// Read the first terminal cause, or `None` for an open or explicitly closed connection.
    pub fn close_cause(&self) -> Option<Error> {
        self.0.cause.borrow().clone()
    }

    /// Read whether this connection has stopped admitting and emitting work.
    pub fn is_closed(&self) -> bool {
        self.0.closed.get()
    }

    /// Read the effective encoded frame limit for carrier validation.
    pub fn frame_limit(&self) -> usize {
        self.0.send_limit()
    }
}

/// Report a peer exceeding its request window.
fn pending_error() -> Error {
    Error::new(Code::Exhausted, "pending_requests", "pending request limit")
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

enum Reply {
    Value(Value),
    StreamEnd(Result<()>),
}

/// Decode a positive limit that is representable on both peers.
fn positive(value: &Value) -> Option<usize> {
    let value = value.as_u64().filter(|n| *n > 0 && *n <= MAX_ID)?;
    usize::try_from(value).ok()
}

impl Inner {
    /// Apply both peers' frame limits to outgoing frames.
    fn send_limit(&self) -> usize {
        self.options
            .max_frame
            .min(self.peer_frame.get().unwrap_or(usize::MAX))
    }

    fn close(&self, cause: Option<Error>) {
        if self.closed.replace(true) {
            return;
        }
        *self.cause.borrow_mut() = cause;
        self.output.close();
        self.requests.borrow_mut().clear();
        self.streams.borrow_mut().clear();
        self.closed_waker.wake();
        let contexts: Vec<_> = self.calls.borrow().values().cloned().collect();
        for context in contexts {
            let _ = context.cancel();
        }
        let claims = std::mem::take(&mut *self.claims.borrow_mut());
        drop(claims);
    }

    fn encode(&self, message: &Value) -> Result<Vec<u8>> {
        encode(message, self.send_limit())
    }
}

/// Encode one JSON frame without growing past its byte budget.
fn encode(message: &impl serde::Serialize, limit: usize) -> Result<Vec<u8>> {
    struct Bounded {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for Bounded {
        fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
            if input.len() > self.limit.saturating_sub(self.bytes.len()) {
                return Err(std::io::Error::other("frame limit"));
            }
            self.bytes.extend_from_slice(input);
            Ok(input.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Bounded {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut output, message).map_err(|_| size_error())?;
    Ok(output.bytes)
}

impl Inner {
    /// Encode a reply or its bounded frame-size refusal.
    fn encode_reply(&self, id: u64, result: Result<Value>) -> Result<Vec<u8>> {
        let message = match result {
            Ok(ok) => json!({"id":id,"ok":ok}),
            Err(error) => {
                json!({"id":id,"error":{"code":error.code.as_str(),"reason":error.reason,"message":error.message}})
            }
        };
        self.encode(&message).or_else(|_| self.encode(&json!({"id":id,"error":{"code":"exhausted","reason":"frame_size","message":"encoded frame exceeds limit"}})))
    }

    /// Coalesce observations while a claim attaches or its carrier write waits.
    fn state(self: &Rc<Self>, reference: u64, value: Value) {
        if self.closed.get() {
            return;
        }
        let bytes = match self
            .encode(&json!({"event":"state","payload":{"reference":reference,"value":value}}))
        {
            Ok(bytes) => bytes,
            Err(error) => {
                self.close(Some(error));
                return;
            }
        };
        if let Some(claim) = self.claims.borrow_mut().get_mut(&reference) {
            claim.pending = Some(bytes);
        }
        self.pump_state(reference);
    }

    /// Keep at most one waiting write and one coalesced update per claim.
    fn pump_state(self: &Rc<Self>, reference: u64) {
        let frame = {
            let mut claims = self.claims.borrow_mut();
            let Some(claim) = claims.get_mut(&reference) else {
                return;
            };
            if !claim.active || claim.sending {
                return;
            }
            claim.pending.take()
        };
        let Some(frame) = frame else { return };
        if self.output.wait.is_none() {
            if let Err(error) = (self.output.send)(FrameKind::Ordinary, frame) {
                self.close(Some(error));
            }
            return;
        }
        if let Some(claim) = self.claims.borrow_mut().get_mut(&reference) {
            claim.sending = true;
        }
        let state = self.clone();
        if let Err(error) = self.host.rpc_spawn(async move {
            if let Err(error) = state.write(FrameKind::Ordinary, frame, || {}).await {
                state.close(Some(error));
                return Ok(());
            }
            if let Some(claim) = state.claims.borrow_mut().get_mut(&reference) {
                claim.sending = false;
            }
            state.pump_state(reference);
            Ok(())
        }) {
            self.close(Some(error));
        }
    }

    async fn dispatch(
        self: &Rc<Self>,
        id: u64,
        op: Op,
        payload: Value,
        prepared: Option<Result<PreparedCall>>,
    ) -> Result<Reply> {
        if self.closed.get() || self.requests.borrow().get(&id) == Some(&true) {
            return Err(Error::new(Code::Cancelled, "request", "request cancelled"));
        }
        match op {
            Op::Describe => Ok(Reply::Value(self.describe())),
            Op::Get => self.get(id, payload).await.map(Reply::Value),
            Op::Call => self.call(id, prepared.expect("prepared call")?).await,
            Op::Unknown => Err(Error::invalid("rpc_operation", "unknown RPC operation")),
            Op::Hello | Op::Cancel | Op::Accept | Op::Release | Op::Pull => unreachable!(),
        }
    }

    fn describe(&self) -> Value {
        Value::Array(self.host.kernel().installed_orbs().into_iter().filter_map(|orb| {
            let services: Vec<_> = orb.declaration.services.iter()
                .filter(|service| (self.options.allow)(&service.name, None))
                .map(|service| json!({"name":service.name,"methods":self.host.rpc_method_surface(&service.name, &self.options.principal)}))
                .collect();
            (!services.is_empty()).then(|| json!({"name":orb.declaration.name,"apiVersion":orb.declaration.api_version,"services":services}))
        }).collect())
    }

    async fn get(self: &Rc<Self>, id: u64, payload: Value) -> Result<Value> {
        #[derive(Deserialize)]
        struct Get {
            service: String,
            key: Vec<String>,
            resources: Option<u32>,
        }
        let input: Get = serde_json::from_value(payload).map_err(invalid)?;
        if !(self.options.allow)(&input.service, Some(&input.key)) {
            return Err(Error::new(
                Code::Forbidden,
                "service",
                "service is not exposed",
            ));
        }
        self.check_references()?;
        let reference = Rc::new(self.host.get(
            &input.service,
            input.key,
            &self.options.principal,
        )?);
        reference.ready().await?;
        if self.closed.get() || self.requests.borrow().get(&id) == Some(&true) {
            return Err(Error::new(
                Code::Cancelled,
                "request",
                "acquisition cancelled",
            ));
        }
        self.check_references()?;
        let methods = reference.rpc_methods()?;
        let next = self.next_reference()?;
        let readable = reference.rpc_state()?;
        let mut result = json!({"reference":next,"methods":methods});
        if let Some(readable) = &readable {
            result["state"] = (*readable.value()?).clone();
        }
        let profile = self.host.rpc_contract(&reference)?;
        let resources = input.resources == Some(1) && profile.is_some();
        if resources {
            result["resources"] = json!(1);
            result["signature"] = json!(profile.as_ref().expect("a profile").signature);
        }
        self.encode(&json!({"id":id,"ok":result}))?;
        self.next.set(next);
        self.claims.borrow_mut().insert(
            next,
            Claim {
                target: Target::Service(reference),
                resources,
                delivery: None,
                methods: methods.into_iter().collect(),
                observation: None,
                active: false,
                sending: false,
                pending: None,
            },
        );
        if let Some(readable) = readable {
            let state: Weak<Self> = Rc::downgrade(self);
            let initial = Cell::new(true);
            let observed = readable.subscribe(move |value| {
                if !initial.replace(false)
                    && let Some(state) = state.upgrade()
                {
                    state.state(next, (*value).clone());
                }
                Ok(())
            });
            match observed {
                Ok(observation) => {
                    if let Some(claim) = self.claims.borrow_mut().get_mut(&next) {
                        claim.observation = Some(observation);
                    }
                }
                Err(error) => {
                    let claim = self.claims.borrow_mut().remove(&next);
                    drop(claim);
                    return Err(error);
                }
            }
        }
        Ok(result)
    }

    fn check_references(&self) -> Result<()> {
        if self.claims.borrow().len() >= self.options.max_references {
            Err(Error::new(
                Code::Exhausted,
                "remote_references",
                "reference limit",
            ))
        } else {
            Ok(())
        }
    }

    /// Allocate once from the existing connection-local reference identity space.
    fn allocate(&self) -> Result<u64> {
        let next = self.next_reference()?;
        self.next.set(next);
        Ok(next)
    }

    /// Validate the next reference identity without publishing or consuming it.
    fn next_reference(&self) -> Result<u64> {
        self.next
            .get()
            .checked_add(1)
            .filter(|id| *id <= MAX_ID)
            .ok_or_else(|| {
                Error::new(
                    Code::Exhausted,
                    "remote_references",
                    "reference ids exhausted",
                )
            })
    }
}
