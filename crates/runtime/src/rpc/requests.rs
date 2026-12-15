//! Reserve connection claims in frame order, then use ordinary managed native admission.
use super::*;
use crate::host::{StreamOpening, monotonic_now};
use crate::portable::{ByteStream, Payload};
use resources::Profile;
use std::time::{Duration, Instant};

/// ECMA-262 defines `Number.MAX_SAFE_INTEGER` as 2⁵³ − 1. Limit wire milliseconds to the
/// consecutive integers a JavaScript peer can represent without rounding.
const MAX_TIMEOUT_MS: u64 = (1_u64 << f64::MANTISSA_DIGITS) - 1;

/// Retire request IDs for the connection's lifetime. Releases can overtake queued IDs.
#[derive(Default)]
pub(super) struct RequestIds(BTreeMap<u64, u64>);

impl RequestIds {
    const MAX_RANGES: usize = 4096;

    /// Record one ID while bounding the space used by sparse or out-of-order peers.
    pub(super) fn insert(&mut self, id: u64) -> Result<()> {
        let previous = self.0.range(..=id).next_back();
        if previous.is_some_and(|(_, &end)| end >= id) {
            return Err(invalid("duplicate request id"));
        }
        let start = previous
            .filter(|&(_, &end)| end + 1 == id)
            .map(|(&start, _)| start);
        let following = self.0.remove(&(id + 1));
        if start.is_none() && following.is_none() && self.0.len() >= Self::MAX_RANGES {
            return Err(Error::new(
                Code::Exhausted,
                "request_ids",
                "request IDs exceed the connection's range limit",
            ));
        }
        self.0.insert(start.unwrap_or(id), following.unwrap_or(id));
        Ok(())
    }
}

/// A received frame owns its receiver reservation and every irreversible argument move.
pub(super) struct PreparedCall {
    target: Target,
    reference: Rc<Reference>,
    profile: Option<Profile>,
    method: String,
    arguments: Value,
    payload: Option<Payload>,
    stream: bool,
    deadline: Option<Instant>,
}

/// Keep the first cause while a received request waits for dispatch.
pub(super) struct RequestState {
    deadline: Option<Instant>,
    stopped: Option<Stopped>,
}

#[derive(Clone, Copy)]
enum Stopped {
    Cancelled,
    Expired,
}

impl Stopped {
    /// Encode the request's recorded interruption.
    fn error(self) -> Error {
        match self {
            Self::Cancelled => Error::new(Code::Cancelled, "request", "request cancelled"),
            Self::Expired => Error::new(Code::Expired, "deadline", "the call deadline elapsed"),
        }
    }
}

impl RequestState {
    /// Report a recorded interruption at delivery without rechecking the deadline.
    pub(super) fn stopped(&self) -> Option<Error> {
        self.stopped.map(Stopped::error)
    }

    /// Find a recorded interruption or an elapsed wire deadline.
    fn cause(&self) -> Option<Stopped> {
        self.stopped.or_else(|| {
            self.deadline
                .filter(|&at| monotonic_now() >= at)
                .map(|_| Stopped::Expired)
        })
    }

    /// Record cancellation at receipt, preserving an earlier expiration.
    pub(super) fn cancel(&mut self) {
        self.stopped = Some(self.cause().unwrap_or(Stopped::Cancelled));
    }
}

struct CallRegistration<'a> {
    state: &'a Inner,
    id: u64,
}

impl Drop for CallRegistration<'_> {
    /// Return the root and stream registrations even if the request unwinds.
    fn drop(&mut self) {
        self.state.calls.borrow_mut().remove(&self.id);
        let mut streams = self.state.streams.borrow_mut();
        if streams
            .get(&self.id)
            .is_some_and(|credit| !credit.open.get())
        {
            streams.remove(&self.id);
        }
    }
}

impl Inner {
    /// Check the first interruption before entering a request or its root.
    pub(super) fn check_request(&self, id: u64) -> Result<()> {
        if self.closed.get() {
            return Err(Error::new(Code::Cancelled, "request", "request cancelled"));
        }
        self.requests
            .borrow()
            .get(&id)
            .and_then(RequestState::cause)
            .map(Stopped::error)
            .map_or(Ok(()), Err)
    }

    /// Track the request before buffered admission or task dispatch can suspend it.
    pub(super) fn register_request(&self, id: u64, prepared: Option<&Result<PreparedCall>>) {
        let deadline = prepared
            .and_then(|call| call.as_ref().ok())
            .and_then(|call| call.deadline);
        self.requests.borrow_mut().insert(
            id,
            RequestState {
                deadline,
                stopped: None,
            },
        );
    }

