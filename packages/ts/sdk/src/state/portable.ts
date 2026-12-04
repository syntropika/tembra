import { CodecTag } from "../bridge/protocol.ts";
import { Errors } from "../errors.ts";
import { refuse } from "../error.ts";

/** Mark checked state for one JSON observation boundary without exposing tags as user data. */
export class StateObservation {
  /** Retain the checked state until the JSON frame is prepared. */
  constructor(readonly value: unknown) {}
}

/** Project validated state into JSON-safe observation data without changing finite WIT floats. */
export function portableState(value: unknown): unknown {
  const visiting = new WeakSet<object>();
  /** Preserve explicit scalar tags and escape records that contain the reserved marker. */
  function pack(value: unknown, depth = 0): unknown {
    if (depth > 64)
      refuse(Errors.Invalid.StateValue, "State nesting exceeds the supported profile");
    if (typeof value === "bigint") return { $tembra: [CodecTag.Bigint, value.toString()] };
    if (value === null || typeof value === "string" || typeof value === "boolean") return value;
    if (typeof value === "number" && Number.isFinite(value))
      return Number.isInteger(value) && !Number.isSafeInteger(value)
        ? { $tembra: [CodecTag.Float, value.toString()] }
        : value;
    if (typeof value !== "object")
      refuse(Errors.Invalid.StateValue, "Portable state requires plain data");
    if (visiting.has(value)) refuse(Errors.Invalid.StateCycle);
    const prototype = Object.getPrototypeOf(value);
    if (!Array.isArray(value) && prototype !== Object.prototype && prototype !== null)
      refuse(Errors.Invalid.StateValue, "Portable state requires plain objects and arrays");
    visiting.add(value);
    try {
      if (Array.isArray(value)) return Array.from(value, (child) => pack(child, depth + 1));
      const entries = Reflect.ownKeys(value).map((key) => {
        if (typeof key !== "string") refuse(Errors.Invalid.StateValue);
        const descriptor = Object.getOwnPropertyDescriptor(value, key)!;
        if (!Object.hasOwn(descriptor, "value")) refuse(Errors.Invalid.StateValue);
        return [key, pack(descriptor.value, depth + 1)];
      });
      return Object.hasOwn(value, "$tembra")
        ? { $tembra: [CodecTag.Object, entries] }
        : Object.fromEntries(entries);
    } finally {
      visiting.delete(value);
    }
  }
  return pack(value);
}
