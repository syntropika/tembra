//! Own the Wasmtime Store, its bounded imported memory and the interpreter's imports on one worker.
use super::{Command, Event};
use crate::worker::EventSender;
use crate::{Engine, abi};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;
use wasmtime::{
    AsContextMut, Caller, ExternType, Linker, Memory, MemoryType, Module, Store, StoreLimits,
    StoreLimitsBuilder,
};

pub(super) struct State {
    pub(super) diagnostics: super::diagnostics::Diagnostics,
    pub(super) wasi: super::wasi::Wasi,
    /// The instance's only linear memory, created by the host with the configured maximum.
    pub(super) memory: Option<Memory>,
    limits: StoreLimits,
    pub(super) events: Option<EventSender>,
    pub(super) packet_bytes: usize,
    /// A synchronous reply waiting for the guest's matching `sync_read`.
    reply: Option<Vec<u8>>,
    /// Standard WASI context and resources of this revision; dropped with the Store.
    ctx: wasmtime_wasi::WasiCtx,
    table: wasmtime::component::ResourceTable,
    http: wasmtime_wasi_http::WasiHttpCtx,
    hooks: crate::http::Hooks,
    /// Physical HTTP work of this revision: active work (resolver, connect, closes, teardown)
    /// and revision-owned connection drivers.
    pub(super) transport: crate::http::Transport,
    pub(super) standard: super::standard::Standard,
    pub(super) callback_scope: crate::io::CallbackScope,
    /// Whether the provider bound to `wasi:sockets/ip-name-lookup` grants name resolution.
    pub(super) resolve: bool,
    /// The incoming HTTP request of the active ingress callback, if any.
    pub(super) ingress: Option<Ingress>,
    /// The host's refusals the active callback's guest received, and the one it failed with.
    pub(super) refusals: Arc<Mutex<Refusals>>,
    /// The host-created end of the active callback's whole byte-stream result, until
    /// `STREAM_RESULT` publishes it. Dropped unpublished at the callback's end, so its caller
    /// learns that no stream was returned.
    pub(super) stream: Option<super::StreamCall>,
}

/// The host's refusals a callback's guest received, by the request each refused, and the one
/// the guest named as its failure. A guest names a refusal only by an identity the executor gave
/// it in this callback: the id of the effect that delivered it, or the id of the synchronous
/// request it asked about at once. So no guest text, and no refusal of another callback, takes a
/// code.
///
/// A guest rethrows a refusal it has just received, so only the most recent
/// [`Refused::KEPT`](super::Refused::KEPT) of each kind are kept: a guest that makes refused
/// requests in a loop does not grow them without bound.
#[derive(Default)]
pub(super) struct Refusals {
    /// The refused requests, oldest first.
    requests: VecDeque<u64>,
    /// Each refused effect and the request it answered, oldest first.
    effects: VecDeque<(u64, u64)>,
    /// The request of the last synchronous call, if the host refused it.
    last: Option<u64>,
    /// The refused request the guest failed with.
    named: Option<u64>,
}

/// Keep one entry, forgetting the oldest beyond the bound.
fn keep<T>(entries: &mut VecDeque<T>, entry: T) {
    if entries.len() == super::Refused::KEPT {
        entries.pop_front();
    }
    entries.push_back(entry);
}

impl Refusals {
    /// The host refused the request of an effect.
    pub(super) fn effect(&mut self, effect: u64, request: u64) {
        keep(&mut self.requests, request);
        keep(&mut self.effects, (effect, request));
    }

    /// The host refused the synchronous request that was made last.
    fn synchronous(&mut self, request: u64) {
        keep(&mut self.requests, request);
        self.last = Some(request);
    }

    /// Keep the refusal the guest names, if this callback still keeps it; anything else names
    /// none.
    fn name(&mut self, named: Option<Named>) {
        let request = named.and_then(|named| match (named.effect, named.request) {
            (Some(effect), None) => self
                .effects
                .iter()
                .find(|(id, _)| *id == effect)
                .map(|(_, request)| *request),
            (None, Some(request)) => Some(request),
            _ => None,
        });
        self.named = request.filter(|request| self.requests.contains(request));
    }

