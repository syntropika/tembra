# Updates

A replacement prepares new declarations before it adopts them.
The engine coordinates active work, resources and state.
The SDK exposes this process for JavaScript orbs and `.wasm` artifacts.
Rebuilding an isolated orb produces a new artifact that can replace the running one.
Trusted native declarations can also be replaced through the host. Their new callback
implementations must already be available in the application; Wasm artifacts can be loaded as data.

## Versions

| Version          | Meaning                                                 |
| ---------------- | ------------------------------------------------------- |
| API version      | The public orb contract that dependencies require.      |
| Code version     | The host's installed implementation snapshot for calls. |
| State version    | The shape of the object's stored state.                 |
| Resource version | The contract for a physical resource and its cleanup.   |

Compatible replacement keeps existing roots on their admitted code version.
New roots use the adopted version.
When a change needs exclusive access, the engine gates the affected scope.
It waits for roots that already used that scope, including their nested calls, and for owned tasks.
Older contexts cannot enter an upgraded scope after commit.

## Prepare, commit or abort

In the SDK, `host.reload([orb])` prepares and commits.
`host.prepare([orb])` returns a handle with `commit()` and `abort()`.
Both accept orb definitions and artifacts as `{ artifact, requires, grants, deniedImports }`.
Rust hosts use `Host::reload` with native or loaded Wasm orbs.
Start replacement outside a root that uses an affected scope.
Otherwise, replacement can wait for the root that is waiting for it.
A preparation deadline aborts an unfinished replacement.

For dynamic SDK state, increase the state version when the stored shape changes and provide
`migrate(previous, previousVersion)` in the state's options. Migration and validation finish
before the new state is adopted.

WIT state reload keeps the retained value when the structural schema and state version match
and validation succeeds. Replace the object or migrate its persisted data explicitly when the
shape changes. See [state handles and reload](state.md#state-handles-and-reload) and
[migration from 0.10.1](state.md#migrate-from-0101).

## Changing import permissions

Use `host.replacePermissions({ artifact, ...options })` in the SDK or
`Host::replace_permissions(orb, deadline_ms)` in Rust. Supply the same artifact for the
installed Orb with its complete updated set of bindings, grants and denials. To revoke
filesystem access, remove the filesystem grant and deny the declared filesystem imports.
To grant access again, omit those denials and supply the grant.

For both grant and revoke, the kernel fences the Orb's older revisions, cancels their active
calls and waits for physical settlement. The operation releases the old Stores and their
descriptors before it returns, even if a root still pins the old code version. A pinned root
keeps access to other Orbs and skips retired participants when it resumes a hook. Compatible
references to the replaced Orb use its new revision from new roots. Aborting preparation
restores admission to the old revision. Calls already cancelled during preparation stay cancelled.

## Resource reuse and recovery

Within one native heap, a compatible resource keeps its physical value.
After commit, the new declaration supplies its callbacks.
Increase its resource version when the value or cleanup contract changes.

An exclusive replacement closes the previous resource first.
If preparation fails, the engine attempts to restore the previous resource.
External effects are not a durable transaction.

A replaced isolated orb receives a new Wasm instance and its new grants. Its resources
are reacquired in the new heap even when their declared versions match; guest values
cannot cross isolated heaps.
For ordinary replacements, roots admitted before commit keep the previous instance until the
kernel releases their version.

See [core replacement](../crates/core/src/program/reload.rs) and [SDK replacement](../packages/ts/sdk/src/runtime/reload.ts).
