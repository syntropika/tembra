# tembra-orb-macro

`#[orb]` declares a compiled Orb from a Rust module. The module is the contract: the macro derives
the WIT from it and generates the bindings, so an author writes neither a `.wit` file nor a build
script. [`cargo tembra build`](../cargo-tembra/README.md) compiles the crate, reads the contract the
macro embedded in the component and packages the artifact. The
[service example](../../examples/rust-orb-service/README.md) shows the whole path; the
[hook contribution example](../../examples/rust-orb-hook-contribution/README.md) adds a
contribution to another Orb's hook and keeps its counts in a resource of the Orb's root; the
[hook declaration example](../../examples/rust-orb-hook-declaration/README.md) declares a hook; the
[state example](../../examples/rust-orb-state/README.md) gives a service kernel-managed state.

```rust
#[tembra::orb(package = "example:greeter@1.0.0")]
mod greeter {
    /// The service's module: the service and what belongs to it.
    pub mod greeting {
        /// Counts over a text.
        pub struct Stats {
            pub words: u32,
            pub chars: u32,
        }

        /// The service: a unit struct marked #[service], with an impl block of public functions.
        #[service]
        pub struct Greeting;

        impl Greeting {
            /// Greet by name.
            pub fn hello(name: String) -> String {
                format!("Hello, {name}!")
            }

            /// Words and characters of a text.
            pub fn measure(text: String) -> Stats {
                Stats { words: text.split_whitespace().count() as u32, chars: text.chars().count() as u32 }
            }
        }
    }
}
```