    /// Admit ordinary requests in receipt order when the carrier can begin a write.
    pub(super) fn admit_buffered(
        self: &Rc<Self>,
        id: u64,
        request: Request,
        prepared: Option<Result<PreparedCall>>,
    ) -> Result<()> {
        let previous = self.admission_tail.borrow().clone();
        if previous
            .as_ref()
            .is_none_or(|tail| tail.clone().now_or_never().is_some())
            && let Some(ready) = self.wait_admission().now_or_never()
        {
            ready?;
            return self.spawn_request(id, request, prepared);
        }

        let (admitted, waiting) = oneshot::channel();
        *self.admission_tail.borrow_mut() = Some(waiting.shared());
        let state = self.clone();
        // Spawn here so a suspended request keeps the embedding's own task scope.
        self.host.rpc_spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let result = async {
                state.wait_admission().await?;
                state.spawn_request(id, request, prepared)
            }
            .await;
            if let Err(error) = result {
                state.close(Some(error));
            }
            drop(admitted);
            Ok(())
        })
    }

    /// Reserve receivers and take moves in frame order before waiting for admission.
    pub(super) fn prepare_request(&self, request: &mut Request) -> Option<Result<PreparedCall>> {
        matches!(request.op, Op::Call)
            .then(|| self.prepare_call(std::mem::take(&mut request.payload)))
    }

    /// Keep a ready response and its request credit until the carrier can accept it.
    pub(super) fn spawn_request(
        self: &Rc<Self>,
        id: u64,
        request: Request,
        prepared: Option<Result<PreparedCall>>,
    ) -> Result<()> {
        let state = self.clone();
        let spawned = self.host.rpc_spawn(async move {
            if let Err(error) = state.run_request(id, request, prepared).await {
                state.close(Some(error));
            }
            Ok(())
        });
        if spawned.is_err() {
            self.requests.borrow_mut().remove(&id);
        }
        spawned
    }

    /// Dispatch one admitted request and publish its result before enabling observations.
    async fn run_request(
        self: &Rc<Self>,
        id: u64,
        request: Request,
        prepared: Option<Result<PreparedCall>>,
    ) -> Result<()> {
        let result = self
            .dispatch(id, request.op, request.payload, prepared)
            .await;
        if self.closed.get() {
            return Ok(());
        }
        let result = match result {
            Ok(Reply::StreamEnd(outcome)) => return self.stream_end(id, outcome).await,
            Ok(Reply::Value(value)) => Ok(value),
            Err(error) => Err(error),
        };
        let activated = if matches!(request.op, Op::Get) {
            result
                .as_ref()
                .ok()
                .and_then(|value| value["reference"].as_u64())
        } else {
            None
        };
        let frame = self.encode_reply(id, result)?;
        self.write(FrameKind::Ordinary, frame, || {
            // The client may send its next frame synchronously.
            self.requests.borrow_mut().remove(&id);
        })
        .await?;
        if let Some(reference) = activated {
            if let Some(claim) = self.claims.borrow_mut().get_mut(&reference) {
                claim.active = true;
            }
            self.pump_state(reference);
        }
        Ok(())
    }

    /// Preflight the selected channel and take moves before queueing or refusing work.
    fn prepare_call(&self, payload: Value) -> Result<PreparedCall> {
        #[derive(Deserialize)]
        struct Call {
            reference: u64,
            method: String,
            arguments: Option<Vec<Value>>,
            input: Option<String>,
            capabilities: Option<Capabilities>,
            #[serde(rename = "timeoutMs")]
            timeout_ms: Option<u64>,
        }
        let input: Call = serde_json::from_value(payload).map_err(invalid)?;
        let deadline = input
            .timeout_ms
            .map(|ms| {
                (ms <= MAX_TIMEOUT_MS)
                    .then(|| monotonic_now().checked_add(Duration::from_millis(ms)))
                    .flatten()
                    .ok_or_else(|| invalid("invalid call timeout"))
            })
            .transpose()?;
        let target = {
            let claims = self.claims.borrow();
            let claim = claims
                .get(&input.reference)
                .ok_or_else(|| Error::new(Code::Forbidden, "method", "unknown reference"))?;
            if !claim.methods.contains(&input.method) {
                return Err(Error::new(
                    Code::Forbidden,
                    "method",
                    "method is not admitted",
                ));
            }
            if input.capabilities.is_some() && !claim.resources {
                return Err(resources::unsupported());
            }
            claim.target.clone()
        };
        if matches!(target, Target::Resource(..)) && input.capabilities.is_none() {
            return Err(resources::unsupported());
        }
        let reference = target.reference()?;
        let profile = self.host.rpc_contract(&reference)?;
        if let Target::Resource(owner, _) = &target
            && profile
                .as_ref()
                .is_none_or(|profile| profile.revision != owner.revision())
        {
            return Err(Error::new(
                Code::Gone,
                "resource",
                "issuing provider was reloaded",
            ));
        }
        let mut stream = false;
        let needs_resources = if let Some(profile) = &profile {
            let slot = profile
                .contract
                .bind(&profile.binding, &input.method, true)
                .map_err(|error| Error::invalid("contract", error.to_string()))?;
            let roles = profile
                .contract
                .resource_signature(slot)
                .map_err(|error| Error::invalid("contract", error.to_string()))?;
            stream = roles.stream_result;
            if stream && input.capabilities.is_none() {
                return Err(Error::new(
                    Code::Unsupported,
                    "stream",
                    "byte stream results require a checked WIT call",
                ));
            }
            stream || roles.receiver.is_some() || roles.owned_arguments || roles.owned_results
        } else {
            reference.rpc_payload_method(&input.method)?
        };
        if needs_resources
            && (input.capabilities.is_none() || !reference.rpc_payload_method(&input.method)?)
        {
            return Err(resources::unsupported());
        }
        if input.capabilities.is_some() && profile.is_none() {
            return Err(resources::unsupported());
        }
        let arguments = match (&input.capabilities, input.arguments, input.input) {
            (None, Some(arguments), None) => Value::Array(arguments),
            (Some(_), None, Some(input)) => serde_json::from_str(&input).map_err(invalid)?,
            _ => {
                return Err(invalid(
                    "a call sends either ordinary arguments or captured WIT input",
                ));
            }
        };
        let payload = match input.capabilities {
            Some(capabilities) => Some(self.prepare_resources(
                &target,
                profile.as_ref().ok_or_else(resources::unsupported)?,
                &input.method,
                arguments.clone(),
                capabilities,
            )?),
            None => None,
        };
        Ok(PreparedCall {
            target,
            reference,
            profile,
            method: input.method,
            arguments,
            payload,
            stream,
            deadline,
        })
    }

    /// Execute a frame's reserved claims through the host's existing root and managed calls.
    pub(super) async fn call(self: &Rc<Self>, id: u64, prepared: PreparedCall) -> Result<Reply> {
        let state = self.clone();
        self.host
            .root(&self.options.principal, move |mut ctx| {
                async move {
                    state.check_request(id)?;
                    ctx.rpc_request = true;
                    state.calls.borrow_mut().insert(id, ctx.clone());
                    let _registration = CallRegistration { state: &state, id };
                    if prepared.stream {
                        // Only stream requests need to retain the opening and transfer state.
                        return Box::pin(state.call_stream(id, prepared, &ctx)).await;
                    }
                    let scoped;
                    let opening = match prepared.deadline {
                        Some(at) => {
                            scoped = ctx.with_deadline(at)?;
                            &scoped
                        }
                        None => &ctx,
                    };
                    match prepared.payload {
                        Some(payload) => state
                            .call_resources(
                                id,
                                prepared.target,
                                prepared.profile.ok_or_else(resources::unsupported)?,
                                &prepared.method,
                                payload,
                                opening,
                            )
                            .await
                            .map(Reply::Value),
                        None => prepared
                            .reference
                            .rpc_call(opening, &prepared.method, prepared.arguments)
                            .await
                            .map(Reply::Value),
                    }
                }
                .boxed_local()
            })
            .await
    }
}

