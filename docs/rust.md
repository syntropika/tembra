# Rust

Use one `tembra` dependency to declare and run native Rust Orbs and load isolated Wasm Orbs.
The default build contains the native host only; it does not compile Wasmtime, TLS or WIT tooling.

```toml
[dependencies]
tembra = "0.11.5"
```

The facade has seven public features:

| Feature                | Purpose                                                                                   |
| ---------------------- | ----------------------------------------------------------------------------------------- |
| `host`                 | Native host execution; enabled by default                                                 |
| `macros`               | Rust Orb declarations and generated WIT bindings                                          |
| `contracts`            | Prepared contract model through `tembra::contracts`                                       |
| `authoring`            | WIT parsing, component verification and artifact packaging                                |
| `wasm`                 | Isolated native Wasmtime execution through `tembra::wasm`; enables `host` and `contracts` |
| `embedded-interpreter` | Bundled TypeScript interpreter for native hosts; enables `wasm`                           |
| `rpc`                  | Native RPC transport; enables `host`                                                      |

Hooks, managed subscriptions, method access policies and WIT state are standard host capabilities.
Telemetry is available in the SDK but records only when `HostOptions.telemetry` is set.
The browser target keeps the native host lean even when workspace features are enabled;
browser applications execute isolated Orbs through the TypeScript SDK.

### Migrating from capability flags

Removing the `hooks`, `subscriptions`, `views` and `telemetry` Cargo features is a breaking
manifest change. Remove those four names from dependency feature lists and build commands.
Keep the features above that the application uses. Existing hook declarations,
subscriptions and access policies continue to work with `host` alone. Enabling telemetry
still requires the runtime option; removing its Cargo flag does not start recording.

With `default-features = false`, add `host` explicitly if a removed feature previously
enabled native hosting. `rpc` and `wasm` continue to enable `host`.
Low-level adapters that match `core::Action` exhaustively must also handle `Deliver`,
`DetachSubscription` and `SubscriptionFailed`, now present in every build.

## Author a compiled Orb

Guest crates use the same facade with host execution disabled:

```toml
[dependencies]
tembra = { version = "0.3.0", default-features = false, features = ["macros"] }
```

```rust,ignore
#[tembra::orb(package = "example:greeting@1.0.0")]
mod greeting {
    pub mod api {
        #[service]
        pub struct Api;

        impl Api {
            pub fn hello(name: String) -> String {
                format!("Hello, {name}!")
            }
        }
    }
}
```

Each service lives in a module of its own, with its `#[state]` and its `#[wit_resource]` structs;
the Orb's own items, such as a root `#[resource]` or a `#[hook]`, stay outside every service's
module.

The macro uses `std` by default. A freestanding guest uses `#![no_std]`, the `no_std` macro
option and `dlmalloc`; see the [macro guide](../crates/orb-macro/README.md). The `macros`
feature brings the `wit-bindgen` the generated bindings use, at the version whose rules the
macro follows, so a guest does not name it; it builds the procedural macro for the compiler and
adds no host runtime, Wasmtime or WIT parser to the guest binary.

## Declare an orb

```rust
use tembra::{Orb, Service};

fn greeting() -> Orb {
    let service = Service::new("greeting", |_| Ok(()))
        .method("hello", |_, _, name: String| async move {
            Ok(format!("Hello, {name}"))
        });
    Orb::new("greeting", 1).service(service)
}
```

`Service::new()` receives a synchronous declaration factory.
It can declare state and managed resources.
`method()` binds one callback for local and portable calls.
Its argument type must implement `DeserializeOwned`; its result must implement `Serialize`.
Local invocation still passes native values without serializing them.
`local_method()` accepts types without those portable traits and refuses every portable call
before entering the callback; use it for host-owned values such as streaming HTTP bodies.

`orb.declaration()` borrows its `core::Orb` metadata before installation. The `services`
list exposes each service's `name`, `methods` and optional canonical `signature`, so consumers
can check a required service and compare its declared signature with the expected contract.
Inspection does not install the Orb, execute factories or call methods; callbacks remain private.
Read descriptor values through an ordinary method call after installation. `api_version` is
the API contract version and remains separate from the consumer's distribution version.

## Execute and close

The application supplies a `LocalSpawn` executor, such as `LocalPool::spawner()`.
`Host::new()` does not start a runtime or worker thread.
Use `host.install()` to register orbs and `host.get()` to acquire an object reference.
Native `get()` returns before activation finishes; `ready().await` waits for it.
`get()` and `get_with_options()` are nonblocking: if the previous instance at the exact
service, key and principal is closing, they return `unavailable/disposing`.
Use `host.get_wait(service, key, principal, options).await` to wait for that instance's
physical close before acquiring again. `context.get_wait(service, key, options).await`
uses the caller's principal and releases the claim when its root ends. Cancellation or
root expiry stops the wait without interrupting cleanup. Other admission failures return
immediately, and admission requirements are checked again after the close. These methods
wait for address availability; call `ready().await` separately to await activation.
Compiled WIT instance selection uses this same waiting acquisition path.

