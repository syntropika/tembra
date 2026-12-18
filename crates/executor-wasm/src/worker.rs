//! Keep Wasmtime on an owned worker; only scope-bound requests cross to the native host.
//!
//! One session owns one Store per Orb revision. A source revision runs the interpreter core
//! module behind the private fixed-buffer ABI in `abi.rs`. Its preview 1 imports carry no
//! filesystem or network authority; generated WASI calls use its separately granted context.
//! A compiled revision runs its component on the same owner and
//! speaks the same private host protocol (see `component::worker`).
use crate::protocol::GuestCommand;
use crate::{Engine, abi::Operation, failure};
pub(crate) use events::{EventBudget, EventReceiver, EventSendError, EventSender};
use futures::{FutureExt, StreamExt, stream::FuturesUnordered};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Mutex, mpsc},
    thread,
};
use tembra::Result;
use tokio::sync::oneshot;

pub(crate) mod arguments;
pub(crate) mod diagnostics;
mod events;

/// Allow two upstream WASI filesystem operations to make progress independently per Store.
/// This keeps a spare worker for a filesystem call while bounding thread use across revisions.
const STORE_BLOCKING_THREADS: usize = 2;
/// Retain the existing Wasmtime interval of 10,000 fuel per scheduler turn.
/// At the default fuel limit this divides a full callback into 10,000 fuel intervals.
/// Batching fuel gives timers and I/O a polling opportunity during guest computation.
pub(crate) const STORE_FUEL_YIELD_INTERVAL: u64 = 10_000;

#[cfg(test)]
mod deadlines;
mod runtime;
mod standard;
mod steps;
pub(crate) mod wasi;

pub(crate) use runtime::check;
pub(crate) use standard::{Pipe, PipeConsumer, StreamAdapter, adapter as stream_adapter};

/// Reject a result after the absolute deadline even if a busy worker ran the timer late.
pub(crate) async fn within<F: Future>(deadline: Instant, work: F) -> Option<F::Output> {
    let deadline = tokio::time::Instant::from_std(deadline);
    if tokio::time::Instant::now() >= deadline {
        return None;
    }
    match tokio::time::timeout_at(deadline, work).await {
        Ok(output) if tokio::time::Instant::now() < deadline => Some(output),
        _ => None,
    }
}

/// Keep the opening deadline until the RPC carrier takes over a published producer.
pub(crate) async fn within_callback<F: Future>(
    deadline: Instant,
    remote: Option<tokio::sync::watch::Receiver<bool>>,
    work: F,
) -> Option<F::Output> {
    let Some(mut remote) = remote else {
        return within(deadline, work).await;
    };
    let deadline = tokio::time::Instant::from_std(deadline);
    if tokio::time::Instant::now() >= deadline && !*remote.borrow() {
        return None;
    }
    let mut work = std::pin::pin!(work);
    let outcome = tokio::select! {
        biased;
        true = async { remote.wait_for(|&held| held).await.is_ok() } => return Some(work.await),
        outcome = tokio::time::timeout_at(deadline, work.as_mut()) => outcome,
    };
    // Publication can race the timer on the host thread while this worker polls the guest.
    let streaming = *remote.borrow();
    match outcome {
        Ok(output) if streaming || tokio::time::Instant::now() < deadline => Some(output),
        Err(_) if streaming => Some(work.await),
        _ => None,
    }
}

/// Apply the host's fallback only when a caller did not propagate a deadline.
pub(crate) fn callback_deadline(timeout: Duration, propagated: Option<Instant>) -> Result<Instant> {
    match propagated {
        Some(at) => Ok(at),
        None => Instant::now().checked_add(timeout).ok_or_else(|| {
            tembra::Error::invalid(
                tembra::core::Reason::Deadline,
                "callback deadline exceeds the monotonic clock",
            )
        }),
    }
}

/// Report expiration with a stable code across both execution modes.
pub(crate) fn callback_expired() -> tembra::Error {
    tembra::Error::new(
        tembra::core::Code::Expired,
        tembra::core::Reason::Deadline,
        "callback timed out at its wall time limit",
    )
}

/// Preserve the cancellation cause when the deadline elapsed after cancellation.
fn callback_cause(
    signal: Option<&tembra::Cancellation>,
    deadline: Option<Instant>,
) -> Option<tembra::Error> {
    match signal {
        Some(signal) => signal.check_deadline(deadline).err(),
        None => deadline
            .filter(|at| Instant::now() >= *at)
            .map(|_| callback_expired()),
    }
}

/// Report cancellation during callback admission.
fn callback_cancelled() -> tembra::Error {
    tembra::Error::new(
        tembra::core::Code::Cancelled,
        tembra::core::Reason::Context,
        "the callback was cancelled",
    )
}

/// Record the first reason before closing the command or event channel.
pub(crate) fn quarantine(state: &Mutex<Option<String>>, cause: impl ToString) {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_or_insert_with(|| cause.to_string());
}

/// Report a quarantined Store with its retained reason, including after mutex poisoning.
fn quarantine_error(state: &Mutex<Option<String>>) -> Option<tembra::Error> {
    let (state, poisoned) = match state.lock() {
        Ok(state) => (state, false),
        Err(error) => (error.into_inner(), true),
    };
    let cause = state
        .as_deref()
        .or(poisoned.then_some("the quarantine lock was poisoned"))?;
    Some(tembra::Error::new(
        tembra::core::Code::Unavailable,
        "wasm_executor_quarantined",
        cause,
    ))
}

/// Why a callback failed, as its worker reports it. Only the worker's own code builds a variant
/// other than `Text`, so no guest text can take a code the executor answers.
#[derive(Debug)]
pub(crate) enum Failed {
    /// The executor's own text: the call answers `unavailable/wasm_executor`.
    Text(String),
    /// A refusal the worker made with the code a native host answers.
    Coded(tembra::Error),
    /// The host's refusal of the request `request` of this callback, which the callback failed
    /// with unchanged: the call answers that very refusal, as a native one does. A source guest
    /// names it by the identity the executor gave it, never by its text.
    Host { request: u64, text: String },
}

impl std::fmt::Display for Failed {
    /// Format the cause for quarantine diagnostics.
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(text) | Self::Host { text, .. } => out.write_str(text),
            Self::Coded(error) => error.fmt(out),
        }
    }
}

impl Failed {
    /// The failure of a value a lift refused: the refusal itself when its code is not the
    /// executor's own, such as a result's `invalid/result`.
    pub(crate) fn lifted(error: tembra::Error) -> Self {
        if error.code == tembra::core::Code::Invalid {
            Self::Coded(error)
        } else {
            Self::Text(error.to_string())
        }
    }

    /// The error a call answers: a coded refusal keeps its code, and any text is the executor's.
    pub(crate) fn error(self) -> tembra::Error {
        match self {
            Self::Coded(error) => error,
            Self::Text(text) | Self::Host { text, .. } => failure(text),
        }
    }
}

impl From<String> for Failed {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<&str> for Failed {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

/// The host's refusals of one callback's requests, by request id, which a callback that fails with
/// one unchanged answers.
#[derive(Default)]
pub(crate) struct Refused(std::collections::VecDeque<(u64, tembra::Error)>);

impl Refused {
    /// A guest rethrows a refusal it has just received: only the most recent ones are kept, so a
    /// guest that makes refused requests in a loop does not grow this without bound.
    pub(crate) const KEPT: usize = 64;

    /// Keep the host's refusal of the request `request`.
    pub(crate) fn insert(&mut self, request: u64, error: tembra::Error) {
        if self.0.len() == Self::KEPT {
            self.0.pop_front();
        }
        self.0.push_back((request, error));
    }

