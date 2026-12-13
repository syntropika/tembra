//! Integration tests that share a Bazel test executable.

#[path = "../control_batches.rs"]
mod test_control_batches;
#[path = "../protocol.rs"]
mod test_protocol;
#[path = "../reload.rs"]
mod test_reload;
#[path = "../scalar_checks.rs"]
mod test_scalar_checks;
#[path = "../terminal_observation.rs"]
mod test_terminal_observation;
#[path = "../typescript.rs"]
mod test_typescript;
