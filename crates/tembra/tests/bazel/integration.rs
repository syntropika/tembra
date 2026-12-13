//! Integration tests that share a Bazel test executable.

#[path = "../acquisition_closing.rs"]
mod test_acquisition_closing;
#[path = "../call_context.rs"]
mod test_call_context;
#[path = "../call_signal.rs"]
mod test_call_signal;
#[path = "../clock.rs"]
mod test_clock;
#[path = "../codec_methods.rs"]
mod test_codec_methods;
#[path = "../composition.rs"]
mod test_composition;
#[path = "../context_values.rs"]
mod test_context_values;
#[path = "../contract_facade.rs"]
mod test_contract_facade;
#[path = "../embedded_interpreter.rs"]
mod test_embedded_interpreter;
#[path = "../events.rs"]
mod test_events;
#[path = "../hook_observation.rs"]
mod test_hook_observation;
#[path = "../hook_observation_regression.rs"]
mod test_hook_observation_regression;
#[path = "../hooks.rs"]
mod test_hooks;
#[path = "../host_macro.rs"]
mod test_host_macro;
#[path = "../host_resources.rs"]
mod test_host_resources;
#[path = "../issued_calls.rs"]
mod test_issued_calls;
#[path = "../local_methods.rs"]
mod test_local_methods;
#[path = "../native.rs"]
mod test_native;
#[path = "../native_resources.rs"]
mod test_native_resources;
#[path = "../portable_delivery.rs"]
mod test_portable_delivery;
#[path = "../portable_streams.rs"]
mod test_portable_streams;
#[path = "../reactive.rs"]
mod test_reactive;
#[path = "../reload.rs"]
mod test_reload;
#[path = "../review_regressions.rs"]
mod test_review_regressions;
#[path = "../rpc.rs"]
mod test_rpc;
#[path = "../spawn_root.rs"]
mod test_spawn_root;
#[path = "../task_failures.rs"]
mod test_task_failures;
#[path = "../waterfall_until.rs"]
mod test_waterfall_until;