    /// The refused request the guest named as its failure, if it named one.
    pub(super) fn named(&mut self) -> Option<u64> {
        self.named.take()
    }
}

/// The guest's question about the synchronous call that just failed: the id of the request the
/// host refused, or `null`.
const REFUSAL: &str = r#"{"operation":"refusal"}"#;

/// The prefix of the guest's naming of the refusal it fails with, by `effect` or `request` id.
const REFUSED: &str = r#"{"operation":"refused","#;

/// A refusal the guest names.
#[derive(serde::Deserialize)]
struct Named {
    effect: Option<u64>,
    request: Option<u64>,
}

/// The upstream request body's processing result.
pub(super) type Received = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = std::result::Result<(), wasmtime_wasi_http::Error>> + Send,
    >,
>;

/// One source ingress callback: the call's exchange, its unpublished head and the request
/// handle issued to the guest. Its response is published once, by `INGRESS_HEAD`.
pub(super) struct Ingress {
    pub(super) exchange: Arc<crate::ingress::Exchange>,
    pub(super) head: Option<oneshot::Sender<crate::ingress::Head>>,
    /// The request body's processing result, joined into the response's transmission result.
    pub(super) received: Option<Received>,
    pub(super) request: u64,
    /// The handler's `error-code`, which completes the callback with an error (after
    /// settlement) for hosts that read it from the completion.
    pub(super) refused: Option<String>,
}

impl State {
    /// Start an ingress callback: the request becomes an owned standard handle of this
    /// revision, and the guest's dispatch packet names it as `request`.
    fn begin_ingress(
        &mut self,
        packet: &str,
        call: crate::ingress::IngressCall,
    ) -> wasmtime::Result<std::result::Result<String, String>> {
        let mut packet: serde_json::Value = match serde_json::from_str(packet) {
            Ok(serde_json::Value::Object(packet))
                if packet.get("kind") == Some(&"ingress".into()) =>
            {
                serde_json::Value::Object(packet)
            }
            _ => return Ok(Err("malformed ingress command".into())),
        };
        let crate::ingress::IngressCall {
            request,
            exchange,
            head,
        } = call;
        let (request, received) =
            wasmtime_wasi_http::p3::Request::from_http(&mut self.hooks, request);
        let request = self.table.push(request)?;
        let id = match super::standard::issue_request(self, request)? {
            Ok(id) => id,
            Err(refusal) => return Ok(Err(refusal)),
        };
        packet["request"] = id.into();
        self.ingress = Some(Ingress {
            exchange,
            head: Some(head),
            received: Some(Box::pin(received)),
            request: id,
            refused: None,
        });
        Ok(Ok(packet.to_string()))
    }

    /// End an ingress callback. A body still being delivered after a failed or unsettled
    /// callback ends with an error, never a truncated end; a request the guest never took is
    /// released, since a request belongs to its callback.
    ///
    /// Returns the error the callback completes with: the handler's `error-code`, or a
    /// callback that ended without ever publishing its response. The caller applies it only
    /// to a callback that otherwise succeeded, so a trap or the callback's own error wins.
    fn end_ingress(&mut self, failed: bool) -> wasmtime::Result<Option<String>> {
        let Some(ingress) = self.ingress.take() else {
            return Ok(None);
        };
        // Decided before cleanup: an unpublished head is a failed request, never `ok` without
        // a response.
        let refused = match (ingress.refused, ingress.head.is_some()) {
            (Some(refused), _) => Some(refused),
            (None, true) => Some("the incoming HTTP handler returned no response".to_owned()),
            (None, false) => None,
        };
        if failed || !ingress.exchange.ended() {
            ingress.exchange.fail();
        }
        super::standard::release_unclaimed(self, ingress.request)?;
        Ok(refused)
    }
}

