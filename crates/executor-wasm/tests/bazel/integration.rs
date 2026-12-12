//! Integration tests that share a Bazel test executable.

#[path = "../cancellation.rs"]
mod test_cancellation;
#[path = "../compilation.rs"]
mod test_compilation;
#[path = "../compiled_authority.rs"]
mod test_compiled_authority;
#[path = "../compiled_cancellation.rs"]
mod test_compiled_cancellation;
#[path = "../compiled_context.rs"]
mod test_compiled_context;
#[path = "../compiled_exit.rs"]
mod test_compiled_exit;
#[path = "../compiled_hook_declaration.rs"]
mod test_compiled_hook_declaration;
#[path = "../compiled_hooks.rs"]
mod test_compiled_hooks;
#[path = "../compiled_imports.rs"]
mod test_compiled_imports;
#[path = "../compiled_pipeline.rs"]
mod test_compiled_pipeline;
#[path = "../compiled_probe.rs"]
mod test_compiled_probe;
#[path = "../compiled_resources.rs"]
mod test_compiled_resources;
#[path = "../compiled_service_policies.rs"]
mod test_compiled_service_policies;
#[path = "../compiled_service_resources.rs"]
mod test_compiled_service_resources;
#[path = "../compiled_state.rs"]
mod test_compiled_state;
#[path = "../compiled_wide.rs"]
mod test_compiled_wide;
#[path = "../component.rs"]
mod test_component;
#[path = "../context_acquire.rs"]
mod test_context_acquire;
#[path = "../context_acquire_compiled.rs"]
mod test_context_acquire_compiled;
#[path = "../flow.rs"]
mod test_flow;
#[path = "../hooks.rs"]
mod test_hooks;
#[path = "../http.rs"]
mod test_http;
#[path = "../http_ingress.rs"]
mod test_http_ingress;
#[path = "../http_ingress_source.rs"]
mod test_http_ingress_source;
#[path = "../ingress_carrier.rs"]
mod test_ingress_carrier;
#[path = "../orb_macro_async.rs"]
mod test_orb_macro_async;
#[path = "../orb_macro_imports.rs"]
mod test_orb_macro_imports;
#[path = "../orb_macro_native.rs"]
mod test_orb_macro_native;
#[path = "../orb_macro_parity.rs"]
mod test_orb_macro_parity;
#[path = "../orb_macro_runtime.rs"]
mod test_orb_macro_runtime;
#[path = "../reload.rs"]
mod test_reload;
#[path = "../resources.rs"]
mod test_resources;
#[path = "../safety.rs"]
mod test_safety;
#[path = "../sockets.rs"]
mod test_sockets;
#[path = "../source_authoring.rs"]
mod test_source_authoring;
#[path = "../source_port_refusals.rs"]
mod test_source_port_refusals;
#[path = "../source_stream_imports.rs"]
mod test_source_stream_imports;
#[path = "../source_streams.rs"]
mod test_source_streams;
#[path = "../source_wide.rs"]
mod test_source_wide;
#[path = "../standard.rs"]
mod test_standard;
#[path = "../storage.rs"]
mod test_storage;
#[path = "../stream_imports.rs"]
mod test_stream_imports;
#[path = "../streams.rs"]
mod test_streams;
#[path = "../wasi_http.rs"]
mod test_wasi_http;
#[path = "../wasi_operations.rs"]
mod test_wasi_operations;
#[path = "../wasi_sockets.rs"]
mod test_wasi_sockets;
#[path = "../wit_state.rs"]
mod test_wit_state;
