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

## Typed component state

Rust `#[state]` declarations derive a data-only WIT schema shared by initialization, reads,
updates, observations and reload validation. Author types need `Default`; Serde attributes do
not control the state shape. JavaScript observes WIT 64-bit integer fields as `bigint`, optional
values as `null`, and lists as immutable plain arrays. Numeric text remains text.

Generated guests index owner snapshots in a least-recently-used cache per state type. Each cache
keeps at most 1,024 entries and an estimated 16 MiB of retained snapshot payload. The estimate
includes the snapshot's inline storage, string capacities and list allocations; allocator
overhead and fragmentation are outside that estimate. One snapshot larger than the budget is
kept alone, so the cache never rejects otherwise valid state merely to meet its retention budget.
Every access checks the authoritative owner and revision before reusing a snapshot. Eviction
only causes another checked read; it never changes the retained state or retries a mutation.
Guests send typed field or list patches.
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

Reloading typed state requires the same structural schema and version. Incompatible schemas,
legacy/typed transitions and adding typed state to an already live stateless object need an
explicit migration adapter; this API does not provide one. Existing dynamic SDK state migrations
remain supported. See [Rust state types](rust.md#reactive-state-and-deadlines) for supported shapes.

See [native state](../crates/runtime/src/state.rs), [SDK state](../packages/ts/sdk/src/state/binding.ts)
and [state migration](updates.md).
