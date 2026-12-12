//! Native Orb integration tests that share a Bazel test executable.

#[path = "../accumulators.rs"]
mod test_accumulators;
#[path = "../canonical_packages.rs"]
mod test_canonical_packages;
#[path = "../client_result_errors.rs"]
mod test_client_result_errors;
#[path = "../counters.rs"]
mod test_counters;
#[path = "../exchange.rs"]
mod test_exchange;
#[path = "../filter.rs"]
mod test_filter;
#[path = "../hollow.rs"]
mod test_hollow;
#[path = "../hooks.rs"]
mod test_hooks;
#[path = "../imported_resource_cancellation.rs"]
mod test_imported_resource_cancellation;
#[path = "../imported_resource_containers.rs"]
mod test_imported_resource_containers;
#[path = "../imported_resources.rs"]
mod test_imported_resources;
#[path = "../interoperable_clients.rs"]
mod test_interoperable_clients;
#[path = "../keeper.rs"]
mod test_keeper;
#[path = "../library.rs"]
mod test_library;
#[path = "../metering.rs"]
mod test_metering;
#[path = "../native.rs"]
mod test_native;
#[path = "../notebook.rs"]
mod test_notebook;
#[path = "../pier.rs"]
mod test_pier;
#[path = "../resource.rs"]
mod test_resource;
#[path = "../resource_context.rs"]
mod test_resource_context;
#[path = "../session.rs"]
mod test_session;
#[path = "../sketch.rs"]
mod test_sketch;
#[path = "../state.rs"]
mod test_state;
#[path = "../trail.rs"]
mod test_trail;
#[path = "../unsupported.rs"]
mod test_unsupported;
#[path = "../wit_state.rs"]
mod test_wit_state;
#[path = "../worker.rs"]
mod test_worker;
