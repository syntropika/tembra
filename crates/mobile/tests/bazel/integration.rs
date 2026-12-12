//! Integration tests that share a Bazel test executable.

#[path = "../compiled_filesystem.rs"]
mod test_compiled_filesystem;
#[path = "../compiled_imports.rs"]
mod test_compiled_imports;
#[path = "../execution.rs"]
mod test_execution;
#[path = "../kernel.rs"]
mod test_kernel;
