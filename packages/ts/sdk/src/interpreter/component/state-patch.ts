/** Immutable, validated snapshots and incremental private-wire size accounting. */
import { protect } from "../../values.ts";
import { VALUE_LIMIT } from "../codec.ts";

type RecordValue = Record<string, unknown>;
interface SnapshotSize {
  readonly size: number;
  readonly fields: ReadonlyMap<string, number>;
}

/** Retain provenance only for fresh, deeply protected snapshots issued by one state codec. */
export class StateSnapshots {
  readonly #sizes = new WeakMap<object, number>();
  readonly #roots = new WeakMap<object, SnapshotSize>();

  /** Protect a validated decoded snapshot and measure its exact canonical JSON wire once. */
  issue(wire: unknown, value: unknown): unknown {
    protect(value);
    if (value !== null && typeof value === "object" && !Array.isArray(value)) {
      const size = this.measure(wire, value);
      this.bound(size);
      const fields = new Map(
        Object.entries(value).map(([name, child]) => [name, this.size(child)]),
      );
      this.#roots.set(value, { size, fields });
    }
    return value;
  }

  /** Recognize only immutable snapshots this codec itself validated and issued. */
  has(value: unknown): value is RecordValue {
    return value !== null && typeof value === "object" && this.#roots.has(value);
  }

  /** Apply a Rust-checked patch without traversing or encoding unchanged state branches. */
  apply(current: RecordValue, wire: RecordValue, patch: RecordValue): unknown {
    const candidate = { ...current };
    const previousSize = this.#roots.get(current)!;
    const fields = new Map(previousSize.fields);
    let size = previousSize.size;
    for (const [name, raw] of Object.entries(patch)) {
      if (!Object.hasOwn(current, name)) throw new Error("State patch names an unknown field");
      const change = raw as { tag: string; val?: unknown };
      const encoded = wire[name] as { val?: unknown };
      if (change.tag === "keep") continue;
      const previous = current[name];
      let value: unknown;
      let nextSize: number;
      if (change.tag === "set" || change.tag === "replace") {
        value = change.val;
        nextSize = this.measure(encoded.val, value);
      } else if (change.tag === "update") {
        if (!Array.isArray(previous) || !Array.isArray(change.val) || !Array.isArray(encoded.val))
          throw new Error("State list update requires a list");
        const list = previous.slice();
        nextSize = this.size(previous);
        const seen = new Set<number>();
        for (const [position, rawEntry] of change.val.entries()) {
          const entry = rawEntry as { index: number; value: unknown };
          if (!Number.isInteger(entry.index) || entry.index < 0 || entry.index >= previous.length)
            throw new Error("State list update index is out of range");
          if (seen.has(entry.index)) throw new Error("State list update repeats an index");
          seen.add(entry.index);
          const wireEntry = encoded.val[position] as { value: unknown };
          nextSize += this.measure(wireEntry.value, entry.value) - this.size(previous[entry.index]);
          list[entry.index] = entry.value;
        }
        this.#sizes.set(list, nextSize);
        value = list;
      } else throw new Error("State patch carries an unknown change tag");
      size += nextSize - fields.get(name)!;
      fields.set(name, nextSize);
      Object.defineProperty(candidate, name, {
        value,
        enumerable: true,
        writable: true,
        configurable: true,
      });
    }
    this.bound(size);
    protect(candidate);
    this.#sizes.set(candidate, size);
    this.#roots.set(candidate, { size, fields });
    return candidate;
  }

  /** Read an unchanged subtree's measured size; primitive spelling is bounded scalar work. */
  private size(value: unknown): number {
    if (value !== null && typeof value === "object") {
      const size = this.#sizes.get(value);
      if (size === undefined) throw new Error("State snapshot has no measured subtree");
      return size;
    }
    return typeof value === "bigint" ? String(value).length + 2 : JSON.stringify(value).length;
  }

  /** Pair checked wire and decoded containers, caching every retained subtree's UTF16 size. */
  private measure(wire: unknown, value: unknown): number {
    if (value === null || typeof value !== "object") return JSON.stringify(wire).length;
    let size = 2;
    if (Array.isArray(value)) {
      const encoded = wire as unknown[];
      for (let index = 0; index < value.length; index++)
        size += (index ? 1 : 0) + this.measure(encoded[index], value[index]);
    } else {
      const encoded = wire as RecordValue;
      let first = true;
      for (const [name, child] of Object.entries(value)) {
        size +=
          (first ? 0 : 1) + JSON.stringify(name).length + 1 + this.measure(encoded[name], child);
        first = false;
      }
    }
    this.#sizes.set(value, size);
    return size;
  }

  /** Preserve the complete-state encoder's exact UTF16 budget before returning a candidate. */
  private bound(size: number): void {
    if (size > VALUE_LIMIT) throw new Error("State value exceeds its size bound");
  }
}