    /// The refusal a failure names, if this callback still keeps it.
    pub(crate) fn answer(
        &mut self,
        failed: &std::result::Result<String, Failed>,
    ) -> Option<tembra::Error> {
        let Err(Failed::Host { request, .. }) = failed else {
            return None;
        };
        let index = self.0.iter().position(|(id, _)| id == request)?;
        self.0.remove(index).map(|(_, error)| error)
    }
}

/// A new identity for a host request, unique in this process: a refusal of the host is known by
/// the request it refused.
pub(crate) fn request_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) enum Event {
    Host {
        /// The request's identity, by which the host keeps its refusal.
        id: u64,
        packet: String,
        asynchronous: bool,
        /// Send structured refusals for guest imports whose ABI carries them.
        coded: bool,
        reply: oneshot::Sender<std::result::Result<String, String>>,
    },
    /// Owned arguments consumed by the compiled import's canonical ABI, never serialized.
    Arguments {
        packet: String,
        moves: arguments::Moves,
        reply: oneshot::Sender<std::result::Result<String, String>>,
        pipe: Option<Arc<Mutex<Pipe>>>,
    },
    Done(std::result::Result<String, Failed>),
    /// Incoming HTTP carrier events of a platform exchange (`crate::ingress::IngressPort`).
    Ingress(crate::ingress::IngressEvent),
    /// A guest's asynchronous import whose whole result is a `stream<u8>`: a compiled guest's
    /// stream import, or a source guest's `STREAM_IMPORT`. The Store created `pipe` for the
    /// guest's reader; the host fills it from the delivered stream end. It is never serialized,
    /// and no number in `packet` names it.
    Stream {
        packet: String,
        reply: oneshot::Sender<std::result::Result<String, String>>,
        pipe: Arc<Mutex<Pipe>>,
    },
}

/// How a guest's host request reached the host. A request on the stream carrier may only call
/// an import whose whole result is a `stream<u8>`, and such an import is called only on it; the
/// host checks this before it issues the call.
pub(crate) enum Carried {
    /// A synchronous request: the guest stack waits for it.
    Sync,
    /// An asynchronous request whose answer is data, or resources the reply delivers.
    Async,
    /// An asynchronous import call answered with a stream end, pumped into the Store's pipe.
    Stream,
    Arguments {
        moves: arguments::Moves,
        stream: bool,
    },
}

/// The dependency call one host request issued, if any. When the callback stops waiting for
/// that request, its answer cancels exactly this call and keeps owning it until it has
/// physically ended.
pub(crate) type Issued = Cell<Option<tembra::IssuedCall>>;

/// Cancels the dependency call of a request whose answer is dropped before it settled (its
/// callback's driver went away): never silently detached, at least signalled.
struct Abandon<'a>(&'a Issued);

impl Drop for Abandon<'_> {
    fn drop(&mut self) {
        if let Some(call) = self.0.take() {
            call.cancel();
        }
    }
}

/// Whether a callback still joins the dependency calls its abandoned requests issued. It stops
/// when the caller's cancellation revoked the callback or its Store stopped: those calls are then
/// only signalled and stay counted by the kernel, as for a root cancellation. A frame value:
/// waiters allocate only when a request was abandoned.
#[derive(Default)]
struct Release {
    released: Cell<bool>,
    waiters: std::cell::RefCell<Vec<std::task::Waker>>,
}

impl Release {
    fn release(&self) {
        self.released.set(true);
        for waiter in self.waiters.take() {
            waiter.wake();
        }
    }

    async fn released(&self) {
        std::future::poll_fn(|context| {
            if self.released.get() {
                return std::task::Poll::Ready(());
            }
            let mut waiters = self.waiters.borrow_mut();
            if !waiters
                .iter()
                .any(|waiter| waiter.will_wake(context.waker()))
            {
                waiters.push(context.waker().clone());
            }
            std::task::Poll::Pending
        })
        .await
    }
}

/// Bound pending and delivered stream imports to 16 per callback, since each import can pin
/// an upstream invocation and its buffers. This leaves room for fan-out within one callback.
const STREAM_IMPORTS: usize = 16;

/// One answer to a guest's host request.
///
/// Capabilities installed for the answer stay owned by its `delivery` until the worker has
/// actually received the reply. Only then are they committed; otherwise dropping the delivery
/// rolls them back and closes them.
pub(crate) struct Reply {
    pub(crate) value: Value,
    pub(crate) delivery: Option<crate::bindings::Delivery>,
    /// The delivered end of a stream import's result; it never leaves the host thread.
    pub(crate) stream: Option<tembra::portable::ByteStream>,
}

impl From<Value> for Reply {
    fn from(value: Value) -> Self {
        Self {
            value,
            delivery: None,
            stream: None,
        }
    }
}

/// One host-selected operation and the channel that carries its scoped requests and completion.
pub(crate) struct Command {
    pub(crate) operation: Operation,
    pub(crate) packet: String,
    pub(crate) events: EventSender,
    /// Absolute deadline of an admitted call. Queued cleanup starts its own budget on entry.
    pub(crate) deadline: Option<Instant>,
    /// The typed request and head channel of an incoming HTTP call; never serialized.
    pub(crate) ingress: Option<crate::ingress::IngressCall>,
    /// The host-created end of a compiled call's byte-stream result; never serialized.
    pub(crate) stream: Option<StreamCall>,
    /// Once the RPC carrier owns the producer, it also owns the wait for consumer credit.
    pub(crate) remote_stream: Option<tokio::sync::watch::Receiver<bool>>,
    pub(crate) arguments: Option<arguments::Arguments>,
}

/// Typed values a callback carries beside its packet. They never cross as JSON, so a guest
/// cannot name or forge them.
#[derive(Default)]
pub(crate) enum Carrier {
    #[default]
    None,
    Ingress(Box<crate::ingress::IngressCall>),
    Stream(StreamCall),
    Arguments {
        arguments: arguments::Arguments,
        stream: Option<StreamCall>,
    },
}

/// A compiled export's byte-stream result, created by the host before the call.
///
/// The Store pipes the guest's stream into `pipe` exactly once and then signals `head`; the
/// call keeps running, under its admission, until its task group and the pipe have ended.
pub(crate) struct StreamCall {
    pub(crate) pipe: Arc<Mutex<Pipe>>,
    pub(crate) head: futures::channel::oneshot::Sender<()>,
}

/// Terminal completions that must wait until the Store and its runtime have stopped.
pub(crate) type Terminal = Vec<(EventSender, Failed)>;

/// Keep the Store's permit together with the caller's deadline through dispatch.
pub(crate) struct Admitted {
    _permit: tokio::sync::OwnedSemaphorePermit,
    pub(crate) deadline: Instant,
}

struct Owner {
    commands: std::cell::RefCell<Option<mpsc::Sender<Command>>>,
    thread: std::cell::RefCell<Option<thread::JoinHandle<()>>>,
    busy: Cell<bool>,
    /// Cleanups queued during a callback stay with that driver's physical settlement.
    cleanups: std::cell::RefCell<std::collections::VecDeque<EventReceiver>>,
    event_budget: EventBudget,
    packet_bytes: usize,
    admission: Arc<tokio::sync::Semaphore>,
    remote_stream: tokio::sync::watch::Sender<bool>,
    poison: Arc<Mutex<Option<String>>>,
    /// Published only after Store, runtime and blocking work have physically exited.
    stopped: Arc<std::sync::atomic::AtomicBool>,
    heap_bytes: usize,
    diagnostics: diagnostics::Diagnostics,
    callback_timeout: Duration,
    io: crate::io::SourceIo,
}

impl Owner {
    fn close_cleanups(&self) {
        for events in self.cleanups.borrow_mut().drain(..) {
            close_replies(&events);
        }
    }

    /// Release buffered replies and refuse future calls; the first recorded reason wins.
    /// The abandoned callback's epoch ends first, so its pending standard work is revoked.
    fn abandon(&self, events: &EventReceiver, reason: &str) {
        self.io.scope().end_callback();
        close_replies(events);
        self.close_cleanups();
        quarantine(&self.poison, reason);
    }
}

