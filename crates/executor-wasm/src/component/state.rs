//! Serve checked typed state through the existing invocation and declaration channels.
use super::*;

/// A pending typed state response and the ABI shape its caller expects.
pub(super) struct Answer {
    receive: oneshot::Receiver<std::result::Result<String, String>>,
    snapshot: bool,
}

/// Capture the physical caller's authority before publishing a typed state operation.
pub(super) fn request(
    state: &State,
    binding: &str,
    function: &str,
    params: &[Val],
) -> wasmtime::Result<Answer> {
    let authority = issuing_authority(state, "typed state has no admitted invocation")?;
    if authority.state_binding.as_deref() != Some(binding) {
        return Err(wasmtime::Error::msg(
            "typed state belongs to another service",
        ));
    }
    let id = authority
        .state
        .ok_or_else(|| wasmtime::Error::msg("service declares no state"))?;
    let packet = match (function, params) {
        ("current", []) => json!({"operation":"state.current", "id":id}),
        ("read", []) => json!({"operation":"state.read", "id":id}),
        ("apply", [expected, change]) => json!({
            "operation":"state.apply", "id":id,
            "expected":values::lift(expected.clone()).map_err(|error| wasmtime::Error::msg(error.to_string()))?,
            "change":values::lift(change.clone()).map_err(|error| wasmtime::Error::msg(error.to_string()))?,
        }),
        _ => return Err(wasmtime::Error::msg("unknown typed state function")),
    };
    Ok(Answer {
        receive: Channel::of(state, &authority).publish(packet.to_string())?,
        snapshot: function == "read",
    })
}

/// Lower a wire response using the executable component's actual result type.
pub(super) async fn settle(
    answer: Answer,
    ty: &ComponentFunc,
    results: &mut [Val],
) -> wasmtime::Result<()> {
    let text = answer
        .receive
        .await
        .map_err(|_| wasmtime::Error::msg("host callback scope ended"))?
        .map_err(|message| wasmtime::Error::msg(format!("kernel state refused: {message}")))?;
    let mut value: Value = serde_json::from_str(&text)?;
    if answer.snapshot {
        value = json!({"cursor": {"owner":value["owner"], "revision":value["revision"]}, "value":value["value"]});
    }
    store_result(results, lower_result(ty, &value)?)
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
        .ok_or("component declares no typed state initializer")?;
    let call = Call {
        function,
        roles: Resolved::default(),
        environment,
        receiver: None,
        stream: None,
        arguments: None,
    };
    let answer = invoke(engine, store, call, &json!([]), authority, groups).await??;
    let initial: Value = serde_json::from_str(&answer).map_err(|error| error.to_string())?;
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