impl crate::sockets::CallCancellation for State {
    /// Source callbacks cancel by aborting their Store tasks, which drops a pending connect or
    /// UDP operation; there is no call signal to race.
    fn cancellation(&mut self) -> Option<crate::http::Cancelled> {
        None
    }
}

impl crate::dns::DnsView for State {
    fn dns(&mut self) -> crate::dns::Lookup<'_> {
        crate::dns::Lookup {
            allowed: self.resolve,
            transport: &self.transport,
        }
    }
}

impl wasmtime_wasi::WasiView for State {
    fn ctx(&mut self) -> wasmtime_wasi::WasiCtxView<'_> {
        wasmtime_wasi::WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

impl wasmtime_wasi_http::WasiHttpView for State {
    /// Standard HTTP resources share the Store's table; sends pass through Tembra hooks.
    fn http(&mut self) -> wasmtime_wasi_http::WasiHttpCtxView<'_> {
        wasmtime_wasi_http::WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.hooks,
        }
    }
}

#[cfg(test)]
impl State {
    /// Replace this test Store's HTTP grants and transport.
    pub(super) fn grant_http(&mut self, grants: crate::Grants, transport: crate::http::Transport) {
        self.hooks = crate::http::Hooks::new(
            Arc::new(grants),
            Arc::new(CallbackAuthority(self.callback_scope.clone())),
            transport.clone(),
        );
        self.transport = transport;
    }
}

/// Source HTTP authority: the guest callback that is active when upstream sends.
struct CallbackAuthority(crate::io::CallbackScope);

impl crate::http::Authority for CallbackAuthority {
    fn admit(&self) -> Result<crate::http::Admission, crate::http::Refusal> {
        let timing = self
            .0
            .timing()
            .ok_or_else(|| crate::http::Refusal::Ended("callback ended".into()))?;
        // Source sends are callback-owned Store tasks: the Store ledger is their owner.
        Ok(crate::http::Admission {
            confirmation: Box::pin(std::future::ready(Ok(()))),
            call: None,
            // Source sends are aborted with their callback's Store tasks instead.
            cancelled: None,
            timing,
        })
    }
}

/// Refuse interpreter modules whose imports or exports differ from the private ABI.
pub(crate) fn check(module: &Module) -> std::result::Result<(), String> {
    for import in module.imports() {
        let (namespace, name) = (import.module(), import.name());
        let allowed = match import.ty() {
            ExternType::Memory(memory) => {
                (namespace, name) == (abi::MEMORY_MODULE, abi::MEMORY_IMPORT)
                    && memory.minimum() == u64::from(abi::MEMORY_INITIAL_PAGES)
                    && memory.maximum().is_none()
                    && !memory.is_64()
                    && !memory.is_shared()
            }
            ExternType::Func(_) => {
                (namespace == abi::IMPORT_MODULE
                    && [abi::SYNC_IMPORT, abi::SYNC_READ_IMPORT].contains(&name))
                    || (namespace == abi::WASI_MODULE && abi::WASI_IMPORTS.contains(&name))
            }
            _ => false,
        };
        if !allowed {
            return Err(format!(
                "interpreter import {namespace}::{name} is not allowed"
            ));
        }
    }
    for name in [abi::INITIALIZE_EXPORT, abi::ALLOC_EXPORT, abi::CALL_EXPORT] {
        if !matches!(module.get_export(name), Some(ExternType::Func(_))) {
            return Err(format!("interpreter export {name} is missing"));
        }
    }
    Ok(())
}

/// Dispatch a request through the current invocation's channel, never a guest-selected scope.
/// Returns the request's id, by which a refusal of the host is known, and its reply.
pub(super) fn request(
    state: &State,
    packet: String,
) -> std::result::Result<(u64, oneshot::Receiver<std::result::Result<String, String>>), String> {
    if packet.len() > state.packet_bytes {
        return Err("host packet limit exceeded".into());
    }
    let (reply, receive) = oneshot::channel();
    let id = super::request_id();
    state
        .events
        .as_ref()
        .ok_or("no active invocation")?
        .try_send(Event::Host {
            coded: false,
            id,
            packet,
            asynchronous: true,
            reply,
        })
        .map_err(|_| "host operation queue is full or closed")?;
    Ok((id, receive))
}