impl Owner {
    /// Close the command stream and join only this interpreter's worker.
    fn close(&self) {
        self.io.scope().end_callback();
        self.close_cleanups();
        self.commands.borrow_mut().take();
        if let Some(thread) = self.thread.borrow_mut().take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.close();
    }
}

/// The native facade remains thread-affine; no callback or kernel handle enters the Store.
#[derive(Clone)]
pub(crate) struct Session(Rc<Owner>);

/// Keep waiters out of a revision whose active producer depends on a remote reader.
pub(crate) struct RemoteStreamAdmission(tokio::sync::watch::Sender<bool>);

impl RemoteStreamAdmission {
    /// Wake callers already waiting for the revision's admission.
    pub(crate) fn hold(state: tokio::sync::watch::Sender<bool>) -> Self {
        state.send_replace(true);
        Self(state)
    }
}

impl Drop for RemoteStreamAdmission {
    /// Restore ordinary admission when the producer settles.
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

impl Session {
    /// Close a revoked Store after its scopes have settled.
    pub(crate) fn close(&self) {
        self.0.close();
    }

    /// Whether two environments belong to the same physical Store revision.
    pub(crate) fn same_revision(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn stopped(&self) -> bool {
        self.0.stopped.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Share the callback epoch so a foreign event receiver can end the callback.
    pub(crate) fn scope(&self) -> crate::io::CallbackScope {
        self.0.io.scope().clone()
    }

    /// Start one source Store with this installation's checked standard context.
    pub(crate) fn start(engine: Engine, orb: String, io: crate::io::SourceIo) -> Result<Self> {
        let worker = engine.clone();
        let standard = io
            .take_standard()
            .ok_or_else(|| failure("source installation context was already used"))?;
        Self::spawn(&engine, orb, io, move |commands, poison, diagnostics| {
            runtime::run(worker, commands, poison, diagnostics, standard)
        })
    }

    /// Run one Store loop on a dedicated thread behind the shared admission and poison owner.
    ///
    /// The loop receives only owned commands; its terminal completions are published after its
    /// runtime, including blocking WASI work, has stopped.
    pub(crate) fn spawn<F, Run>(
        engine: &Engine,
        orb: String,
        io: crate::io::SourceIo,
        run: F,
    ) -> Result<Self>
    where
        F: FnOnce(
                mpsc::Receiver<Command>,
                Arc<Mutex<Option<String>>>,
                diagnostics::Diagnostics,
            ) -> Run
            + Send
            + 'static,
        Run: std::future::Future<Output = Terminal>,
    {
        let (send, receive) = mpsc::channel();
        let packet_bytes = engine.limits.packet_bytes;
        let heap_bytes = engine.limits.memory_bytes / 2;
        let diagnostics = diagnostics::Diagnostics {
            orb,
            sink: engine.logger.clone(),
        };
        let worker_diagnostics = diagnostics.clone();
        let terminal_diagnostics = diagnostics.clone();
        let callback_timeout = Duration::from_millis(engine.limits.timeout_ms);
        let poison = Arc::new(Mutex::new(None));
        let worker_poison = poison.clone();
        let instances = engine.active_instances.clone();
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stopped = stopped.clone();
        let thread = thread::Builder::new()
            .name("tembra-wasm".into())
            .spawn(move || {
                instances.fetch_add(1, std::sync::atomic::Ordering::Release);
                let count = Count(instances, worker_stopped);
                // Compiled upstream work has a small fallback pool. Qualified source file calls
                // run inline under the process-wide active budget in io::file_turn.
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .max_blocking_threads(STORE_BLOCKING_THREADS)
                    .enable_all()
                    .build();
                if let Ok(runtime) = runtime {
                    let terminal =
                        runtime.block_on(run(receive, worker_poison.clone(), worker_diagnostics));
                    publish_after_shutdown(
                        runtime,
                        count,
                        &worker_poison,
                        &terminal_diagnostics,
                        terminal,
                    );
                }
            })
            .map_err(failure)?;
        Ok(Self(Rc::new(Owner {
            commands: Some(send).into(),
            thread: Some(thread).into(),
            busy: Cell::new(false),
            cleanups: Default::default(),
            event_budget: EventBudget::new(packet_bytes),
            packet_bytes,
            // One callback at a time owns this Store, including its physical cleanup.
            admission: Arc::new(tokio::sync::Semaphore::new(1)),
            remote_stream: tokio::sync::watch::channel(false).0,
            poison,
            stopped,
            heap_bytes,
            diagnostics,
            callback_timeout,
            io,
        })))
    }

    /// Reserve the serialized interpreter before the host enters a synchronous factory.
    pub(crate) async fn reserve_factory(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        self.wait_admission().await
    }

    /// Let a portable stream opt in to remote backpressure without retaining the Store.
    pub(crate) fn remote_stream(&self) -> tokio::sync::watch::Sender<bool> {
        self.0.remote_stream.clone()
    }

    /// Load source without issuing any host authority to module initialization.
    ///
    /// The guest receives the contract description and, once, the exported-function table that
    /// every later `invoke` and `contribute` command selects from by id.
    pub(crate) fn load(
        &self,
        source: &str,
        contract: &tembra_contracts::PreparedContract,
    ) -> Result<Value> {
        let packet = crate::protocol::Load {
            source: source.into(),
            heap_bytes: self.0.heap_bytes,
            contract: contract.describe(),
            instruction_ticks: crate::protocol::DEFAULT_INSTRUCTION_TICKS,
            builtins: self.0.io.builtins(),
            exports: crate::adapter::exported_functions(contract)?,
        };
        self.blocking(
            Operation::Load,
            serde_json::to_string(&packet).map_err(failure)?,
            |packet, _| self.log(packet),
        )
    }

    /// Accept diagnostics independently of execution authority and attribute them to this revision.
    pub(crate) fn log(&self, packet: &str) -> Result<Value> {
        self.0
            .diagnostics
            .accept(packet)
            .unwrap_or_else(|| Err(failure("module initialization has no host capability")))
    }

    /// Queue pure guest bookkeeping after the native scope's last owner is released.
    pub(crate) fn release_environment(&self, environment: u64) {
        self.cleanup(GuestCommand::Release { environment }, None);
    }

    /// Release an environment whose revision holds imported resources; see [`Self::cleanup`].
    pub(crate) fn release_environment_with(&self, environment: u64, release: &mut dyn FnMut(u32)) {
        self.cleanup(GuestCommand::Release { environment }, Some(release));
    }

    /// Destroy one exported resource whose last owner was dropped; see [`Self::cleanup`].
    pub(crate) fn destroy(
        &self,
        environment: u64,
        instance: u32,
        release: Option<&mut dyn FnMut(u32)>,
    ) {
        self.cleanup(
            GuestCommand::Destroy {
                environment,
                instance,
            },
            release,
        );
    }

    /// Run a host-initiated cleanup: an environment release or a resource destruction.
    ///
    /// It needs no admission and no caller. When the revision is idle and holds imported
    /// resources (`release` is given), it runs now on this thread, and every imported slot its
    /// destructors drop is passed to `release`. It releases imported handles and local view
    /// claims, granting the destructors no call authority. A busy callback's driver also owns
    /// queued cleanup channels, including their releases and physical terminal completion.
    /// A failure is reported, never passed off as a clean release.
    fn cleanup(&self, packet: GuestCommand<'_>, release: Option<&mut dyn FnMut(u32)>) {
        let packet = match serde_json::to_string(&packet) {
            Ok(packet) => packet,
            Err(error) => {
                let _ = self.0.diagnostics.emit(
                    crate::protocol::LogLevel::Error,
                    format!("resource cleanup could not be encoded: {error}"),
                );
                return;
            }
        };
        let poisoned = quarantine_error(&self.0.poison).is_some();
        if let Some(release) = release.filter(|_| !self.0.busy.get() && !poisoned) {
            let outcome = self.blocking(Operation::Start, packet, |packet, _| {
                match crate::protocol::Request::decode(packet) {
                    Ok(crate::protocol::Request::ReferenceRelease { id, .. }) => {
                        release(id);
                        Ok(Value::Null)
                    }
                    _ => Err(failure("a cleanup performs no other host operation")),
                }
            });
            if let Err(error) = outcome {
                let cause = quarantine_error(&self.0.poison);
                let _ = self.0.diagnostics.emit(
                    crate::protocol::LogLevel::Error,
                    match cause {
                        Some(cause) => format!("revision quarantined: {}", cause.message),
                        None => format!("resource cleanup failed: {error}"),
                    },
                );
            }
            return;
        }
        let (events, receive) = self.0.event_budget.channel();
        if self.0.busy.get() && !poisoned {
            self.0.cleanups.borrow_mut().push_back(receive);
        } else {
            drop(receive);
        }
        let command = Command {
            operation: Operation::Start,
            packet,
            events,
            deadline: None,
            ingress: None,
            stream: None,
            remote_stream: None,
            arguments: None,
        };
        if let Some(sender) = self.0.commands.borrow().as_ref() {
            let _ = sender.send(command);
        }
    }

    /// Submit one callback, refusing reentry before it could deadlock on this Store.
    #[cfg(test)]
    pub(crate) fn begin(&self, operation: Operation, packet: String) -> Result<EventReceiver> {
        self.begin_with(operation, packet, Carrier::None, None)
    }

    /// Submit an incoming HTTP callback for a platform port. The typed request travels beside
    /// the command; the returned sender lets its carrier publish events on the same stream.
    pub(crate) fn begin_ingress(
        &self,
        packet: String,
        head: crate::ingress::IngressRequestHead,
        deadline: Option<Instant>,
    ) -> Result<(EventReceiver, crate::ingress::IngressPort)> {
        let (sender, events) = self.0.event_budget.channel();
        let (call, port) = crate::ingress::begin_carrier(head, sender.clone())?;
        let receive = self.submit(
            Operation::Start,
            packet,
            Carrier::Ingress(Box::new(call)),
            deadline,
            (sender, events),
        )?;
        Ok((receive, port))
    }

    /// Submit one callback with its typed carrier, if any.
    pub(crate) fn begin_with(
        &self,
        operation: Operation,
        packet: String,
        carrier: Carrier,
        deadline: Option<Instant>,
    ) -> Result<EventReceiver> {
        self.submit(
            operation,
            packet,
            carrier,
            deadline,
            self.0.event_budget.channel(),
        )
    }

    /// Queue one callback on its own event channel, refusing reentry before it could deadlock.
    fn submit(
        &self,
        operation: Operation,
        packet: String,
        carrier: Carrier,
        deadline: Option<Instant>,
        (send, receive): (EventSender, EventReceiver),
    ) -> Result<EventReceiver> {
        if let Some(error) = quarantine_error(&self.0.poison) {
            return Err(error);
        }
        if packet.len() > self.0.packet_bytes {
            return Err(failure("interpreter packet exceeds its configured limit"));
        }
        let deadline = callback_deadline(self.0.callback_timeout, deadline)?;
        if deadline <= Instant::now() {
            return Err(callback_expired());
        }
        if self.0.busy.replace(true) {
            return Err(failure(
                "concurrent or reentrant calls to this interpreter are not supported",
            ));
        }
        let (ingress, stream, arguments) = match carrier {
            Carrier::None => (None, None, None),
            Carrier::Ingress(call) => (Some(*call), None, None),
            Carrier::Stream(call) => (None, Some(call), None),
            Carrier::Arguments { arguments, stream } => (None, stream, Some(arguments)),
        };
        let command = Command {
            operation,
            packet,
            events: send,
            deadline: Some(deadline),
            ingress,
            remote_stream: stream.as_ref().map(|_| self.0.remote_stream.subscribe()),
            stream,
            arguments,
        };
        // Transport streams opened by this callback belong to its epoch until it completes.
        self.0
            .io
            .scope()
            .begin_callback(deadline, command.remote_stream.clone());
        if self
            .0
            .commands
            .borrow()
            .as_ref()
            .is_none_or(|sender| sender.send(command).is_err())
        {
            self.0.io.scope().end_callback();
            self.0.busy.set(false);
            return Err(failure("interpreter worker has stopped"));
        }
        Ok(receive)
    }

    /// Reopen a raw platform exchange only after its receiver observed physical completion.
    pub(crate) fn finish_exchange(&self) {
        self.0.busy.set(false);
    }

    /// Close buffered reply senders and refuse future calls when a platform driver is abandoned.
    pub(crate) fn abandon_exchange(&self, events: &EventReceiver) {
        self.0.abandon(
            events,
            "platform callback driver ended before physical settlement",
        );
    }

    /// Execute a synchronous declaration while servicing only immediate scope operations.
    pub(crate) fn blocking(
        &self,
        operation: Operation,
        packet: String,
        host: impl FnMut(&str, bool) -> Result<Value>,
    ) -> Result<Value> {
        self.blocking_with_deadline(operation, packet, None, host)
    }

    /// Drive a synchronous callback with the platform caller's optional deadline.
    pub(crate) fn blocking_with_deadline(
        &self,
        operation: Operation,
        packet: String,
        deadline: Option<Instant>,
        mut host: impl FnMut(&str, bool) -> Result<Value>,
    ) -> Result<Value> {
        let events = self.begin_with(operation, packet, Carrier::None, deadline)?;
        let deadline = self.0.io.scope().deadline();
        let mut guard = Busy {
            owner: &self.0,
            events: &events,
            completed: false,
        };
        // The host's refusals in this declaration, by request. A worker that fails with one
        // unchanged keeps its code, as a native declaration does, such as `invalid/state_version`.
        let mut refused = Refused::default();
        loop {
            let event = events.recv_blocking().map_err(|error| {
                callback_cause(None, deadline)
                    .or_else(|| quarantine_error(&self.0.poison))
                    .unwrap_or_else(|| failure(error))
            })?;
            match event {
                // Carrier events exist only on platform ingress exchanges.
                Event::Ingress(_) => {}
                Event::Done(result) => {
                    self.0.io.scope().end_callback();
                    guard.completed = true;
                    if let Some(error) = refused.answer(&result) {
                        return Err(error);
                    }
                    return decode(result);
                }
                Event::Host {
                    id,
                    packet,
                    asynchronous,
                    coded,
                    reply,
                } => {
                    let result = if asynchronous {
                        Err(failure(
                            "factories cannot perform asynchronous host operations",
                        ))
                    } else {
                        host(&packet, false)
                    };
                    if let Err(error) = &result {
                        refused.insert(id, error.clone());
                    }
                    let _ = reply.send(encode_reply(
                        result.map(|value| value.to_string()),
                        self.0.packet_bytes,
                        coded,
                    ));
                }
                Event::Stream { reply, .. } => {
                    let _ = reply.send(Err("declarations cannot import streams".into()));
                }
                Event::Arguments { reply, .. } => {
                    let _ =
                        reply.send(Err("declarations cannot transfer resource arguments".into()));
                }
            }
        }
    }

    /// Wait for the serialized interpreter; a cancelled caller leaves the queue before guest code.
    pub(crate) async fn admit(
        &self,
        cancellation: Option<&tembra::Cancellation>,
        deadline: Option<Instant>,
    ) -> Result<Admitted> {
        let cancelled = async {
            match cancellation {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let expired = async {
            match deadline {
                Some(at) => {
                    futures_timer::Delay::new(at.saturating_duration_since(Instant::now())).await
                }
                None => std::future::pending().await,
            }
        };
        let mut cancelled = std::pin::pin!(cancelled.fuse());
        let mut expired = std::pin::pin!(expired.fuse());
        let mut admission = std::pin::pin!(self.wait_admission().fuse());
        // Dropping the permit request leaves the queue without claiming the Store.
        let permit = futures::select_biased! {
            () = cancelled => {
                return Err(callback_cause(cancellation, deadline)
                    .unwrap_or_else(callback_cancelled));
            },
            () = expired => return Err(callback_expired()),
            permit = admission => permit?,
        };
        if let Some(error) = callback_cause(cancellation, deadline) {
            return Err(error);
        }
        Ok(Admitted {
            _permit: permit,
            deadline: callback_deadline(self.0.callback_timeout, deadline)?,
        })
    }

    /// Wait for the existing Store permit or refuse once a remote stream holds it.
    async fn wait_admission(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        let mut state = self.0.remote_stream.subscribe();
        let remote_stream = std::pin::pin!(state.wait_for(|&held| held));
        match futures::future::select(
            remote_stream,
            Box::pin(self.0.admission.clone().acquire_owned()),
        )
        .await
        {
            futures::future::Either::Left(_) => Err(tembra::Error::new(
                tembra::core::Code::Unavailable,
                "wasm_executor_busy",
                "the revision is producing a remote byte stream",
            )),
            futures::future::Either::Right((permit, _)) => permit.map_err(failure),
        }
    }

    /// Keep the callback physically owned until guest completion and requested host work settle.
    /// Keep the admission permit across waits because the callback and its queued cleanups still use this Store.
    ///
    /// An incoming HTTP call carries its typed payload here; it publishes its response head on
    /// its own channel and completes like any callback, only after physical settlement.
    pub(crate) async fn dispatch(
        &self,
        admission: Admitted,
        operation: Operation,
        cancellation: Option<&tembra::Cancellation>,
        packet: impl serde::Serialize,
        carrier: Carrier,
        host: impl AsyncFn(&str, Carried, &Issued) -> Result<Reply>,
    ) -> Result<Value> {
        let events = self.begin_with(
            operation,
            serde_json::to_string(&packet).map_err(failure)?,
            carrier,
            Some(admission.deadline),
        )?;
        let mut guard = Busy {
            owner: &self.0,
            events: &events,
            completed: false,
        };
        // Outstanding stream imports of this callback; a plain counter on this frame, so data
        // requests pay nothing for it. Declared first: the pending answers borrow it, and
        // whether they still join the dependency calls of abandoned requests.
        let streams = Cell::new(0_usize);
        // The host's refusals in this callback, by request: a callback that fails with one
        // unchanged answers it, as a native one does.
        let refused = RefCell::new(Refused::default());
        let release = Release::default();
        let mut pending = FuturesUnordered::new();
        let mut cause = None;
        let deadline = || (!*self.0.remote_stream.borrow()).then_some(admission.deadline);
        loop {
            let next = async {
                loop {
                    if pending.is_empty() {
                        return events.recv().await;
                    }
                    let event = std::pin::pin!(events.recv());
                    let completed = std::pin::pin!(pending.next());
                    match futures::future::select(completed, event).await {
                        futures::future::Either::Left(_) => continue,
                        futures::future::Either::Right((event, _)) => return event,
                    }
                }
            };
            let event = if let Some(cancellation) = cancellation.filter(|_| cause.is_none()) {
                let next = std::pin::pin!(next);
                let cancelled = std::pin::pin!(cancellation.cancelled());
                match futures::future::select(cancelled, next).await {
                    futures::future::Either::Right((event, _)) => event,
                    futures::future::Either::Left(_) => {
                        self.0.io.scope().end_callback();
                        cause = callback_cause(Some(cancellation), deadline());
                        release.release();
                        continue;
                    }
                }
            } else {
                next.await
            };
            let event = event.map_err(|error| {
                cause
                    .clone()
                    .or_else(|| callback_cause(cancellation, deadline()))
                    .or_else(|| quarantine_error(&self.0.poison))
                    .unwrap_or_else(|| failure(error))
            });
            match event? {
                // The native facade reads its response through the call's `Exchange`; carrier
                // events exist only on platform ingress exchanges.
                Event::Ingress(_) => {}
                Event::Done(result) => {
                    let interruption = if result.is_err() {
                        cause.or_else(|| callback_cause(cancellation, deadline()))
                    } else {
                        None
                    };
                    // End this callback's epoch before waiting, so abandoned requests settle now;
                    // their completion is still awaited. A stopped Store only signals them.
                    self.0.io.scope().end_callback();
                    if quarantine_error(&self.0.poison).is_some() {
                        release.release();
                    }
                    while pending.next().await.is_some() {}
                    let cleanup = self.finish_cleanups(&host).await;
                    guard.completed = true;
                    if let Some(error) = interruption {
                        return Err(error);
                    }
                    if let Some(error) = refused.borrow_mut().answer(&result) {
                        return Err(error);
                    }
                    let value = decode(result)?;
                    cleanup?;
                    return Ok(value);
                }
                Event::Host {
                    id,
                    packet,
                    asynchronous,
                    coded,
                    reply,
                } => pending.push(self.answer(
                    &host,
                    packet,
                    if asynchronous {
                        Carried::Async
                    } else {
                        Carried::Sync
                    },
                    reply,
                    None,
                    &release,
                    Some((id, &refused, coded)),
                )),
                Event::Arguments {
                    packet,
                    moves,
                    reply,
                    pipe,
                } => {
                    let carried = Carried::Arguments {
                        moves,
                        stream: pipe.is_some(),
                    };
                    let stream = match pipe {
                        Some(pipe) => {
                            if streams.get() >= STREAM_IMPORTS {
                                let _ = reply.send(Err(format!("a callback may have at most {STREAM_IMPORTS} stream imports outstanding")));
                                continue;
                            }
                            Some((pipe, StreamSlot::take(&streams)))
                        }
                        None => None,
                    };
                    pending
                        .push(self.answer(&host, packet, carried, reply, stream, &release, None));
                }
                Event::Stream {
                    packet,
                    reply,
                    pipe,
                } => {
                    if streams.get() >= STREAM_IMPORTS {
                        let _ = reply.send(Err(format!(
                            "a callback may have at most {STREAM_IMPORTS} stream imports outstanding"
                        )));
                        continue;
                    }
                    let slot = StreamSlot::take(&streams);
                    pending.push(self.answer(
                        &host,
                        packet,
                        Carried::Stream,
                        reply,
                        Some((pipe, slot)),
                        &release,
                        None,
                    ));
                }
            }
        }
    }
}

impl Session {
    /// A queued destructor has no call authority. Only its imported-resource releases are
    /// handled here; its completion belongs to the callback that was busy when it was queued.
    async fn finish_cleanups(
        &self,
        host: &impl AsyncFn(&str, Carried, &Issued) -> Result<Reply>,
    ) -> Result<()> {
        let mut failed = None;
        loop {
            let events = self.0.cleanups.borrow_mut().pop_front();
            let Some(events) = events else {
                break;
            };
            loop {
                match events.recv().await {
                    Ok(Event::Host {
                        packet,
                        asynchronous: false,
                        reply,
                        ..
                    }) => {
                        let result = match crate::protocol::Request::decode(&packet) {
                            Ok(crate::protocol::Request::ReferenceRelease { .. }) => {
                                host(&packet, Carried::Sync, &Issued::default())
                                    .await
                                    .map(|reply| reply.value.to_string())
                            }
                            _ => Err(failure("a cleanup performs no other host operation")),
                        };
                        let _ = reply.send(encode(result, self.0.packet_bytes));
                    }
                    Ok(Event::Done(result)) => {
                        if let Err(error) = result {
                            failed.get_or_insert_with(|| error.error());
                        }
                        break;
                    }
                    Ok(
                        Event::Host { reply, .. }
                        | Event::Arguments { reply, .. }
                        | Event::Stream { reply, .. },
                    ) => {
                        let _ = reply.send(Err(
                            "a cleanup performs no asynchronous host operation".into(),
                        ));
                    }
                    Ok(Event::Ingress(_)) => {}
                    Err(error) => {
                        failed.get_or_insert_with(|| {
                            quarantine_error(&self.0.poison).unwrap_or_else(|| failure(error))
                        });
                        break;
                    }
                }
            }
        }
        match failed {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Answer one host request of a callback. Capabilities installed for the answer are
    /// committed only once the worker received it; anything else rolls back. A stream import's
    /// delivered end is then pumped into its pipe, within this callback: the pump ends at the
    /// stream's end, at a failure, when the guest closes its reader, or when the callback's
    /// epoch ends.
    ///
    /// If the callback stops waiting for the answer while a dependency call it issued is still
    /// running, that call is cancelled at once: it and the calls it issued only, never its root
    /// or another call. While the callback settles normally the call also stays owned by this
    /// answer until it has physically ended, so the callback, and a stream it published,
    /// settles only after it; a callee that ignores the cancellation keeps it unsettled, and
    /// counted, as long as it runs. If the caller's cancellation revoked the callback or its
    /// Store stopped, the call is only signalled, and stays counted by the kernel, as for a root
    /// cancellation.
    #[allow(clippy::too_many_arguments)]
    fn answer<'a>(
        &'a self,
        host: &'a impl AsyncFn(&str, Carried, &Issued) -> Result<Reply>,
        packet: String,
        carried: Carried,
        mut reply: oneshot::Sender<std::result::Result<String, String>>,
        stream: Option<(Arc<Mutex<Pipe>>, StreamSlot<'a>)>,
        release: &'a Release,
        refused: Option<(u64, &'a RefCell<Refused>, bool)>,
    ) -> futures::future::LocalBoxFuture<'a, ()> {
        async move {
            let issued = Issued::default();
            let _abandon = Abandon(&issued);
            let result = {
                let operation = std::pin::pin!(host(&packet, carried, &issued));
                let closed = std::pin::pin!(reply.closed());
                match futures::future::select(operation, closed).await {
                    futures::future::Either::Left((result, _)) => Some(result),
                    futures::future::Either::Right(_) => None,
                }
            };
            let Some(result) = result else {
                if let Some(call) = issued.take() {
                    call.cancel();
                    let settled = std::pin::pin!(call.settled());
                    let released = std::pin::pin!(release.released());
                    futures::future::select(settled, released).await;
                }
                return;
            };
            // Answered: the dependency call completed for this request; nothing to cancel.
            issued.take();
            let (text, delivery, end) = match result {
                Ok(answer) => (Ok(answer.value.to_string()), answer.delivery, answer.stream),
                Err(error) => (Err(error), None, None),
            };
            // A stream end is answered only to a stream import, and a stream import only with
            // an end; a mismatch refuses, which drops (and so closes) any end.
            let text = match (&end, &stream, text) {
                (Some(_), Some(_), text) | (None, None, text) | (_, _, text @ Err(_)) => text,
                _ => Err(failure("the import's stream result differs from its call")),
            };
            if let (Some((request, refused, _)), Err(error)) = (refused, &text) {
                refused.borrow_mut().insert(request, error.clone());
            }
            let text = encode_reply(
                text,
                self.0.packet_bytes,
                refused.is_some_and(|(_, _, coded)| coded),
            );
            let accepted = text.is_ok();
            if reply.send(text).is_err() || !accepted {
                return;
            }
            if let Some(delivery) = delivery {
                delivery.commit();
            }
            if let (Some(end), Some((pipe, _slot))) = (end, stream) {
                crate::bindings::pump(end, pipe, self.0.io.scope().cancelled()).await;
            }
        }
        .boxed_local()
    }
}

/// One outstanding stream import of a callback, released when its answer and pump end.
struct StreamSlot<'a>(&'a Cell<usize>);

impl<'a> StreamSlot<'a> {
    fn take(count: &'a Cell<usize>) -> Self {
        count.set(count.get() + 1);
        Self(count)
    }
}

impl Drop for StreamSlot<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

struct Busy<'a> {
    owner: &'a Owner,
    events: &'a EventReceiver,
    completed: bool,
}
impl Drop for Busy<'_> {
    /// Reopen admission only after physical completion; poison an abandoned driver.
    fn drop(&mut self) {
        if self.completed {
            self.owner.busy.set(false);
        } else {
            self.owner.abandon(
                self.events,
                "interpreter callback driver ended before physical settlement",
            );
        }
    }
}

/// Runtime destruction joins WASI blocking work before a quarantine becomes observable.
///
/// The live-Store metric retires first, then the first terminal diagnostic becomes the
/// quarantine reason, then each terminal completion is published.
fn publish_after_shutdown(
    runtime: tokio::runtime::Runtime,
    count: Count,
    poison: &Mutex<Option<String>>,
    diagnostics: &diagnostics::Diagnostics,
    terminal: Terminal,
) {
    drop(runtime);
    drop(count);
    if let Some((_, error)) = terminal.first() {
        quarantine(poison, error);
    }
    for (events, error) in terminal {
        // A command nobody awaits, such as a resource destruction or an environment release,
        // has no caller to receive its failure; report it rather than letting it pass silently.
        if let Err(EventSendError::Closed(Event::Done(Err(error)))) =
            events.send_blocking(Event::Done(Err(error)))
        {
            let _ = diagnostics.emit(
                crate::protocol::LogLevel::Error,
                format!("revision quarantined: {error}"),
            );
        }
    }
}

/// Count one live Store until its thread has dropped the Store and its runtime.
struct Count(
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
);
impl Drop for Count {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Release);
        self.1.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Parse guest output only after preserving boundary diagnostics.
fn decode(result: std::result::Result<String, Failed>) -> Result<Value> {
    let text = result.map_err(Failed::error)?;
    serde_json::from_str(&text).map_err(failure)
}

/// Close an event stream and drop its buffered reply senders so no request outlives its driver.
pub(crate) fn close_replies(events: &EventReceiver) {
    events.close();
    while let Ok(event) = events.try_recv() {
        drop(event);
    }
}

/// Bound one encoded host result without transferring native handles or callbacks.
pub(crate) fn encode(result: Result<String>, limit: usize) -> std::result::Result<String, String> {
    let value = result.map_err(|error| error.to_string())?;
    if value.len() > limit {
        return Err("host result exceeds the configured packet limit".into());
    }
    Ok(value)
}

/// Preserve both fields of a structured host refusal when the import can return them.
pub(crate) fn encode_reply(
    result: Result<String>,
    limit: usize,
    coded: bool,
) -> std::result::Result<String, String> {
    match result {
        Err(error) if coded => {
            Err(serde_json::json!([error.code.as_str(), error.reason, error.message,]).to_string())
        }
        result => encode(result, limit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Contract, Limits};
    use std::time::{Duration, Instant};

    /// A callback answers one of its most recent refusals by request, once; an older one, or a
    /// failure that names none, answers nothing.
    #[test]
    fn a_callback_keeps_only_its_most_recent_refusals() {
        let mut refused = Refused::default();
        let kept = Refused::KEPT as u64;
        for request in 0..=kept {
            refused.insert(
                request,
                tembra::Error::new(tembra::core::Code::Forbidden, "key", request.to_string()),
            );
        }
        let host = |request| {
            Err(Failed::Host {
                request,
                text: String::new(),
            })
        };
        assert!(refused.answer(&host(0)).is_none());
        assert_eq!(refused.answer(&host(1)).unwrap().message, "1");
        assert!(refused.answer(&host(1)).is_none());
        assert_eq!(
            refused.answer(&host(kept)).unwrap().message,
            kept.to_string()
        );
        assert!(refused.answer(&Err(Failed::Text("2".into()))).is_none());
        assert!(refused.answer(&Ok("2".into())).is_none());
        assert_eq!(refused.0.len(), Refused::KEPT - 2);
    }

    #[test]
    fn callback_release_wakes_each_waiter_once_after_repeated_polls() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct Wakes(AtomicUsize);
        impl futures::task::ArcWake for Wakes {
            fn wake_by_ref(this: &Arc<Self>) {
                this.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let release = Release::default();
        let first = Arc::new(Wakes::default());
        let second = Arc::new(Wakes::default());
        let first_waker = futures::task::waker(Arc::clone(&first));
        let second_waker = futures::task::waker(Arc::clone(&second));
        let mut first_context = std::task::Context::from_waker(&first_waker);
        let mut second_context = std::task::Context::from_waker(&second_waker);
        let mut first_wait = std::pin::pin!(release.released());
        let mut second_wait = std::pin::pin!(release.released());
        for _ in 0..1024 {
            assert!(first_wait.as_mut().poll(&mut first_context).is_pending());
            assert!(second_wait.as_mut().poll(&mut second_context).is_pending());
        }
        release.release();
        assert_eq!(first.0.load(Ordering::Relaxed), 1);
        assert_eq!(second.0.load(Ordering::Relaxed), 1);
        assert!(first_wait.as_mut().poll(&mut first_context).is_ready());
        assert!(second_wait.as_mut().poll(&mut second_context).is_ready());
        release.release();
        assert_eq!(first.0.load(Ordering::Relaxed), 1);
        assert_eq!(second.0.load(Ordering::Relaxed), 1);
    }

    /// A detached WASI blocking operation must finish before quarantine is published.
    #[test]
    fn quarantine_waits_for_blocking_runtime_work() {
        let (started, ready) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (events, receive) = EventBudget::new(crate::Limits::default().packet_bytes).channel();
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stopped = stopped.clone();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.spawn_blocking(move || {
                let _ = started.send(());
                let _ = blocked.recv();
            });
            let instances = Arc::new(std::sync::atomic::AtomicUsize::new(1));
            let poison = Mutex::new(None);
            publish_after_shutdown(
                runtime,
                Count(instances, worker_stopped),
                &poison,
                &diagnostics::Diagnostics {
                    orb: "test".into(),
                    sink: None,
                },
                vec![(events, "quarantined".into())],
            );
        });
        ready.recv().unwrap();
        let (published, observed) = mpsc::channel();
        let observer = thread::spawn(move || {
            let _ = published.send(receive.recv_blocking());
        });
        let premature = observed.recv_timeout(Duration::from_millis(50));
        assert!(!stopped.load(std::sync::atomic::Ordering::Acquire));
        release.send(()).unwrap();
        thread.join().unwrap();
        assert!(stopped.load(std::sync::atomic::Ordering::Acquire));
        assert!(
            premature.is_err(),
            "quarantine preceded physical completion"
        );
        assert!(
            matches!(observed.recv().unwrap(), Ok(Event::Done(Err(Failed::Text(error)))) if error == "quarantined")
        );
        observer.join().unwrap();
    }

    /// Abandon an actual buffered synchronous import and prove Store destruction cannot hang.
    #[test]
    #[ignore = "requires TEMBRA_WASM_ENGINE"]
    fn abandoned_buffered_sync_import_releases_worker() {
        let bytes =
            std::fs::read(std::env::var_os("TEMBRA_WASM_ENGINE").expect("TEMBRA_WASM_ENGINE"))
                .unwrap();
        let engine = Engine::new(Limits {
            timeout_ms: 500,
            ..Limits::default()
        })
        .unwrap()
        .interpreter(&bytes)
        .unwrap();
        let session = Session::start(
            engine.clone(),
            "abandoned".into(),
            crate::io::SourceIo::new(
                &engine.providers,
                &[],
                &crate::Grants::default(),
                &crate::Cli::default(),
            )
            .unwrap(),
        )
        .unwrap();
        let contract = Contract::from_source("checks.wit","package example:abandon; interface checks { run: func() -> u32; } world test { export checks; }",None).unwrap();
        session.load(r#"globalThis.__tembraOrb={services:{checks:{create(){__hostSync('{"operation":"state.read"}');return {}},methods:{run(){return 1}}}}};"#,&contract).unwrap();
        let events = session
            .begin(
                Operation::Declare,
                serde_json::json!({"kind":"create","environment":1,"service":"checks"}).to_string(),
            )
            .unwrap();
        let guard = Busy {
            owner: &session.0,
            events: &events,
            completed: false,
        };
        let started = Instant::now();
        while events.is_empty() && started.elapsed() < Duration::from_millis(400) {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !events.is_empty(),
            "the real synchronous import was not buffered"
        );
        // A busy callback owns queued cleanup receivers too. Abandonment must close them
        // before joining the worker, or their buffered synchronous replies can strand it.
        let (queued, cleanup) = EventBudget::new(crate::Limits::default().packet_bytes).channel();
        let (reply, mut answer) = oneshot::channel();
        queued
            .try_send(Event::Host {
                coded: false,
                id: request_id(),
                packet: r#"{"operation":"reference.release","id":1}"#.into(),
                asynchronous: false,
                reply,
            })
            .unwrap();
        session.0.cleanups.borrow_mut().push_back(cleanup);
        drop(guard);
        assert!(matches!(
            answer.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        drop(events);
        let started = Instant::now();
        drop(session);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(engine.instances(), 0);
    }

    /// Load the real interpreter into a bare Store for transport-level checks.
    fn transport(memory_bytes: usize) -> (Engine, tokio::runtime::Runtime) {
        let bytes =
            std::fs::read(std::env::var_os("TEMBRA_WASM_ENGINE").expect("TEMBRA_WASM_ENGINE"))
                .unwrap();
        let engine = Engine::new(Limits {
            memory_bytes,
            ..Limits::default()
        })
        .unwrap()
        .interpreter(&bytes)
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        (engine, runtime)
    }

    /// Snapshot capture requires a loaded idle heap and returns its bytes through the ABI.
    #[test]
    #[ignore = "requires TEMBRA_WASM_ENGINE"]
    fn idle_heap_snapshot_capture() {
        let (engine, runtime) = transport(Limits::default().memory_bytes);
        let contract = Contract::from_source("checks.wit", "package example:capture; interface checks { run: func() -> u32; } world test { export checks; }", None).unwrap();
        runtime.block_on(async {
            let diagnostics = diagnostics::Diagnostics {
                orb: "capture".into(),
                sink: None,
            };
            let (mut store, driver) = runtime::instantiate(
                &engine,
                diagnostics,
                crate::io::StandardContext {
                    clocks: None,
                    resolve: false,
                    wasi: wasmtime_wasi::WasiCtxBuilder::new(),
                    allowed: Default::default(),
                    scope: {
                        let scope = crate::io::CallbackScope::default();
                        scope.begin_callback(
                            Instant::now() + Duration::from_millis(engine.limits.timeout_ms),
                            None,
                        );
                        scope
                    },
                    grants: Default::default(),
                },
                Default::default(),
            )
            .await
            .unwrap();
            assert!(driver.capture(&mut store).await.unwrap().is_err());
            let load = serde_json::json!({
                "source": "globalThis.__tembraOrb={services:{checks:{methods:{run(){return 1}}}}};",
                "heap_bytes": 32 << 20,
                "contract": contract.describe(),
                "exports": crate::adapter::exported_functions(&contract).unwrap(),
            });
            let outcome = driver
                .call(Operation::Load, load.to_string(), &mut store)
                .await
                .unwrap();
            assert!(outcome.value.is_ok() && !outcome.interrupted);
            let snapshot = driver.capture(&mut store).await.unwrap().unwrap();
            assert!(snapshot.len() > 1024, "snapshot has heap contents");
        });
    }

    /// The host-supplied memory maximum bounds total linear memory independently of the VM heap.
    #[test]
    #[ignore = "requires TEMBRA_WASM_ENGINE"]
    fn imported_memory_maximum_bounds_linear_memory_beyond_the_heap_limit() {
        let memory_bytes = 8 << 20;
        let (engine, runtime) = transport(memory_bytes);
        let contract = Contract::from_source("checks.wit", "package example:memory; interface checks { run: func() -> u32; } world test { export checks; }", None).unwrap();
        runtime.block_on(async {
            let diagnostics = diagnostics::Diagnostics {
                orb: "memory".into(),
                sink: None,
            };
            let (mut store, driver) = runtime::instantiate(
                &engine,
                diagnostics,
                crate::io::StandardContext {
                    clocks: None,
                    resolve: false,
                    wasi: wasmtime_wasi::WasiCtxBuilder::new(),
                    allowed: Default::default(),
                    scope: { let scope = crate::io::CallbackScope::default(); scope.begin_callback(Instant::now() + Duration::from_millis(engine.limits.timeout_ms), None); scope },
                    grants: Default::default(),
                },
                Default::default()
            )
            .await
            .unwrap();
            // The VM heap limit is deliberately larger than the linear-memory maximum.
            let load = serde_json::json!({
                "source": "const chunks=[];for(let i=0;i<64;i++)chunks.push(new Uint8Array(1<<20));globalThis.__tembraOrb={services:{checks:{methods:{run(){return 1}}}}};",
                "heap_bytes": 256 << 20,
                "contract": contract.describe(),
                "exports": crate::adapter::exported_functions(&contract).unwrap(),
            });
            let outcome = driver.call(Operation::Load, load.to_string(), &mut store).await;
            let failed = outcome.map_or(true, |outcome| outcome.value.is_err() && outcome.interrupted);
            assert!(failed, "allocation beyond the memory maximum must fail the instance");
            let memory = store.data().memory.unwrap();
            assert!(memory.data_size(&store) <= memory_bytes);
        });
    }

    /// Start a session whose fuel and wall time leave the guest tick bound as the first limit.
    fn tick_bounded_session(orb: &str) -> (Engine, Session) {
        let bytes =
            std::fs::read(std::env::var_os("TEMBRA_WASM_ENGINE").expect("TEMBRA_WASM_ENGINE"))
                .unwrap();
        let engine = Engine::new(Limits {
            fuel: 10_000_000_000,
            timeout_ms: 5000,
            ..Limits::default()
        })
        .unwrap()
        .interpreter(&bytes)
        .unwrap();
        let session = Session::start(
            engine.clone(),
            orb.into(),
            crate::io::SourceIo::new(
                &engine.providers,
                &[],
                &crate::Grants::default(),
                &crate::Cli::default(),
            )
            .unwrap(),
        )
        .unwrap();
        (engine, session)
    }

    /// Source factories cannot enter through dispatch, and refusals do not corrupt declarations.
    #[test]
    #[ignore = "requires TEMBRA_WASM_ENGINE"]
    fn source_commands_cannot_cross_execution_entrypoints() {
        let (_engine, session) = tick_bounded_session("entrypoints");
        let contract = Contract::from_source("checks.wit", "package example:entrypoints; interface checks { run: func() -> u32; } world test { export checks; }", None).unwrap();
        session.load(r#"globalThis.__tembraOrb={services:{checks:{create(){return {value:7}},methods:{run(environment){return environment.value}}}}};"#,&contract).unwrap();
        let create =
            serde_json::json!({"kind":"create","environment":1,"service":"checks"}).to_string();
        let run = contract
            .bind("example:entrypoints/checks", "run", true)
            .unwrap();
        let invoke = serde_json::json!({"kind":"invoke","environment":1,"function":run,"args":[]})
            .to_string();
        let no_host =
            |_: &str, _: bool| -> tembra::Result<Value> { panic!("no host requests expected") };
        let error = session
            .blocking(Operation::Start, create.clone(), no_host)
            .unwrap_err();
        assert!(
            error.message.contains("Unknown interpreter command"),
            "{error}"
        );
        let error = session
            .blocking(Operation::Declare, invoke.clone(), no_host)
            .unwrap_err();
        assert!(
            error.message.contains("Only factory declarations"),
            "{error}"
        );
        session
            .blocking(Operation::Declare, create, no_host)
            .unwrap();
        assert_eq!(
            session.blocking(Operation::Start, invoke, no_host).unwrap(),
            serde_json::json!(7)
        );
    }

    /// Quarantine actual JavaScript tick exhaustion even when it returns without a Wasm trap.
    #[test]
    #[ignore = "requires TEMBRA_WASM_ENGINE"]
    fn exhausted_guest_with_queued_reactions_is_quarantined() {
        let (engine, session) = tick_bounded_session("exhausted");
        let contract = Contract::from_source("checks.wit", "package example:exhausted; interface checks { run: func() -> u32; } world test { export checks; }", None).unwrap();
        let source = r#"globalThis.__tembraOrb={services:{checks:{methods:{run(){
          for(let i=0;i<4000;i++) Promise.resolve().then(()=>i+1);
          while(true){}
        }}}}};"#;
        session.blocking(Operation::Load, serde_json::json!({"source":source,"heap_bytes":64<<20,"contract":contract.describe(),"instruction_ticks":50,"exports":crate::adapter::exported_functions(&contract).unwrap()}).to_string(), |_,_| Ok(Value::Null)).unwrap();
        session
            .blocking(
                Operation::Declare,
                serde_json::json!({"kind":"create","environment":1,"service":"checks"}).to_string(),
                |_, _| Ok(Value::Null),
            )
            .unwrap();
        let run = contract
            .bind("example:exhausted/checks", "run", true)
            .unwrap();
        let error = session
            .blocking(
                Operation::Start,
                serde_json::json!({"kind":"invoke","environment":1,"function":run,"args":[]})
                    .to_string(),
                |_, _| Ok(Value::Null),
            )
            .unwrap_err();
        assert!(error.to_string().contains("interrupted"), "{error}");
        assert!(
            !error.to_string().contains("interpreter trap"),
            "test must reach the guest tick limit: {error}"
        );
        let error = session.begin(Operation::Start, "{}".into()).err().unwrap();
        assert_eq!(error.reason, "wasm_executor_quarantined");
        drop(session);
        assert_eq!(engine.instances(), 0);
    }

    /// Cleanup after a settled callback receives the configured tick bound, not the default.
    #[test]
    #[ignore = "requires TEMBRA_WASM_ENGINE"]
    fn cleanup_uses_the_configured_instruction_bound() {
        let (engine, session) = tick_bounded_session("cleanup");
        let contract = Contract::from_source("checks.wit", "package example:cleanup; interface checks { run: func() -> u32; } world test { export checks; }", None).unwrap();
        // The rejection handler runs only when cleanup revokes the unsent wait effect. Its loop
        // fits the default budget but not the configured one.
        let source = r#"globalThis.__tembraOrb={services:{checks:{methods:{run(){
          tembra.wait(1).catch(()=>{for(let i=0;i<5000000;i++){}});
          return 1;
        }}}}};"#;
        let load = crate::protocol::Load {
            source: source.into(),
            heap_bytes: 64 << 20,
            contract: contract.describe(),
            instruction_ticks: 50,
            builtins: Default::default(),
            exports: crate::adapter::exported_functions(&contract).unwrap(),
        };
        session
            .blocking(
                Operation::Load,
                serde_json::to_string(&load).unwrap(),
                |_, _| Ok(Value::Null),
            )
            .unwrap();
        session
            .blocking(
                Operation::Declare,
                serde_json::json!({"kind":"create","environment":1,"service":"checks"}).to_string(),
                |_, _| Ok(Value::Null),
            )
            .unwrap();
        let run = contract
            .bind("example:cleanup/checks", "run", true)
            .unwrap();
        let error = session
            .blocking(
                Operation::Start,
                serde_json::json!({"kind":"invoke","environment":1,"function":run,"args":[]})
                    .to_string(),
                |_, _| Ok(Value::Null),
            )
            .unwrap_err();
        // The default budget would let cleanup finish and return `Ok(1)`.
        assert!(error.to_string().contains("interrupted"), "{error}");
        assert!(
            !error.to_string().contains("interpreter trap"),
            "test must reach the guest tick limit: {error}"
        );
        let error = session.begin(Operation::Start, "{}".into()).err().unwrap();
        assert_eq!(error.reason, "wasm_executor_quarantined");
        drop(session);
        assert_eq!(engine.instances(), 0);
    }
}
