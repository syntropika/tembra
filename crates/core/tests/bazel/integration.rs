//! Integration tests that share a Bazel test executable.

#[path = "../call_cancellation.rs"]
mod test_call_cancellation;
#[path = "../context_lifetime.rs"]
mod test_context_lifetime;
#[path = "../context_values.rs"]
mod test_context_values;
#[path = "../execution_frames.rs"]
mod test_execution_frames;
#[path = "../hook_contracts.rs"]
mod test_hook_contracts;
#[path = "../kernel_rules.rs"]
mod test_kernel_rules;
#[path = "../programs.rs"]
mod test_programs;
#[path = "../provider_moves.rs"]
mod test_provider_moves;
#[path = "../runtime.rs"]
mod test_runtime;
#[path = "../terminal_observation.rs"]
mod test_terminal_observation;
