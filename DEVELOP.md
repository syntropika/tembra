# Development

This guide covers the development environment and repository checks.
For tag builds and registry publication, see the [release guide](docs/releases.md).
For runtime concepts and language APIs, see the [Tembra guide](docs/README.md).
For module layout and code style, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Tools

Use [mise](https://mise.jdx.dev/) to install and select the pinned development tools:

| Tool                                                         | Configuration                                                           | Purpose                                                               |
| ------------------------------------------------------------ | ----------------------------------------------------------------------- | --------------------------------------------------------------------- |
| Rust                                                         | [rust-toolchain.toml](rust-toolchain.toml)                              | Cargo, rustfmt, Clippy and the WASM target                            |
| Bun                                                          | [mise.toml](mise.toml) and [.bun-version](.bun-version)                 | TypeScript dependencies, builds and tests                             |
| Node.js                                                      | [mise.toml](mise.toml) and [.node-version](.node-version)               | SDK compatibility tests for Node                                      |
| Just                                                         | [mise.toml](mise.toml) and [CI workflow](.github/workflows/quality.yml) | Repository commands                                                   |
| Bazelisk                                                     | [mise.toml](mise.toml) and [.bazelversion](.bazelversion)               | Native Rust builds and tests                                          |
| wasm-bindgen, wasm-component-ld, cargo-machete and git-cliff | [justfile](justfile)                                                    | WASM bindings, component linking, dependency checks and the changelog |
| Chrome or Chromium                                           | `TEMBRA_BROWSER`                                                        | Browser and module Worker acceptance                                  |

Rustup reads the pinned Rust toolchain and installs its configured components and target.
From the repository root, install the mise tools, build tools and TypeScript dependencies:

```sh
mise trust
mise install
mise exec -- just install-tools
mise exec -- just install
mise exec -- just check-all
```

`mise exec` selects the repository's versions for the command and all child processes.
With [mise shell activation](https://mise.jdx.dev/getting-started.html#activate-mise)
enabled, the `bun`, `node` and `just` commands below use those versions automatically.
Keep the mise versions aligned with `.bun-version`, `.node-version`, `package.json`
and the CI workflow when updating tools. Older Bun versions can fail in the formatter's
Markdown worker path even when Node can format the same files.

Run these commands from the repository root.
For generated resource clients against real native and Wasm RPC providers, run
`just test-rpc-resources`; `just test-rpc-browser` exercises them in Chrome without a prepared
browser component. Both commands build their Rust host and component fixtures.
The root manifest defines the Bun workspaces, development tools and lockfile.
TypeScript packages are in `packages/ts`.

## Build

Build the engines before the SDK so generated WASM declarations are available:

```sh
just build-node
just build-wasm
just build-sdk
```

Each package also owns its build command:

```sh
bun run --cwd packages/ts/engine-node build
bun run --cwd packages/ts/engine-wasm build
bun run --cwd packages/ts/sdk build
```

Bun runs the repository build scripts. The release matrix also runs the Node-only engine
build script directly with the pinned Node version. Node runs SDK compatibility tests.

Engine package builds default to release mode. Pass `--debug` for a development build.
`just build-node` selects debug mode; `just build-wasm` selects release mode. Cargo compiles
Rust. The engine scripts package its output, and wasm-bindgen generates the browser loader.

The SDK build emits JavaScript and declarations. Bun can import SDK TypeScript sources directly.
Engine artifacts live in their owning package's `dist` directory.

### Native Rust with Bazel

Bazel builds and tests the native Rust targets on Linux and builds Node addons for macOS and Windows. It reads dependency versions from
`Cargo.lock` and provisions the Rust and LLVM toolchains pinned in `MODULE.bazel`. Keep the
Rust version there aligned with `rust-toolchain.toml`.

```sh
just bazel-build
just bazel-test
just bazel-test //crates/tembra/...
```

The definitions beside the Rust manifests declare the runtime, facade, contract, macro and
native fixture targets. They also build and test the executor and mobile Rust libraries on the
host. Cargo still checks its own feature configurations, compilation diagnostics and subprocess
tests. Swift, Kotlin, the browser and compiled Wasm acceptance use the build recipes documented
in this guide. Run `just bazel-lock` after changing inputs to Bzlmod and
commit the updated `MODULE.bazel.lock`.

Crates with a `tests/bazel/integration.rs` entry point link their integration tests into one
Bazel executable. Add new integration modules to that entry point. Run all the executor's
integration cases with `just bazel-test //crates/executor-wasm:integration_test`, or select a
module with `--test_filter=test_compiled_probe::`. The per-file targets remain available when
passed explicitly.

Bazelisk uses a per-worktree output base. Worktrees share the action cache, dependency downloads
and fetched repositories under `~/.cache/tembra/bazel` on Linux. Set per-machine overrides in
`user.bazelrc` at the repository root. Git ignores that file. Bazel expires inactive actions and
unused fetched repositories after seven days.

The [Tembra CI workflow](.github/workflows/quality.yml) runs the Bazel native checks in a separate
GitHub-hosted Ubuntu job. It restores an action-cache archive with GitHub Actions Cache and saves
one generation per week after the library build succeeds on `main`. Each pull request uses its own
disk directory and GitHub cache under the pull request's merge ref. Its first compatible archive can
start from `main`. Later commits restore that pull request archive and Bazel rebuilds changed
inputs. The [cleanup workflow](.github/workflows/bazel-cache-cleanup.yml) removes the Bazel entries
for pull requests merged into `main`. It runs on pushes to `main` and after PR workflows finish
to catch archives saved during a merge.

The tests run in the same job and reuse the library build outputs and disk cache. The cache also
includes the executor unit and integration test executables, which CI passes to the native acceptance jobs.
The archives use the repository cache quota. Bazel uses the process wrapper sandbox on the hosted image.

The [Bazel Node workflow](.github/workflows/bazel-node.yml) builds x64 and Arm64 addons on native
macOS runners and cross-compiles the Windows addons on Linux. Each native target runner loads its
addon with Node and constructs a `NodeKernel`. The Windows jobs verify the SHA-256 digest from the
Linux build before loading the addon. The release workflow builds macOS and Windows addons with Bazel
on native runners and Linux addons with Cargo. To build a local addon using the local Bazel disk
cache, run `node packages/ts/engine-node/build.ts --bazel`. On Windows, use an installed Visual Studio
C++ toolchain and Git Bash.

The Node jobs restore GitHub action caches by platform, architecture and Bazel toolchain. Each
pull request saves its own archive under its merge ref and can seed it from the matching `main`
archive. Cleanup deletes the merged PR archives by cache ID within its merge ref.
Windows cross-build caches use separate keys and directories for x64 and Arm64. The shared archives
keep Rust compiler outputs. Windows SDK setup runs on each Linux runner.

The pinned MSVC toolchain can cross-compile Windows Node addons from Linux. Accept the Visual
Studio Build Tools and Windows SDK licenses before running the build.

```sh
BAZEL_MSVC_RUNTIME_VISUAL_STUDIO_EULA=1 BAZEL_WINDOWS_SDK_EULA=1 \
  node packages/ts/engine-node/build.ts --bazel --windows-target=x64
```

Use `--windows-target=arm64` for Windows on Arm. Both builds use the local Bazel disk cache and
write their respective `tembra-win32-*.node` files in `packages/ts/engine-node/dist`. Load the addon
with Node on Windows to verify it on the target architecture.

## Isolated orbs

Source orbs run in a reusable dquickts interpreter core module. Build it once; orb changes do not
require rebuilding it. Compiled-only hosts do not need it.

The interpreter build requires WASI SDK 34 and the Rust nightly named by the justfile `nightly`
variable, with the `wasm32-wasip1` target. The compiled Rust provider fixture uses the same nightly
with the `wasm32-wasip3` target. The no-std probe uses `wasm32-unknown-unknown` with the component
linker and explicit WASI 0.3 bindings, so compiler runtime CLI imports cannot affect its tests.
The build pins and verifies the dquickts revision and the module's
exact private imports and exports. Without a dquickts checkout, it clones one into the cache.

```sh
rustup toolchain install "$(just --evaluate nightly)" --profile minimal --target wasm32-wasip1 --target wasm32-wasip3 --target wasm32-unknown-unknown
just build-interpreter <wasi-sdk> <cache-directory> [<dquickts-checkout>]
just build-provider <provider-target-directory>
just build-probe <provider-target-directory>
just build-consumer <provider-target-directory>
just build-keyed-router <provider-target-directory>
just build-resources <provider-target-directory>
just build-streams <provider-target-directory>
just build-contributor <provider-target-directory>
just build-http-client <provider-target-directory>
just build-sockets <provider-target-directory>
just build-system <provider-target-directory>
just build-filesystem <provider-target-directory>
just build-http-handler <http-handler-target-directory>
```

The interpreter recipe packages the same `interpreter.wasm` into `packages/ts/engine-node/dist` and
`packages/ts/engine-wasm/dist/interpreter`. Use reusable cache and target directories.

The Rust `embedded-interpreter` feature includes `crates/executor-wasm/interpreter.wasm` directly
from the crate source. Release packaging uses that file for npm with `just package-embedded-interpreter`.
When changing interpreter code or its toolchain, stage any new input files and run
`just refresh-embedded-interpreter <wasi-sdk> <cache-directory> [<dquickts-checkout>]` with the pinned
tools. Commit both the rebuilt interpreter and its fingerprint. `just check-embedded-interpreter`
verifies that the bundled bytes and their tracked inputs still match. The original checked-in file
came from the `@syntropika/tembra-engine-node@0.7.0` npm archive.

Run both Rust configurations with Cargo. The fixture at `crates/tembra/tests/fixtures/doubler.orb`
contains its TypeScript entry, WIT contract and JavaScript prepared with the SDK's `bundleOrbPackage`.
To regenerate it, run `just build-node` and `bun scripts/fixtures/doubler.ts`.

```sh
cargo test --locked -p tembra --no-default-features --features wasm --test embedded_interpreter
cargo test --locked -p tembra --no-default-features --features embedded-interpreter --test embedded_interpreter
```

Runtime acceptance uses real artifacts. Build the engines, interpreter and SDK first. Then run
every isolated orb suite with an output directory outside the checkout:

```sh
just test-wasm-acceptance --out <directory> \
  --provider <provider-target-directory>/wasm32-wasip3/release/tembra_wasm_arithmetic.wasm \
  --probe <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_probe.wasm \
  --consumer <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_pipeline.wasm \
  --keyed-router <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_keyed_router.wasm \
  --contributor <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_contributor.wasm \
  --http-client <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_http_client.wasm \
  --sockets <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_sockets.wasm \
  --system <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_system.wasm \
  --filesystem <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_filesystem.wasm \
  --http-handler <http-handler-target-directory>/handler/wasm32-unknown-unknown/release/tembra_wasm_http_handler.wasm \
  --http-proxy <http-handler-target-directory>/proxy/wasm32-unknown-unknown/release/tembra_wasm_http_handler.wasm \
  --resource-provider <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_resource_provider.wasm \
  --resource-consumer <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_resource_consumer.wasm \
  --stream-producer <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_stream_producer.wasm \
  --stream-consumer <provider-target-directory>/wasm32-unknown-unknown/release/tembra_wasm_stream_consumer.wasm
```

The runner builds the fixture orbs into `<directory>/fixtures`, or reuses `--fixtures <directory>`.
It runs the Rust executor tests including artifact-dependent cases, the SDK Bun and Node suites, Chrome with the default and
override engines, `bun run test:browser`, the [Wasm orb example](examples/wasm-orb/README.md), and
packed consumers in Node, Bun and Chrome, including a clean NodeNext typecheck. The SDK suite
also uses the built stream producer for compiled byte stream RPC conformance. The probe verifies
component quarantine, physical WASI settlement, filesystem grants and calls with a one-thread libuv pool.

CI passes the Bazel-built executor test executables via `--executor-tests-dir`. The integration cases
run with the same fixture paths and include cases marked ignored outside acceptance. Tests of Cargo
behavior still invoke Cargo.

On Linux, `just bazel-build-orb-parity <directory>` builds the parity fixture as a component.
Pass the output to `just test-wasm-acceptance` with
`--parity-component <directory>/tembra_orb_parity_fixture.wasm` to qualify that build.
Repeat `--suite native|sdk|node|browser|example|package` to run a subset. Tembra CI builds the
shared engines and compiled Orb fixtures alongside the Linux addon with its own Bazel cache.
It then builds the SDK and source and browser fixtures once using those outputs.
The native jobs reuse the executor binaries. Two jobs split the core integration cases, and only
the first runs the unit tests. Source streams, SDK and packaged consumers, and Node, Chrome and
mobile run in parallel. Use `--suite native-core` or `--suite native-streams` to run either native
group locally.

The Bazel job also qualifies both feature configurations of the native Orb fixture and builds
the RPC host for the SDK and Chrome jobs. Cargo checks isolated fixture flag resolution in the
configuration job. The native and Wasm build job compares the embedded stream adapter with a
fresh compilation. Both HTTP handler fixtures use a shared Cargo target directory and are
packaged as separate components.
Incoming HTTP acceptance requires both the handler-only
and outgoing-proxy fixtures through `--http-handler` and `--http-proxy`. Use `--suite native` to run the Rust tests with the same complete artifact set.

CI restores Cargo dependencies and pinned tools separately from the verified interpreter build cache.
Only runs on `main` save the Cargo caches, and only after a pass. Other runs restore them when their
keys match.
Every build and all acceptance suites still run on cache hits. CI matrix jobs disable debug information and incremental output to fit hosted runner disks; debug assertions remain enabled. Interpreter cache keys include its
sources, private ABI and standard bindings, dependencies and pinned toolchains; the build rechecks
the upstream source revision and WASI SDK archive checksum. Acceptance then packages the
checked-in interpreter so its tests exercise the exact bytes distributed by Rust and npm.
The test profile optimizes Cranelift's compiler while retaining debug assertions in Tembra, avoiding
repeated unoptimized guest compilation in source-Orb tests. Tembra CI runs on pull requests and
pushes to `main`. The Release workflow calls it for the release candidate. A new PR commit cancels
obsolete checks for that PR. Failed acceptance logs are retained as workflow
artifacts so compiler setup, test execution and fixture preparation can be investigated separately.

## Native builds

The Swift and Kotlin packages use UniFFI to generate bindings from the same Rust library.
Their TypeScript build scripts run with Bun. Neither package depends on React Native.

```sh
just build-mobile-bindings
```

For Swift, use macOS with Xcode installed:

```sh
just build-swift
just test-swift
```

The build creates `packages/swift/native/TembraFFI.xcframework` for iOS and macOS.
It contains arm64 device libraries and arm64/x86_64 libraries for the simulator and macOS.
The minimum versions are iOS 15.1 and macOS 11.
Swift Package Manager and CocoaPods compile the shared Swift sources.

The mobile FFI crate is an internal build target, like the Node binding; the Swift, Kotlin and React Native packages distribute its compiled libraries. React Native native packaging also copies the qualified `packages/ts/engine-node/dist/interpreter.wasm`; build that shared interpreter before packaging the mobile module.

The executor currently pins Wasmtime and `wasmtime-wasi` together to `51.0.0-rc.1`.
This prerelease includes the [Android `openat2` API-level guard](https://github.com/bytecodealliance/wasmtime/commit/b67df87c061d548508aa7b9be692392f14b80770),
which prevents the app sandbox from terminating compiled WASI filesystem calls on older Android API levels.
Qualify upgrades with the native, browser and mobile acceptance suites; an Android shell process does not exercise the app's seccomp restrictions.

For Kotlin/JVM, install Java 17 and Gradle 8.11.1:

```sh
just build-kotlin
just test-kotlin
```

This build does not require the Android SDK.
The JVM JAR includes the Rust library for the current host as a JNA resource.
Use `just build-kotlin --targets x86_64-unknown-linux-gnu,aarch64-unknown-linux-gnu` to select other targets.
Each target needs its Rust target and a compatible linker.
The build supports target libraries for Linux, macOS and Windows.

For Android, also install the Android SDK and NDK.
Set `ANDROID_HOME` and `ANDROID_NDK_HOME` to their installation directories.

```sh
cargo install cargo-ndk --locked
just build-kotlin-android
```

The default ABIs are `arm64-v8a` and `x86_64`. The minimum Android API is 24.
Use `just build-kotlin-android --abis arm64-v8a,armeabi-v7a,x86,x86_64` to build all supported ABIs.
Both builds write Maven packages and dependency metadata to `packages/kotlin/build/repository`.
The JVM artifact is `tembra-kotlin-jvm`. The Android artifact is `tembra-kotlin`.

## React Native builds

Use React Native 0.88.1 or newer with React 19.3 or newer and the New Architecture.
Hermes V1 is the qualified runtime; the host must provide `WeakRef`, `FinalizationRegistry`
and `Symbol.asyncIterator`.
The binary incoming HTTP bridge requires Codegen support for `ArrayBuffer` arguments and
synchronous results. Its asynchronous receive announces metadata before a synchronous buffer
take; no Promise carries an `ArrayBuffer` across the TurboModule.

The adapter builds and packages the same native code:

```sh
bun run --cwd packages/ts/react-native build:ios
bun run --cwd packages/ts/react-native build:android
```

The iOS build copies the Swift package sources and XCFramework into the adapter archive.
CocoaPods compiles those sources with the React Native adapter.
The Android build copies the Kotlin Maven package. Gradle resolves it as a library dependency.
Build both platforms before you create a package archive. Git excludes generated sources and binaries.
Applications that install the archive do not need Rust or UniFFI.
See the [React Native guide](docs/react-native.md) for application setup.

## Examples

Run `just examples` for the native Rust examples.
See the [Rust guide](docs/rust.md) for their source and individual commands.

## Checks

### Checks for one change

Run these while you change one area. They cover less than `just ci` and take less time.

First check the format of the change:

```sh
cargo fmt --all --check
bun run format:check
```

Then run Clippy and the tests of each Rust crate you change, with all features, as CI does:

```sh
cargo clippy --locked -p <crate> --all-features --all-targets -- -D warnings
cargo test --locked -p <crate> --all-features
```

Then run the recipe of the area. Each area below names its crates and its recipe:

- The macro: `tembra-orb-macro`, `tembra-orb-native-fixture` and `tembra-orb-macro-compile-fail`,
  whose cases (`crates/orb-macro/compile-fail/tests/ui`) check where rustc puts the macro's errors.
  Clippy and the tests of the three take about 80 seconds cold and 40 seconds warm on 16 cores.
  Run `just test-orb-macro`, which runs the macro's guests as components. A change to what the macro generates also needs the recipe that
  builds it the way users do: `just test-orb-examples` for the examples,
  `just test-configurations` for the features and targets that only Cargo sets up,
  `just test-orb-parity` for the answers of native and compiled Orbs, and
  `just test-orb-both-ways` for each Orb crate built, or checked, the other way.
- The runtime and the executor: `tembra-core`, `tembra-runtime`, `tembra` and
  `tembra-executor-wasm`. Run `just test-hook-lifecycle`, and `just test-minimal-host` when you change
  feature gates or shared bridge operations.
- The contracts and `cargo tembra`: `tembra-contracts`, `tembra-contracts-wasm` and
  `cargo-tembra`. Run `just test-cargo-tembra`.
- The TypeScript SDK: no crate. Build the engines and the SDK, then check the types, lint and
  test the SDK:

  ```sh
  just build-node build-wasm build-sdk
  bun run typecheck
  bun run lint
  bun run --cwd packages/ts/sdk test
  bun run --cwd packages/ts/sdk test:node
  ```

  `test:node` skips the compiled-Orb tests unless their `TEMBRA_WASM_*` variables are set, and says
  so at the end. For a change under `packages/ts/sdk/src/interpreter/component`, also run
  `just test-wasm-acceptance`, which sets them.

- The release tooling: `cliff.toml`, `scripts/release*` and the justfile's `changelog` and
  `install-tools`. Run `bun test scripts/release*.test.ts` and `just changelog`.

### The full verification

`just ci` runs the full verification. It runs these parts in order:

- `just check`, described below;
- `just test-orb-examples`, which builds and runs every `#[orb]` example. The contracts and
  lockfiles beside the examples must not change;
- `just test-orb-macro`, which runs the macro's guests as components in the executor;
- `just test-cargo-tembra`, which runs `cargo tembra new`, `build --out`, `wit` and `inspect` on
  scratch crates that build as components and natively;
- `just test-orb-parity`, which builds the parity fixture's Orb natively and as a component and
  requires the same answers from both;
- `just test-configurations`, which builds the configurations that only Cargo sets up: a
  workspace whose application enables `host` beside a guest, a library whose other targets hold
  Orb modules, and the facade with each feature alone;
- `just test-orb-both-ways`, which builds each Orb crate the way the other parts do not: the
  examples' Orb crates, the async and host feature fixtures and the runtime fixture's default
  module natively, with the facade's `host`. It checks the native fixture for wasm32;
- `just bazel-test` on x86-64 or Arm64 Linux, which runs the native Bazel build and test targets.

`just ci` does not run `just test-wasm-acceptance`, which CI runs in its acceptance matrix. That
recipe qualifies the isolated orbs on native Rust, Node and Chrome. It needs the built interpreter,
the compiled fixtures and Chrome; see [Isolated orbs](#isolated-orbs).

`just ci` also fails when the parts change the tree: a modified or deleted file, or a new file
that `.gitignore` does not list. It compares the tree after the parts with the tree before them,
so the edits you made first do not count. The examples are the exception.
`just test-orb-examples` ends with `git diff --exit-code -- examples`, which compares `examples/`
with the index. The contracts and lockfiles committed beside the examples must match what the
builds write. Any other edit under `examples/` must be staged or committed. Commit an edit under
`examples/`, with the contract and the lockfile it changes, before you run `just ci`.

Tembra CI groups check names by Core, Orbs, Tooling and Acceptance. Each part runs in its own
parallel job with a clean checkout, then checks the checkout for changes. A new Cargo or Bun part
is a recipe in `ci` and a line in the [workflow matrix](.github/workflows/quality.yml) with a display
name and timeout. `just check` runs `just check-ci-parts`, which fails when the recipes and matrix
differ.

```sh
just ci
bun run test:browser
```

### Commands

`just check` builds the engines and SDK. It checks formatting, TypeScript types and dependencies.
It also checks that the parts of `just ci` are the jobs of Tembra CI.
It runs Clippy, oxlint, Rust tests, SDK tests and React Native adapter tests.
It also runs Node compatibility tests, the WASM target check and the Rust examples.
It does not build the interpreter, so isolated orb tests skip. Browser and isolated orb acceptance
run separately; see [Isolated orbs](#isolated-orbs).

| Command                    | Purpose                                           |
| -------------------------- | ------------------------------------------------- |
| `just fmt`                 | Format Rust, TypeScript and project documents     |
| `just fmt-check`           | Check formatting without changing files           |
| `just lint`                | Run Clippy and oxlint                             |
| `just deps`                | Check for unused Rust dependencies                |
| `just test`                | Build packages and run Rust, SDK and Node tests   |
| `just test-doc`            | Run Rustdoc examples with all features            |
| `just test-hook-lifecycle` | Build adapters and test the native hook lifecycle |
| `just test-minimal-host`   | Test standard capabilities in the minimal host    |
| `just check-wasm`          | Check the WASM target with all features           |
| `just check-ci-parts`      | Check that the parts of `just ci` are CI jobs     |
| `just check-clean-tree`    | Fail on a modified, deleted or untracked file     |
| `bun run typecheck`        | Check TypeScript across the workspace             |
| `bun run test:browser`     | Exercise Chrome and a module Worker               |

`just test` runs Rust tests and doctests across the workspace with all features enabled.
In Tembra CI, the `check` job delegates the facade, executor, core, bridge, runtime, contract
and browser-binding crate suites to the Bazel job. Its Cargo run covers the rest of the workspace.
Both paths run `just test-minimal-host` in separate Cargo invocations, so adapter features cannot
hide dependencies through feature unification. This recurring check exercises the core and
bridge without optional dependencies, including hook observation, and the facade with `host`
alone for hooks, subscriptions and composition.
It is included in `just check`, `just check-all` and CI through `just test`.

Use `just test-doc` when changing public Rust guarantees or executable examples. It runs the
all-feature doctests alone; the full check already executes them through `just test`.
Use `just test-hook-lifecycle` for focused hook lifecycle checks.
It builds the Node and WASM engines and SDK before testing the core, native facade and Wasm executor.
Use `just test-minimal-host` directly when changing feature gates or shared bridge operations.

The browser runner uses `google-chrome` by default. Select another compatible executable with
`TEMBRA_BROWSER`, for example:

```sh
TEMBRA_BROWSER=chromium bun run test:browser
```

Native acceptance uses the actual Node addon. Isolated orb acceptance uses built artifacts; see
[Isolated orbs](#isolated-orbs).

React Native adapter tests use the Rust Node binding as a test transport.
For mobile acceptance, build an application and test it on each target platform.

Compare the same workloads when changing hot paths. Record the build profile, enabled features,
runtime and workload with every size or performance result. Keep profiling reports outside the
source tree.

To test the mobile execution transport with real interpreter and compiled-provider bytes on the current Rust host:

```sh
just test-mobile-wasm /path/to/interpreter.wasm /path/to/arithmetic-component.wasm /path/to/filesystem-probe.wasm /path/to/http-handler.wasm
```

This checks portable execution, heap isolation, filesystem/network grants, compiled calls, foreign continuation delivery and invalidation. It complements application tests on iOS and Android; a successful host run does not establish handset qualification.
