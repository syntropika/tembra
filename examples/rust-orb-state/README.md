# Rust Orb with kernel-managed state

This example writes a compiled Orb whose state belongs to the kernel, not to the component. The
`counter` Orb has one service, `counter`, and one state, `Count`, with a rule of its own. Its
methods read and update the state through the kernel, which stores only what the rule accepts;
the host observes the state through a reference, with no method call, sees an update refused, and
reloads the Orb with a fresh component instance while the count stays.

| File                         | Role                                                                                                   |
| ---------------------------- | ------------------------------------------------------------------------------------------------------ |
| `counter/src/lib.rs`         | The Orb: `#[state]` on a struct with a `#[validate]` function, `Count::read()` and `Count::update(..)` |
| `counter/contract/tally.wit` | The contract `cargo tembra build` wrote: the kernel's state interfaces in the world                    |
| `host/src/main.rs`           | The wiring: subscribes to the state, calls `add`, reloads, calls again; it defines no Orb              |
| `run.sh`                     | Build, show the contract, run the host                                                                 |

## The state

```rust
/// The state of one counter object: its total and the number of additions made.
#[state(version = 1)]
#[derive(Default)]
pub struct Count {
    pub total: i64,
    pub steps: u32,
}
```

`#[state]` marks the struct as the state of the objects of a service: the service whose module
holds it, `Counter` here, which sits beside `Count` in `pub mod counter`. The kernel keeps exactly one state per object, so a service
has one state struct; `version` is what the kernel compares when the Orb is reloaded. The macro
generates `Count::read()` and `Count::update(|count| ...)`. The initial value is
`Count::default()`. WIT defines the state shape independently of Serde; no author serialization,
cloning or equality derives are needed. `total` is an `i64`: the WIT says `s64`, and the
executor carries 64-bit integers exactly across the boundary. JavaScript observers receive
`bigint` values at these positions; numeric strings remain strings.

```rust
impl Count {
    /// The rule of this state: a total never goes below zero.
    #[validate]
    pub fn validate(&self) -> Result<(), String> {
        if self.total < 0 {
            return Err(format!("a total of {} is below zero", self.total));
        }
        Ok(())
    }
}
```

A state may carry its rule: a function of its `impl` block marked `#[validate]`, of the shape
`fn(&self) -> Result<(), String>`, under any name. Then `Count::update` returns
`Result<Count, String>`: the closure's result is validated before the kernel stores it, and a
refusal leaves the previous value in place, so `add` returns a `result<count, string>` in the WIT.
The same function answers the kernel on a reload, when the new instance is asked whether it
accepts the value it inherits; a refusal fails the reload and the running revision keeps serving.
Without the marker, a function named `validate` is ordinary Rust, and a reload still checks that
the inherited value reads as a `Count`.

The generated world imports a typed state interface and exports its typed initializer. Their
records contain `total: s64` and `steps: u32`, including the values used to initialize, read,
patch and validate state. Checked metadata associates these interfaces with the counter service.
The executor serves the state import itself: the installer requires and grants nothing.
The generated code may reuse a snapshot while the kernel's object identity and revision match,
then send only changed fields. A stale or cancelled update returns the retained state without
rerunning the mutation closure. The kernel remains responsible for adoption and notification.

## Build

Run from the repository root.

```sh
cargo install --path crates/cargo-tembra
cargo tembra build --manifest-path examples/rust-orb-state/counter/Cargo.toml
```

The summary names the state next to the service:

```text
exports, the services of counter:
  counter::example:counter/counter@1.0.0  methods: add, read
kernel-managed typed state: example:counter/counter@1.0.0, version 1 (example:counter/state-counter@1.0.0)
imports: none; the installer grants nothing
```

## Run

```sh
cargo run --manifest-path examples/rust-orb-state/host/Cargo.toml -- examples/rust-orb-state/counter/artifacts/counter.orb.wasm
```

```text
observed state      {"steps":0,"total":0}
observed state      {"steps":1,"total":5000000000}
add(5000000000)  -> ok {"steps":1,"total":5000000000}
observed state      {"steps":2,"total":4999999998}
add(-2)          -> ok {"steps":2,"total":4999999998}
add(-6000000000) -> refused: a total of -1000000002 is below zero
reloaded            component instances: 1
read()           -> {"steps":2,"total":4999999998}
observed state      {"steps":3,"total":4999999999}
add(1)           -> ok {"steps":3,"total":4999999999}
```

The `observed state` lines come from `reference.state::<Count>()?.subscribe(..)` in the host: the
first with the initial value, then one per update the kernel adopts, before the method returns. The
refused addition reaches no observer: the validator stopped it in the component, before the kernel
saw a new value, and `add` reports it as the `err` case of its WIT `result`. The reload installs a
second load of the same artifact as a new revision: the new instance validates the count it
inherits, the old component instance is retired (`instances: 1` once the handover settles), the
object and its state remain, and `read` returns the count the previous instance left. A count kept
in a `static` would have restarted from zero. `run.sh` runs the three steps in order. The
executor's `compiled_state` test shows the other outcome of a reload, a value the new instance
refuses, with the running revision kept.

## Limits

A state belongs to one service object and is reached only by that service's methods: a call runs
on one object, and the kernel refuses an update from any other context. The Orb's root is not an
object, so a hook contribution has no kernel state; a root resource is what it can use, see
[the hook contribution example](../rust-orb-hook-contribution/README.md#why-the-counts-are-a-resource-not-a-state). The
state schema follows WIT field and case names, even if the author's Serde attributes use other
names, flatten records or tag enums differently. The root must be a data-only record; supported
fields include WIT scalars, records, variants, lists, options, results and tuples. Resource-containing or
recursive state, opaque JSON, unsupported external types and containers, and 128-bit integers
are rejected at compile time. Nested options are outside the portable profile. Floating-point
values must be finite; stored negative zero becomes positive zero.

A reload checks the structural schema and version before decoding and validating retained
state. Changing a field type or name is refused, even if the old and new values could have the
same JSON spelling. There is no automatic state migration. Crossing between generated typed
state and the low-level legacy JSON state interface also requires an explicit migration outside
this API. Source Orb state remains dynamic, and previously rounded integers cannot be recovered.