Use `host.root()` to obtain a context.
`reference.call(&ctx, method, arguments)` waits for activation and invokes the method.
Calls check their argument and result types at native dispatch.
Release the reference, then run `host.close()` to completion on the executor.
Native asynchronous callback panics become structured `unavailable` callback errors;
other queued work can continue and shutdown still waits for physical settlement.

Failed host declarations release their scopes and resource names. Orb installation
publishes metadata before running factories, as in JavaScript. A failed orb factory
keeps its original error for later acquisitions; it never supplies a fallback environment.

## Examples

Run these from the repository root:

| Command                                            | Source                                                                    |
| -------------------------------------------------- | ------------------------------------------------------------------------- |
| `cargo run --locked -p tembra --example counter`   | [orb.rs](../examples/rust/orb.rs) and [host.rs](../examples/rust/host.rs) |
| `cargo run --locked -p tembra --example addresses` | [Shared and separate objects](../examples/rust/addresses.rs)              |
| `cargo run --locked -p tembra --example lifetime`  | [Resource reuse and cleanup](../examples/rust/lifetime.rs)                |
| `cargo run --locked -p tembra --example executor`  | [Application executor](../examples/rust/executor.rs)                      |

`just examples` runs these and the hook/composition examples below.

See [native declarations](../crates/runtime/src/orb.rs).

## Isolated orbs

Native Rust orbs are trusted application code. To run TypeScript or a compiled component in
WebAssembly, enable the optional backend and load a built `.wasm` artifact:

```toml
[dependencies]
tembra = { version = "0.3.0", features = ["wasm"] }
```

```rust,ignore
use tembra::wasm::{Engine, Install, Limits};

let engine = Engine::new(Limits::default())?
    .interpreter(&interpreter_bytes)? // only for TypeScript source orbs
    .filesystem("data", data_directory)?
    .network("outbound")?;
let orb = engine.load(&artifact_bytes, Install::default().requires(import, "provider", 1))?;
host.install(vec![orb])?;
```

