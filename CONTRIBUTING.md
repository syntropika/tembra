# Code structure

For environment setup, tools and verification commands, see [DEVELOP.md](DEVELOP.md).

The core owns admission, versions, ownership and lifecycle order. Adapters execute callbacks and keep language values. Infrastructure owns transport and coordination. Build tooling runs outside the runtime.

## Modules

- Keep each module focused on one responsibility.
- Keep records and their index updates together.
- Use private modules before adding another crate or package.
- Keep public entrypoints stable. Internal code imports the owning module.
- Prefer files below 300 lines. Keep a cohesive dispatcher together when splitting would add noise.
- Keep one lifecycle engine in Rust. Do not copy its policy into JS.

## Layout

Use the project formatters. Leave one blank line between methods. Group related fields. Separate validation, mutation and publication when these steps have different guarantees.

Do not compress control flow to save lines. Avoid helpers that only rename one expression.

## Comments

Use simple technical English. Write short, active sentences. Put one idea in each sentence.

Give every production method a short doc sentence that states its purpose or guarantee. Use inline comments for constraints, reasons and lifetime rules. Do not restate the code. Keep long examples and design notes outside inline comments.

```rust
// Keep ownership until the callback settles.
```

## Invariants

A change keeps each invariant below. Each one names the tests that guard it, and the recipe in parentheses runs them. A change that adds a case to an invariant adds a test for it. A case that is known to break an invariant is named under it, with the pull request that fixes it, which removes the line.

- RPC preparation failures reject only their request and free its pending slot. After entering the transport, failed acquisition delivery remains uncertain and closes the connection without replay. Cancellation retains cleanup work only for requests that entered the transport.
  - `packages/ts/sdk/test/rpc-delivery.test.ts`, for local size and serialization failures, transport throws and rejections with the same error code, and cancellation in each delivery phase (`bun run --cwd packages/ts/sdk test`).
- RPC peers announce receiving limits before application work. Clients wait for count, byte and request credit, take the oldest eligible request, and retain delivered cancellation slots until a reply. An empty queue can admit one frame above its byte budget. Control writes use independent capacity. A server returns capacity before publishing a reply.
  - `packages/ts/sdk/test/rpc-window.test.ts` and `rpc.test.ts`, for mandatory negotiation, FIFO under saturation, absolute frame refusal, cancellation, independent control writes and synchronous replies (`bun run --cwd packages/ts/sdk test`).
  - `crates/tembra/tests/rpc/window.rs` and `request_and_reference_budgets_recover_after_work_is_released`, for greeting validation, FIFO under saturation, absolute frame refusal, cancellation, independent control writes, reentrant replies and physical settlement (`cargo test --locked -p tembra --all-features --test rpc`).
- Buffered RPC servers retain ready replies and pause ordinary admission when carrier output fills. Validated controls use separate capacity. Malformed controls and frames over the negotiated limit fail with structured errors.
  - `crates/tembra/tests/rpc/backpressure.rs` and `packages/ts/sdk/test/rpc-backpressure.test.ts`, for draining ready replies, admission pause and resume, large cancellation and typed validation.
  - `packages/ts/sdk/test/rpc-native.test.ts`, for delivery after the buffered stdio writer saturates (`just test-native-rpc`).
- A checked RPC byte stream call reserves a stream slot before delivery and returns its request slot with the result. A full stream window makes further stream calls wait in call order for shared ordinary queue credit. Dropping or aborting a waiting call returns any credit it held without sending its `call` or `cancel` frame. SDK cleanup of owned WIT arguments can send `release` through the independent release window. Connection close rejects queued calls with its cause. The server independently refuses excess streams before producer entry and holds admitted slots through physical settlement. Clients reuse slots after initial refusal or terminal delivery, including after cancellation. Each grant admits at most one bounded raw frame, and ordinary calls and notifications can proceed between chunks. The compiled executor refuses admission to a revision while its producer depends on remote credit. EOF, producer errors, cancellation and connection loss release stream ownership through the existing root and producer.
  - `crates/tembra/tests/rpc/streams.rs`, for 40 concurrent calls, queue budgets, unsent cancellation, queued close errors, server refusal, large results, frame and credit validation, interleaving and typed errors (`cargo test --locked -p tembra --all-features --test rpc`).
  - `packages/ts/sdk/test/rpc-streams.test.ts`, for 40 concurrent generated calls over real Rust frames, unsent cancellation, queued close errors, server refusal, interleaving and typed errors (`just test-native-rpc`).
  - `crates/executor-wasm/tests/streams/rpc.rs` and the compiled cases in `packages/ts/sdk/test/rpc-streams.test.ts`, for revision refusal and terminal failures between pulls (`just test-wasm-acceptance`).
  - `packages/ts/sdk/test/rpc-stream-frames.test.ts`, for shared queue budgets, stream reservations before the head and through cancellation, frame ordering, byte ownership and reply validation (`bun run --cwd packages/ts/sdk test`).
  - `whole_byte_stream_results_of_async_exports_are_the_only_stream_shape` in `crates/contracts/src/resource_profile_tests.rs` (`cargo test --locked -p tembra-contracts --all-features`).
