//! Serve checked WIT state through the existing invocation and declaration channels.
use super::*;

/// A WIT state response and the ABI shape its caller expects.
pub(super) enum Answer {
    /// The kernel answers a published request.
    Pending {
        receive: oneshot::Receiver<std::result::Result<String, String>>,
        operation: Operation,
    },
    /// The executor answers without the kernel: no object of the binding's service runs the call.
    Outside,
    /// The callback channel could not accept an authorized request.
    Unavailable(String),
}

/// The WIT state function a pending answer belongs to.
#[derive(Clone, Copy)]
pub(super) enum Operation {
    Current,
    Read,
    Apply,
}

/// Capture the physical caller's authority before publishing a WIT state operation. A call
/// that no object of the binding's service runs gets `err(outside)` and publishes nothing.
pub(super) fn request(
    state: &State,
    binding: &str,
    function: &str,
    params: &[Val],
) -> wasmtime::Result<Answer> {
    let Ok(authority) = issuing_authority(state, "WIT state has no admitted invocation") else {
        return Ok(Answer::Outside);
    };
    if authority.state_binding.as_deref() != Some(binding) {
        return Ok(Answer::Outside);
    }
    let Some(id) = authority.state else {
        return Ok(Answer::Outside);
    };
    let (packet, operation) = match (function, params) {
        ("current", []) => (
            json!({"operation":"state.current", "id":id}),
            Operation::Current,
        ),
        ("read", []) => (json!({"operation":"state.read", "id":id}), Operation::Read),
        ("apply", [expected, change]) => (
            json!({
                "operation":"state.apply", "id":id,
                "expected":values::lift(expected.clone()).map_err(|error| wasmtime::Error::msg(error.to_string()))?,
                "change":values::lift(change.clone()).map_err(|error| wasmtime::Error::msg(error.to_string()))?,
            }),
            Operation::Apply,
        ),
        _ => return Err(wasmtime::Error::msg("unknown WIT state function")),
    };
    Ok(
        match Channel::of(state, &authority).publish_with_refusal(packet.to_string(), true) {
            Ok(receive) => Answer::Pending { receive, operation },
            Err(error) => Answer::Unavailable(error.to_string()),
        },
    )
}

/// Lower a wire response using the executable component's actual result type. A kernel refusal
/// and an ended callback scope answer `err(unavailable(..))`; `state.apply` answers its own
/// result.
pub(super) async fn settle(
    answer: Answer,
    ty: &ComponentFunc,
    results: &mut [Val],
) -> wasmtime::Result<()> {
    let value = match answer {
        Answer::Outside => json!({"tag":"err", "val":{"tag":"outside"}}),
        Answer::Unavailable(message) => unavailable(&message),
        Answer::Pending { receive, operation } => match receive.await {
            Err(_) => unavailable("host callback scope ended"),
            Ok(Err(message)) => match serde_json::from_str::<[String; 3]>(&message) {
                Ok([code, reason, message]) => refusal(&code, &reason, &message),
                Err(_) => unavailable(&message),
            },
            Ok(Ok(text)) => {
                let value: Value = serde_json::from_str(&text)?;
                match operation {
                    Operation::Current | Operation::Apply => value,
                    Operation::Read => json!({"tag":"ok", "val":{
                        "cursor": {"owner":value["owner"], "revision":value["revision"]},
                        "value":value["value"],
                    }}),
                }
            }
        },
    };
    store_result(results, lower_result(ty, &value)?)
}

/// The state refusal of a failed callback channel.
fn unavailable(message: &str) -> Value {
    refusal("unavailable", "state", message)
}

/// Lower a host refusal without folding its category into channel failures.
fn refusal(code: &str, reason: &str, message: &str) -> Value {
    json!({"tag":"err", "val":{"tag":"unavailable", "val":{ "code":code, "reason":reason, "message":message }}})
}

/// Initialize one service's state and register its typed reload validator.
pub(super) async fn declare(
    state: &tembra_contracts::StateBinding,
    environment: u64,
    authority: Authority,
    environments: &mut Environments,
    events: &Sender<Event>,
    limit: usize,
    runtime: Runtime<'_>,
) -> std::result::Result<(), Failure> {
    let Runtime {
        engine,
        store,
        exports,
        groups,
    } = runtime;
    let function = exports
        .kernel
        .get(&(state.init.clone(), "initial".to_owned()))
        .copied()
        .ok_or("component declares no WIT state initializer")?;
    let call = Call {
        function,
        roles: Resolved::default(),
        environment,
        receiver: None,
        stream: None,
        arguments: None,
    };
    let answer = invoke(engine, store, call, &json!([]), authority, groups).await??;
    let answer: Value = serde_json::from_str(&answer).map_err(|error| error.to_string())?;
    let initial = initial(answer)?;
    let callback = environments.callback()?;
    environments.callbacks.insert(
        callback,
        Callback::State {
            environment,
            interface: state.init.clone(),
            typed: true,
        },
    );
    let id = declaration(
        events,
        json!({"operation":"state.declare", "initial":initial,
        "version":state.version, "validate":callback, "binding":state.binding}),
        limit,
    )
    .await?;
    let id = id
        .as_u64()
        .and_then(|id| u32::try_from(id).ok())
        .ok_or("invalid state handle")?;
    environments.states.insert(environment, id);
    environments
        .state_bindings
        .insert(environment, Arc::from(state.binding.as_str()));
    Ok(())
}

/// The value of an `initial` result. A refusal fails the object as the native declaration does:
/// `invalid/state` for the value check and `invalid/state_validation` for the owner's rule.
fn initial(answer: Value) -> std::result::Result<Value, Failure> {
    let Value::Object(mut answer) = answer else {
        return Err("the state initializer answered no result".into());
    };
    let payload = answer.remove("val").unwrap_or(Value::Null);
    match answer.get("tag").and_then(Value::as_str) {
        Some("ok") => Ok(payload),
        Some("err") => {
            let reason = match payload.get("tag").and_then(Value::as_str) {
                Some("value") => tembra::core::Reason::State,
                Some("rule") => tembra::core::Reason::StateValidation,
                _ => return Err("the state initializer answered an unknown refusal".into()),
            };
            let message = payload
                .get("val")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Err(Failed::Coded(tembra::Error::invalid(reason, message)).into())
        }
        _ => Err("the state initializer answered no result".into()),
    }
}
