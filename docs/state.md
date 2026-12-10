# State

Each object can declare one versioned state value.
Use fields in that value to group related data.
The kernel stores the adopted value ID, revision and state version.
It notifies observers after adoption.

## Change and observe SDK state

Inside an SDK method with a declared `state` handle, use a synchronous change function:

```ts
state.update(ctx, (current) => ({ ...current, count: current.count + 1 }));
```

The SDK validates the candidate. A rejected candidate leaves the current state unchanged.
The kernel checks the call, owner and revision before adoption.

The SDK freezes state objects and arrays recursively. Unchanged branches can retain their
identity. `state.value` reads the current snapshot. An earlier snapshot keeps its earlier value.
`select(compute)` creates a read-only projection of the current state.
It caches the value or failure for the current input by `Object.is` identity.
Selections can be chained. Selected values are frozen.
Reading `.value` throws if the source is invalid or the current projection failed.
`select(compute)` throws if the initial projection fails.

`subscribe(listener, { onError })` delivers the current value immediately, then changes by
`Object.is` until detached. The options are optional.
If the current value fails, subscription throws and registers no listener.
A later projection failure reaches `onError`, including failures from an inner selection.
The value listener skips that input. The host or RPC client reports the projection failure once
per failing input, and the subscription stays active.
After an error reaches `onError`, the next valid value is delivered even if it equals the last
delivered value. Without `onError`, delivery remains change-only.
Exceptions from either callback go to error reporting. Adopted state remains available to other
observers. Releasing a reference detaches its subscriptions.

## WIT state