- A build for wasm32 is a component, whatever the facade's features. A guest gets the facade's `host` feature when its `tembra` keeps the default features, or when another crate of the build enables it. Its component still answers each call as the guest built without `host` does.
  - `a_wasm32_guest_with_the_host_feature_answers_as_a_component` in `crates/executor-wasm/tests/orb_macro_runtime.rs`, which builds `crates/orb-macro/host-feature-fixture` both ways, std and `no_std` (`just test-orb-macro`).
  - `the_facade_checks_for_wasm32_with_macros` in `crates/orb-macro/tests/configurations.rs` (`just test-configurations`).
  - `a_freestanding_guest_builds_for_wasm32_whatever_links_std` in `crates/orb-macro/tests/configurations.rs`, which builds the `no_std` guest `crates/orb-macro/config-fixtures/freestanding` with no facade feature, `host` and `contracts` (`just test-configurations`).
- A part that the native side does not support never fails a build, whatever runtime features the build enables. The module compiles, and its `orb()` names the part. Only a host that installs the Orb fails.
  - `crates/orb-macro/native-fixture/tests/unsupported.rs` (`just test-native-fixture`).
  - The native tests of the modules `system` and `io` in `crates/orb-macro/runtime-fixture/src` (`just test-orb-macro`).
  - The native hosts in `crates/orb-macro/config-fixtures/native-hosts` (`just test-orb-both-ways`).
- The facade has seven public dependency and tooling features. Standard hosts support hooks, subscriptions, access policies and WIT state without additional Cargo flags. SDK telemetry records only when enabled at runtime.
  - `the_facade_has_seven_public_dependency_and_tooling_features` in `crates/orb-macro/tests/configurations.rs` (`cargo test --locked -p tembra-orb-macro`).
  - `host_capabilities_are_available_in_the_standard_kernel` in `crates/bridge/tests/protocol.rs`, and the facade's hook, event, composition and hook-observation tests with `host` alone (`just test-minimal-host`).
  - `telemetry stays opt-in with standard kernel capabilities` in `packages/ts/sdk/test/runtime.test.ts`, and the same scenario in Chrome and a module Worker (`bun run --cwd packages/ts/sdk test`, `bun run test:browser`).
  - `a_workspace_whose_application_enables_host_checks_beside_a_guest` in `crates/orb-macro/tests/configurations.rs` (`just test-configurations`).
- The embedded TypeScript interpreter is opt-in. The Rust and npm packages ship the same bytes.
  - `crates/tembra/tests/embedded_interpreter.rs` exercises both feature configurations (`just test`).
  - `scripts/release-workflow.test.ts` checks that release packaging rejects mismatched bytes (`bun test scripts/release*.test.ts`).
- Generated code reaches the facade only by the name that `crate = ".."` gives it, and reaches the module's items by paths that the module can see.
  - `examples/rust-orb-native/italian`, which builds as a component and natively (`just test-orb-examples`).
  - `crates/orb-macro/native-fixture/tests/trail.rs` (`just test-native-fixture`).
  - `a_renamed_facade_serves_the_copies_both_ways` in `crates/executor-wasm/tests/orb_macro_runtime.rs`, which builds the module `tally` of the runtime fixture both ways (`just test-orb-macro`).
- Only the library of the primary package writes the WIT and TypeScript client outputs. The Orb modules of tests, benches, binaries and examples write nothing.
  - `the_other_targets_of_a_library_leave_its_outputs_unchanged` in `crates/orb-macro/tests/configurations.rs`, on `crates/orb-macro/config-fixtures/library` (`just test-configurations`).
  - Known exception: an example built with `crate-type = ["lib"]` can write both outputs because the macro treats it as the library. The macro's guide names this limit.