Each service lives in an inline module of its own, with its `impl`, its state, its WIT
resources and the resources of its objects; what lies outside every service's module belongs to
the Orb, see [organizing the module in sub-modules](#organizing-the-module-in-sub-modules).

The public Rust facade re-exports this macro. A guest enables only the authoring entry point,
without linking the application's host runtime:

```toml
[dependencies]
tembra = { version = "0.3.0", default-features = false, features = ["macros"] }
```

The feature brings the `wit-bindgen` the generated bindings use, pinned to the version whose
rules the macro follows, so a guest does not name it; its `async` feature serves the bindings of
a `pub async fn`, of an import by key, whose `get` is asynchronous, and of a WASI interface that
waits.

A guest that depends on the facade under another name gives that name with `crate` on the
attribute, as serde's and tokio's attributes do; without it, the generated code reaches the facade
as `::tembra`. With

```toml
[dependencies]
sdk = { package = "tembra", version = "0.3.0", default-features = false, features = ["macros"] }
```

the module is marked `#[sdk::orb(package = "example:greeter@1.0.0", crate = "sdk")]`. The value is
the name as the guest's code writes it, a Rust identifier: `my_sdk` for a dependency named
`my-sdk`. The macro refuses another value at the literal.

The crate of a native-only module, see [using the Orb natively](#using-the-orb-natively), also
depends on `tembra` with `host` on native targets: its own code names the runtime.

## Canonical package inputs and build outputs

`wit = "path"` reads one package directory and its `deps/`. When capabilities own their
packages separately, pass their canonical paths together:

```rust,ignore
#[tembra::orb(
    package = "example:session@1.0.0",
    wit = ["../models/wit", "../metadata/wit", "../tools/wit", "../context/wit"],
    contract = env!("OUT_DIR"),
    import = "example:model-agent/agent@1.0.0"
)]
mod session {
    // Services use the imported interface's types directly.
}
```

Each list entry names a text `.wit` file or a package directory. Directory entries also read
one local `deps/` level. Paths are relative to `Cargo.toml`; absolute paths work too. The
resolver orders dependencies by package identity and version, independently of list order.
The same canonical file reached twice is read once. Two different sources defining one package,
missing dependencies and dependency cycles fail expansion. Standard packages come from Tembra;
a local standard file must match its bundled contract. Encoded WIT dependencies remain supported
by the single-directory form; the canonical input list accepts text packages.

The macro resolves and embeds the canonical closure in memory. It does not create schema copies
or a staged `deps/` tree. Both native bindings and component bindings use that closure, and Cargo
tracks the canonical source files. The emitted contract includes the complete consumed interfaces,
including functions this consumer does not call.

`contract = "path"` selects an exact output directory relative to the manifest. Alternatively,
`contract = env!("OUT_DIR")` uses Cargo's build output directory; the package must have a build
script so Cargo supplies `OUT_DIR`. An empty build script is sufficient. Any other named build
environment variable is supported with the same `env!` syntax. An unset variable is a compile
error. This follows relocated Cargo target directories without embedding their paths in the
component manifest. Without `contract`, ordinary Cargo builds write `contract/` beside the
manifest. Only the primary package's library writes a contract; dependencies and other targets
keep the existing emission rules.

Add `ts_client = "browser/clients"` to write typed TypeScript host clients during the same Cargo
build. Both paths are relative to the Orb's `Cargo.toml`:

```rust,ignore
#[tembra::orb(
    package = "example:notes@1.0.0",
    contract = "contract/notes",
    ts_client = "browser/clients",
)]
```

The macro uses the same resolved WIT for both outputs and the service ABI signatures. This works
for interfaces derived from Rust and interfaces implemented from supplied WIT. Client generation
runs in Rust for native and Wasm builds. Setting `ts_client` requires at least one callable host
interface. The client files follow the contract's target rules,
including the library-example limitation described in the generated code section. See
[typed clients for host applications](../../docs/tooling.md#typed-clients-for-host-applications)
for the generated API.

Build tooling can set `TEMBRA_CONTRACT_DIR` to override the attribute and the source default.
`cargo tembra build --out <dir>` uses that override and writes the macro contract directly beside
the packaged artifacts. It does not create a source contract mirror. Output environment values
participate in Cargo's dependency tracking. The standard `client({ wit, world, out })` generator
can consume the emitted `.wit` file directly, including a path under Cargo's output directory.

## Standard library and freestanding guests

A guest uses Rust's standard library by default. The macro leaves its allocator and panic handler
to `std`, so the ordinary `String`, `Vec` and `format!` prelude works without `dlmalloc`. This also
allows dependencies that need `std`; a `wasm32-unknown-unknown` build still has that target's usual
limits on operating-system I/O, networking and threads. Linking `std` does not grant host access.

For a freestanding guest, opt in explicitly on both the crate and the Orb:

```rust
#![cfg_attr(target_arch = "wasm32", no_std)]
extern crate alloc;

#[tembra::orb(package = "example:greeter@1.0.0", no_std)]
mod greeter {
    pub mod greeting {
        use alloc::string::String;

        #[service]
        pub struct Greeting;

        impl Greeting {
            pub fn hello(name: String) -> String { name }
        }
    }
}
```

That guest additionally lists `dlmalloc` with its `global` feature. The macro emits its allocator and trapping
panic handler only for the Wasm target; a host `cargo check` continues to use `std`. When the
facade gets a feature that links `std`, `host` or `contracts`, std's panic handler serves in place of the macro's. The `no_std`
option selects runtime ownership and does not change the WIT contract. A procedural attribute
cannot inspect the crate's `#![no_std]`, so the two declarations must agree. `cargo tembra new`
starts with this explicit freestanding mode.

## What the macro reads

| In the module                                                                           | In the WIT                                                                                                                                                           |
| --------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| the module name                                                                         | the `world`                                                                                                                                                          |
| `package = "..."` on the attribute                                                      | `package ns:name@version;`                                                                                                                                           |
| `wit = "dir"` on the attribute                                                          | the directory with the WIT packages the Orb consumes, relative to the crate                                                                                          |
| `context` on the attribute                                                              | `import tembra:guest/context` in the world: the call's principal and cancellation, the object's address, the log                                                     |
| a unit struct with `#[service]` and an `impl` block of `pub fn`, in a module of its own | an exported `interface`, in kebab-case                                                                                                                               |
| `#[service("ns:name/interface@version")]` on a unit struct                              | `export` of that interface of a consumed package, implemented by the `impl` block                                                                                    |
| `#[service(lifetime = host)]` or `#[service(linger_ms = n)]`                            | nothing in the WIT: the ownership policy of the service's objects, in the manifest                                                                                   |
| `import = "ns:name/interface@version"` on the attribute                                 | `import` of that interface of a consumed package, bound to a provider at installation                                                                                |
| `import = "wasi:name/interface@0.3.0"` on the attribute                                 | `import` of that interface of a WASI package bundled with `tembra-contracts`, granted at installation                                                                |
| `import("ns:name/interface@version", keyed)` on the attribute                           | `import` of a view of that interface, `interface-ref` in the package: a resource with the interface's functions as methods, and `get`, selecting an object by key    |
| a struct with `#[wit_resource]` and an `impl` block of `pub fn`                         | a `resource` of the interface of the service whose module holds it: the `#[constructor]` function its constructor, the `&self` functions its methods                 |
| a `#[wit_resource]` struct or an imported `iface::Name` as a parameter                  | an owned handle, `own<t>`, which the call takes from its caller; an imported interface's resource is `use`d from it                                                  |
| a consumed interface's type named through its module, `greeting::Entry`                 | `use` of that type from its interface, in the derived interface naming it: the consumed package's type, which the bindings and the author's code share               |
| each `pub fn` without `self`                                                            | a `func`; name and parameters in kebab-case                                                                                                                          |
| a struct with named fields, when a service method uses it                               | a `record`; the struct stays the author's, converted to and from the bindings' type at the boundary                                                                  |
| an enum, when a service method uses it                                                  | an `enum` when every variant is empty, otherwise a `variant`; the enum stays the author's, converted to and from the bindings' type at the boundary                  |
| a case with named fields, `Refused { reason: String }`, of such an enum                 | a `record` of its own, `<enum>-<case>`, the case's payload; the enum stays the author's, converted to and from the bindings' type, and so does every type holding it |
| `i32`, `u32`, `String`, `Vec<T>`, `Option<T>`, `Result<T, E>`, tuples                   | `s32`, `u32`, `string`, `list<T>`, `option<T>`, `result<T, E>`, `tuple<...>`                                                                                         |
| free JSON, `serde_json::Value`, by that path                                            | a `string` that holds its JSON text, written and read at the boundary; a type holding it stays the author's, converted to and from the bindings' type                |
| a newtype, a tuple struct of one field, `struct Id(String)`                             | its field's type, `string`: the struct stays the author's, written as its field, read back through `From`, natively `TryFrom`; a type holding it stays the author's  |
| a free `pub fn` with `#[hook("ns:name/hook@version", priority = n)]`                    | `import` and `export` of that hook interface in the world: a contribution                                                                                            |
| a unit struct with `#[hook("ns:name/hook@version", composition = c)]`                   | `import` and `export` of that hook interface in the world: a declaration                                                                                             |
| a unit struct with `#[hook(composition = c, input = Type)]`                             | a hook `interface` of the package under the struct's name, its callback `apply` and the types the input reaches, imported and exported by the world: a declaration   |
| a struct with named fields and `#[state(version = n)]` in a service's module            | a typed `state-<service>` import and `state-<service>-init` export, with named state data and uses of shared WIT types                                               |
| a struct with `#[resource(version = n)]` and a function marked `#[open]`                | `import tembra:guest/resources` and `export tembra:guest/resources-init` in the world; in a service's module, `export tembra:guest/service-resources-init` instead   |
| `#[validate]` on a `fn(&self) -> Result<(), String>` of a `#[state]` struct             | the typed initializer's `validate` callback; the author's rule runs on initialization, updates and reload                                                            |
| `#[derive(..)]` on a struct or an enum that enters the WIT                              | nothing in the WIT: the type stays the author's, with its derives, attributes and impls as written                                                                   |
| `#[close]` on a `fn(self)` of a `#[resource]` struct                                    | nothing in the WIT: run by the kernel at teardown, or when the object owning the resource goes                                                                       |
| an inline `mod`                                                                         | nothing of its own: a service's module holds the service and what belongs to it, any other module holds items of the Orb or of the service above it                  |
| `///` comments and `/** */` blocks                                                      | `///` comments in the WIT, one per line                                                                                                                              |

Nothing is exported by accident. A service is a unit struct marked `#[service]`, in a module of
its own; the `pub fn` of its `impl` blocks are its methods, private functions stay private. A struct or enum enters the public service WIT only
when a service method, a WIT resource's function or a hook's input uses it, directly or through the
fields of another type that enters. A state contributes a WIT schema that reuses public data definitions. The other types of the
module, and unit structs without the marker, remain ordinary Rust, whatever they hold: only a type
that enters the WIT needs a WIT spelling for its fields and cases, so an array field or a case with
two unnamed payloads is a compile error there and nowhere else.

Every type of the module stays the author's, with the derives, attributes and impls its author
writes, whether it enters the WIT or not: the macro adds no derive to it, and carries none onto the
bindings' types. A state's `Default` is the author's too; state encoding needs no Serde,
`Clone` or `PartialEq` implementation on author types (see [kernel-managed state](#kernel-managed-state)).

A type that enters the WIT is declared inside the Orb module, written inline, and named as rustc
names it there: by the module that declares it, a path through the Orb's modules, a `use` by name,
or an alias that is only a path (see [organizing the module in
sub-modules](#organizing-the-module-in-sub-modules)). The only other names are a consumed
interface's type named through its module, `greeting::Entry`, or by a `use` of it, and free JSON,
`serde_json::Value`. A glob import, a `crate::` path, an alias that is more than a path, a type
declared outside the Orb module and a name the module neither declares nor imports are compile
errors that say how to write the name. A contract that falls outside these rules is written in WIT
by hand and implemented with `#[service("ns:pkg/iface@version")]` or
`#[hook("ns:pkg/hook@version", composition = c)]`, or its crate uses `wit-bindgen` without the
macro. A service with the name of
the module is a compile error, because WIT refuses a world and an interface of one name. So is a method named `then`,
`release`, `state`, `ready`, `status` or `opaque`: every reference to a service object has those
members, and the kernel refuses such a method when it installs the Orb. The package and every
identity an attribute names are WIT identities, `ns:name@version` and `ns:name/interface@version`:
names of kebab-case words of lowercase letters and digits, each word starting with a letter, none
of them a WIT keyword, and a semantic version.

A name that enters the WIT is the kebab-case form of the Rust name, a raw identifier without its
`r#`: `HTTPRequest` is `http-request` and `r#type` is `type`. A WIT keyword, such as `list`,
`record` or `interface`, is written with WIT's `%` escape. The bindings name each item back from
its WIT name, `HttpRequest`, `get` for a function `GET`, `move_` for `r#move`, `type_` for a field
`r#type` and `Http` for a case `HTTP`, and the bridges speak their names: a function or a resource
keeps the author's name, and a record or an enum stays the author's type, whose fields and cases
keep their names, since the conversions between the two types name each side's own. Inside an
interface, types and functions share one
namespace in WIT, as do the methods and static functions of a resource: two items of one WIT name
there, a record `Stats` and a function `stats`, are a compile error naming both.

Nothing is bound by name either. The functions the generated code calls by role, a state's rule,
a root resource's opening and closing and a WIT resource's constructor, carry a marker,
`#[validate]`, `#[open]`, `#[close]` or `#[constructor]`, whatever their names and visibility; a
function without a marker is ordinary Rust, and a marker on a function of the wrong shape, or of
a struct of another kind, is a compile error.

A newtype, a tuple struct of one field without generic parameters, has no WIT type of its own:
wherever a type that enters the WIT names it, the WIT spells its field's type, so `struct
Code(String)` is a `string` and `struct Tagged(Entry)` is an `entry`. The struct stays the
author's, and so does a record or a variant holding one. A value crosses as its field, and comes
back through `From` of the field's type, which the author implements:

```rust
/// A unit of measure, by its symbol.
pub struct Unit(String);

impl From<String> for Unit {
    fn from(symbol: String) -> Self {
        Self(symbol)
    }
}
```

Natively, `TryFrom` of the field's type reads it instead, which a `From` implements too, so a
newtype may refuse a value there: a refused value fails that call alone, as its arguments, with
the error's message (see [Using the Orb natively](#using-the-orb-natively)). A component has no
such channel: it could refuse an argument before its method runs only by trapping, which would
retire its revision for every caller until a reload. So a component reads a newtype through
`From`, and a newtype that only a refusing `TryFrom` makes is native only: a component build of
the module fails, with an error that names the newtype and says why. A newtype is the one its
name resolves to, as any contract type's, whatever another module declares of the name. A newtype
holding a
resource is a compile error; a newtype beside a resource in one parameter or result, and a newtype
in a derived hook's input, cross as its field there too.

## Contributing to a hook

A hook is declared by another Orb and described by a WIT interface with one callback taking one
input. To contribute, name the directory holding the provider's WIT package on the attribute and
mark a free `pub fn` with the hook's identity and, when it matters, a priority (default 0; lower
runs first):

```rust
#[tembra::orb(package = "example:filter@1.0.0", wit = "../wit")]
mod filter {
    /// Block negative values; let the others continue down the hook unchanged.
    #[hook("example:admission/guard@1.0.0", priority = -7)]
    pub fn block_negative(input: guard::Admission) -> guard::Admission {
        if input.value < 0 {
            return guard::Admission { value: input.value, blocked: true };
        }
        input
    }
    // ... at least one service, as above
}
```

The macro reads the callback's name from that WIT, imports and exports the interface in the world
as the portable hook contract requires, re-exports the generated module under the interface name so
the author writes `guard::Admission`, and forwards the callback to the function. The function's Rust
name is free; its single parameter and its result are the callback's. The priority travels in the
component, in a `tembra:manifest` custom section, and `cargo tembra build` packages it with the
artifact. A service's function names the hook's types the same way, `guard::Admission`, which its
interface `use`s from the hook's: see [the types of a consumed interface](#the-types-of-a-consumed-interface).

## Declaring a hook

An Orb that owns a hook marks a unit struct with the composition, one of `series`, `waterfall` and
`bail`, and the type of the callback's input; the macro derives the hook's interface from them,
under the struct's name in the Orb's package, as it derives a service's:

```rust
#[tembra::orb(package = "example:gate@1.0.0")]
mod gate {
    /// Each contributor may change the admission or block it, in plan order.
    #[hook(composition = waterfall, input = Admission)]
    pub struct Guard;

    pub struct Admission { pub value: i32, pub blocked: bool }

    pub mod admissions {
        use super::{Admission, Guard};

        #[service]
        pub struct Admissions;

        impl Admissions {
            /// Run the hook over a fresh admission and report what the contributors decided.
            pub async fn admit(value: i32) -> Result<Admission, String> {
                Guard::run(Admission { value, blocked: false })
                    .await
                    .map_err(|error| error.to_string())
            }
        }
    }
}
```

The interface `guard` holds the callback `apply`, whose result follows the composition, nothing
for a series hook, the input type for a waterfall, an option for a bail, and the types the input
reaches; the services borrow them with `use`, so `Admission` is one type for the whole module. The
macro gives the struct `Guard::run(input).await`, which hands the input to the kernel: the kernel calls
the contributions of other Orbs in plan order and returns the composed result. The Rust entry
is awaitable in native and component builds. Its domain output is the same in both builds; a
transport failure ends the enclosing callback through the existing call mechanism. The hook's
WIT callback remains synchronous. A component wrapper directly calls that synchronous binding
when polled and adds no suspension point. A service method that awaits a hook becomes `async fn`
and exports `async func`; update fixed consumer contracts to that calling convention. In the world the
hook interface is imported and exported, as for a contribution: the export is what the portable
hook contract requires of a provider, and the macro answers it with a callback that traps, because
the contributions answer the hook; the import is the typed entry to the plan. The bindings spell the
hook's types once per side, so the macro generates the conversions `run` applies. Contributors read
the hook from the provider's contract, `wit = "../gate/contract"` and
`#[hook("example:gate/guard@1.0.0", priority = n)]`; see
[rust-orb-hook-declaration](../../examples/rust-orb-hook-declaration/README.md).

A hook that is a contract of its own, written by hand because no single Orb owns it or because its
provider is native, is declared by its identity instead, with the directory holding its package:
`#[hook("example:admission/guard@1.0.0", composition = waterfall)]` under `wit = "../wit"`. The
hook's types then belong to the consumed package, re-exported under the interface's name,
`guard::Admission`, and `run` takes and returns them; the macro checks that the callback's shape
fits the composition. The world imports the hook, which `run` calls, and exports it, as the
portable hook contract requires; the bindings would spell the hook's types once per side, so the
macro gives them one copy, the export's: `guard` is the export's module, and the bindings of the
hook's import, generated apart, name its types. A service's function takes and returns
`guard::Admission` as a derived interface's type, as `run` does, and the
view of the hook's keyed import names it too; a type the hook `use`s from another interface of its
package, `guard::Verdict`, is that interface's, which every side names. The `gatehouse` of the
[runtime fixture](runtime-fixture/src/hooks.rs) does each. Which role an interface plays travels in
the `tembra:manifest` section next to the contribution priorities, and `cargo tembra build`
packages it; an Orb declares a hook or contributes to it, never both. The world holds an interface in one
role: the macro refuses a hook's interface the module also implements or imports plainly, and an
interface imported or implemented twice, at the second import or item, naming both.

## The lifetime of a service's objects

The kernel creates one object per key and principal that a reference names, and by default keeps
it while something references it. The attribute can choose otherwise, as a TypeScript service does
in its declaration:

```rust
/// One ledger, created when the host installs the Orb and kept until the host closes.
#[service(lifetime = host)]
pub struct Ledger;

/// A cache whose objects stay two and a half seconds after their last reference is released.
#[service(linger_ms = 2500)]
pub struct Cache;
```

`lifetime = host` pins the objects: the host creates the `main` object under its own principal
when it installs the Orb, and nothing releases it before the host closes; such an object is
acquired only as `main` by the principal `host`. `linger_ms = n` keeps an unreferenced object, and
the kernel state it owns, for `n` milliseconds before the kernel releases it, so a reference taken
again soon finds the same object. A host-lifetime object cannot linger. The policy is not WIT: it
travels in the component's `tembra:manifest` section, keyed by the interface identity, and
`cargo tembra build` packages it in the artifact, where the executor reads it as a source
bundle's own declaration.

## Kernel-managed state

The kernel keeps one state per service object: a versioned value it retains across reloads and
whose changes it reports to whoever observes the object's reference. A struct with named fields
marked `#[state]` is that state for the objects of one service, the service whose module holds it,
directly or in a module below; it takes a version (default 1) the kernel compares on reload:

```rust
#[tembra::orb(package = "example:counter@1.0.0")]
mod tally {
    pub mod counter {
        /// The state of one counter object.
        #[state(version = 1)]
        #[derive(Default)]
        pub struct Count {
            pub total: i64,
            pub steps: u32,
        }

        #[service]
        pub struct Counter;

        impl Counter {
            /// Add `by` to the count and return the new count.
            pub fn add(by: i64) -> Result<Count, String> {
                Count::update(|count| {
                    count.total += by;
                    count.steps += 1;
                })
                .and_then(|()| Count::read())
                .map_err(|error| error.to_string())
            }
        }
    }
}
```

`Count::read()` returns `Result<Count, tembra::StateError>`.
`Count::update(|count| ...)` returns `Result<(), tembra::StateError>`. Read separately when you
need the committed snapshot.
Use them during a method or WIT resource call of the owning service. `read` returns the current
state and `update` reports whether the change was accepted. The state type supplies `Default`. The macro
generates the structural WIT codecs, so author types need no Serde, `Clone` or `PartialEq` derives.
Serde attributes leave the state schema and encoding unchanged. Implement `Default` by hand to
choose a different initial value:

```rust
impl Default for Count {
    fn default() -> Self {
        Count { total: 100, steps: 0 }
    }
}
```

A derived `Default` gives each field its type's `Default`, so a field whose type has none, an enum
of the module for instance, is a compile error: give the field's type one, by hand or by a derive,
which for an enum marks the case it starts from, or implement the state's by hand:

```rust
#[derive(Default)]
pub enum Phase {
    #[default]
    Open,
    Closed,
}
```

For `Counter`, the world imports `state-counter` and exports `state-counter-init` in the
Orb's package. The import uses each shared type from its defining interface. A data-only
interface such as `counter-types` defines types shared by the state import and service export.
The state import defines any state-only Rust types under their kebab-case names. It also defines
a typed snapshot, a cursor with the object and revision, and typed patches. Its callbacks have
these result types:

```wit
record failure { code: string, reason: string, message: string }
variant refusal { outside, cancelled, unavailable(failure) }
current: func() -> result<cursor, refusal>;
read: func() -> result<snapshot, refusal>;
apply: func(expected: cursor, change: patch) -> result<commit, refusal>;
```

For a state record named `Count`, the initializer exports:

```wit
use state-counter.{count};
variant initial-refusal { value(string), rule(string) }
initial: func() -> result<count, initial-refusal>;
validate: func(value: count) -> result<_, string>;
```

The initial refusal distinguishes an invalid WIT value from a rule refusal. State-role metadata
binds both interfaces to the owning service. The executor supplies the state import without a
provider grant. A native host uses the same checked WIT schema. See
[using the Orb natively](#using-the-orb-natively).

Each state has its own type namespace. When two source types share a name, the macro qualifies
them with their defining interface or Rust module. A WIT import keeps its name when it only
clashes with a Rust-only type. Generated helpers such as `cursor` and `status-change` take a
`state-` prefix if a type already uses the name. An occupied qualified name produces a compile
error. Field names and enum cases use the WIT boundary's spelling.
JavaScript observers receive `bigint` at WIT `u64` and `s64` positions. Ordinary numeric strings
remain strings.

The component keeps at most one generated mirror per state, including in `no_std` builds. Every
read checks the current object's owner and revision before reusing that mirror. An update runs the
author's closure once, then submits a patch against that cursor. The host either acknowledges the
candidate or returns its authoritative retained snapshot; a refused update never replays the
closure. Changed root fields use explicit `keep` or `set` variants, so setting an `Option<T>` to
`None` clears it. Root lists can use indexed updates for sparse edits with unchanged length, or a
full replacement. Nested records and lists are replaced as typed subtrees; this does not provide
arbitrary deep patch optimization.

Mark a function of the state with `#[validate]` to define a rule. The function can have any name
and takes the form `fn(&self) -> Result<(), String>`. The state value check rejects NaN and
infinity and normalizes negative zero before the rule runs. An invalid initial value fails
creation with `invalid/state`. A rule refusal fails it with `invalid/state_validation`.

The generated accessors return these errors in native and component builds:

| `StateError`          | Cause                                                                                                               |
| --------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `Outside`             | The current call does not belong to an object of this service. This includes creates, tasks and hook contributions. |
| `Cancelled`           | The call was cancelled before or during the update.                                                                 |
| `Refused(String)`     | A WIT value check or the state rule refused the candidate.                                                          |
| `Unavailable(String)` | The host refused access for another reason, such as replaced code.                                                  |

A failed update keeps the stored value. A stale update keeps the retained value without
replaying the change. Reload checks the retained schema and version, reads the value as the new
state type, and applies the new rule. A refusal keeps the running revision. See the
[state example](../../examples/rust-orb-state/README.md) for a refused update and a successful reload.

The root is a struct with named fields. Fields can hold local records, enums, variants, WIT
scalars, strings, lists, options, results and tuples. Records, variants, enums and flags
from a plain, keyed or types-only import are also supported when all reachable types carry
data only. Use these alternatives for unsupported shapes:

| Unsupported shape                            | Alternative                                                         |
| -------------------------------------------- | ------------------------------------------------------------------- |
| An option, string or list at the root        | Put it in a one-field record.                                       |
| `HashMap` or `BTreeMap`                      | Use `Vec<(K, V)>` or a list of entry records.                       |
| `u128` or `i128`                             | Use two `u64` fields or a record. Use `String` for UUIDs.           |
| `usize` or `isize`                           | Choose a fixed-width WIT integer such as `u32` or `u64` for counts. |
| `Option<Option<T>>`                          | Use an enum with one case for each state.                           |
| `serde_json::Value`                          | Store JSON text in a `String` field.                                |
| A resource or handle                         | Use an object `#[resource]`.                                        |
| A recursive type                             | Use a list of records with indices.                                 |
| A type from an implemented interface or hook | Use an imported data type or a local copy.                          |

Only an invocation on the owning object can update state. A native task declared by that
object can update it through a state handle. A hook contribution runs at the Orb root and can
use a root resource.

## Resources of the Orb's root

A resource is a value the kernel opens when the Orb is activated and closes when it is torn down,
in the order its dependencies require, and that every method and hook callback of the Orb can
use. A struct marked `#[resource]`, with a function marked `#[open]`, `fn() -> Self` or
`fn() -> Result<Self, E>`, and optionally one marked `#[close]`, `fn(self)`, in its `impl` block,
outside every service's module, is a resource of the Orb's root; in a service's module it is a
resource of each of the service's objects, see
[resources of a service's objects](#resources-of-a-services-objects):

```rust
/// What this contributor observed.
#[resource]
pub struct Counts { pub seen: u32, pub blocked: u32 }

impl Counts {
    #[open]
    pub fn open() -> Counts { Counts { seen: 0, blocked: 0 } }
}

#[hook("example:admission/guard@1.0.0", priority = -7)]
pub fn block_negative(input: guard::Admission) -> guard::Admission {
    Counts::with(|counts| counts.seen += 1)
        .expect("a contribution reaches its open root resource");
    input
}
```

The macro generates `Counts::with(|counts| ...)`. It gives the closure the open value and
returns `Result<R, tembra::ResourceError>`, where `R` is the closure's result. It returns
`Outside` without a call in the owning scope, `Closed` when the resource is not open, or `Busy`
when another closure is using that value. In a component, `tembra:guest/resources.read` returns
`result<u32, refusal>` with `outside` and `closed` refusal cases. Busy is checked when the
component borrows the value.

The world imports `tembra:guest/resources` and exports `tembra:guest/resources-init`. When the kernel creates the
root it asks the component for its resource declarations (name, version and the resources it
depends on), runs the `#[open]`
function during activation and the `#[close]` one at teardown; `with` asks the kernel for the handle of the open resource
first. The value lives in the component, one per instance, as the TypeScript guest's root
resources do: a reload gives the Orb a fresh instance whose resources the kernel opens again. A
native host keeps the value across a reload instead, while the resource's name and version stay
the same, as it keeps the resources of every native Orb: nothing closes or opens, and the new
code's `with` gives the value the old code opened. The struct of another module is another Rust
type, even with the same fields, so a reload to another module whose resource keeps that name
needs a new version: otherwise each call of the new code answers `invalid/rust_type` before it
runs, as the runtime answers a hand-written Orb that reads the value as another type. At a new
version, `#[resource(version = 2)]`, the host opens the new code's resource with its `#[open]`
function, then closes the old value, once, through the old code's `#[close]` function. A native
host keeps a resource only while the resources it [depends on](#resources-of-the-orbs-root) are
the ones it opened after, so a resource whose dependency opens again opens again too, whatever its
own version: when `Db` moves to version 2, a `Cache` with `depends = [Db]` that stays at version 1
opens with the new `Db` and its old value closes. A resource
struct enters the WIT only when a service method uses it; a resource may hold types the WIT has no
spelling for, such as a client of some granted I/O. A native host opens the same resources, see
[using the Orb natively](#using-the-orb-natively).

A resource that needs another one open names it, by its struct's name, in `depends`:

```rust
#[resource]
pub struct Db { /* .. */ }

#[resource(depends = [Db])]
pub struct Cache { pub rows: u32 }

impl Cache {
    #[open]
    pub fn open() -> Result<Cache, tembra::ResourceError> {
        Ok(Cache { rows: Db::with(|db| db.rows())? })
    }
}
```

The kernel opens `Db` before `Cache` and closes `Cache` before `Db`, as a component and natively,
so the `#[open]` and `#[close]` functions of `Cache` may use `Db` with its `with`. The component's
declarations list each resource after the resources it depends on, and otherwise in the module's
order, with their names as its dependencies; natively the Orb's create declares them in the same
order with `Declaration::resource_async`, each with the keys of its dependencies. A name that is
not a `#[resource]` of the Orb, the resource itself and a cycle are errors on the name in the
attribute.

An `#[open]` that can fail returns `Result<Self, E>`, with `E: Display`, or an alias of
`Result` with one type argument, such as `io::Result<Self>` or `anyhow::Result<Self>`; `Self`
may also be a path to the resource's struct:

```rust
impl Db {
    #[open]
    pub fn open() -> Result<Db, Refused> { Db::connect() }
}
```

An `Err` fails the open with the error's text, as a component and natively: the component's
`open` answers it as `err`, and the host, the worker or the JS adapter, fails the open with
`unavailable/resource` and ``the resource `db` did not open: ..``, the error a native opener
fails with too. The Orb's activation fails, a call waiting on it fails with that error, and the
kernel closes the resources that already opened, in reverse. A panic in `#[open]` is not an
answer: it traps a component, while a native host catches it. An `E` without `Display` is an
error on `E`, and any return type other than `Self` or a `Result` of it is an error on the type.

## Resources of a service's objects

A `#[resource]` struct in a service's module, or in a module below it, is a resource of each
object of that service: the kernel opens one value when it creates the object, before the object
answers a call, and closes it when the object goes. Its `#[open]`, `#[close]` and `depends` are
written as for a root resource, and `with`, in a method of the service, gives the value of the
object running the call:

```rust
#[resource]
pub struct Harbor { pub berths: u32, pub taken: u32 }

pub mod ship {
    #[service]
    pub struct Ship;

    impl Ship {
        /// The berth this ship moors at.
        pub fn berth() -> Result<u32, String> {
            Mooring::with(|mooring| mooring.berth).map_err(|error| error.to_string())
        }
    }

    /// The berth of one ship, taken from the harbor when the kernel creates the ship.
    #[resource(depends = [Harbor])]
    pub struct Mooring { pub berth: u32 }

    impl Mooring {
        #[open]
        pub fn open() -> Result<Mooring, String> {
            super::Harbor::with(|harbor| {
                if harbor.taken < harbor.berths { harbor.taken += 1; Ok(Mooring { berth: harbor.taken }) }
                else { Err(String::from("no berth is free")) }
            }).map_err(|error| error.to_string())?
        }
    }
}
```

Behind it, the world exports `tembra:guest/service-resources-init`, beside `resources-init` when
the root owns resources too: when the kernel creates an object of the service it asks the component
for the declarations of the service's resources, by the service's interface, opens each for that
object after the root's resources it depends on, and closes it when the object goes, before them.
The `#[open]` function runs once per object; its value lives in the component, in a table of the
objects' values under the handle the open answered, which `with` reads back from the kernel for the
object running the call. In the `#[open]` and `#[close]` functions `with` reaches the root's
resources and the object's earlier ones; the object's state does not exist yet there. An `Err`
fails the creation of that object with the same words as a failed root open, and the kernel closes
what the object already opened; the other objects and the root are unaffected. A root resource
depends on root resources alone, since it opens before any object; a service resource on root
resources and on resources of its own service, never on another service's, whose objects come and
go on their own: either dependency is an error on the name in `depends`, as is a second resource
of a name, since `depends` and the kernel name a resource by its struct's name in kebab-case,
wherever the struct sits: `DbPool` and `DBPool` are both `db-pool`. A native host opens the same
resources per object, see [using the Orb natively](#using-the-orb-natively); the
[service resource example](../../examples/rust-orb-service-resource/README.md) runs one both ways.

A service resource's `with` returns the same `Result` in native and component builds. A call
from another service's method, a hook contribution or a root resource's `#[open]` gets
`ResourceError::Outside`.

## The call's context

A method runs inside a call the kernel admitted, on an object the kernel created for a key and a
principal. With `context` on the attribute the module imports the kernel's `tembra:guest/context`
interface, re-exported as `context`, and reads that view:

```rust
#[tembra::orb(package = "example:audit@1.0.0", context)]
mod audit {
    pub mod auditor {
        use super::context;
        use alloc::{format, string::String};

        #[service]
        pub struct Auditor;

        impl Auditor {
            /// Who is calling, and which object answers.
            pub fn whoami() -> Result<String, String> {
                let object = context::object().map_err(|error| error.to_string())?;
                context::log(context::Level::Info, "whoami was asked")
                    .map_err(|error| error.to_string())?;
                let principal = context::principal().map_err(|error| error.to_string())?;
                Ok(format!("{principal} calls {:?} of {}", object.key, object.principal))
            }
        }
    }
}
```

`context::principal()` is the principal of the current call and `context::object()` the address
of the object running it: the key its reference was acquired with and the principal that acquired
it, or an empty key and the principal `host` in a hook contribution, which runs in the Orb's root.
`context::cancelled()` tells whether the caller cancelled the call, `context::cancel()` cancels it,
and `context::log(level, message)` writes a record the host's log observers receive, attributed to
this Orb by the host. The executor serves the interface itself, as it does the state: the installer
requires and grants nothing, and the world exports nothing for it. The functions return
`Result<_, tembra::ContextError>` in both builds. A call outside any callback returns
`ContextError::Outside`. An operation the current callback cannot perform returns
`ContextError::Unavailable`.

## Implementing a shared interface

A plain `#[service]` derives a new interface from the `impl` block, in the Orb's own package.
`#[service("ns:name/interface@version")]` names an interface that exists already, in a package of
the directory `wit = "dir"` points to, and the `impl` block implements it:

```rust
#[tembra::orb(package = "example:keeper@1.0.0", wit = "../wit")]
mod keeper {
    pub mod keeping {
        use super::book;
        use alloc::vec::Vec;

        /// Implements `book` of the shared package: every function of the interface.
        #[service("example:ledger/book@1.0.0")]
        pub struct Keeper;

        impl Keeper {
            pub fn add(entry: book::Entry) -> u32 { /* ... */ }
            pub fn total() -> i64 { /* ... */ }
            pub fn entries() -> Vec<book::Entry> { /* ... */ }
        }
    }
}
```

The world exports that interface instead of a derived one, its generated module is re-exported
under the interface's name, so the author writes `book::Entry`, and the macro generates the bridge
from each WIT function to the `pub fn` of the same WIT name, `move_` or `r#move` for a function
`move`, named in the bridge as the bindings name it. The interface is fixed by its WIT: the
`impl` provides every function, with its parameter and result types, and nothing else; a missing or
extra `pub fn` is a compile error and a wrong type fails to compile at the bridge. A resource of the
interface is implemented by a `#[wit_resource]` struct of the resource's name, in the module of
`Keeper`, with its constructor and methods; they too take and return what the WIT says, in the package's
types, `book::Entry` or an owned `book::Cursor` handle as a parameter, so no type of the module
enters the WIT through them. A function returning the resource, alone or in an `Option`, a
`Result`, a `Vec` or a tuple, returns the struct there, and the bridge wraps it into its handle. The
derived contract has no interface of its own, only the world, and `cargo tembra build` nests the
shared package whole after it: the kernel holds every keeper of `example:ledger/book@1.0.0`, native
or compiled, to one contract, and an installer binds a consumer of the interface to either. A
derived service of the same Orb takes and returns the interface's types as they are, `book::Entry`;
see [the types of a consumed interface](#the-types-of-a-consumed-interface). For state, use a
local copy of an implemented interface type, or a data type from an import.

## Importing another Orb's interface

`import = "ns:name/interface@version"` on the attribute, repeatable, adds `import` of that
interface to the world and generates its awaitable Rust module under the interface's name:

```rust
#[tembra::orb(
    package = "example:welcomer@1.0.0",
    wit = "../greeter/contract",
    import = "example:greeter/greeting@1.0.0"
)]
mod welcomer {
    pub mod welcoming {
        use super::greeting;

        #[service]
        pub struct Welcoming;

        impl Welcoming {
            pub async fn welcome(names: Vec<String>) -> Result<Vec<String>, String> {
                let mut greetings = Vec::new();
                for name in names {
                    greetings.push(greeting::hello(name).await.map_err(|error| error.to_string())?);
                }
                Ok(greetings)
            }
        }
    }
}
```

The package comes from the directory `wit` names, here the contract the provider's own build wrote.
`greeting::hello(name).await` calls through the kernel at run time, under
the caller's principal; a resource an imported function returns is an owned handle with the
resource's methods, destroyed in the provider when the handle drops. Which Orb answers is the
installer's choice: it binds the import to a provider Orb with `Install::requires`, as for any
dependency, and the import reaches that provider's `main` object. The macro records the directory
in the manifest and `cargo tembra build` nests the imported package whole in the contract, so the
kernel checks the provider against the same signature. The interface's types are the module's to
pass on: a derived function takes or returns `greeting::Entry` as the imported functions do, see
[the types of a consumed interface](#the-types-of-a-consumed-interface). See
[rust-orb-import](../../examples/rust-orb-import/README.md) and, for a handed-out resource,
[rust-orb-wit-resource](../../examples/rust-orb-wit-resource/README.md). To reach the object of
another key, import the interface [by key](#importing-another-orbs-interface-by-key).

## Importing another Orb's interface by key

The kernel keeps one object per key and principal of a service. A plain import reaches the
provider's `main` object; `import("ns:name/interface@version", keyed)` on the attribute,
repeatable, reaches the object of a key the call chooses, as a TypeScript Orb does with
`context.get`:

```rust
#[tembra::orb(
    package = "example:router@1.0.0",
    wit = "../counters/contract",
    import("example:counters/counter@1.0.0", keyed)
)]
mod router {
    pub mod routing {
        use super::counter_ref;

        #[service]
        pub struct Routing;

        impl Routing {
            /// Add one to the count of the object of `key` and return its count.
            pub async fn bump(key: String) -> Result<u32, String> {
                let counter = counter_ref::get(vec![key]).await.map_err(|error| error.to_string())??;
                counter.add(1).await.map_err(|error| error.to_string())
            }
        }
    }
}
```

The macro reads the interface from the directory `wit` names, as for a plain import, and derives
a view of it, an interface of the Orb's package named after it followed by `-ref`, which the
world imports:

```wit
/// The objects of `example:counters/counter@1.0.0`, each selected by its key.
interface counter-ref {
  use example:counters/counter@1.0.0.{tally};
  /// An object of `example:counters/counter@1.0.0`: its methods are the interface's functions.
  resource counter {
    add: func(amount: u32) -> u32;
    read: async func() -> tally;
  }
  /// The object of `key` under the principal of the call, or why it was refused.
  get: async func(key: list<string>) -> result<counter, string>;
}

world router {
  import tembra:guest/context@1.0.0;
  import counter-ref;
  export routing;
}
```

The view's resource takes the interface's name, and its methods are the interface's functions,
with their parameters, results and documentation, `async` where a function is; the types they
name are `use`d from the interface, so they stay the provider's, and a derived function takes and
returns them through the view's module, `counter_ref::Tally`, as
[the types of a consumed interface](#the-types-of-a-consumed-interface) are. The view's generated
module is re-exported under the view's name: `counter_ref::get(key)` acquires the object of the key, the
`Vec<String>` of its parts, under the principal of the call, and returns a `counter_ref::Counter`
whose methods call that object. `get` returns a `ContextError` if the callback has no context.
An acquisition refused by the provider is reported in the inner result. One key reaches one object, through any
number of handles; another key or another principal reaches another object. `get` is
asynchronous: the function calling it is a `pub async fn`, `async` in the WIT as well, whose
bindings use the `async` feature of `wit-bindgen`, which the facade enables. A handle
belongs to the call's root: dropping it releases its claim when the call settles, and the root's
end expires every claim, a handle kept in a `static` included, so a later call cannot use it.

The manifest's `references` map the view to the interface it reaches, and `cargo tembra build`
packages that role in the artifact; the kernel checks the view's methods against the provider's
functions when the Orb is installed. The installer binds the view by its own identity, as it
binds a plain import:

```rust
let install = Install::default().requires("example:router/counter-ref@1.0.0", "counters", 1);
let router = engine.load(&artifact, install)?;
```

The objects of a view carry data: an interface with a resource, or a function taking or
returning a resource handle, a stream or a future, is not imported by key, nor one with a function
carrying data the runtime refuses in a signature, an option of an option, a map or a list of a
fixed length. Nor is an interface with a function `handle`, `take-handle` or `from-handle`, which
every object's bindings define for its handle, an error on the import, or with a parameter `self`,
which names a method's object. A plain import of the same interface may stand next to the keyed one, re-exported under the interface's name. An
interface the module implements may be imported by key, and only so: a proxy serving the interface
reaches the objects of other providers through the view, and a plain import of it is an error on
the import, since a world that imports the interface itself and exports it is a hook, which
`#[hook(..)]` contributes to or declares. The view `use`s the interface's types,
so the elaborated world imports the interface it exports, for the types alone, which `cargo tembra
build` and the kernel tell from a hook, an interface the world imports itself. A derived signature
names such an interface's types through the implemented interface's module, `counter::Tally`, the
copy of the export the derived interface takes; the view's `counter_ref::Tally` is the import's,
which the view's methods take and return, and the compiler reports it in a derived signature as a
type other than the one the derived interface takes. So for a view of a hook the module
contributes to or declares beside the keyed import, an interface the world exports too: a derived
signature names a contributed hook's types through the hook's module, `guard::Admission`. A
declared hook's types have one copy, the export's, which the hook's module and the view name
alike ([declaring a hook](#declaring-a-hook)). A type such an interface `use`s from an
interface the world only imports has no copy of its own: the import, the export and the view all
name that interface's type, so a derived signature names it through the view and through the
interface's module alike. The
`counting` and `lending` services of the [runtime fixture](runtime-fixture/src/lib.rs) import by
key, `lending` the interface the fixture implements.

## Importing WASI interfaces

The host serves WASI 0.3 to a compiled Orb, under the grants of its installation. The same
`import` option imports one of its interfaces; the `wasi` namespace tells it from another Orb's:

```rust
#[tembra::orb(
    package = "example:dice@1.0.0",
    import = "wasi:random/random@0.3.0",
    import = "wasi:clocks/monotonic-clock@0.3.0"
)]
mod dice {
    pub mod die {
        use super::{monotonic_clock, random};

        #[service]
        pub struct Die;

        impl Die {
            /// A throw of the die, from the host's secure random source.
            pub fn throw() -> u8 {
                (random::get_random_u64() % 6) as u8 + 1
            }

            /// Wait on the host's monotonic clock, then throw.
            pub async fn throw_after(nanoseconds: u64) -> u8 {
                monotonic_clock::wait_for(nanoseconds).await;
                Die::throw()
            }
        }
    }
}
```

The world imports each interface, `import wasi:random/random@0.3.0;`, and its generated module is
re-exported under the interface's name, `random` and `monotonic_clock` here, as for another Orb's.
The bindings' own path names it too, `wasi::random::random`, and every interface an import builds
on, such as `wasi::filesystem::types`, which `wasi:filesystem/preopens` brings: an Orb importing
`wasi:filesystem/preopens` and `wasi:sockets/types` reaches the filesystem's types by that path,
since two imports of one interface name, both `types`, would be re-exported under one name, which
the macro refuses, naming both, as any two modules it would re-export under one name.

The WASI packages are bundled with `tembra-contracts`, so a WASI import needs no `wit = "dir"`:
the macro reads the interface from its bundled package and nests that package, with the bundled
packages it builds on, in the WIT the bindings read. A consumed directory may hold some of them
already, as a contract `cargo tembra build` wrote holds those it depends on in its `deps/`: the
bindings read those from there. As the tools that load the directory require, every copy of a
bundled package the directory holds, whether the Orb uses it or not, must be a file of `deps/`
itself, either the bundled file line for line, comments included, whatever its line endings, or
an encoded WIT package that the tools merge with the bundled one: another copy there is an error
naming its file, and a copy in a directory of `deps/` or nested in the file of another package,
even line for line, is an error asking to remove it, and so is a copy of the kernel's package an
encoded package holds, in an Orb with a state, a resource or the context, for which the macro
brings that package itself. An encoded package holds only the parts of the bundled packages it
uses, and the bindings read those from it: an import that needs a part it lacks, the imported
interface whole or what a nested package uses, is an error on the import naming the copy, its
file and the part. The `wasi` namespace holds the bundled packages and nothing else: an identity
naming none of their interfaces, of another version or unstable like `wasi:clocks/timezone`, is a
compile error listing what there is.

WASI 0.3 is asynchronous where it waits: a clock's waits, files, sockets and HTTP are `async func`,
whose bindings are `async fn` a method awaits, as `throw_after` does, and standard input and output
are streams and futures. The bindings of such an interface use `wit-bindgen`'s `async` feature,
which the facade enables, even when its methods call only the interface's synchronous
functions, such as `monotonic_clock::now()`; `wasi:random` needs none.

Nothing binds a WASI import to another Orb: the installation grants it. `cargo tembra build`
writes the WASI packages the contract depends on into `contract/deps/`, as it writes the kernel's,
and its summary names the grant each import needs, here:

```text
WASI imports, grants the installer must give:
  system: clocks: wasi:clocks/monotonic-clock@0.3.0
  system: random: wasi:random/random@0.3.0
```

At installation the kernel binds each WASI import to the host's provider of that grant, as for
any compiled component, and refuses an installation that does not grant it: the installer of
`dice` sets `install.grants.system` to `SystemCapability::Random` and `SystemCapability::Clocks`,
and the methods then draw from the host's random source and wait on its monotonic clock. A
filesystem, socket or HTTP import needs the `FilesystemGrant`, `NetworkGrant` or `HttpGrant` of a
configured provider. An interface no host serves as an import, such as `wasi:cli/run` or
`wasi:http/handler`, which a component exports instead, is a compile error on the import naming
the interfaces of its package the hosts do serve; `tembra_contracts::host_serves` is the rule,
the one the installation's grant check applies. An interface of types only, `wasi:clocks/types`,
asks nothing of a host and is imported as it is.

## The types of a consumed interface

A derived signature names a type of a consumed interface through the module the Orb module
re-exports for that interface, as the author's code does: `greeting::Entry` for
`import = "example:greeter/greeting@1.0.0"`, `book::Entry` for an implemented
`#[service("example:ledger/book@1.0.0")]`, `guard::Admission` for a hook the module contributes
to, and `counter_ref::Tally` for a type the view of an interface imported by key uses, which is the
interface's own. A record, a variant, an enum, a flags or an alias of the interface is a parameter
or the result of a derived service's function or of a `#[wit_resource]` struct's constructor,
methods and static functions, alone or in an `Option`, a `Result`, a `Vec` or a tuple, and a field
or a case of a record or a variant of the module that enters the WIT:

```rust
#[tembra::orb(
    package = "example:archivist@1.0.0",
    wit = "../greeter/contract",
    import = "example:greeter/greeting@1.0.0"
)]
mod archivist {
    pub mod archive {
        use super::greeting;

        /// A greeter's entry, with when it was archived.
        pub struct Archived { pub entry: greeting::Entry, pub at: u64 }

        #[service]
        pub struct Archive;

        impl Archive {
            pub fn keep(entry: greeting::Entry, at: u64) -> Archived { Archived { entry, at } }
            pub fn latest(archived: Vec<Archived>) -> Option<greeting::Entry> { /* ... */ }
        }
    }
}
```

```wit
interface archive {
  use example:greeter/greeting@1.0.0.{entry};
  /// A greeter's entry, with when it was archived.
  record archived {
    entry: entry,
    at: u64,
  }
  keep: func(entry: entry, at: u64) -> archived;
  latest: func(archived: list<archived>) -> option<entry>;
}
```

The derived interface naming the type, in its functions or in the types it defines, `use`s it from
the interface defining it, under the kebab-case form of its Rust name, renamed with `as` where its
WIT name differs, `a-b as ab` for `AB`. The bindings of the derived interface then name the type the
consumed interface's bindings generate, so the author's value crosses as it is, with no copy into a
type of the module and no conversion. Which type that is follows from the world: the types of an
interface the world only imports are in its import module, which the Orb module re-exports, and so
are those a view uses; an interface the world exports, an implemented one or a hook, has a copy of
its types in its export module, which a derived interface, exported too, takes, and which the Orb
module re-exports for an implemented interface and a contributed hook. The contract names the
consumed package, which `cargo tembra build` nests whole, as it does for the import or the export.

A consumed type implements what its bindings give it: a record or a variant `Clone`, `Copy` and
`Debug` as its contents allow, an enum the comparisons too and a flags `Hash` as well, none of them
`Default`. A derive of another trait on a type of the module holding one, `PartialEq` on
`Archived`, needs the author's `impl PartialEq for greeting::Entry`, written anywhere in the crate,
whose type the bindings' is; `Copy` on one holding a consumed type that holds a string or a list is
a compile error on the derive, naming the consumed type.

Named state types must be local records or enums. A consumed type is a compile error in
state, including through a local record's fields; convert its data into a local type to retain it.
The macro does not derive Serde for a type merely because state reaches it.

What a derived interface does not take from a consumed interface is a compile error on
the type that names it:

- a name the interface does not define, the error listing its types and resources, and through a
  view's module, `counter_ref::Count`, a type the view does not use, since it uses only the types
  the interface's functions name, the error listing those;
- a type that holds a resource handle, a stream or a future anywhere: a derived interface takes the
  consumed types that carry data only;
- a type that holds an option of an option, a map or a list of a fixed length anywhere, which the
  runtime refuses in a signature;
- an object of a view, `counter_ref::Counter`, which belongs to the call that acquired it;
- a type of an implemented interface or of a hook the module contributes to named through the
  bindings' module of its import, `self::example::counters::counter::Tally`, or through a name a
  `use` binds to it, `counter::Tally` after `use super::example::counters::counter;`, the import's
  copy, where a derived interface takes the export's, which the interface's own module names,
  `counter::Tally`; a type the interface `use`s from an interface the world only imports has one
  copy, that interface's, which every module names;
- a type or a handle of a WASI interface, named through that interface's module or through a
  consumed interface that `use`s it from WASI, `files::Descriptor` for a
  `use wasi:filesystem/types@0.3.0.{descriptor};` in `files`;
- a type or a handle of an interface imported, plainly or by key, that `use`s types of an
  interface the world exports, one the module implements or a hook it contributes to or declares,
  directly or through other interfaces: the derived interface would `use` it from the import, and
  WIT refuses a world whose import depends on one of its exports;
- a consumed type in a derived hook's input, itself or in the types it reaches, which hold the
  module's own;
- a type, a resource or a function of the module named like a consumed type in a derived interface
  that knows both, since an interface's types and functions share one namespace.

A derived function whose signature the runtime refuses is a compile error on the parameter or the
result that carries what it refuses, which names its type, the runtime's reason and the remedy, from
the check of tembra-contracts that `cargo tembra build` runs on the component too: an `Option` of a
consumed type that is an option, `Option<catalog::Opt>` for a `type opt = option<u32>`, which is an
option of an option, and a resource the function cannot carry, an implemented interface's resource
anywhere, or an imported interface's handle in its result, alone or in a type of the module; an
imported interface's handle taken as a parameter, alone or in an option, a result, a list, a tuple
or a type of the module, is carried ([taking a resource](#taking-a-resource)).

The runtime fixture's `readings` service takes and returns the record of an imported interface, and
its `library` service the records of an interface it implements; see
[runtime-fixture](runtime-fixture/README.md).

## Exporting a WIT resource

A struct marked `#[wit_resource]` becomes a `resource` of the interface of the service whose module
holds it, directly or in a module below: the function marked `#[constructor]`, `fn(..) -> Self`, is its constructor,
the `pub fn` taking `&self` are its methods, the other `pub fn` its static functions; a `pub fn new`
without the marker is one of those.

```rust
pub mod texts {
    /// A text under construction: the caller owns it and pushes one character per call.
    #[wit_resource]
    pub struct Builder { text: RefCell<String> }

    impl Builder {
        #[constructor]
        pub fn new() -> Builder { /* the constructor */ }
        pub fn push(&self, ch: char) -> u32 { /* a method */ }
        pub fn text(&self) -> String { /* a method */ }
    }

    #[service]
    pub struct Texts;

    impl Texts {
        /// Start an empty text; the caller owns the returned handle.
        pub fn start() -> Builder { Builder::new() }
    }
}
```

```wit
interface texts {
  resource builder {
    constructor();
    push: func(ch: char) -> u32;
    text: func() -> string;
  }
  start: func() -> builder;
}
```

The struct keeps its fields and its `Drop`. The value lives in the component; a method returning
the struct, or an `Option`, a `Result`, a `Vec` or a tuple holding it, returns an owned handle in
its place, which crosses to the caller, native or compiled, and every method call travels back
under the caller's own admission; when the last owner drops the handle, the kernel destroys the
value, which runs `Drop`. WIT methods borrow `self`, so a method changes a value through `Cell` or
`RefCell`; a `&mut self` method is a compile error. A function of the interface takes the resource
back as a parameter, [below](#taking-a-resource). The resource belongs to one interface, that of the service whose module
holds it, and only that interface returns it: the runtime returns a resource only from the interface that defines it, so a function of
another service or of another service's resource returning it, alone, nested or in a record or a
variant, is a compile error on its result type. A record or an enum is defined in the interface
of the earliest service, in declaration order, that mentions it, in its functions or its
resources' functions, and the others `use` it from there. See
[rust-orb-wit-resource](../../examples/rust-orb-wit-resource/README.md).

## Taking a resource

A derived function takes a resource as a parameter, owned: a `#[wit_resource]` struct of its own
interface, `T`, which the WIT names `own<t>`, or the handle of an imported interface,
`texts::Builder`, named through the interface's module, which the derived interface `use`s from
the imported one. Either may sit in an `Option`, a `Result`, a `Vec`, a tuple, or a record or a
variant of the module, and a service's functions, a resource's constructor, its methods and its
static functions take them alike:

```rust
impl Builder {
    /// Append another builder's text to this one; the other builder is consumed.
    pub fn append(&self, other: Builder) -> u32 { /* ... */ }
}

impl Texts {
    /// Take a builder back and return its text.
    pub fn finish(builder: Builder) -> String { builder.text.into_inner() }
}
```

```wit
interface texts {
  resource builder {
    /* ... */
    append: func(other: builder) -> u32;
  }
  finish: func(builder: builder) -> string;
}
```

The caller's handle moves into the call, and the caller loses it: a native caller attaches its
`Owned` to the call's payload, a compiled one passes its handle. The bridge takes the handle back
into the author's value, which the function then owns and drops, running `Drop`, unless it keeps
it. An imported interface's handle crosses as the bindings' own type, the one the imported
functions return; the derived interface knows its resource by the kebab-case form of the handle's
Rust name, so a type or a resource of the module named like the handle is a compile error in an
interface that also defines or uses it. A record or a variant of the module holding a resource
stays the author's type, holding the resource's struct: its conversions take the struct back from
the bindings' handle, so a function taking one gets the value, and wrap it into the handle again
on the way out.

The runtime moves an owned resource only into the interface that defines it, or into an Orb that
imports that interface, anywhere in an argument: a record or a variant of the module holds an
imported interface's handle where only parameters reach it. It refuses at installation today an Orb
whose function takes a borrowed resource, `borrow<t>` ("borrow requires a dedicated interpreter
value adapter"), so the macro derives none: `&T` is refused as every reference in a signature is. A
function taking a resource of another service's interface or of an implemented interface, itself or
in a record or a variant of the module, a WASI handle, also one an imported interface `use`s from
WASI, which the runtime moves between no Orbs, and a hook's input holding a resource are compile
errors too; so is a derived function returning an imported interface's handle, itself or in a
record or a variant of the module, or another service's resource, which the runtime returns only
from the interface that defines it.

## Organizing the module in sub-modules

The Orb module holds sub-modules, written inline; the macro reads them as part of the Orb and
leaves them in place. One rule says what belongs to whom: **every service lives in an inline module
of its own**, its service's module, which holds one service.

```rust
#[tembra::orb(package = "example:ledger@1.0.0")]
mod ledger {
    use std::cell::Cell;

    /// The Orb's: a resource of the root, outside every service's module.
    #[resource]
    pub struct Audit { pub entries: Cell<u32> }

    impl Audit {
        #[open]
        pub fn open() -> Audit { Audit { entries: Cell::new(0) } }
    }

    pub mod pinned {
        /// Pinned's: the balance of one pinned ledger object, kept by the kernel.
        #[state]
        #[derive(Default)]
        pub struct Balance { pub total: i64 }

        #[service(lifetime = host)]
        pub struct Pinned;

        impl Pinned {
            pub fn add(amount: i64) -> Result<i64, String> {
                super::Audit::with(|audit| audit.entries.set(audit.entries.get() + 1))
                    .map_err(|error| error.to_string())?;
                Balance::update(|balance| balance.total += amount)
                    .and_then(|()| Balance::read())
                    .map(|balance| balance.total)
                    .map_err(|error| error.to_string())
            }
        }
    }

    pub mod passing { /* its own Balance, its own service */ }
}
```

What a service's module holds, directly or in a module below it, belongs to that service: its
`#[service]` struct and `impl` blocks, its `#[state]`, its `#[wit_resource]` structs and the
`#[resource]` structs of its objects. The owner of a state, a WIT resource or a service resource is
the service of the nearest service's module above it, so a state may sit in `pinned::kept` as well
as in `pinned`. What lies outside every service's module belongs to the Orb: the `#[root]`, the
`#[inputs]` struct, the root's `#[resource]` structs, the `#[hook]` declarations and the
contributions. Types and functions that are neither may sit anywhere. The macro refuses, on the
item, with the fix in the error: a `#[service]` in the Orb module; two services in one module, or a
service's module inside another's; a `#[state]` or a `#[wit_resource]` outside every service's
module, and `service = Name` on either, which the rule replaces; and a `#[root]`, an `#[inputs]` or
a `#[hook]` inside a service's module.

A service's methods are the `pub fn` of the `impl` blocks of its own module, and a marked function
goes in the module of its struct. The bridges the macro generates for an item go in the item's
module, so the author's types and functions resolve where they were written: a WIT resource's
bridge, for a derived or an implemented interface, sits next to its struct and calls its
`#[constructor]` whatever its visibility. What the Orb module itself reaches, a state, a
resource, of the root or of a service's objects, a WIT resource, the `#[inputs]` struct, a state's
`#[validate]` function and a resource's `#[open]` and `#[close]` functions, is visible to the Orb
module: `pub` or `pub(crate)` at any depth, `pub(super)` one level down only. The macro names such an item through every module
of its path, from the Orb module, and a WIT resource from its service's module, so each of those
modules is visible there too: a WIT resource may sit below a private module that also holds its
service. A `pub use` re-exporting the item past a module hidden there does not help. The compiler
reports an item or a module that is not visible, on the author's line. Natively, a WIT resource's
`#[constructor]` and static functions are methods of its service's client, written in the
resource's module, which sits in the service's module or below it and so sees the client.

A name that enters the WIT is one across the modules, because the package has one namespace: the
services, the hooks, the resources and the types a method or a hook mentions. State schemas are
independent, so state-only types may repeat their names module by module, as `Balance` does. The modules the macro
re-exports in the Orb module, `context`, an imported interface, a hook declared from a consumed
package, and the Orb's own items are reached from a service's module through `super::`. See
[rust-orb-service-lifetime](../../examples/rust-orb-service-lifetime/README.md).

A type that a signature, a hook's input or a field of a type entering the WIT names resolves as
rustc resolves it inside the Orb module, whatever another module declares of the name: a type the
writing module declares, a path through the Orb's modules, `self::model::Entry` or
`super::model::Entry`, a name a `use` imports, with `as`, in a group or through a sub-module's
`pub use`, and an alias that is only a path, `type Item = super::model::Entry;`. The WIT names the
type by its own name, `entry` for `Item` after `use super::model::Entry as Item;`. A consumed
interface's type resolves through its module, `greeting::Entry`, or through a `use` of it,
`use super::greeting::Entry;`. The macro does not follow a glob import, `use super::model::*;`, a
path from `crate::`, an alias that is more than a path, `type Entries = Vec<Entry>;`, or a type
declared outside the Orb module: each is a compile error saying how to name the type instead. A
name the module neither declares nor imports is an error too, naming the module that declares the
type and the `use` to write, since the macro does not pick a type by its name alone.

## Using the Orb natively

The same module serves a native host: the macro also generates
`orb() -> tembra::Result<tembra::Orb>`, the Orb a host installs with `Host::install`, from the same
reading of the module as the component. Each `#[service]` is a `Service` named
`<orb>::<interface identity>`, with the signature of its interface, the lifetime and linger of its
attribute, and one method per `pub fn` under its WIT name. A local caller passes the arguments as a
tuple of the parameters in WIT order, `()` without parameters, and gets the Rust value back:
`Reference::call` checks the types only at run time, and another type fails the call with
`rust_type`. So for each service the macro also generates a typed client in the service's module,
as visible as its struct, `MathClient` for `Math`: `MathClient::new(reference)` wraps an
`Rc<Reference>` to one of the service's objects, and each function of the interface, and the
constructor and static functions of its WIT resources, as below, is an async method that takes the
call's `&Context` first and then the function's parameters, which the compiler checks. A function
named `new` is `new_` on the client, since `new` builds the client; its WIT name stays `new`. The
client of a service in a private module is as unreachable as the module: make the module `pub` for
a host to use it, or re-export the client where the runtime is linked, since a component build has
none. The client encodes every WIT call with the canonical codec and invokes the existing portable
entrypoint once, then decodes its result. Its Rust types can therefore differ from a compatible
implementation's independently generated types, including records and variants. `#[local]`
methods keep direct native dispatch with the provider's Rust types. This conversion allocates and
traverses a value tree and reconstructs strings and containers; it is not a zero-copy native fast
path. Argument conversion failures occur before execution; result conversion failures can occur
after execution, and are never retried. The portable representation excludes nested nullable
options, non-finite floats and negative zero. Resource ownership stays in the existing portable
attachments. See [native WIT composition](../../docs/native-imports.md#generated-rust-clients) for
the calling and ownership rules. A portable caller's JSON array of arguments goes through a codec
the macro writes from the WIT, so the author's types need no serde. The Orb's name and API version
come from `[package.metadata.tembra]` of the crate manifest, with the defaults of
`cargo tembra build`: the crate name and 1. Only the native side reads the manifest: one the macro
cannot read fails a native build with an error naming it, and a component build does without it.
`orb_named(name, api_version, ..)` builds the same Orb under a name and API version the host
chooses at run time, so that a host can also install the crate twice; `orb(..)` only calls it with
the manifest's, passing its own arguments on. Both return the runtime's `Orb`, an ordinary builder:
before installing it, a host may append services written by hand and the requirements they need.

```rust,ignore
#[tembra::orb(package = "example:calculator@1.0.0")]
pub mod calculator {
    pub mod math {
        #[service]
        pub struct Math;

        impl Math {
            pub fn add(a: u32, b: u32) -> u32 {
                a + b
            }
        }
    }
}

// In a native host, under a root context.
host.install(vec![calculator::orb()?])?;
let math = host.get("calculator::example:calculator/math@1.0.0", vec!["main".into()], "host")?;
let math = Rc::new(math);
let sum: u32 = math.call(&context, "add", (1u32, 2u32)).await?;
let sum: Value = math.call_portable(&context, "add", json!([1, 2])).await?;
let sum: u32 = calculator::math::MathClient::new(math).add(&context, 1, 2).await?;
```

The native items sit inside `tembra::__host!`, a hidden macro of the facade that expands its input
only where the facade's `host` feature is on, outside wasm32, and Cargo unifies features across a
build: a native host that depends on the Orb crate and on `tembra` with `host`, the default, gets
`orb()`; a component build enables only `macros`, gets none of it, and the component stays the
same. A build for wasm32 is a component whatever the features, as the macro's `export!` is, so a
guest whose `tembra` keeps the default features, or gets `host` from another crate of the build,
gets none of it either. The generated code names the facade as `::tembra`, or by the name
`crate = ".."` gives it, so an Orb crate needs no dependency of its own for the runtime or its
JSON; a host whose `tembra` lacks `host` finds no `orb()`. The crate is rebuilt when its manifest
changes, so `orb()` follows the table. See
[rust-orb-native](../../examples/rust-orb-native/README.md), where one host links two Orb crates
that export the same interface.

A native host can lend the Orb values a component cannot be given. The struct marked `#[inputs]`
is the argument of `orb(..)`, and of `orb_named(..)` after the name and API version, one value for
every service of the Orb, which the host builds: `notebook::orb(notebook::Inputs { .. })`. It stays the author's struct, out of the WIT, so its
fields may hold anything, such as `Rc` handles or closures. An Orb has at most one, visible to the
Orb module, without generic parameters.

A service reads them in its function marked `#[create]`,
`fn(&Inputs, &Declaration) -> tembra::Result<Self>`, naming the inputs `super::Inputs` or through a
`use` from the service's module, which builds each object of the service, a
key and a principal, before its first call, and builds it again for the new code when the host
reloads the Orb with `Host::reload`. The `Declaration` gives the object's address and declares its
state, its resources and its tasks. What the create returns is the object's environment: the
service struct may then have fields, and its methods borrow them through `&self`, a receiver the
WIT leaves out. Without a `#[create]`, a service stays a unit struct whose methods take no `self`.
Only a native host builds such objects, so the component has no bridge for the service.

```rust,ignore
#[service]
pub struct Notes {
    title: String,
}

impl Notes {
    #[create]
    fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
        let address = declaration.address()?;
        Ok(Self { title: (inputs.title)(&address) })
    }

    pub fn title(&self) -> String {
        self.title.clone()
    }
}
```

What every object of the Orb shares comes from the free function marked `#[root]`,
`fn(&Inputs, &Declaration) -> tembra::Result<T>`, the Orb's create: `orb(..)` hands it to
`Orb::create`, so the host runs it once when it installs the Orb, before any object is built. Its
`Declaration` declares what the Orb holds for its lifetime: its resources, with `resource_async`
for an asynchronous open that depends on other resources or an asynchronous close, its background
tasks, and the references it keeps. A `#[create]` reads the value as an `Rc<T>` with
`declaration.orb::<T>()`, and may keep it for its methods. An Orb has at most one, visible to the
Orb module, outside every service's module.

```rust,ignore
pub struct Catalogue {
    books: Cell<u32>,
}

#[root]
fn catalogue(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Catalogue> {
    Ok(Catalogue { books: Cell::new(0) })
}

pub mod shelf {
    use super::{Catalogue, Inputs};

    impl Shelf {
        #[create]
        fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
            Ok(Self { catalogue: declaration.orb::<Catalogue>()? })
        }
    }
}
```

`Host::install` commits the Orb before it runs the root, so a root that fails makes `install`
return its error and leaves the Orb installed: installing it again is refused with the code
`invalid` and the reason `orb_installed`. `Host::reload` runs the root and the creates again for
the new code, but refuses with the code `unsupported` and the reason `task_restart` while a task
that the root or an object declared is still running, such as the task of the native fixture's
`worker`, which runs until the host closes.

A native-only module, such as one with `#[inputs]`, may export nothing: an Orb whose only content is
its `#[root]`, or root resources, runs what they declare while the host keeps it installed, such as
a background task. Its WIT is then an empty world, and `orb(..)` registers no service.

Likewise, a service that its `#[create]` builds may have no method: its objects only run what the
create declares, such as tasks, while they are referenced. Its interface is empty in the WIT. A
contract plans no service for an empty interface, so `orb(..)` registers the service without a
signature, beside the services of its contract's plan.

Like any native-only module, a module with a `#[create]` or a `#[root]` serves only a native host.
They name `Declaration` and `tembra::Result`, which the facade has only with `host`, so the crate
depends on `tembra` with `host` on native targets and compiles the module only there, under
`#[cfg(not(target_arch = "wasm32"))]`, as the native fixture's manifest and its `notebook` do:

```toml
[dependencies]
tembra = { version = "0.3.0", default-features = false, features = ["macros"] }

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
tembra = { version = "0.3.0", default-features = false, features = ["macros", "host"] }
```

`#[service(key = main)]` and `#[service(principal = "name")]`, alone or together, guard the
address of the service's objects: the native factory refuses an object at another key than
`["main"]` with the code `forbidden` and the reason `key`, or of another principal with the reason
`principal`, before the create runs. A component could not check them, so they make the module
native only. A host-lifetime object belongs to the principal `host`, so `lifetime = host` takes no
other principal.

A method that returns `tembra::Result<T>` answers `T`, which is all its WIT result carries, or
fails the call with its error, for a local and a portable caller alike: `tembra::Result` is the
call's error channel, which a method that uses `?` on the runtime's results needs, such as the
value of a resource its environment holds. Any other `Result<T, E>` is a value, a WIT `result`.
The runtime's `Result` exists only where the facade links the runtime, so a module with such a
method is native only.

A method may also take the call's `&Context` among its parameters, for the caller's principal or
the call's cancellation. The WIT, the codec and the tuple of arguments leave it out, and the native
side passes the call's own context there. Only a native host has a context to pass, so such a
module is native only.

A `pub fn` marked `#[local]` is a method for native callers only, for values that exist only in
the host process, such as a closure or a type without serde. The WIT leaves it out, with the types
only it uses, which need no WIT spelling; the native side registers it with `local_method` under
the name it would have in WIT, so a local caller passes its arguments as for any method, or calls
it through the service's client, and a portable caller is refused with `LocalValue`. No other
method of the service, local or portable, may take that name, and a service without a `#[create]`
keeps at least one portable method for its interface. Such a module is native only too.

A component build refuses a native-only module: in a build for `wasm32`, each marker that makes it
native only, `#[inputs]`, `#[create]`, `#[root]`, an address guard, a method's `&Context` parameter
or `tembra::Result` result, and `#[local]`, is a compile error at the marker, all reported at once.
Compile such a module for native targets only, as above.

The codec reads and writes the JSON form compiled and TypeScript callers send and validate: the
arguments as an array, `null` too without parameters; a record as an object of its fields, keyed by
the lowerCamelCase form of their WIT names; an enum as the WIT name of its case; a variant and a
`Result` as `{"tag": .., "val": ..}`, without `val` for a case or a side that carries nothing, the
record of a case with named fields as an object; an option as `null` or the value; 64-bit integers
as exact numbers; a flags as an object of the flags set, each `true`, which reads a flag left out, or
`false`, as unset. A float crosses only when finite and not `-0`, and an `f32` only when it narrows
to such a number too: a value the codec refuses fails the call as its arguments, before the method
runs, and a result it cannot write fails it as its result. Free JSON, `serde_json::Value`, crosses
as a string that holds its text. Natively, a text that holds no JSON fails only that call, with the
reason `arguments`. A component has no error channel for it: its method panics and traps, as any
panic in a component method does, and the trap takes the revision down for every caller, each
later call and every other object failing as `unavailable`, until a reload installs the Orb again.
A newtype crosses as its field, read back through its `TryFrom`, which a `From` implements too: a
value it refuses fails only that call, with the error's message and the reason `arguments`. A
component reads a newtype through `From` instead, as it has no channel for that refusal but a trap,
so a newtype only a refusing `TryFrom` makes is native only: a component build of the module fails,
naming it. Each type of the module that enters the WIT, and each newtype, reads and writes its
JSON in its own module, through a hidden trait of the Orb module. A record, a variant, an enum or a
flags of an interface the module implements is the bindings' type, which implements the same trait
in the Orb module, written from the interface's WIT, wherever the WIT defines it: in that
interface, or in one it `use`s from, which the world imports.

With `context` on the attribute, both builds expose the principal, address, cancellation and
diagnostics of the current callback. In a native service, the method, the `#[create]` and an
object task's `scope.root` future each run under their own context. A component initializer reads
its object's context. The principal belongs to the admitted root and remains available after
cancellation. `log` attributes each record to the Orb. A future polled outside a callback of its
Orb receives `ContextError::Outside`.

A `#[wit_resource]` struct is natively a value the Orb issues as a capability of its resource type,
as `tembra::portable::Issuable` names it: the resource's constructor and static functions, and a
function whose result holds the struct, alone or in an `Option`, a `Result`, a `Vec` or a tuple,
issue what they return into the call's result, and each method reads its `self` from the call. A
record or a variant holding the struct is component-only: a component's bridge wraps the resource
into the bindings' handle, while the native boundary carries a resource only beside the data, never
inside the JSON of a record, so where the runtime is linked the module's `orb()` answers an error
naming the field, as for all the native side does not cover yet, see the end of this section. A
tuple carries the resource beside its data in both builds:

```rust,ignore
impl Texts {
    /// A builder and the label it was started under: a tuple, where a record holding the builder
    /// would be component-only.
    pub fn labelled(label: String) -> (Builder, String) {
        (Builder::new(), label)
    }
}
```

The value belongs to the object that issued it, as a compiled exporter's belongs to its Store: it
closes, running its `Drop`, with its last owner, or when that object is reloaded or released or the
host closes. A method may be `async`: its call holds the value until it ends, through the guard of
`Receiver::guard`, so `&self` stays valid across its awaits, as in a component, also when the Orb is
reloaded meanwhile, after which the value closes once the call has ended. An owned resource
argument consumes the original value at its issuing object. The native client takes its generated
handle by value, including handles nested in lists, options, results and tuples; the provider still
takes its authored resource struct. The implicit method receiver remains borrowed. Explicit borrows
and authored resource records or variants retain their existing restrictions.

Native resource methods and static functions may take the invocation's `&Context`, once and at
any position among their parameters. The contract and the transported arguments leave it out.
The method receives the actual invocation, including its address, principal, context values and
cancellation signal. A return spelled `tembra::Result<T>` supplies the transport error channel;
the WIT result is `T`. For example, `tembra::Result<Result<Option<Update>, String>>` returns a
WIT `result<option<update>, string>` while keeping transport failures outside that domain result.
These signatures make the module native only, just as they do for service methods. Compile the
module under `#[cfg(not(target_arch = "wasm32"))]`; a component build rejects these markers.
WIT constructors remain synchronous and return the resource itself. Use a static factory when
creation needs a transport result or asynchronous execution.

These functions have no local entrypoint, so the service's client calls them portably, through the
codec, and answers each resource as its handle type, `<Resource>Handle`, `BuilderHandle` for
`Builder`, public in the resource's module. A handle owns the resource's `Owned` handle, whose drop
drops the resource, and has one async method per method of the resource, which takes the call's
`&Context` first, as the client's do. Every host handle call returns `tembra::Result<WitValue>`,
including a nested result when the WIT declares `result`; this existing client interface applies
to both native and compiled providers. The client offers the resource's constructor as
`new_<resource>` and each static function as `<resource>_<function>`, and a function whose result
holds the resource answers a handle in its place, alone or nested in a list, an option, a result or
a tuple, each handle naming its own value:

```rust,ignore
// In a native host, under a root context, with a reference to the `texts` object.
let texts = text::texts::TextsClient::new(reference);
let builder: text::texts::BuilderHandle = texts.new_builder(&context).await?;
assert_eq!(builder.push(&context, 'a').await?, 1);
let (labelled, label): (text::texts::BuilderHandle, String) =
    texts.labelled(&context, "b".into()).await?;
assert_eq!((labelled.text(&context).await?, label), (String::new(), "b".into()));
drop(builder); // drops the resource: the Orb's value closes
```

Two methods of one name on a client, such as a function `new_builder` of the service beside the
constructor of `Builder`, make the module's `orb()` answer an error naming both, where the runtime
is linked.
`BuilderHandle::try_from(owned)` wraps an `Owned` handle of the resource, such as one
`call_portable` delivers. An `Owned` handle of another resource type comes back as the error, still
open, so a caller holding a resource of an interface with several resource types can try the
handle type of each in turn; `Owned::from(handle)` gives the owned handle back, to move the
resource into a call's arguments. See [owned WIT resources](../../docs/rust.md#owned-wit-resources).

A native service can declare its [`#[state]`](#kernel-managed-state) in `#[create]` with
`declaration.state(initial)?`. Build the initial value from the create inputs and use the returned
`State<T>` to read it. If the create leaves the state undeclared, the factory declares it from
`Default`. On reload the declaration keeps and validates the retained value.

Clone the handle into a `declaration.task` and use `state.update(&context, ...)` within the
task's `scope.root` operation. `context.state::<T>()?` can also obtain the handle in an
invocation on the owner. The kernel checks the context on each update. The generated static
accessors return `StateError::Outside` in the create and task. See the [declaration and task
example](../../docs/state.md#declare-wit-state-natively).

The kernel retains the Rust state value. A native host can read or observe it with
`reference.state::<Count>()?` when `Count` is the state type. A read of the stored Rust type
shares its `Rc`. A view of a component's state decodes its canonical WIT value, including exact
64-bit fields.

A [`#[resource]`](#resources-of-the-orbs-root) of the Orb's root serves a native host as it serves
a component. `orb(..)` gives each Orb it builds a table of its resources, which the Orb's create
fills, declaring each with `Declaration::resource_async` before the `#[root]`, if any, runs: the
host opens each with its `#[open]` function once the create returns, after the resources it
[depends on](#resources-of-the-orbs-root), once for the Orb and before any object of it is built,
and closes it, through its `#[close]` function, when it removes the Orb, before the resources it
depends on. A reload keeps it while its version and its dependencies stay the same, and replaces it
at a new version or with a dependency it replaces, as [above](#resources-of-the-orbs-root). The value lives in the host, one per Orb, so a crate
installed twice under two names has two of each.
`with` gives the open value to the methods of every service of the Orb and the functions of their
WIT resources, which the native side runs with their Orb's table around each poll of their future,
as for the `context` functions, and to the `#[open]` and `#[close]` functions of its resources,
which run with that table too.
In a `#[root]`, a `#[create]` or a task, the generated `with` returns
`ResourceError::Outside`. It returns `Closed` for a resource that is not open in the current
scope and `Busy` for a reentrant use of the same value. If a `#[root]` returns an error, the
create fails before the resources open.

An import of another Orb's interface, [plain](#importing-another-orbs-interface) or
[by key](#importing-another-orbs-interface-by-key), serves a native host through awaitable calls,
including functions whose WIT calling convention is synchronous. The struct `Providers`, generated beside `orb(..)`, names the Orb that
answers each import, a `tembra::Provider` of its name and API version, under the name of the
import's module, `gauge` or `gauge_ref`. `orb(..)` takes it last, `orb(providers)` or
`orb(inputs, providers)`, and so does `orb_named(..)`, so a host that leaves an import without a
provider does not compile:

```rust,ignore
let orb = metering::orb(metering::Providers {
    gauge: tembra::Provider::new("meters", 1),
    gauge_ref: tembra::Provider::new("meters", 1),
})?;
```

The Orb requires each provider, with the signature of the interface, as the plan of a compiled Orb
requires the provider an installation selects, so the host refuses the Orb without it. An import of
an interface of types only needs no provider, as `cargo tembra build` binds a component's to
nothing: `Providers` leaves it out. In place of the bindings' import module, the Orb module names a
module of the same name, with the interface's types and functions, all `async` in both builds and
taking their parameters owned. Natively each writes its arguments as the boundary's JSON, calls the provider
through the kernel, under the context of the method running, and reads the result back. A call the
method stops awaiting, a future it drops before the answer, is cancelled, and the method ends once
that call has ended, unless its own call is cancelled, as a component's executor cancels and joins
an import its callback abandons. A plain import reaches the provider's `main` object, of the
principal `host`, through a reference the Orb's create declares, as a component's root does; the
view of an import by key acquires the object of a key under the principal of the call, whose root
holds the claim: a view dropped releases it when the call settles, and a `get` that fails releases
it at once, as in a component. A call that fails, or whose arguments or result the codec refuses, ends its importing callback
with that error. A component traps when the provider fails. A generated import returns
`Result<T, ContextError>`, where `T` is the declared WIT return type. A keyed `get` preserves
its own WIT result inside this context result. The context error is `Outside` when no callback
can issue the operation. Native methods, `async #[create]` factories, and futures inside an
object task's `scope.root` can await imports. Components can issue imports from an admitted
initializer or method. A component's `func` wrapper calls the synchronous binding when polled.
An `async func` import can suspend. Native admission can suspend for either calling convention.

An importing method is `async fn`, deriving an `async func` export in both builds. A fixed-WIT
export must explicitly declare `async func` when its implementation awaits an import. The macro
rejects a calling-convention mismatch and does not rewrite that contract. Rust checks that awaits
occur in an asynchronous function; the macro does not infer indirect calls through helpers or
traits. For other component work to advance during an import, the pinned bindings require the
import itself to be `async func` too. Keep synchronous pure providers synchronous.

Imported resources are non-cloneable wrappers backed by `portable::Owned` natively and the existing
component handles in Wasm. Constructors
are awaitable `iface::Resource::new(..)` calls, static functions are awaitable associated functions,
and methods, synchronous or asynchronous in WIT, are awaitable `&self` methods. Results preserve
nominal identity through lists, options, tuples, results, records and variants. Records and variants
holding resources have native handle-bearing types in the import module. An explicit owned
argument moves its existing owner through the portable payload. A dropped imported handle follows
the same callback settlement checkpoint as a compiled import; physical receiver loans remain
owned by their admitted calls. Reload retires the issuing revision, and closure uses the existing
reference errors. Keyed service views retain their separate reference claims.

See [native WIT composition](../../docs/native-imports.md) for shared-source examples and limits.

The resources of a service's objects serve a native host too: the factory of the service declares
each on the object's declaration, in the order the component lists them, after the root's resources
and the object's earlier ones it depends on, so the host opens them with the object and closes them
when the object goes. `with` on such a resource gives the value of the object running the call in
the service's methods and in the functions of its WIT resources, and in the `#[open]` and `#[close]`
functions of the object's later resources; elsewhere, in a contribution, a method of another service
or a root resource's functions, it returns `ResourceError::Outside` in both builds. An `#[open]`
that answers `Err`
fails the creation of that object alone, with `unavailable/resource` and the error's text, as a
component's does. With the `context` option, an `#[open]` or `#[close]` function reads the
`context` natively as a component's does: the host runs it outside any call, in a context of the
resource's owner, so `log` writes for the Orb, `object()` is the owning object's address for a
service resource and, for a root resource, an empty key with the principal `host`, as in a hook
contribution, and `cancelled()` answers the resource's own cancellation in an `#[open]`.
`principal()` is `host`, as a component and natively. The
[service resource example](../../examples/rust-orb-service-resource/README.md)
logs from its openers and closers both ways.

A [contribution to a hook](#contributing-to-a-hook) serves a native host too. `Providers` names the
Orb that declares each hook the module contributes to, under the name of the hook's module,
`guard`, and the Orb requires the hook of it, with the signature of its callback, as the plan of a
compiled contributor does. `orb(..)` adds each contribution with its priority, after the services:
the kernel runs it in the hook's plan, whether a native or a compiled Orb declares the hook, and
it reads the hook's input with the codec, runs the author's function and writes its answer back.
It runs in the Orb's root, as a component's contribution does: with the root's resources, its
imports and the call's `context`, whose `object()` is an empty key and the principal `host`, and
with no state. Contributions are a standard capability of the native host. A
[hook declaration](#declaring-a-hook) serves native hosts through the same prepared signatures
and existing `Hook` compositions. Each service object binds handles in its own `Declaration`,
and `Hook::run(input).await` uses the actual invocation context and caller's plan. Encoding uses
the generated WIT codecs, so author types acquire no `Clone` or serde requirements. Participant
errors end the caller with their transport error. Cancellation, release, reload and closure use
the runtime's existing admission and physical settlement. The facade's `host` feature provides
both hook declarations and contributions. Generated hooks
expose `run`; terminal observation remains available through the runtime's `HookHandle` API.

The bindings of the kernel's `tembra:guest` package, which a module with a state, a root resource
or the `context` option imports, are a module named `tembra` inside the Orb module, which hides the
facade there: such a module names the facade `::tembra`, as in `::tembra::Result<Self>` and
`use ::tembra::Declaration;`.

Today the native side covers services whose functions take and return numbers, `bool`, `String`,
`char`, free JSON, records, enums, variants, flags, newtypes, `Result`s, and `Vec`, `Option` and
tuples of them, the types of an implemented or imported interface or of a hook among them, WIT
resources as above, states, the resources of the Orb's root and of a service's objects, imports of synchronous and
asynchronous interfaces and their owned resources, and contributions to hooks. Native exporter
records holding resources remain outside this slice. Other unsupported cases, such as a WASI
import, an explicit `borrow<T>` parameter, a stream, a future or an
`Option` of an `Option`, which the boundary's JSON cannot tell from `None`, and the other cases
above, leaves the module compiling where the runtime is linked: its `orb()` and `orb_named(..)`,
which take the inputs if the module has an `#[inputs]` struct and no providers, answer an error
with the code `unsupported` and the reason `native`, naming the item, so only a host that installs
the Orb fails. Cargo enables the facade's `host` for an Orb crate whenever another crate of the
build does, so a compile error there would also fail builds that never install the Orb, such as
`cargo check --workspace`. A component build of the same module is unaffected.

## Moving an existing Orb to these rules

An Orb written before the macro left its types to their author needs these changes. The state
ABI now uses structural WIT types: reload from legacy JSON state is refused while an object retains
that state. Start new objects with the typed revision or migrate data explicitly outside this
automatic reload path. Serde naming and flatten attributes no longer define retained state.

A state supplies `Default`; Serde derives may be removed when no other code needs them
(see [kernel-managed state](#kernel-managed-state)):

```rust
// Before: the macro added the derives.
#[state]
pub struct Count { pub total: i64 }

// After: the author's.
#[state]
#[derive(Default)]
pub struct Count { pub total: i64 }
```

Types reached by state need no Serde derives. A field whose type has no `Default`, an enum for
instance, needs one of its own when the state derives `Default`:

```rust
// Before: only the state was marked.
pub enum Phase { Open, Closed }

// After: the type the state reaches, with the case it starts from.
#[derive(Default)]
pub enum Phase {
    #[default]
    Open,
    Closed,
}
```

A `#[flags]` struct becomes a record: the macro has no WIT `flags` of its own, and a struct of
`bool` fields is a record. The struct has no bit operations, so code that combined flags sets
the fields. The flags of a consumed package keep
working, as the bindings' types:

```rust
// Before.
#[flags]
pub struct Pen { pub filled: bool, pub dashed: bool }

// After.
#[derive(Clone, Copy, Default)]
pub struct Pen { pub filled: bool, pub dashed: bool }
```

A contract type is named by a path or a `use`, not through a glob or `crate::`. The error gives
the line to write:

```rust
// Before.
use super::model::*;
pub fn first() -> Entry { /* ... */ }
pub fn all() -> crate::books::model::Entry { /* ... */ }

// After.
use super::model::Entry;
pub fn first() -> Entry { /* ... */ }
pub fn all() -> super::model::Entry { /* ... */ }
```

An alias that is more than a path, `type Entries = Vec<Entry>;`, is written out where it is used,
and a type declared outside the Orb module is moved into it, or the contract is written in WIT
(see [what the macro reads](#what-the-macro-reads)).

A module type that entered the WIT stays the author's, so it has what its author derives, and not
what the bindings' type had. Add the derives it needs, `Clone`, `Copy`, `Debug` and `PartialEq`
among them, and an import the replaced type used to hide, `std::fmt` for a hand-written `Display`
for instance. Where it holds a consumed type, which has `Clone`, `Copy` and `Debug` only, a
derive of another trait on the author's type needs the author's impl on the consumed one (see
[the types of a consumed interface](#the-types-of-a-consumed-interface)). An enum's `Debug` prints
what the author derives, `North` where the bindings' type printed `Heading::North`. That is no
compile error: a test, a log line or a message that compared the text changes.

A state field can retain a data type from an imported interface directly. For a type from an
implemented interface or a hook, convert it into a local state type.

Turning a `#[flags]` struct into a record changes the WIT, `flags pen` into `record pen`, and the
JSON a portable caller reads and writes, from an object of the flags set to an object holding
every field, `true` or `false`. A compile succeeds, so nothing in `cargo check` shows it: an Orb
that imports the interface was built against the old WIT and no longer pairs with the provider at
installation, which compares the interface's contract. Raise the version of the providing package
and rebuild the Orbs that import it together.

An Orb written before every service lived in a module of its own moves in four steps; until
each is done, the macro or rustc refuses the module on the item, with the fix in the error:

1. Put each `#[service]` in an inline module of its own, `pub mod <service in snake_case>`, with
   its `impl` blocks, its `#[state]` and its `#[wit_resource]` structs. The `#[root]`, the
   `#[inputs]` struct, the root's `#[resource]` structs and the `#[hook]` items stay outside every
   service's module.
2. Drop `service = Name` from `#[state]` and `#[wit_resource]`: the module that holds the item says
   which service owns it, the nearest service's module above it.
3. Name through `super::` what the Orb module holds, from the service's module: `context`, the
   module of an imported interface, an implemented one or a hook, and the types the services share,
   `use super::{context, greeting, Entry};`.
4. A native host names the service's client, and a WIT resource's handle, through the service's
   module: `english::greeter::GreetingClient` where it named `english::GreetingClient`.

```rust
// Before.
#[tembra::orb(package = "example:counter@1.0.0", context)]
mod tally {
    #[state(service = Counter)]
    #[derive(Default)]
    pub struct Count { pub total: i64 }

    #[service]
    pub struct Counter;

    impl Counter {
        pub fn add(by: i64) -> Result<String, String> {
            Count::update(|count| count.total += by).map_err(|error| error.to_string())?;
            let count = Count::read().map_err(|error| error.to_string())?;
            let principal = context::principal().map_err(|error| error.to_string())?;
            Ok(format!("{principal} counts {}", count.total))
        }
    }
}

// After.
#[tembra::orb(package = "example:counter@1.0.0", context)]
mod tally {
    pub mod counter {
        use super::context;

        #[state]
        #[derive(Default)]
        pub struct Count { pub total: i64 }

        #[service]
        pub struct Counter;

        impl Counter {
            pub fn add(by: i64) -> Result<String, String> {
                Count::update(|count| count.total += by).map_err(|error| error.to_string())?;
                let count = Count::read().map_err(|error| error.to_string())?;
                let principal = context::principal().map_err(|error| error.to_string())?;
                Ok(format!("{principal} counts {}", count.total))
            }
        }
    }
}
```

The WIT, the interfaces' names and the contract stay the same: only the Rust paths move. The
compile-fail cases `service_in_the_orb_module`, `two_services_in_one_module`,
`service_module_inside_another`, `state_outside_every_service`,
`wit_resource_outside_every_service`, `state_naming_its_service`, `root_in_a_service_module`,
`inputs_in_a_service_module` and `hook_in_a_service_module` show each error.

Tests cover author-owned derives and `Default`, WIT state without Serde, scoped state names,
unsupported state shapes, and the unchanged public contract naming and conversion rules.

## Moving a hand-written service to the macro

A native service written by hand with the runtime's builder, `Service::new(name, factory)` and its
`method(..)`s, keeps working as it is. Its names are the author's, often a service named like its
Orb and snake_case methods, and its JSON is whatever serde writes for its types. Moved to the
macro, as a `#[service]` struct with an `impl` block of `pub fn`, the service gets a WIT contract,
which compiled and TypeScript callers read, and its callers name, pass and receive other things:

- The service is named `<orb>::<interface identity>`: `<orb>` is the name the host installs the Orb
  under, from `[package.metadata.tembra]` or `orb_named(..)`, and the interface is the struct's
  name in kebab-case, in the Orb's package, unless `#[service("..")]` names the one it implements.
  `Plotter` of `example:calculator@1.0.0`, in an Orb installed as `calculator`, is
  `calculator::example:calculator/plotter@1.0.0`, the name a caller gives `Host::get` in place of
  the one the author chose.
- A method is named by its WIT name, the kebab-case form of its Rust name, for local callers too:
  `give_up` is `give-up`. The service's client keeps the Rust name, `give_up`.
- A local caller passes the arguments as a tuple of the parameters in WIT order, `()` without
  parameters, where each hand-written method chose its own argument type, such as `(T,)`, `()`,
  `[Value; 0]` or a struct of every argument. A portable caller sends them as a JSON array in WIT
  order, `[]` or `null` without parameters. A struct a method took whole is a record parameter,
  sent as `[{..}]`, unless its fields become the parameters.
- The fields of a record and the flags of a flags are keyed by the lowerCamelCase form of their WIT
  names, `dashedLine` for `dashed_line`, and an enum's cases are their WIT names, `north` for
  `North`, where serde writes the Rust names.
- A variant and a `Result` cross as `{"tag": .., "val": ..}`, without `val` for a case or a side
  that carries nothing, where serde writes an externally tagged `{"Rect": ..}` or `{"Ok": ..}`, or
  the tag of an internally tagged enum beside its fields. A case with named fields carries a record
  of its own, `<enum>-<case>`: the case `Rect { width, height }` of `Shape` carries a `shape-rect`.
- WIT has no generics, so a type that enters the WIT takes no type parameter. A record generic over
  what it holds, such as a page of any item, is written as a concrete record for each use, such as
  a page of notes whose items are a `Vec<Note>`; a type parameter reads as a type the module does
  not declare, a compile error.
- Free JSON, `serde_json::Value`, stays the author's type in the methods and crosses as a WIT
  `string` that holds its JSON text: a portable caller sends and receives the text, where the
  hand-written method took and gave the JSON itself. A local caller passes the value as before.
- A newtype, `struct Id(String)`, crosses as its field, as serde writes it, and is read back
  through its `TryFrom` natively and its `From` in a component: one that only a refusing `TryFrom`
  makes is native only, see [what the macro reads](#what-the-macro-reads).

The rest is as in [using the Orb natively](#using-the-orb-natively): a method whose error fails the
call returns `tembra::Result<T>`, an object's environment comes from a `#[create]`, and a method
that takes or returns host values is `#[local]`; each makes the module native only.

The native fixture's `calculator` shows the changes. Its plotter draws shapes:

```rust,ignore
#[tembra::orb(package = "example:calculator@1.0.0", context)]
pub mod calculator {
    pub enum Shape {
        Dot,
        Square(u32),
        Rect { width: u32, height: u32 },
    }

    pub mod plotter {
        use super::Shape;

        #[service]
        pub struct Plotter;

        impl Plotter {
            /// The area of a shape, or why it has none.
            pub fn area(shape: Shape) -> Result<u64, String> {
                /* .. */
            }
        }
    }
}
```

Its tests name, send and receive what the right column holds, where a hand-written service would
take and give what serde writes, in the left column:

| By hand, with serde                      | With the macro                                      |
| ---------------------------------------- | --------------------------------------------------- |
| a service `calculator`                   | `calculator::example:calculator/plotter@1.0.0`      |
| a method `give_up`                       | `give-up`                                           |
| `"North"`                                | `"north"`                                           |
| `{"Square": 4}`                          | `{"tag": "square", "val": 4}`                       |
| `{"Rect": {"width": 2, "height": 3}}`    | `{"tag": "rect", "val": {"width": 2, "height": 3}}` |
| `"Dot"`                                  | `{"tag": "dot"}`                                    |
| `{"Ok": 6}`                              | `{"tag": "ok", "val": 6}`                           |
| `{"filled": false, "dashed_line": true}` | `{"filled": false, "dashedLine": true}`             |
| `[1, 2]` as free JSON                    | `"[1,2]"`                                           |

```rust,ignore
// In a native host, under a root context.
let plotter = Rc::new(host.get(
    "calculator::example:calculator/plotter@1.0.0",
    vec!["main".into()],
    "host",
)?);
let rect = Shape::Rect { width: 2, height: 3 };
let area = plotter.call::<_, Result<u64, String>>(&context, "area", (rect,)).await?;
assert_eq!(area, Ok(6));
let rect = json!([{ "tag": "rect", "val": { "width": 2, "height": 3 } }]);
let area = plotter.call_portable::<_, Value>(&context, "area", rect).await?;
assert_eq!(area, json!({ "tag": "ok", "val": 6 }));
let client = calculator::plotter::PlotterClient::new(plotter);
assert_eq!(client.area(&context, Shape::Rect { width: 2, height: 2 }).await?, Ok(4));
```

## Items under `#[cfg]`

An attribute macro reads the module before the compiler evaluates the `#[cfg(..)]`s in it. On the
items the macro reads into the WIT and into `orb(..)`, a `#[service]` struct, an `impl` block of
one, a `pub fn` or the `#[create]` of such a block, the function marked `#[root]`, a function or a
struct marked `#[hook]`, and a sub-module that holds a service, the root or a hook, the macro
evaluates them itself: it expands the module once per combination of their distinct predicates.
Each copy of the module leaves out the items its combination rules out and goes through
`#[tembra::orb]` again under the `#[cfg]` of its combination, and the compiler keeps the one copy
whose combination holds. So a Cargo feature can add a service, a method, the Orb's root or a hook:
the WIT, the signatures, `orb(..)` and the contract the macro writes are those of the configuration
being built.

```rust,ignore
pub mod notes {
    #[service]
    pub struct Notes;

    impl Notes {
        pub fn add(text: String) -> u32 {
            /* .. */
        }

        #[cfg(feature = "archive")]
        pub fn archive() -> u32 {
            /* .. */
        }
    }
}

/// The service's module, and the service with it, goes with the feature.
#[cfg(feature = "archive")]
pub mod shelf {
    #[service]
    pub struct Shelf;

    impl Shelf {
        pub fn count() -> u32 {
            /* .. */
        }
    }
}
```

A predicate counts once however often it is written, and `not(feature = "archive")` is the same
predicate as `feature = "archive"`, turned over. A module takes at most 4 distinct predicates, 16
copies; a 5th is a compile error at its `#[cfg]`. A copy left with nothing to export, every
service of the module under a `#[cfg]` that does not hold, is a compile error that names the
configuration of the build. The copies name the macro as `::tembra::orb`, through the facade the
crate depends on, by the name `crate = ".."` gives it if any.

Any other `#[cfg]` is left to the compiler. On a field of the `#[inputs]` struct, which `orb(..)`
takes whole, or on a sub-module holding no service, root or hook, such as `#[cfg(test)] mod tests`,
it works as anywhere else; on another item the macro reads, such as a `#[state]`, a `#[resource]`
or a type that enters the WIT, it is a compile error, since the macro would read the item in every
configuration. A `#[cfg_attr(..)]` wrapping a `#[cfg(..)]` on an item of this section is a compile
error too: the macro evaluates the plain form alone. A `#[cfg]` on a `#[service]` struct leaves its
module behind, so a `#[state]`, a `#[wit_resource]` or a `#[resource]` there is a compile error in
the configuration that leaves the service out; put the `#[cfg]` on the service's module instead, as
`shelf` above does, and the module's items go with the service.

The contract the macro writes follows the last build that compiled the crate for itself, with its
features. `cargo test --all-features` writes the contract of every feature, and a later
`cargo tembra build`, which compiles the component with the crate's default features, writes that
configuration's back. When consumers use a committed source contract, commit the configuration
they build against: for a component, run `cargo tembra build` last before committing the source
default `contract/`; for a native-only crate, use its default-feature build. Contracts written to
Cargo's output directory are build artifacts. Consume them through the supported
[output directory](#canonical-package-inputs-and-build-outputs) and official tooling without
committing a source mirror.

## What it generates

The macro rewrites the module, or each copy of it under `#[cfg]`, see
[items under `#[cfg]`](#items-under-cfg), with:

1. `pub const WIT: &str`, the derived WIT text. When Cargo compiles the crate's library for
   itself, as the primary package, the macro also writes `<world>.wit` and its standard packages
   under `deps/` in the [selected output directory](#canonical-package-inputs-and-build-outputs).
   The source default is `<crate>/contract/`; a Cargo output or build-tool override writes
   directly to its selected directory. The consumed packages are nested whole, and files change
   only when their content changes. Dependencies and the Orb modules of integration tests,
   benches, binaries and binary examples write nothing. An example built as a library with
   `crate-type = ["lib"]` still writes there, since the macro does not distinguish it from the
   primary library. The writer removes a former world of the same nominal package and version,
   preserving other packages and unrelated files. Each Orb module therefore needs its own
   package and a distinct world name. Consumers that read a directory through WIT tooling need
   one root package in that directory; use distinct output directories for distinct packages.
2. the same text as a `tembra:wit` custom section of the Wasm module, and the manifest, the
   declared hooks with their composition, the contributions with their priorities, the
   services that chose a lifetime or a linger, the views of the interfaces imported by key with
   the interface each reaches, and the `wit` directory, as a `tembra:manifest`
   section. `cargo tembra build` reads them and packages the contract exactly as written here,
   with the `///` comments the binary type section loses, the hook imports the linker drops
   because nothing calls them, and every consumed package nested whole, not the part the
   component happens to call;
3. only with the `no_std` option, the freestanding Wasm prelude: `#[global_allocator]` on
   `dlmalloc` and a `#[panic_handler]` that traps, under `#[cfg(target_arch = "wasm32")]`; std
   guests keep their standard runtime, and host checks require no Wasm target. The panic handler
   goes through the facade's hidden `__freestanding!`, which drops it when the facade links `std`,
   through `host` or `contracts`, on wasm32 too: std brings its own. When the macro
   refuses the module of a `no_std` guest, the prelude comes with its error, which is then the
   only one the compiler reports; when it refuses a `crate = ".."` that names no Rust identifier,
   the prelude writes its panic handler without the facade, whose name it does not know;
4. `generate!({ inline: WIT, world, generate_all, runtime_path })`, the official `wit-bindgen`
   macro, called through the facade's re-export of the version whose rules the macro follows,
   with the bindings' runtime reached there too, and the WIT
   as a string, plus `path` for a single consumed directory. Canonical path lists are embedded
   directly in that string. With a state, a resource or
   the context, the kernel's `tembra:guest` package nested in the inline text, unless the consumed
   directory holds it already, as a contract `cargo tembra build` wrote does in its `deps/`; that
   copy, as every copy of a bundled package the directory holds, used or not, must be a file of
   `deps/` itself, the bundled file line for line, whatever its line endings, or, for a WASI
   package, an encoded package the tools merge with it; the macro names any other, and asks to
   remove a copy of the kernel's package an encoded package holds, since it brings that package
   itself. With a WASI import, the WASI packages it needs are nested the same way, from the
   sources `tembra-contracts` bundles.
   With a hook declared from a consumed package, also `with` on the hook's import, mapped to its
   export module, so the bindings generate no import of the hook, and a second `generate!` in the
   hidden module `__tembra_declared`, of a world importing the hooks alone, whose `with` maps the
   types each hook defines to the export's and the interfaces they use to the first invocation's
   modules: `run` calls that import, and the hook's types have one Rust type.
   For WIT state, the component bindings derive comparisons on the generated mirrors and on
   imported data types the state reaches. The author's local types need no additional derives.
5. for each record, enum and variant of the module, `From` in both directions between the
   author's type and the bindings', written in the type's module, where its private fields are
   visible: a record field by field, an enum and a variant case by case, a case with named fields
   into the record of the case, each part through `Into`, the identity for a scalar, a string or a
   consumed package's type and the generated `From` for a type of the module, inside lists,
   options, results and tuples too, a resource of the module wrapped into its handle type or taken
   back from it. The bindings name a field or a case from its WIT name, `type_` for `r#type`, so
   each side keeps its own names;
   `pub use exports::...::guard;` for each contributed hook, each hook declared from a consumed package and each
   implemented interface, and `pub use ...::guard;`, the import module, for each hook declared from
   a consumed package. Orb imports get public modules with owned, awaitable functions and resource
   wrappers; keyed imports get the same API through their view. Raw component bindings live in a
   private module. `pub use ...::context;` appears with the `context` option, inside
   `tembra::__guest!`, so only in a component build;
6. the author's items, unchanged;
7. a private struct implementing the `Guest` trait of every interface, derived or implemented,
   but that of a service its `#[create]` builds, by forwarding to the author's functions, hook
   callbacks and each WIT state's initializer and
   `resources-init` callbacks included, with a trapping callback for each declared hook, and
   `export!` under `#[cfg(target_arch = "wasm32")]`, so that a native build defines none of the
   component's export symbols; the resource trait of each `#[wit_resource]` struct on the struct
   itself, its constructor and methods forwarded and each type of the module converted, each handle wrapped, or taken back, at the boundary; with a declared hook, `run` on its struct, calling the hook's import, and, for a hook derived from `input = Type`, `From` in both directions between the author's types it reaches and the import side of the bindings too, whose copy of each type is another Rust type of the same WIT definition;
8. with a state, its `Default` requirement, structural codecs and `read`/`update` functions;
   a bounded generated-mirror cache in component builds, cursor-checked typed field and root-list
   patches, and native access to the state each method's object declared; typed `initial` and
   `validate` exports that check the value and run the author's `#[validate]` rule;
9. with a resource, one slot in the component's memory per root resource, filled by the `#[open]`
   function and emptied by the `#[close]` one, and one table per service resource, holding each
   object's value under the handle its open answered, and the `with` function on each resource
   type, which reaches the slot, or the running object's value in the table, in a component build,
   inside `tembra::__guest!`, and natively, inside `tembra::__host!`, the resource of the Orb whose
   method runs, from a hidden table of the Orb's root resources that the Orb's create fills, or of
   the object whose method runs, from a table per object that the service's factory fills,
   declaring each resource after the root's and the object's earlier ones it depends on;
10. inside `tembra::__host!`, so only in a native build that links the runtime, `pub fn orb()`, or
    `orb(inputs)` with an `#[inputs]` struct, which builds the Orb named by the manifest through
    `pub fn orb_named(name, api_version, ..)`, whose Orb's create declares the root's resources and
    runs its `#[root]`, from one
    hidden function per service, written in the service's module and declaring the codec of each
    of its methods, and the state of its objects, if they own one, next to the service's typed
    client, `<Service>Client`, the handle type of each WIT resource, `<Resource>Handle`, in the
    resource's module, an `include_bytes!` of the manifest, and a hidden trait that each
    type of the module entering the WIT implements in its own module, reading and writing its JSON;
    with the `context` option, the native `context`, whose functions read the call each method's
    future runs for, see [using the Orb natively](#using-the-orb-natively).

The crate must list `dlmalloc` (feature `global`) among its dependencies only with `no_std`.
WIT state needs no direct `serde` or `serde_json` dependency: generated native codecs reach the
facade's value representation. `wit-bindgen` it does not list: the facade's `macros` feature brings
the version whose rules the macro follows, and the generated code reaches it there.

## Limits

- A component holds one Orb module, of its crate or of a dependency. A crate with several Orb
  modules builds natively, each module an Orb of its own, and so does an Orb crate whose
  dependency holds an Orb module, but its component would hold the WIT of both in one `tembra:wit`
  section, which `cargo tembra build` does not read, and export the kernel's interfaces twice. So
  a build for wasm32 fails, with an error whose symbol says how to split the crates,
  `A component holds one Orb module, ...`: a crate holding two fails to compile on the second
  module, "symbol `A component holds one Orb module, ...` is already defined"; a component whose
  dependency holds one fails to link, "duplicate symbol: A component holds one Orb module, ...".
  Put each Orb module a component serves in a crate of its own, and what another crate uses of it
  in a crate without one. `cargo check` for wasm32 defines no symbol, so it passes.
- WASI interfaces are imported, never implemented: serving incoming HTTP, an export of
  `wasi:http/handler`, is not expressed, and a WASI interface's types and handles stay out of a
  derived signature, also where another Orb's interface `use`s them. An Orb consumes another
  Orb's WIT by importing an interface, plainly or by key, implementing one or contributing to a
  hook, and passes the interface's data types on as they are. A view takes the name of the
  interface imported by key, so two interfaces of one name are not both imported by key.
- A hook derived from `input = Type` shares the module's types, defined in the hook's interface; its input is a record, an enum, a variant, a newtype, a scalar, a string or a list, of the module's own types, and a newtype, alone or held, converts to each side of the hook's bindings, the export's and the import's copy of the record its field holds. `run` hands the import a string, a list, or a record or variant holding one by reference, as the bindings take them, and lends an option, a result or a tuple over them piece by piece, as the bindings borrow it, copying its other parts.
- A service's functions are associated functions without `self`, unless the service's
  `#[create]` builds its objects, natively; the methods of a `#[wit_resource]` struct take
  `&self`, and none takes `&mut self`. Besides a service's state, a resource's fields, the root's
  resources and the fields of a service its `#[create]` builds, data lives in `static`s, as in
  the compiled fixtures of `executor-wasm`.
- A `#[resource]` outside every service's module belongs to the root, one per Orb, and one in a
  service's module to each object of that service; each opens after the resources its `depends`
  names and closes before them. The `#[open]` and `#[close]` functions take no arguments besides
  the value.
- A state is a record with an author-supplied `Default` and a generated WIT codec. Its schema
  copies local types and uses data types from imports. A native create can supply a value from
  its inputs. Lists stored as root fields support sparse indexed edits. Deeper subtrees use
  replacement. See [kernel-managed state](#kernel-managed-state) for the shapes and typed errors.
- Types: records, enums, variants and the scalar, string, list, option, result and tuple types;
  64-bit integers cross the boundary exactly. A struct of `bool` fields is a record; a `flags`
  enters only as the type of a consumed interface. A consumed interface's data
  type, named through its module, crosses as the consumed package's own type, see
  [the types of a consumed interface](#the-types-of-a-consumed-interface). A `resource` is a
  `#[wit_resource]` struct or the handle of an imported interface. A derived function takes either
  as an owned parameter, a struct only in the interface that defines it, and returns only a struct
  of its own interface; an implemented interface takes the owned handles its WIT says. A borrowed
  parameter, `borrow<t>`, is not derived: the runtime refuses it at installation today ("borrow
  requires a dedicated interpreter value adapter"). No `stream` or `future`. `()` is nothing only
  as a function's result or a side of a `Result`, which WIT then leaves out: `Result<T, ()>` is
  `result<t>`, `Result<(), E>` is `result<_, e>` and `Result<(), ()>` is `result`; `Option<()>` has
  no equivalent, use `bool`. A function carrying `Option<Option<T>>`, an option of an option, is
  refused on the parameter or the result that holds it, itself or in a type of the module, as the
  runtime refuses it in a signature: write an enum of the module with a case for each in its place,
  as the error says.
- An implemented interface is fixed by its WIT: the `impl` adds no function to it. A state is a
  local record with an independent structural schema.
- A record, an enum or a variant that enters the WIT stays the author's type, with its derives,
  its attributes, `#[serde(..)]` and an explicit discriminant included, and the impls the Orb's
  modules write for it, `Display` on a function's error among them, as written: the bindings' type
  is internal to the generated code, and the macro carries nothing onto it. The macro converts the
  author's type to and from the bindings' at the boundary, `From` in both directions written in
  the type's module, where its private fields are visible, inside lists, options, results and
  tuples too; a call converts each value once. The bindings name its fields and cases from their
  WIT names, which the conversions use on their side, so the author's names are free, `r#type` and
  a case `HTTP` included; a field or a case whose kebab-case form is no WIT identifier is a compile
  error naming it. A case with named fields, `Refused { reason: String }`, enters the WIT as a
  record of its own, `<enum>-<case>`, `outcome-refused`, which the bindings give the case as a
  tuple payload and the conversions fill field by field; another type or a function of the
  interface whose WIT name is the record's is a compile error. WIT state defines state-only
  types in the state interface and uses shared data from its defining interface. A resource a
  public method's type holds is wrapped into the bindings' handle type and taken back from it.
  The bindings generate separate import and export types for data defined in a derived hook's
  interface. A data-only interface supplies one binding type when a hook and a state share data.
  A trait the author's type needs of what it holds, `PartialEq` on a record holding a
  consumed record, which its bindings give `Debug`, `Clone` and `Copy` only, as
  [the types of a consumed interface](#the-types-of-a-consumed-interface) says, is the compiler's
  error on the author's derive.
- The macro reads a type that enters the WIT before the compiler evaluates `#[cfg(..)]` and
  `#[cfg_attr(..)]`. The type, a field, a newtype's field, a case or a case's payload under
  `#[cfg(..)]`, written plainly or under `#[cfg_attr(..)]`, beside any other attribute there,
  which the WIT would hold in every configuration, is a compile
  error; the type keeps its other attributes, any other `#[cfg_attr(..)]` included, which the
  compiler evaluates on the author's type.
- The macro writes the code serving a struct marked `#[state]`, `#[resource]` or `#[wit_resource]`,
  and the code calling the `pub fn` of a WIT resource and a function marked `#[constructor]`,
  `#[validate]`, `#[open]` or `#[close]`, before the compiler evaluates `#[cfg(..)]`, and that code
  names the struct or the function in every configuration: such a struct, such a function, the
  `impl` block holding it or a sub-module holding either under `#[cfg(..)]`, written plainly or
  under `#[cfg_attr(..)]`, is a compile error. A `#[service]` struct, its `impl` blocks and their
  `pub fn` and `#[create]`, the `#[root]`, a `#[hook(..)]` item and a sub-module holding one of
  these take a plain `#[cfg(..)]`, which the macro evaluates itself, see
  [items under `#[cfg]`](#items-under-cfg); one under `#[cfg_attr(..)]` there, which the macro
  cannot evaluate, is a compile error that points to the plain form.
- Keep no `wit/` directory in the crate: `wit-bindgen` loads it on its own and finds the package
  twice.

## Async implementations of existing WIT

An implemented interface keeps the calling convention written in its WIT. Implement an
`async func` with `pub async fn`, including resource methods and static factories. The macro
forwards the future with `.await` through the official `wit-bindgen` async bindings; it does
not run an executor or block the guest thread. Those bindings use `wit-bindgen`'s `async` feature,
which the facade enables.

For example, given an existing interface:

```wit
interface feed {
  resource updates {
    next: async func() -> option<u64>;
  }
  subscribe: async func() -> updates;
}
```

```rust,ignore
#[tembra::orb(package = "example:consumer@1.0.0", wit = "wit")]
mod events {
    pub mod feeding {
        #[service("example:events/feed@1.0.0")]
        pub struct Feed;

        impl Feed {
            pub async fn subscribe() -> Updates {
                Updates
            }
        }

        #[wit_resource]
        pub struct Updates;

        impl Updates {
            pub async fn next(&self) -> Option<u64> {
                Some(1)
            }
        }
    }
}
```

Async functions can await asynchronous imports, and a resource's `&self` borrow remains valid
while its method is suspended. A function's async or sync declaration must match the existing
WIT; a mismatch is a macro error. Constructors remain synchronous; use an async static factory
when construction needs to await work. Rust-first declarations also retain `async` in the WIT
they derive.

`just test-orb-macro` builds real guests and exercises host-controlled suspension and resumption
of an interface factory, a resource method and a static factory on both execution engines.