`Engine::load` returns an ordinary `Orb`. It installs, reloads and closes like a native orb and can
call or provide services through the same kernel. Each loaded orb runs in its own Wasm Store.
See [Wasm orb execution](../crates/executor-wasm/README.md) and
[the mixed native/Wasm consumer example](../examples/rust/wasm.rs). It installs a native counter,
a source Orb and a compiled component in one host. Backend values are reexports of the same
implementation types; the facade adds no serialization, wrapper runtime or dispatch step. To write
a compiled orb in Rust without a WIT file, see
[the Rust orb example](../examples/rust-orb-service/README.md): `#[orb]` derives the
contract from a module and `cargo tembra build` packages the artifact. The module's types stay the
author's, with their own derives, and a state's `Default` supplies its initial value;
[the macro guide](../crates/orb-macro/README.md#moving-an-existing-orb-to-these-rules) lists the
steps for an Orb written before that. A service of such an orb
can own kernel-managed state with `#[state]`, validated by the state's own rule; see
[the Rust state example](../examples/rust-orb-state/README.md). Such an orb can also declare a hook
for other orbs to contribute to; see
[the Rust hook declaration example](../examples/rust-orb-hook-declaration/README.md). Its methods
can read the call's principal, the object's address and write to the host's log through the
kernel's context interface, see [the Rust context example](../examples/rust-orb-context/README.md),
and each service can choose the lifetime of its objects, see
[the Rust service lifetime example](../examples/rust-orb-service-lifetime/README.md), and give each
of them resources of their own, opened and closed with the object, see
[the Rust service resource example](../examples/rust-orb-service-resource/README.md). A service
can implement an interface of a shared WIT package instead of deriving one, see
[the Rust shared interface example](../examples/rust-orb-shared-interface/README.md), import
another orb's interface and call it, see
[the Rust import example](../examples/rust-orb-import/README.md), and hand out WIT resources to
other orbs, see [the Rust WIT resource example](../examples/rust-orb-wit-resource/README.md). The
same artifact runs in browsers through an adapter the application's build prepares from it, see
[browser preparation](tooling.md#prepare-a-compiled-orb-for-browsers).

Call `Install::deny_import("example:tools/search@1.0.0")` to load a source or compiled Orb
with that import denied. Pass the same artifact with revised installation options to
`Host::replace_permissions` to grant or revoke permissions. See
[denied imports](../crates/executor-wasm/README.md#denied-imports) for the guest-visible behavior.

## Orb distribution packages

The `wasm` feature also supports the [.orb ZIP format](typescript.md#orb-distribution-packages).
Read the package bytes and pass them to `Engine::load_package` with the same installation options
as `Engine::load`.

```rust,ignore
use tembra::wasm::{Engine, Install, Limits};

let engine = Engine::new(Limits::default())?.interpreter(&interpreter_bytes)?;
let install = || Install::default().requires("example:integrated/arithmetic@1.0.0", "arithmetic", 1);
host.install(vec![engine.load_package(&package_bytes, install())?])?;
host.reload(vec![engine.load_package(&revised_package_bytes, install())?], 5_000)
    .await?;
```

A source package includes a prepared JavaScript `bundle`, which dquickts executes directly.
A component package uses the native component executor and does not require the interpreter.
Use `OrbPackage::decode` to inspect the manifest and read any declared asset with `asset(path)`.
`OrbPackage::wit_files()` borrows the original bytes of the `.wit` files that `contract()` stages for resolution.
It yields paths relative to the directory of `wit.entry`, including sibling files and `deps/`.
When the manifest omits `wit`, the iterator is empty.

To load prepared TypeScript packages without shipping a separate Wasm file, enable
`embedded-interpreter` and configure the engine with the bundled interpreter:

```rust,ignore
let engine = Engine::new(Limits::default())?.embedded_interpreter()?;
host.install(vec![engine.load_package(&package_bytes, Install::default())?])?;
```

The bundled interpreter matches the npm engine assets for the same release. The feature is
disabled by default. Hosts can supply their own interpreter with `Engine::interpreter(bytes)`.

## Serve incoming HTTP

A compiled component can export the standard `wasi:http/handler@0.3.0` interface. The application
owns its listener, authentication and routing, then passes each request to the installed orb:

```rust,ignore
use std::rc::Rc;
use tembra::wasm::ingress::{handler_service, serve};

let reference = Rc::new(host.get(&handler_service("web"), vec!["main".into()], "authenticated-user")?);
reference.ready().await?;
let (response, settled) = serve(&host, "authenticated-user", reference, request).await?;
// Send the status, fields and streaming body with the application's HTTP server.
// The host's supplied executor must keep running while the response is consumed.
send_response(response).await?;
settled.await?;
```

`serve` returns the headers before the body ends. It owns a root on the host's existing executor,
so returning the response or dropping the completion observer does not expire the orb's authority
mid-stream. The body is `Send`; completion and cancellation stay on the host's thread.
`settled.cancel()` cancels the request; dropping its response body signals disconnect and closes
the incoming request body. `host.close()` waits for physical completion.

A handler-only orb needs no outgoing HTTP grant. Importing the outgoing client still requires
its own provider and origin grant. The handler is a host-local entrypoint; other orbs cannot
bind to its owned request/response resources through the portable value ABI.

One streaming request holds the revision's single callback slot. `Limits.timeout_ms` covers the
whole request, including its body; exceeding it quarantines that revision. A guest that ignores
all disconnect signals also remains bounded by that timeout. Source handlers use the same
standard handler contract. The SDK exposes its host-owned request entrypoint separately;
see [WASI coverage](../crates/executor-wasm/README.md#wasi-coverage) for platform qualification.

## Native composition and ownership

`Orb::create` declares one shared typed environment. Service factories read it with
`Declaration::orb::<T>()`; entered hook contributions and task operations can use
`Context::orb::<T>()`. Declare host resources with `Host::declare` before installing
orbs, then inject them with `Declaration::host_resource` or `Context::resource`.
All three scope levels use the same kernel resource programs and physical settlement.
`Host::ready().await` waits for host and orb openers after synchronous installation;
native hook participants also wait for their own orb scope before entering.
`Resource::version` reports the declared contract version.

`Declaration::get(service, key)` resolves the declaring orb's own services or its
explicit `Requirement::methods`, carrying the required API version and method set.
It records ownership and readiness edges before provider activation and rejects cycles.
Scope cleanup releases the claim after resource closers finish; dependency calls from a
cleanup context remain subject to kernel admission. `Context::get` instead returns a
root-owned claim, revoked when the root ends even if its Rust handle is retained.
`Host::get_with_options` exposes independent acquisition with `AcquisitionOptions`.
`Service::access` applies principal-specific method restrictions to
acquisitions. References expose `status()` and retain normal deterministic `release` and
`Drop` behavior. Policy errors reject acquisition or revoke methods on existing claims.

`Reference::call` moves typed native Rust values without
serializing them and does not require extra serialization traits. `call_portable` always
uses the provider's portable entrypoint, whatever its language or isolation, so a typed
native provider receives the same encoded arguments as a dynamic caller. Its arguments are
serializable values or a `tembra::portable::Payload`. Its results are deserializable values,
which refuse host capabilities, or a type that implements `FromPayload`. It preserves the
original root, frame, principal and code version.

## Owned WIT resources

Compiled Orbs installed with `Engine::load` can return a resource as the complete result and
borrow that resource as a method's implicit `self`. For example, this WIT interface:

```wit
interface sessions {
  resource session {
    constructor(seed: u64);
    add: func(n: u64) -> u64;
  }
}
```

After acquiring the compiled interface as `sessions`, native Rust uses a typed owned handle:

```rust
use futures::FutureExt;
use tembra::portable::Owned;

let session: Owned = host.root("alice", move |context| async move {
    sessions.call_portable(&context, "[constructor]session", (4_u64,)).await
}.boxed_local()).await?;

let total: u64 = host.root("alice", move |context| async move {
    let total = session.call_portable(&context, "[method]session.add", (2_u64,)).await?;
    drop(session);
    Ok(total)
}.boxed_local()).await?;
```

Each construction creates a separate guest instance. `Owned` preserves the originating
reference's API, method and view restrictions; it can outlive that reference and its root.
Method calls still enter ordinary kernel admission. Its implicit borrow stays physically
pinned until the call settles, even if the caller abandons its result. Dropping `Owned`
requests destruction on the issuing Store's worker. Handles are neither cloneable nor
serializable, and a numeric value cannot stand in for one.

For decoder or session identity, declare a typed resource factory such as
`open-keyed: func(key: tuple<string, string>, seed: u64) -> own<session>` and keep that key in
the resource's state. The caller chooses it on each open; a resource method can return it.
Equal keys still create independent instances. These keys do not select or deduplicate kernel
objects: plain compiled WIT imports still bind the provider's `main` object. Each method keeps
the originating claim's admission restrictions and uses the current call's root authority.
To select kernel objects by key, use a [typed reference view](tooling.md#keyed-dependency-references).
Its resource is a local handle to a root-owned service claim, with different ownership from
these provider-created resources.

One compiled revision owns one Store and serves one callback at a time, across all its
sessions. A suspended method on one session therefore queues a call on another session of that
revision. Guest drops are released after the importing callback settles; dropping a resource
inside a long callback does not synchronously run its destructor in the provider.

A guest resource belongs to its exporter revision. Reload does not recreate it in the new
Store; stale methods return `Gone/resource`. Environment release and host close drain the
issuing Store's remaining handles. `Engine::resources()` counts entries still held in those
tables; `Engine::instances()` counts live Stores. A removed entry may still be completing
its destructor.

A native Orb exports resources over the same transport, and its callers, native or compiled,
hold them as they hold a compiled exporter's. A Rust type implementing `portable::Issuable`
names the WIT resource type its values are issued as. The exporter serves each function of the
interface under its WIT name and with the interface's signature: a function that issues a resource
or reads its `self` with `Service::payload_method`, and a function taking and returning data only
with `Service::method` or `Service::method_with`, as a compiled exporter serves its own.
`Payload::issue` issues a value into the result and returns the `Slot` to place wherever the
result's data names the resource: alone, or in a record, a list, a tuple, an option, a variant
or a result. `Payload::receiver::<T>()` takes a method's implicit `self` as a `Receiver<T>`, whose
`with` reads the value:

```rust
use serde_json::{Value, json};
use std::cell::Cell;
use tembra::portable::{Issuable, Nominal, Payload};

struct Session {
    total: Cell<u64>,
}

impl Issuable for Session {
    fn nominal() -> Nominal {
        Nominal { interface: "example:sessions/sessions@1.0.0".into(), name: "session".into() }
    }
}

/// The arguments of a call, read from the boundary's JSON array.
fn arguments<A: serde::de::DeserializeOwned>(payload: Payload) -> tembra::Result<A> {
    serde_json::from_value(payload.into_data()?)
        .map_err(|error| tembra::Error::invalid(tembra::core::Reason::Arguments, error.to_string()))
}

let service = Service::new(name, |_| Ok(()))
    .signature(signature)
    .payload_method("[constructor]session", |_, _, payload: Payload| async move {
        let (seed,): (u64,) = arguments(payload)?;
        let mut result = Payload::data(Value::Null);
        let session = result.issue(Session { total: Cell::new(seed) });
        result.encode(session)
    })
    .payload_method("[method]session.add", |_, _, mut payload: Payload| async move {
        let session = payload.receiver::<Session>()?;
        let (n,): (u64,) = arguments(payload)?;
        let total = session.with(|session| {
            session.total.set(session.total.get() + n);
            session.total.get()
        })?;
        Ok(Payload::data(json!(total)))
    });
```

A `self` of another resource type is refused as `Forbidden/resource`, one of another object or of
a retired revision as `Gone/resource`, and a method called without one as `Invalid/resource`. A
function without `self` refuses one lent to it as a compiled exporter's does: `Invalid/resource`
when it issues a resource, as `Payload::into_data` refuses it, and `Invalid/local_value` when it
takes and returns data only, as `method` and `method_with` refuse it. The receiver reads the
value across the call's awaits, since the call pins it, but cannot keep it alive beyond the call.
A method that borrows its `self` across its awaits, as an `async` method does, takes it with
`Receiver::guard`: the guard reads as the value, a `&Session` here, and keeps it alive while the
method holds it, until the call ends, also when the issuing object is reloaded meanwhile. The
value belongs to the object version that issued it, as a guest instance belongs to its Store: it
closes, running its `Drop`, once with its last owner, or when that object is reloaded or released
or the host closes, whatever handles remain; held by a method, it closes once that call ends. A
later call through a remaining handle answers as for a compiled exporter: `Gone/resource` after a
reload, `Gone/object` once the object is released, and `Cancelled/root` from a root the close
cancelled.

This transport covers compiled and native exporters with native or compiled callers through
the Rust facade. Source Orbs and the Node/mobile JSON ports refuse inter-Orb resource contracts until
their capability carriers are implemented. Compiled callers use ordinary generated WIT bindings
for owned results nested in records, lists, tuples, simple options, variants and results. Native
executor adapters receive the same data shape and its separately owned attachments through
`portable::Delivered`; no numeric value grants authority. Refused or undelivered batches close
all owners. Owned arguments move those same claims through supported containers. A native
exporter uses `Payload::take_arguments` and `Payload::receive::<T>` to redeem a moved value only
at its original issuing object. Native macro clients take the generated resource handles by value;
the authored provider takes its original resource struct. Explicit borrows and general futures
remain unsupported. Generated TypeScript clients can use the same owners through the Rust server's
[RPC transport](rpc-resources.md). Byte streams have a separate linear attachment described below.

## Portable byte streams

Remote callers use [RPC byte streams](communication.md#rpc-byte-streams) for the same WIT result
shape. Native RPC producers supply portable chunks of up to 64 KiB.

A compiled or source Orb installed with `Engine::load` can return bytes to a native Rust
caller without buffering the full body, when its async freestanding export's complete WIT
result is `stream<u8>`:

```rust,ignore
use futures::{FutureExt, StreamExt};
use tembra::portable::ByteStream;

host.root("alice", move |context| async move {
    let mut stream: ByteStream = frames
        .call_portable(&context, "frames", (64_u32, 16_384_u32, 0_u32))
        .await?;
    while let Some(chunk) = stream.next().await {
        consume(chunk?).await?;
    }
    stream.close().await?;
    Ok(())
}.boxed_local()).await?;
```

The end arrives while the producer still runs under its original admitted call. The executor
uses a 64 KiB pipe and applies backpressure. `ByteStream` is neither cloneable nor serializable;
its receiving root owns the right to read it. Ending or cancelling that root closes the end
and refuses further reads. Keep the root alive while consuming it; use `Host::spawn_root` for
a consumer that must outlive its initial caller.

Dropping the end asks the producer to stop once. `close().await` additionally waits for the
producer callback and its admitted Orb-import calls to settle physically. A trusted native
callee that ignores cancellation can keep this close pending until it returns; the guest's
callback deadline does not bound that native work. Hooks and other asynchronous host requests
retain their ordinary abandonment behavior.
The executor reports clean EOF only after the producing call succeeds; a trap after
the last byte is still an error. `Host::close` waits for physical settlement even if the
consumer abandons its result.

Source methods return `writeChunks(chunks)` from `@syntropika/tembra-sdk`, an
`AsyncIterable<number>`, or a `Uint8Array`. They use the existing bounded stream writer;
bytes cross as binary chunks. Through the native Rust facade, source Orbs can also import
these streams from native Rust, compiled components and other source Orbs. The source
consumer uses `readChunks(stream)` from the same SDK, or iterates bytes with `for await`.
It can forward a reader by returning `writeChunks(readChunks(stream))`. A domain stream
does not require a WASI import or grant. The Node, browser and mobile executor data ports
require data-only contracts. Node and browser applications can receive domain byte streams as
clients of the Rust RPC server.

The whole source stream runs within one callback and shares its fuel and wall-time limits.
Expiry quarantines the producing revision. Prefer `writeChunks` over per-byte generation for
large bodies. The revision serves no other callback until production ends. After the reader
closes, the producer's asynchronous iterator cleanup cannot rely on starting new host operations.

Source and compiled Orbs can import that same async `stream<u8>` signature from a compiled,
source or native provider. The host pumps bytes into the importing Store with bounded
backpressure and at most 16 outstanding stream imports per callback, until their readers close
or that callback ends.
A compiled producer contributes at most 64 KiB in its pipe, 64 KiB in the pump's current chunk
and 64 KiB in the importer pipe. A trusted native `ByteSource` controls its own chunk size;
Tembra bounds the importer pipe, but does not split or bound that source's allocation.
Consume an imported reader within the callback
that received it; returning from that callback closes it, even if guest state retains it.
Each revision serves one callback at a time, so consume a stream before opening
another against that same producer revision.

When a source or compiled callback abandons a pending Orb import, the executor cancels that
issued call and normally joins it before the callback settles. Cancellation also reaches its
descendants, without cancelling sibling calls or their root. An import abandoned before its
provider starts need not create a resource at all. If the caller itself is cancelled or the
Store is retired, its callback stops joining; outstanding calls remain signalled and counted
until they finish. `Host::close` still waits for them.

Native Rust callers can control one invocation explicitly with `Reference::issue_portable`
or `Owned::issue_portable`. These return an `IssuedCall` and a future for the logical result.
`IssuedCall::cancel()` signals that invocation and its descendants;
`IssuedCall::settled().await` waits for its physical completion. Inside an entered invocation,
`Context::signal()` observes that call's cancellation as well as its root's cancellation.

A plain WIT `stream<u8>` has no error payload. A compiled consumer sees end/drop on producer
failure; the host retains the cause and quarantines a trapped producer. The number of bytes
delivered before failure can vary with scheduling. EOF alone therefore does not prove success
for an imported stream. Model any required completion result explicitly in the application
contract; this profile does not yet admit general WIT futures.

The byte stream profile requires a whole async freestanding result with `u8` elements.
WASI HTTP body streams use their standard resources and host transport instead.

## Typed hooks

Declare a shared `Hook<A, R>` descriptor with `Hook::series`, `Hook::waterfall`,
`Hook::waterfall_until` or `Hook::bail`. Attach it with `Orb::hook`, and bind its handle
during an orb or service factory using `Declaration::hook(&descriptor)`. Only the declaring orb
can bind that hook. Register participants with `Orb::contribute(target, &descriptor, priority, handle)`;
external targets must be declared in `requires`, including the hook name and API version.
Native contracts with incompatible argument/result types are rejected before installation.

| Composition                     | Participant result | Run result                     | Empty plan     |
| ------------------------------- | ------------------ | ------------------------------ | -------------- |
| `Hook::<A, ()>::series`         | `()`               | `()`                           | `()`           |
| `Hook::<A, A>::waterfall`       | `A`                | `A`                            | Original input |
| `Hook::<A, A>::waterfall_until` | `A`                | First terminal or final result | Original input |
| `Hook::<A, Option<R>>::bail`    | `Option<R>`        | First `Some`                   | `None`         |

Plans run in ascending priority, then shared registration order. Series supplies the
same input to each participant; waterfall passes each result forward; bail stops at the
first decision. Series and bail require `A: Clone`; choose `Rc`-backed application data
when shared identity matters. Every composition stops on error.

`waterfall_until(name, should_stop)` checks the initial input and each successful accumulated
result. The first value accepted by the predicate returns unchanged, and later participants do
not run. This lets one contributor transform arguments and a later contributor block the operation
without requiring subsequent contributors to preserve that block:

```rust
use tembra::Hook;

#[derive(serde::Serialize, serde::Deserialize)]
enum Decision {
    Continue { arguments: String },
    Block { reason: String },
}

let before_call = Hook::<Decision, Decision>::waterfall_until("before_call", |decision| {
    matches!(decision, Decision::Block { .. })
});
```

An empty plan returns the input, and terminal input invokes no contributor. Contributor errors
propagate as errors; earlier external effects are not rolled back. Represent an ordinary terminal
decision in the result type. The predicate does not alter cancellation or object ownership.

Local Rust participants receive native values. The kernel selects a plan from the caller's pinned version and admits every contribution
under its own orb. The whole run also retains the declaring scope. Dropping the wait,
releasing a reference or requesting cancellation does not finish an active callback.
Keep the supplied executor running through shutdown.

Run `cargo run --locked -p tembra --example hooks` for a complete example.

### Owner-bound observation

A bound `HookHandle<A, ()>` can `observe(&source, payload)` once on behalf of its original physical
invocation. This uses the same plan, ordering and dispatch as ordinary hooks.
The payload is application-defined; Tembra imposes no execution-outcome type. `run` remains the
ordinary repeatable operation. `observe` provides a separate owner-bound admission that remains
possible after the original operation was cancelled or its logical waiter ended.

```rust,ignore
let primary = execute(&ctx).await;
let payload = describe(&primary);
let observer_result = finished.observe(&ctx, payload).await;
report_observer_result(observer_result);
primary
```

The declaring orb must match the source invocation. An object-bound handle also requires its exact
object; an orb-bound handle retains the actual source object. A bare root, settled source, foreign
owner, observer or observer-dependent call cannot issue this admission. One successful admission
consumes the source invocation's allowance across all its hook handles, even for an empty plan or
participant failure. Validation refusal does not consume it. Original calls remain cancelled or
expired. Keep the physical callback alive and await observation before returning; its logically
cancelled caller need not wait for physical completion.

Observation uses the original principal and exact version with an empty metadata frame. Carry
correlation in the payload. Old frames and storage authority are not restored. Closing or retired
owners and version gates can refuse observation; no newer plan is substituted. Consumer policy
keeps observer errors separate from the primary result and never treats them as replay permission.

Exact source-scope anchors retain the original owner through all still-owned physical descendants.
Dependent calls temporarily retain their own scopes. Once a dependent call has finished, releasing
its reference and cleaning its scope do not cancel the remaining observation. Cleanup of the actual
source owner or an active dependent call cancels relevant observation and waits for settlement.
Cancellation is cooperative, so an uncooperative observer can delay cleanup. Historical root visits
remain version/gate bookkeeping and do not define observation ownership.

Rust and the JavaScript bound hook's `observe(source, payload)` use the same kernel admission and
ownership indexes. See [decisions](decisions.md) and [runtime contracts](contracts.md). This interface
adds no arbitrary callback operation on `Context` and no separate consumer lifecycle manager.

Dependent calls inside observation additionally require exact registered orb/object scopes and
their registered ancestors to exist and remain open. A missing scope returns `gone/scope`; a
closing scope or ancestor returns `conflict/scope_closed`. Ordinary calls keep their existing
admission rules. This allows cleanup to account for every admitted observation call.

## Cancellation, tasks and events

`Context::signal()` exposes cooperative root cancellation, including shared-adapter
cancellation and host shutdown. Its `is_cancelled`, `check` and `cancelled().await`
operations use the same signal mechanism as `ResourceSignal`. Checking a context still
rejects expired invocation authority independently of cancellation observation.

Use `Context::with_deadline` to derive an absolute monotonic deadline. A descendant
inherits the earlier deadline, including an isolated callback's default deadline.
`Context::deadline` reads it. When a callback has no deadline at Store admission, the
executor applies `Limits::timeout_ms` (30 seconds by default). The runtime preserves
a confirmed callback value through settlement. When an interrupted callback ends
without a value, the first interruption determines its error. Expiry reports
`expired/deadline`. Explicit cancellation reports `cancelled` with its cause.

`Reference::ready_with_context` waits for shared factory completion under the same
deadline and cancellation. The wait can end while the factory remains active.
`Context::get` can acquire a reference while its factory is still loading.

The native WASI HTTP transport connects within the callback deadline and defaults to
a five-minute limit while awaiting response data. Configure the idle limit with
`Engine::http_idle_timeout`. Guest connection timeouts apply only to connection setup. Shorter
guest read timeouts, including zero, take precedence over the host idle limit. The first-byte
budget covers the response headers and the first body byte. The between-bytes budget applies to
subsequent body reads.

`Declaration::task` starts a callback after scope activation. `TaskScope::signal`
observes task cancellation; `TaskScope::root` issues a managed owner operation under
the current published version, matching the kernel's task-root policy. Task ownership
continues until physical callback settlement. These are in-memory lifecycle tasks.

Adapt a local producer using `EventSource::new`. Its subscription
callback receives an `EventHandler<T>` and returns a detach callback. Register it with
`Declaration::on(name, source, options, handler)`. `EventOptions` defaults to 64 pending
values and can set pending count, an explicit byte-sizing function and byte limit, or
latest-value coalescing. The kernel owns queue admission and payload release. A handler
receives the declaring owner's principal and an admitted invocation. Queue overflow
stops admissions and detaches the source; handler errors are reported through
`Host::errors`. Delivery acknowledgement and resource cleanup wait for physical handler
settlement. Sources must support synchronous detachment, including detachment during a
subscription callback.

## Reactive state and deadlines

`State::readable` exposes immutable snapshots to the state owner.
`Reference::state::<T>()` observes a service's WIT state as a `Readable<T>`, where `T: WitState`.
It reads from native and compiled providers. A Rust type that matches the stored value can
read the same `Rc<T>`. Other Rust types decode the canonical WIT value through `WitState`.
`Readable::select` caches projections and uses `PartialEq` to retain equal results.
`subscribe` delivers the current value immediately and returns an `Observation` that
detaches on drop. A reference-bound view becomes invalid and all its observations stop
when the reference is released. Keep the handle for as long as observation is desired.

`subscribe_with_error` supplies a callback for failures while reading later snapshots and
selections. The value callback skips failed reads. The next valid value is delivered even
if it equals the last delivered value. The host records notification failures. Adopted state
remains available to other observers.

Generated Rust `#[state]` declarations use a per-service WIT schema for initialization,
reads, updates and reload validation. They need `Default`, but do not require author
`Serialize`, `Deserialize`, `Clone` or `PartialEq` implementations. Serde attributes such as
`rename`, `flatten` and enum tagging leave this schema unchanged. Rust snapshots
preserve exact 64-bit integers. JavaScript snapshots and RPC clients receive
`bigint` values at the corresponding WIT positions. Numeric strings remain strings, including
inside nested records and lists. An absent option is `null` in portable snapshots.

The state root must be a struct with named fields. Fields can contain portable scalars,
strings, lists, options, results, tuples, local records, enums and variants. Records, enums,
variants and flags from plain, keyed or types-only imports can also be fields. All reachable
types must carry data only. Use fixed-width integers for counts, lists of pairs for maps,
and an enum for nested options. See the [complete shape limits](../crates/orb-macro/README.md#kernel-managed-state).
Floating-point state must be finite. Stored negative zero becomes positive zero.

The kernel checks the object's identity and revision before adopting a candidate. A cancelled
update returns an error. A stale plain update returns the retained value. The kernel never
replays the change function. The generated guest can cache a snapshot and send changed fields
or root-list elements. The shared contract checks patch shapes and the author checks the
candidate with its rule.

A reload requires the same structural state schema and version, then decodes and validates the
retained value again. State schema changes require migrating retained data explicitly.
See [native state declarations](state.md#declare-wit-state-natively) for input-based
initialization, owner task updates and hand-written services. See [migration from 0.10.1](state.md#migrate-from-0101)
for the changed APIs.

The native host drives kernel clock ticks and keeps one timer for the next deadline,
including idle/linger expiry. `Host::with_clock` permits a supplied monotonic `Clock`
and wait implementation. The default uses monotonic system time and `futures-timer`;
it does not require Tokio. Custom clocks can override `Clock::now` for fractional milliseconds;
`Clock::now_ms` remains the integer deadline interface. Manual kernel ticks resynchronize
the native clock origin, so subsequent native operations never move time backwards.

Run `cargo run --locked -p tembra --example composition` for managed dependencies,
shared orb data and an owner-bound state selection.

## Capability boundary

| Capability                                                          | Native facade status                                                                                                                                                                                                   |
| ------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Typed hooks, including `waterfall_until`                            | Implemented in the standard host                                                                                                                                                                                       |
| Managed service dependencies and root-owned acquisitions            | Implemented with kernel ownership and readiness edges                                                                                                                                                                  |
| Root/task/resource cancellation and physical shutdown               | Implemented                                                                                                                                                                                                            |
| Typed managed events and bounded queues                             | Implemented in the standard host                                                                                                                                                                                       |
| Native state reads, cached selections and reference-bound observers | Implemented; Rust `PartialEq` replaces JavaScript `Object.is`                                                                                                                                                          |
| Scope-owned tasks and host/orb/object resources                     | Implemented; typed resource handles provide native injection                                                                                                                                                           |
| Acquisition version/method requirements and access policy           | Implemented in the standard host                                                                                                                                                                                       |
| Idle/linger and lifecycle deadlines                                 | Driven by the native clock/timer adapter                                                                                                                                                                               |
| Foreign service calls preserving an entered context                 | Explicit `call_portable`; local `call` keeps its original trait requirements                                                                                                                                           |
| Synchronous Rust views of Wasm-owned state                          | Not exposed; foreign data can be returned through portable methods                                                                                                                                                     |
| Arbitrary hook policies, including parallel and middleware          | Available to trusted TypeScript orbs; the native authoring surface supplies the four typed compositions above                                                                                                          |
| TypeScript and compiled Wasm orbs                                   | Loaded through `tembra::wasm` as ordinary `Orb` values                                                                                                                                                                 |
| Native replacement                                                  | `Host::reload` accepts new native or loaded Wasm declarations. `Host::remove` withdraws named Orbs through the same kernel transaction. State migration and exclusive replacement resources remain outside this facade |
| RPC, multi-host routing, bundling and loading                       | Separate infrastructure; unchanged by native authoring support                                                                                                                                                         |

Hook behavior tests live in `crates/tembra/tests/` (`hooks.rs`, `waterfall_until.rs`,
`hook_observation.rs` and `hook_observation_regression.rs`). Other facade tests cover composition,
events, reactive state and clocks. They exercise public interfaces against the actual kernel,
including active work during closure.