- Native and compiled Orbs answer the same codes and values for the same calls. The runtime preserves a confirmed callback value through settlement and delivery.
  - `crates/executor-wasm/src/worker/deadlines.rs` and `crates/runtime/src/host/reference.rs`, for confirmed values and interruption ordering (`just test-hook-lifecycle`).
  - `packages/ts/sdk/test/component-state-patch.test.ts`, `crates/contracts/src/state_patch_tests.rs` and `crates/runtime/src/wit_state_tests.rs`, for immutable sparse updates, complete-state size limits and checked-patch admission (`bun run --cwd packages/ts/sdk test`, `cargo test --locked -p tembra-contracts -p tembra-runtime --all-features`).
  - `native_and_compiled_wit_state_keep_exact_values_for_the_same_operations` in `crates/executor-wasm/tests/wit_state.rs`, for exact typed values, patches, observations, cancellation and reload (`just test-orb-macro`).
  - `WIT state keeps exact values, patches, observers and reload in both executors` in `packages/ts/sdk/test/component.node.test.mjs`, for the native executor and JavaScript component adapter (`just test-wasm-acceptance`).
  - `Node: source reference snapshots keep typed and untyped numeric policies through reload` in `packages/ts/sdk/test/interpreter.node.test.mjs`, `source reference snapshots preserve numeric policies in the Node JavaScript host` in `packages/ts/sdk/test/component.node.test.mjs`, and the shared browser observation scenario, for unsafe untyped-number refusal and exact typed observations (`just test-wasm-acceptance`).
  - `the_native_build_and_the_component_answer_alike` in `crates/executor-wasm/tests/orb_macro_parity.rs` (`just test-orb-parity`). A new case is a scenario: a module or a function of `crates/orb-macro/parity-fixture`, and a row of its list.
  - `a_platform_port_answers_the_native_codes` in `crates/executor-wasm/tests/compiled_probe.rs`, for a compiled Orb served through a platform port (`cargo test --locked -p tembra-executor-wasm`), and `a_source_guest_that_rethrows_a_refusal_answers_its_code` in `crates/executor-wasm/tests/safety.rs`, for a source Orb that fails with a host's refusal (`just test-wasm-acceptance`, which builds the interpreter it needs).
  - `a trap answers the same reasons in the native worker and in the JS component adapter` and `a TypeScript dependency's refusal traps its compiled caller alike in both hosts` in `packages/ts/sdk/test/component.node.test.mjs`, for the same component on both hosts (`just test-wasm-acceptance`).
  - `portable_refused_entry_after_a_trap_keeps_its_code_and_reason` in `crates/mobile/tests/compiled_filesystem.rs`, for an entry the mobile port refuses after a trap (`just test-mobile-wasm`).
- Explicit denials carry no provider authority. Permission replacement cancels the affected
  Orb's calls and releases its previous Stores even while another root pins their code version.
  Ordinary replacement preserves version pins and their existing admission rules.
  - `crates/executor-wasm/tests/storage.rs`, `hooks.rs` and `compiled_imports.rs` cover admission,
    descriptor retirement, retained references, hot replacement and hook dispatch
    (`just test-hook-lifecycle`).
  - The browser interpreter, compiled filesystem and compiled reference-view scenarios exercise
    denied imports with real artifacts (`just test-wasm-acceptance`).
- An isolated callback's effective deadline reaches every descendant. The first of cancellation and expiry determines the error when the callback ends without a value. Factory readiness waiters can end independently of shared activation. A paused HTTP consumer applies backpressure, and the idle timer runs while a read waits for data.
  - `crates/executor-wasm/src/worker/deadlines.rs`, `crates/executor-wasm/tests/compiled_imports.rs` and `crates/tembra/tests/call_context.rs`, for deadline inheritance, late results, cancellable readiness and cancellation with a full event queue (`just test-hook-lifecycle`).
  - `crates/executor-wasm/src/http/transport.rs`, for idle and connection timeout precedence with paused time (`cargo test --locked -p tembra-executor-wasm`).
  - `compiled_stalled_body_reports_read_timeout_in_trailers` in `crates/executor-wasm/tests/wasi_http.rs`, for a stalled body read reported through the trailers (`just test-wasm-acceptance`).
  - `packages/ts/sdk/test/interpreter-deadlines.test.ts`, `browser-port.test.ts` and `component-port.test.ts`, for readiness, response idle time, deadline and cancellation (`bun run --cwd packages/ts/sdk test`).
- Only the owning object's invocation changes its WIT state. A state handle refuses a context of another object, Orb or host, answers `gone/state` after the object goes, and refuses a cancelled context with `cancelled`.
  - `crates/runtime/src/state_handle_tests.rs`, for method and task updates, contexts of another object, Orb or host, root contexts, removal, cancellation, refused candidates, factories without state and other state types (`cargo test --locked -p tembra-runtime --all-features`).
  - `crates/orb-macro/native-fixture/tests/session.rs`, for a create that initializes state from its inputs, task updates and refusals, reload, and accessors outside their owner (`just test-native-fixture`).
  - `create_and_task_updates_publish_the_same_state_as_the_component` in `crates/executor-wasm/tests/orb_macro_parity.rs`, for the same revisions and observations from a native create and task and a component initializer and methods (`just test-orb-parity`).
  - `packages/ts/sdk/test/rpc-native.test.ts`, for a generated client that reads the state a native factory declares and observes updates from its task (`just test-native-rpc`).