A Rust `#[state]` declaration defines a data-only WIT record for initialization, reads, updates,
observations and reload. The state type supplies `Default`. A native `#[create]` can set the initial
value from its inputs. A component uses `Default`. See [supported Rust shapes](rust.md#reactive-state-and-deadlines).

The generated `read` and `update` accessors return `Result<T, StateError>`. Use them in methods and
WIT resource calls of the owning service. A create, an object task, a hook contribution or a
different service gets `StateError::Outside` from these accessors. Use a native state handle in a
create or task. Cancelled updates return `StateError::Cancelled`. An invalid WIT value or a
`#[validate]` refusal returns `StateError::Refused` and keeps the previous value.

Generated components can reuse snapshots by owner and revision and send typed field or list
patches. The host checks the schema and the kernel checks ownership and revision before adoption.
The SDK shares unchanged immutable branches when applying a patch to a snapshot its codec issued.
Complete-state size limits still apply. Copying a changed list and validating the candidate can
take time proportional to the state size.

### Generated type names

The state interface uses the WIT names of its data types. State-only Rust definitions use their
kebab-case names. A type shared with a derived service or hook is defined once in a data-only
interface such as `checkout-types`. The service and the state interface both `use` that definition.
This lets the component import the shared data without importing the service's methods. Data from
an imported interface keeps its WIT name. The snapshot's `value` field and the initializer refer to
the state record by name.

```wit
interface checkout-types {
  enum watch-status { starting, watching, unavailable }
  record notice { revision: u64, status: watch-status }
}

interface checkout {
  use checkout-types.{notice, watch-status};
  last-notice: func() -> notice;
}

// Excerpt from the generated state import.
interface state-checkout {
  use checkout-types.{notice, watch-status};
  record cursor { owner: u64, revision: u64 }
  record snapshot { cursor: cursor, value: notice }
  variant status-change { keep, set(watch-status) }
}
```

The generated TypeScript client uses `Notice` for both the method result and
`StatefulReference<Notice>`. If a Rust-only type and a WIT import have the same name, the import
keeps its name and the Rust-only type takes a module prefix. Other type clashes use defining
interface or module prefixes. Helpers take a `state-` prefix when their names are taken. The macro
reports the conflicting names if the qualified spelling is also taken.

### Declare WIT state natively

In a macro service, call `declaration.state(initial)?` once in `#[create]` to set the initial value.
The generated factory uses `Default` if the create leaves the state undeclared. The call returns
the object's `State<T>`. A method or an object task can also obtain the handle with
`context.state::<T>()?`. The create can use `state.read()?` to see the value the object holds.

Clone the handle into a task declared by the object. Run each update inside `scope.root` to get
the object's invocation context. This fragment uses an input for the initial value and applies
values supplied to the task. The [native session fixture](../crates/orb-macro/native-fixture/src/sessions.rs)
shows the complete Orb and its validation rule.

```rust,ignore
#[create]
fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
    let state = declaration.state(Progress { done: inputs.start })?;
    let steps = inputs.steps.clone();
    declaration.task(move |scope| {
        Box::pin(async move {
            for done in steps {
                let state = state.clone();
                scope
                    .root(move |context| {
                        Box::pin(async move {
                            state.update(&context, |progress| progress.done = done)?;
                            Ok(())
                        })
                    })
                    .await?;
            }
            Ok(())
        })
    })?;
    Ok(Self)
}
```

For a service built with `Service::new`, implement `WitState` for the Rust state record. Define
the state import and initializer interfaces in WIT and add the role to the selected world:

```wit
/// @tembra-state example:rpc/counter@1.0.0 {"binding":"example:rpc/state-counter@1.0.0","init":"example:rpc/state-counter-init@1.0.0","version":1}
world provider {
  import state-counter;
  export state-counter-init;
  export counter;
}
```

With the `authoring` feature, read the WIT with `tembra::contracts::Contract::from_dir` and use
`StateContract::from_prepared`. A host can also use `StateContract::new` with prepared bytes
and the service, binding, initializer and version from the WIT role. Build the state contract
at service registration. Register it with `Service::state::<T>(state_contract)` and call
`declaration.state(initial)?` in the factory. The factory must declare a value of that type.
For generated RPC methods, also set the ABI signature with `Service::signature` and attach the
prepared bytes with `Service::contract`.

Implement `WitState::encode` and `decode` with exact integer values, lower camel case record
fields and the canonical WIT shapes. Implement `duplicate` to copy a candidate for an update,
`normalize` for WIT value rules and `validate` for the service's rule. See the [complete native
WIT contract](../crates/tembra/tests/support/rpc-state.wit) and [native RPC provider](../examples/rust/rpc.rs).

### State handles and reload

- `State<T>::read` returns an `Rc<T>` snapshot. `readable()` exposes selections and subscriptions,
  and `snapshot()` returns the kernel revision and state version.
- `update` checks the context before running the closure. A context of another object, Orb or
  host, or a context without an object invocation, fails with `forbidden/state_owner`.
  Cancellation before or during a change fails with `cancelled`. If the object is gone, the
  handle returns `gone/state`. Object removal also cancels its tasks.
- `update` runs the closure once on a candidate. The state handle normalizes and validates that
  candidate before adoption. If reentrant code adopts a revision first, `update` returns the
  retained value and discards its candidate. `update_at` and the adapter form `replace_at`
  return `conflict/state_revision` when the expected revision is stale. Closure side effects
  are outside this revision check.
- Each adoption creates a revision and notifies observers. For a periodic refresh, compare the
  new data with a snapshot before calling `update` when you only need to publish changes.
- A reload checks the structural schema, state version and retained value. The create runs again.
  Its declaration keeps and validates the retained state and discards the proposed initial value.
  Replacement while an affected native one-shot task is active fails with
  `unsupported/task_restart`. A schema or version change requires explicit migration or a
  new object.

Rust hosts observe WIT state with `reference.state::<T>()?`, where `T: WitState`. The resulting
`Readable<T>` works with native and compiled providers. Its observers detach when the reference is
released. Use `Declaration::internal_state` for private Rust state. Its `InternalState<T>` handle
supports local reads and observation. Reference reads and RPC snapshots require WIT state.