impl Inner {
    /// Keep the receiving root alive from stream publication through physical settlement.
    async fn call_stream(
        &self,
        id: u64,
        prepared: PreparedCall,
        context: &Context,
    ) -> Result<Reply> {
        let PreparedCall {
            reference,
            profile,
            method,
            payload,
            deadline,
            ..
        } = prepared;
        let profile = profile.ok_or_else(resources::unsupported)?;
        let payload = payload.ok_or_else(resources::unsupported)?;
        let current = self
            .host
            .rpc_contract(&reference)?
            .ok_or_else(resources::unsupported)?;
        if current.signature != profile.signature {
            return Err(resources::unsupported());
        }
        let credit = self.reserve_stream(id)?;
        let head = self.encode(&json!({"id": id, "ok": {"stream": id}}))?;
        // The producer and its opening descendants inherit the wire deadline until publication.
        let phase = Rc::new(StreamOpening::new());
        let mut opening = context.clone();
        opening.opening = Some(phase.clone());
        if let Some(at) = deadline {
            opening = opening.with_callback_deadline(at)?;
        }
        let mut issued = None;
        let stream = opening
            .wait(async {
                let (call, receive) = reference
                    .issue_portable::<_, ByteStream>(&opening, &method, payload)
                    .await?;
                issued = Some(call);
                receive.await
            })
            .await;
        let stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                if let Some(issued) = issued {
                    issued.cancel();
                    issued.settled().await;
                }
                return Err(error);
            }
        };
        let Some(issued) = issued else {
            return Err(Error::invalid("stream", "missing stream invocation"));
        };
        let outcome = match self
            .write_until(FrameKind::Ordinary, head, Some(&opening), || {
                // Change phase before delivery because the reader can grant credit reentrantly.
                stream.start_remote()?;
                phase.publish();
                self.requests.borrow_mut().remove(&id);
                credit.open.set(true);
                Ok(())
            })
            .await
        {
            Ok(()) => self.transfer(id, stream, &credit, context).await,
            Err(error) => {
                drop(stream);
                issued.cancel();
                if !credit.open.get() {
                    issued.settled().await;
                    return Err(error);
                }
                self.close(Some(error.clone()));
                Err(error)
            }
        };
        issued.settled().await;
        Ok(Reply::StreamEnd(outcome))
    }
}

#[cfg(test)]
mod tests;