/// Forget the refusal of the last synchronous call: another one was made.
fn forget_synchronous(state: &State) -> wasmtime::Result<()> {
    state
        .refusals
        .lock()
        .map_err(|_| wasmtime::Error::msg("host refusal lock was poisoned"))?
        .last = None;
    Ok(())
}

/// Serve one synchronous request while the guest stack waits; diagnostics need no scope.
async fn synchronous(state: &mut State, packet: String) -> std::result::Result<String, String> {
    {
        let mut refusals = state.refusals.lock().map_err(|error| error.to_string())?;
        if packet == REFUSAL {
            return Ok(refusals
                .last
                .take()
                .map_or_else(|| "null".into(), |request| request.to_string()));
        }
        if packet.starts_with(REFUSED) {
            refusals.name(serde_json::from_str::<Named>(&packet).ok());
            return Ok("null".into());
        }
        refusals.last = None;
    }
    if let Some(result) = state.diagnostics.accept(&packet) {
        return result
            .map(|value| value.to_string())
            .map_err(|error| error.to_string());
    }
    if packet.len() > state.packet_bytes {
        return Err("host packet limit exceeded".into());
    }
    let id = super::request_id();
    let (reply, receive) = oneshot::channel();
    state
        .events
        .as_ref()
        .ok_or("no active invocation")?
        .send_authority(Event::Host {
            id,
            packet,
            asynchronous: false,
            coded: false,
            reply,
        })
        .await
        .map_err(|_| "host callback scope ended")?;
    match receive.await {
        Ok(Err(refusal)) => {
            state
                .refusals
                .lock()
                .map_err(|error| error.to_string())?
                .synchronous(id);
            Err(refusal)
        }
        Ok(reply) => reply,
        Err(_) => Err("host callback scope ended".into()),
    }
}

/// Link the private host functions and the exact WASI allowlist.
fn linker(engine: &wasmtime::Engine) -> wasmtime::Result<Linker<State>> {
    let mut linker = Linker::<State>::new(engine);
    super::wasi::add(&mut linker)?;
    // The one synchronous import is async-capable: almost every call is ready in its first
    // poll, while WIT-synchronous calls whose upstream is Rust-`async` keep the guest suspended
    // on its fiber until they finish. Same import name and signature as before.
    linker.func_wrap_async(
        abi::IMPORT_MODULE,
        abi::SYNC_IMPORT,
        |mut caller: Caller<'_, State>, (pointer, length): (u32, u32)| {
            Box::new(async move {
                let memory = caller
                    .data()
                    .memory
                    .ok_or_else(|| wasmtime::Error::msg("the interpreter memory is missing"))?;
                if caller.data().reply.is_some() {
                    return Err(wasmtime::Error::msg("synchronous reply was not read"));
                }
                let reply = if length as usize > caller.data().packet_bytes {
                    forget_synchronous(caller.data())?;
                    Err("host packet limit exceeded".to_owned())
                } else if length > 0
                    && memory.data(&caller).get(pointer as usize).copied()
                        == Some(super::standard::PACKET_TAG)
                {
                    // Generated standard WASI calls run in this Store without a foreign carrier.
                    let start = pointer as usize;
                    let packet = memory
                        .data(&caller)
                        .get(start..start + length as usize)
                        .ok_or_else(|| wasmtime::Error::msg("host packet is outside guest memory"))?
                        .to_vec();
                    forget_synchronous(caller.data())?;
                    if caller.data().events.is_none() {
                        Err("no active invocation".to_owned())
                    } else {
                        super::standard::synchronous(caller.as_context_mut(), &packet).await?
                    }
                } else {
                    let start = pointer as usize;
                    let packet = memory
                        .data(&caller)
                        .get(start..start + length as usize)
                        .ok_or_else(|| {
                            wasmtime::Error::msg("host packet is outside guest memory")
                        })?;
                    let packet = std::str::from_utf8(packet)
                        .map_err(|_| wasmtime::Error::msg("host packet is not UTF-8"))?
                        .to_owned();
                    synchronous(caller.data_mut(), packet)
                        .await
                        .map(String::into_bytes)
                };
                let (flag, reply) = match reply {
                    Ok(value) => (0, value),
                    Err(message) => (abi::SYNC_ERROR, message.into_bytes()),
                };
                let length = u32::try_from(reply.len())
                    .ok()
                    .filter(|length| *length <= abi::LENGTH_LIMIT)
                    .ok_or_else(|| {
                        wasmtime::Error::msg("host reply exceeds the ABI length limit")
                    })?;
                caller.data_mut().reply = Some(reply);
                Ok(flag | length)
            })
        },
    )?;
    linker.func_wrap(
        abi::IMPORT_MODULE,
        abi::SYNC_READ_IMPORT,
        |mut caller: Caller<'_, State>, destination: u32, length: u32| -> wasmtime::Result<()> {
            let memory = caller
                .data()
                .memory
                .ok_or_else(|| wasmtime::Error::msg("the interpreter memory is missing"))?;
            let reply = caller
                .data_mut()
                .reply
                .take()
                .filter(|reply| reply.len() == length as usize)
                .ok_or_else(|| wasmtime::Error::msg("synchronous reply read does not match"))?;
            memory.write(&mut caller, destination as usize, &reply)?;
            Ok(())
        },
    )?;
    Ok(linker)
}