- Generated state and resource accessors return typed refusals in native and component builds. A refused state update keeps the stored value. A refused resource access leaves its closure uncalled.
  - `crates/orb-macro/native-fixture/tests/session.rs`, for access from outside the owner and reentrant resource access (`just test-native-fixture`).
  - `the_native_build_and_the_component_answer_alike` in `crates/executor-wasm/tests/orb_macro_parity.rs`, for outside access, cancellation, invalid initial state and busy resource access (`just test-orb-parity`).
  - `malformed_roles_and_callback_shapes_are_refused` in `crates/contracts/src/state_tests.rs`, for the checked state callback ABI (`cargo test --locked -p tembra-contracts --all-features`).
- Generated context and dependency imports use the callback's own authority and return a typed refusal outside it.
  - `context_and_imports_work_in_creates_and_object_task_roots` in `crates/executor-wasm/tests/orb_macro_parity.rs`, for initialization, task roots, callback settlement and calls made without a context (`just test-orb-parity`).
  - `packages/ts/sdk/test/component-kernel.test.ts`, for context refusals outside a callback and attributed diagnostics during declaration (`bun run --cwd packages/ts/sdk test`).
- WIT state fields can use imported data types and keep their structural schema across executors.
  - `a_state_holds_imported_types_both_ways` in `crates/executor-wasm/tests/orb_macro_runtime.rs` (`just test-orb-macro`).
  - `a_state_that_uses_an_imported_record_has_the_schema_of_its_copy` in `crates/contracts/src/state_tests.rs`, for schema identity and patches (`cargo test --locked -p tembra-contracts --all-features`).
  - `crates/orb-macro/compile-fail/tests/ui`, for shapes outside the portable state profile (`cargo test --locked -p tembra-orb-macro-compile-fail`).
- Generated TypeScript clients expose a `state` property exactly when their service declares a WIT state role.
  - `packages/ts/sdk/test/client-tooling.test.ts`, for stateful and stateless clients and the property check (`bun run --cwd packages/ts/sdk test`).
  - `packages/ts/sdk/test/typed-services.types.ts`, for narrowing and a compile error when a stateless client's state is read (`bun run typecheck`).
- Generated Rust WIT clients use canonical portable calls across independently generated implementations. Only `#[local]` methods require the provider's Rust types. Calls never retry after execution or result conversion failures.
  - `one_client_interoperates_with_independently_generated_implementations` in `crates/orb-macro/native-fixture/tests/interoperable_clients.rs`, and `a_client_result_conversion_error_never_retries_an_executed_call` in `crates/orb-macro/native-fixture/tests/client_result_errors.rs` (`just test-native-fixture`).
- Generated hook declarations use the runtime's prepared plans and physical settlement in native and component builds. Their Rust `run` is awaitable while the WIT callback stays synchronous.
  - `a_contribution_runs_in_native_hosts_and_components`, `generated_hook_declarations_and_contributions_compose_in_each_executor` and `hooks_a_component_declares_compose_their_contributions` in `crates/executor-wasm/tests/orb_macro_runtime.rs` (`just test-orb-macro`), and `crates/orb-macro/native-fixture/tests/hooks.rs` (`just test-native-fixture`). The runtime fixture's `the_archive_runs_its_declared_hook_natively` also exercises a feature-selected declaration (`just test-orb-macro`).
- `Host` releases on close every callback it keeps, so that a callback holding the host does not keep it alive.
  - `closing_the_host_releases_its_observer` in `crates/tembra/tests/call_context.rs` (`cargo test --locked -p tembra`).
- Every option that the macro's guide, `crates/orb-macro/README.md`, documents has a test that builds it, both ways where the guide promises both.
  - The modules of `crates/orb-macro/runtime-fixture` (`just test-orb-macro`): the default one, `guest`, as a component only; each other one, under its feature, as a component, whose test calls it, and natively, where its native tests call it. The native test of `flagged` runs from `crates/orb-macro/native-fixture/tests/flags.rs` (`just test-native-fixture`). `just test-orb-both-ways` builds `guest` natively.
  - Each Orb crate of the examples and the fixtures, built the way the other recipes do not, and the native fixture, checked for wasm32 (`just test-orb-both-ways`).
  - The `cargo tembra` commands, run on the crates they write (`just test-cargo-tembra`).
- The full verification leaves the tree as it found it: no modified file, and no new file that `.gitignore` does not list.
  - Each CI build job runs the check in `just check-clean-tree` directly or through that recipe. `just ci` compares the tree after its parts with the tree before them.

## Verification

Run the checks of the area you change, and `just ci` for the full verification, as [DEVELOP.md](DEVELOP.md#checks) describes. `just ci` does not run `just test-wasm-acceptance`, the suite of the `acceptance` job of CI. Run it after building WASM, or run the browser tests alone with `bun run test:browser`. Compare the same workloads when changing hot paths. Record the build profile, feature set and runtime. Keep performance reports outside the source tree.