### Update TypeScript consumers

A generated client for a service with WIT state exposes `StatefulReference<State>`. Use
`client.reference.state.value`, `.select` and `.subscribe`. A generated stateless client exposes
`ReferenceBase`. Use a property check in a generic observer:

```ts
import type { ReferenceBase, StatefulReference } from "@syntropika/tembra-sdk";

function observeNodeClient<T>(
  client: { reference: ReferenceBase | StatefulReference<T> },
  listener: (value: Readonly<T>) => void,
): (() => void) | undefined {
  if ("state" in client.reference) return client.reference.state.subscribe(listener);
}
```

The SDK exposes WIT 64-bit integers as `bigint`, absent options as `null`, and lists as immutable
plain arrays. Numeric text remains text. The generated client checks state and method results in
local and RPC calls. Malformed input to this validation raises `TembraError` with
`code === "invalid"`, `reason === "wit_value"` and a `path` such as `messages[3].role`
(`$` for the whole value). After subscription, malformed updates go to the host or RPC observer
error handler. Listeners receive valid snapshots.

## Migrate from 0.10.1

Upgrade the Rust crates and TypeScript SDK together. Rebuild every component with the updated
toolchain and regenerate its WIT and TypeScript clients. The generated state callbacks and the
reserved `tembra:guest/resources` and `tembra:guest/context` imports have new result types.

| Previous API or shape                                            | Replacement                                                                                                                              |
| ---------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `typed-state` Cargo feature                                      | Remove the flag. WIT state is part of the standard host.                                                                                 |
| `Declaration::typed_state(...)` and `TypedStateContract`         | Use `Declaration::state(initial)` and `StateContract`. For a hand-written service, register `Service::state::<T>(contract)`.             |
| `Declaration::state(initial, version, validate)` (0.9)           | Use the same WIT declaration, or `Declaration::internal_state` for private state.                                                        |
| `State<T>` from `internal_state`                                 | Use `InternalState<T>` and `read()` in place of `value()`.                                                                               |
| `reference.state::<Value>()` or `reference.state::<Option<X>>()` | Read a WIT record with `reference.state::<T>()` where `T: WitState`.                                                                     |
| Generated state `read` and `update` accessors                    | Handle `Result<T, StateError>` from `read` and `Result<(), StateError>` from `update`. Read separately when you need the retained value. |
| Generated resource `with`                                        | Handle `Result<R, ResourceError>`.                                                                                                       |
| A task calling a service method to change state                  | Clone `State<T>` into the task and call `state.update(&context, ...)` inside `scope.root`.                                               |
| `ReferenceBase<State>` and `ReferenceBase<never>`                | Use `StatefulReference<State>` and `ReferenceBase`, respectively.                                                                        |
| Optional progress or string revision at the root                 | Put it in a one-field record, such as `Progress { latest: Option<ModelProgress> }` or `Settings { revision: String }`.                   |
| `usize` counters, UUID values and maps                           | Use `u32` or `u64` for counts, `String` for UUIDs and `Vec<(K, V)>` for maps.                                                            |

Use imported data types directly for fields such as session context or agent status. Keep the
root as a record. If the stored shape changes, convert externally persisted data before
declaring the new state. See [reload behavior](updates.md#prepare-commit-or-abort).

## Boundary behavior

- A generated update returns unit on success. Use `read` for the retained value after the update.
- State refusals carry their kernel code, reason and message across the component boundary.
  Hand-written Rust codecs also check their encoded shape before admitting a native value.
- A native `#[create]` may be asynchronous to await Orb imports. An object task inherits context
  and imports during its `scope.root` operation. The component parity scenarios use the state
  initializer and an admitted method, the compiled entry points for those operations.
- A dynamically acquired TypeScript reference reveals its state through a `"state" in reference`
  check. For a TypeScript service definition, state inference uses the handle its factory returns.