/// Create one isolated Store whose imported memory and StoreLimits both enforce the memory bound.
pub(super) async fn instantiate(
    engine: &Engine,
    diagnostics: super::diagnostics::Diagnostics,
    standard: crate::io::StandardContext,
    transport: crate::http::Transport,
) -> wasmtime::Result<(Store<State>, super::steps::Driver)> {
    let crate::io::StandardContext {
        mut wasi,
        allowed,
        scope,
        clocks,
        grants,
        resolve,
    } = standard;
    // Qualified source filesystem calls run inline during bounded Store polls. They cannot
    // leave detached spawn_blocking work behind when a callback future is revoked.
    wasi.allow_blocking_current_thread(true);
    let module = engine
        .interpreter
        .as_ref()
        .ok_or_else(|| wasmtime::Error::msg("source Orbs require a configured interpreter"))?;
    let mut store = Store::new(
        &engine.engine,
        State {
            diagnostics,
            wasi: super::wasi::Wasi::new(clocks),
            memory: None,
            limits: StoreLimitsBuilder::new()
                .memory_size(engine.limits.memory_bytes)
                .build(),
            events: None,
            packet_bytes: engine.limits.packet_bytes,
            reply: None,
            ctx: wasi.build(),
            table: wasmtime::component::ResourceTable::new(),
            http: wasmtime_wasi_http::WasiHttpCtx::new(),
            hooks: crate::http::Hooks::new(
                grants,
                Arc::new(CallbackAuthority(scope.clone())),
                transport.clone(),
            ),
            transport,
            standard: super::standard::Standard::new(
                allowed,
                engine.open_files.clone(),
                Arc::clone(&engine.stream_adapter),
            ),
            callback_scope: scope,
            resolve,
            ingress: None,
            refusals: Arc::default(),
            stream: None,
        },
    );
    store.limiter(|state| &mut state.limits);
    store.set_fuel(engine.limits.fuel)?;
    store.fuel_async_yield_interval(Some(super::STORE_FUEL_YIELD_INTERVAL))?;
    let maximum = u32::try_from(engine.limits.memory_bytes / abi::PAGE_BYTES as usize)?;
    let memory = Memory::new(
        &mut store,
        MemoryType::new(abi::MEMORY_INITIAL_PAGES, Some(maximum))?,
    )?;
    store.data_mut().memory = Some(memory);
    let mut linker = linker(&engine.engine)?;
    linker.define(&store, abi::MEMORY_MODULE, abi::MEMORY_IMPORT, memory)?;
    let instance = linker.instantiate_async(&mut store, module).await?;
    let driver = super::steps::Driver::new(&instance, &mut store, memory).await?;
    Ok((store, driver))
}

