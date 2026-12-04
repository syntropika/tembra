import { portableState } from "./portable-state.ts";

// Own state is bounded JSON; reference snapshots may select the portable observation profile.
(() => {
  /** Copy and freeze data without silently changing dates, functions, integers or cycles. */
  function protectValue(
    value: unknown,
    ancestors = new Set<object>(),
    depth = 0,
    portable = false,
  ): ObservedState {
    if (depth > 64) throw new Error("State nesting exceeds the supported profile");
    if (value === null || typeof value === "string" || typeof value === "boolean") return value;
    if (portable && typeof value === "bigint") return value;
    if (
      typeof value === "number" &&
      Number.isFinite(value) &&
      !Object.is(value, -0) &&
      (portable || !Number.isInteger(value) || Number.isSafeInteger(value))
    )
      return value;
    if (typeof value !== "object" || ancestors.has(value))
      throw new Error("State requires finite JSON data without cycles");
    if (
      !Array.isArray(value) &&
      Object.getPrototypeOf(value) !== Object.prototype &&
      Object.getPrototypeOf(value) !== null
    )
      throw new Error("State objects require a JSON data codec");
    if (value === null) return null;
    ancestors.add(value);
    const copy = Array.isArray(value)
      ? Array.from(value, (item) => protectValue(item, ancestors, depth + 1, portable))
      : Object.fromEntries(
          Object.entries(value).map(([name, item]) => [
            name,
            protectValue(item, ancestors, depth + 1, portable),
          ]),
        );
    ancestors.delete(value);
    return Object.freeze(copy);
  }

  /** Enforce the bounded JSON profile for source-owned state. */
  function protect(value: unknown): Json {
    return protectValue(value) as Json;
  }

  /** Derive values only when the retained snapshot changes. */
  function selection(
    source: { readonly value: ObservedState },
    compute: (value: ObservedState) => ObservedState,
    portable: () => boolean,
  ): GuestReadable {
    let previous: ObservedState | symbol = Symbol();
    let previousResult: ObservedState | symbol = Symbol();
    let selected: ObservedState = null;
    const view = Object.freeze({
      get value() {
        const value = source.value;
        if (!Object.is(previous, value)) {
          const next = compute(value);
          if (!Object.is(previousResult, next))
            selected = protectValue(next, undefined, 0, portable());
          previous = value;
          previousResult = next;
        }
        return selected;
      },
      select(next: (value: ObservedState) => ObservedState) {
        return selection(view, next, portable);
      },
      subscribe() {
        throw new Error("Observable state subscriptions are not implemented by this profile");
      },
    });
    return view;
  }

  /**
   * Retain snapshot identity until its kernel revision changes. Each read names the retained
   * revision so the host may omit an unchanged value; a changed revision must carry its value.
   */
  function readable(read: (known: string | undefined) => Snapshot, portable = false) {
    let revision: string | undefined;
    let value: ObservedState = null;
    let portableSnapshot = false;
    const binding = {
      adopt(snapshot: Snapshot) {
        if (revision !== snapshot.revision) {
          if (!Object.hasOwn(snapshot, "value"))
            throw new Error("Host omitted a changed state value");
          const tagged = snapshot.portable === true;
          if (tagged && !portable) throw new Error("Unexpected portable own-state snapshot");
          value = protectValue(
            tagged ? portableState(snapshot.value) : snapshot.value,
            undefined,
            0,
            tagged,
          );
          portableSnapshot = tagged;
          revision = snapshot.revision;
        }
        return value;
      },
      get value() {
        return binding.adopt(read(revision));
      },
      select(compute: (value: ObservedState) => ObservedState) {
        return selection(binding, compute, () => portableSnapshot);
      },
      subscribe() {
        throw new Error("Observable state subscriptions are not implemented by this profile");
      },
    };
    return Object.freeze(binding);
  }

  globalThis.__tembraState = Object.freeze({ protect, readable });
})();
