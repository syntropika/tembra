# State

Each object can declare one versioned state value.
Use fields in that value to group related data.
The orb supplies a synchronous validator.
The kernel stores the adopted value ID, revision and state version.

## Change state

Inside an SDK method with a declared `state` handle:

```ts
state.update(ctx, (current) => ({ ...current, count: current.count + 1 }));
```

An update follows these steps:

1. Read the current value and revision.
2. Build and validate a candidate value.
3. Check the call, owner and revision.
4. Adopt the candidate.
5. Notify observers after adoption.

A rejected candidate leaves the current state unchanged.
An old revision cannot overwrite a newer revision.
The state change function must finish synchronously.

## Read and observe

In JS, state contains plain data. The SDK freezes objects and arrays recursively.
Unchanged branches can retain their identity.
`state.value` reads the current snapshot.
An earlier snapshot keeps its earlier value.

`select(compute)` caches a derived value.
`subscribe(callback)` receives the current value, then changes, until detached.
Selectors use `Object.is` to decide whether their result changed.
For an array length, select `items.length`; a different length produces a different number.
Observer failures are reported without undoing an adopted change.

Rust `State<T>` uses checked updates and returns `Rc<T>` snapshots.
The validator belongs to the Rust service. `readable()` exposes native selections and subscriptions;
a reference-bound readable expires when its reference is released.

## WIT state

Rust `#[state]` declarations derive a data-only WIT schema shared by initialization, reads,
updates, observations and reload validation. Author types need `Default`; Serde attributes do
not control the state shape. JavaScript observes WIT 64-bit integer fields as `bigint`, optional
values as `null`, and lists as immutable plain arrays. Numeric text remains text.

Generated guests cache snapshots by owner and revision and send typed field or list patches.
The host checks the schema; the kernel checks ownership and revision before adoption.
A stale or cancelled commit retains the authoritative snapshot without replaying the mutation.
The author validates canonical candidate data before attempting a commit, so an author refusal
can precede a stale or cancelled commit. SDK callers still observe cancellation of their call.

The SDK validates changed patch payloads and shares unchanged immutable state branches. Only
snapshots issued by that checked state codec use this path; other input receives full validation.
Complete-state size limits still apply. The native host checks a prepared patch and validates
its candidate once before adoption. Native snapshot cloning, changed-list copies, guest mirror
conversion and author validation can still scale with state size; patching does not make every
update constant-time.

A nested update of the same state can commit before the outer update applies its candidate.
The outer `update` then returns `Ok` with the authoritative retained value, discarding its stale
candidate without retrying the closure. The same rule applies if other reentrant code commits
between the snapshot read and apply; nesting is an example, not a separate conflict policy.
Earlier side effects of the closure are not rolled back. Avoid reentrant mutations when an
outer candidate must be adopted.

Reloading WIT state requires the same structural schema and version. Switching from internal
state, changing field types, and adding state to a live stateless object require replacing
the object or migrating its persisted data before declaration. Existing dynamic SDK state
migrations remain supported. See [Rust state types](rust.md#reactive-state-and-deadlines) for
supported shapes.

### Migrate a native Rust Orb

Replace `Declaration::state(initial, version, validate)` with a `#[state]` declaration in an
`#[orb]` module. The macro writes the WIT state role with the service's contract. Rebuild
the Orb and regenerate its client from the emitted WIT.

For a service authored directly with `Service::new`, enable the `typed-state` feature on
`tembra`. Define the state record and the state import and initializer interfaces in the
service's WIT. Put a `@tembra-state` line in the selected world's documentation:

```wit
/// @tembra-state example:rpc/counter@1.0.0 {"binding":"example:rpc/state-counter@1.0.0","init":"example:rpc/state-counter-init@1.0.0","version":1}
world provider {
  import state-counter;
  export state-counter-init;
  export counter;
}
```

With the `authoring` feature, read that WIT with `tembra::contracts::Contract::from_dir`.
For a parser-free host, encode the prepared contract at build time. At runtime,
`TypedStateContract::new` takes those bytes and the service, binding, initializer and version
from the same WIT role. For generated RPC calls, set the service's ABI signature with
`Service::signature` and attach the prepared bytes with `Service::contract`.

```rust,ignore
let state_contract = TypedStateContract::from_prepared(
    contract.prepared().clone(),
    "example:rpc/counter@1.0.0",
)?;

let state = declaration.typed_state(
    serde_json::json!({ "count": 0, "started": false, "blob": "", "ownerId": u64::MAX }),
    state_contract,
    validate,
)?;
```

Use exact integer JSON numbers in Rust, the field spellings emitted for the SDK, and
`null` for absent options. The version comes from the WIT role. Keep the existing business
validator and apply updates through the returned `State<Value>`. Start a fresh object when
switching from previously declared Serde state. Explicitly convert any externally persisted
values into the WIT record before calling `typed_state`. See the [complete native WIT
contract](../crates/tembra/tests/support/rpc-state.wit) and [native declaration](../examples/rust/rpc.rs).

Use `Declaration::internal_state` for Rust state used only by the owning implementation.
Its returned `State<T>` and `State::readable` support local reactive work. Reference reads,
reference-bound observers and RPC snapshots require WIT state.

### Update TypeScript consumers

Upgrade the crates and `@syntropika/tembra-sdk` together to 0.10.1 and regenerate the
client. Use `client.reference.state.value`, `.select` and `.subscribe` directly. They
expose the generated WIT type, including `bigint` fields. Method results use the same
validation in local and RPC clients. A malformed value raises `TembraError` with
`code === "invalid"`, `reason === "wit_value"` and a `path` such as
`messages[3].role` (`$` for the whole value). After subscription, malformed updates go
to the existing host or RPC observer error handler. Listeners receive valid snapshots.

See [native state](../crates/runtime/src/state.rs), [SDK state](../packages/ts/sdk/src/state/binding.ts)
and [state migration](updates.md).