/// Instantiate once, run commands serially, and quarantine the Store after a trap.
pub(super) async fn run(
    engine: Engine,
    mut commands: UnboundedReceiver<Command>,
    poison: Arc<Mutex<Option<String>>>,
    diagnostics: super::diagnostics::Diagnostics,
    standard: crate::io::StandardContext,
) -> super::Terminal {
    let transport = crate::http::Transport::new(engine.http_idle_timeout);
    let outcome = async {
        let (mut store, driver) =
            instantiate(&engine, diagnostics, standard, transport.clone()).await?;
        while let Some(mut command) = commands.recv().await {
            let deadline = super::callback_deadline(
                std::time::Duration::from_millis(engine.limits.timeout_ms),
                command.deadline,
            )
            .map_err(wasmtime::Error::new)?;
            // An ingress command issues its request before the guest runs.
            let mut packet = std::mem::take(&mut command.packet);
            if let Some(call) = command.ingress.take() {
                match store.data_mut().begin_ingress(&packet, call)? {
                    Ok(named) => packet = named,
                    Err(refusal) => {
                        let _ = command.events.send(Event::Done(Err(refusal.into()))).await;
                        continue;
                    }
                }
            }
            store.data_mut().stream = command.stream.take();
            store.data_mut().events = Some(command.events.clone());
            *store
                .data()
                .refusals
                .lock()
                .map_err(|_| wasmtime::Error::msg("host refusal lock was poisoned"))? =
                Refusals::default();
            store.set_fuel(engine.limits.fuel)?;
            let result = super::within_callback(
                deadline,
                command.remote_stream.take(),
                driver.call(command.operation, packet, &mut store),
            )
            .await
            .ok_or_else(|| wasmtime::Error::new(super::callback_expired()))
            .and_then(|result| result)
            .map_err(|error| {
                if error.is::<tembra::Error>() {
                    error
                } else {
                    super::standard::attribute_trap(error, engine.interpreter.as_deref())
                }
            });
            store.data_mut().events = None;
            store.data_mut().stream = None;
            let mut trapped = result.as_ref().map_or(true, |outcome| outcome.interrupted);
            let mut result = result;
            // Ending an ingress callback cannot fail unless the Store's tables are inconsistent;
            // that quarantines it like a trap.
            match store.data_mut().end_ingress(trapped) {
                // A handler `error-code` completes the callback with that error.
                Ok(Some(refused)) => {
                    result = result.map(|outcome| super::steps::Outcome {
                        value: outcome.value.and(Err(refused)),
                        interrupted: outcome.interrupted,
                    })
                }
                Ok(None) => {}
                Err(error) => {
                    trapped = true;
                    result = Err(error);
                }
            }
            let deadline_error = result
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref::<tembra::Error>())
                .cloned();
            let result = result
                .map(|outcome| outcome.value)
                .unwrap_or_else(|error| {
                    Err(match crate::providers::exit_status(&error) {
                        Some(status) => {
                            format!("orb exited with status {status}; revision retired")
                        }
                        None => format!("interpreter trap: {error:#}"),
                    })
                })
                .and_then(|value| {
                    if value.len() <= engine.limits.packet_bytes {
                        Ok(value)
                    } else {
                        Err("guest result exceeds the configured packet limit".into())
                    }
                });
            if trapped {
                let error = result
                    .err()
                    .unwrap_or_else(|| "interpreter interrupted; Store quarantined".into());
                super::quarantine(&poison, &error);
                drop(store);
                let cause = match deadline_error {
                    Some(error) => super::Failed::Coded(error),
                    None => super::Failed::Text(error),
                };
                return Ok(vec![(command.events, cause)]);
            }
            // A guest that failed with the host's refusal unchanged answers it.
            let named = store
                .data()
                .refusals
                .lock()
                .map_err(|_| wasmtime::Error::msg("host refusal lock was poisoned"))?
                .named();
            let result = result.map_err(|text| match named {
                Some(request) => super::Failed::Host { request, text },
                None => super::Failed::Text(text),
            });
            let _ = command.events.send(Event::Done(result)).await;
        }
        Ok::<_, wasmtime::Error>(Vec::new())
    }
    .await;
    // The Store is gone: upstream's connection driver tasks are aborted and drop on the next
    // runtime turn, closing their sockets; resolver jobs end when their lookups return. The
    // revision retires only after every unit physically ended.
    transport.store_work.settled().await;
    transport.drivers.settled().await;
    match outcome {
        Ok(terminal) => terminal,
        Err(error) => std::iter::from_fn(|| commands.try_recv().ok())
            .map(|command| {
                (
                    command.events,
                    format!("interpreter initialization failed: {error:#}").into(),
                )
            })
            .collect(),
    }
}

