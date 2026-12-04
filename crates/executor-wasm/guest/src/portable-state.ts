import { CodecTag } from "../../../../packages/ts/sdk/src/bridge/protocol.ts";

/** Restore explicit observation tags without interpreting numeric strings as integers. */
export function portableState(value: unknown, depth = 0): unknown {
  if (depth > 64) throw new Error("State nesting exceeds the supported profile");
  if (value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map((child) => portableState(child, depth + 1));
  const prototype = Object.getPrototypeOf(value);
  if (prototype !== Object.prototype && prototype !== null)
    throw new Error("Portable state requires plain objects and arrays");
  if (Object.hasOwn(value, "$tembra")) {
    const tag = (value as Record<string, unknown>).$tembra;
    if (Object.keys(value).length !== 1 || !Array.isArray(tag) || tag.length !== 2)
      throw new Error("Malformed portable state tag");
    const [type, data] = tag;
    if (type === CodecTag.Bigint && typeof data === "string" && /^-?(0|[1-9]\d*)$/.test(data))
      return BigInt(data);
    if (
      type === CodecTag.Float &&
      typeof data === "string" &&
      /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/.test(data) &&
      Number.isFinite(Number(data)) &&
      Number.isInteger(Number(data)) &&
      !Number.isSafeInteger(Number(data))
    )
      return Number(data);
    // State keeps ordinary immutable arrays instead of mutable typed-array buffers.
    if (
      type === CodecTag.Bytes &&
      Array.isArray(data) &&
      data.every((item) => Number.isInteger(item) && item >= 0 && item <= 255)
    )
      return [...data];
    if (
      type === CodecTag.Object &&
      Array.isArray(data) &&
      data.every(
        (entry) => Array.isArray(entry) && entry.length === 2 && typeof entry[0] === "string",
      )
    )
      return Object.fromEntries(data.map(([key, child]) => [key, portableState(child, depth + 1)]));
    throw new Error("Unknown or malformed portable state tag");
  }
  return Object.fromEntries(
    Object.entries(value).map(([key, child]) => [key, portableState(child, depth + 1)]),
  );
}