/// Supply a real upstream context to focused binding tests without a guest module.
#[cfg(test)]
pub(super) fn test_state(ctx: wasmtime_wasi::WasiCtx) -> State {
    let transport = crate::http::Transport::default();
    let scope = crate::io::CallbackScope::default();
    scope.begin_callback(
        std::time::Instant::now()
            + std::time::Duration::from_millis(crate::Limits::default().timeout_ms),
        None,
    );
    State {
        diagnostics: super::diagnostics::Diagnostics {
            orb: "standard-test".into(),
            sink: None,
        },
        wasi: super::wasi::Wasi::default(),
        memory: None,
        limits: StoreLimitsBuilder::new().build(),
        events: None,
        packet_bytes: 1 << 20,
        reply: None,
        ctx,
        table: Default::default(),
        http: wasmtime_wasi_http::WasiHttpCtx::new(),
        hooks: crate::http::Hooks::new(
            Arc::default(),
            Arc::new(CallbackAuthority(scope.clone())),
            transport.clone(),
        ),
        transport,
        standard: super::standard::Standard::new(
            Default::default(),
            crate::engine::FileBudget::new(crate::engine::OPEN_FILES),
            Arc::default(),
        ),
        callback_scope: scope,
        resolve: false,
        ingress: None,
        refusals: Arc::default(),
        stream: None,
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::{Named, Refusals};

    /// A guest names one of the most recent refusals of its callback, by effect or by request; an
    /// older one, or one never received, names none.
    #[test]
    fn a_callback_keeps_only_its_most_recent_refusals() {
        let kept = super::super::Refused::KEPT as u64;
        let mut refusals = Refusals::default();
        for effect in 0..=kept {
            refusals.effect(effect, 1000 + effect);
        }
        refusals.synchronous(5000);
        let name = |refusals: &mut Refusals, effect, request| {
            refusals.name(Some(Named { effect, request }));
            refusals.named()
        };
        // The synchronous refusal pushed out the oldest effect's request too.
        assert_eq!(name(&mut refusals, Some(0), None), None);
        assert_eq!(name(&mut refusals, Some(1), None), None);
        assert_eq!(name(&mut refusals, Some(2), None), Some(1002));
        assert_eq!(name(&mut refusals, Some(kept), None), Some(1000 + kept));
        assert_eq!(name(&mut refusals, None, Some(5000)), Some(5000));
        assert_eq!(name(&mut refusals, None, Some(4999)), None);
        assert_eq!(name(&mut refusals, Some(2), Some(1002)), None);
        assert_eq!(refusals.requests.len(), super::super::Refused::KEPT);
        assert_eq!(refusals.effects.len(), super::super::Refused::KEPT);
    }
}
