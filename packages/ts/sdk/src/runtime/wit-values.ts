import { Code } from "../bridge/identifiers.ts";
import { TembraError } from "../error.ts";
import type { GraphFunction, TypeGraph } from "../interpreter/component/values.ts";
import { integerValue, isInteger } from "../interpreter/wit-shape.ts";
import { isProtectedData } from "../values.ts";

type WitType = GraphFunction["result"];
type Name = { readonly name: string };
type Key = string | number | symbol;
type Mode = "wire" | "domain" | "state";
type Path = Key[];
type Read = (value: unknown, path: Path, depth: number, mode: Mode) => unknown;
export type WitDecoder = (value: unknown, mode: Mode) => unknown;

const BOOL: Read = (value, path, depth) =>
  typeof value === "boolean" ? value : invalid(path, depth, "expected bool");
const LONE_SURROGATE = /[\uD800-\uDFFF]/u;
const INTEGER_RANGES = {
  u8: [0, 0xff],
  u16: [0, 0xffff],
  u32: [0, 0xffff_ffff],
  s8: [-0x80, 0x7f],
  s16: [-0x8000, 0x7fff],
  s32: [-0x8000_0000, 0x7fff_ffff],
} as const;

/** Format the path only on failure, keeping successful traversal allocation-free per field. */
function invalid(path: Path, depth: number, message: string, key?: Key): never {
  if (key !== undefined) path[depth++] = key;
  let field = "";
  for (let index = 0; index < depth; index++) {
    const part = path[index]!;
    if (typeof part === "string" && /^[\w$]+$/.test(part)) field += index === 0 ? part : "." + part;
    else field += typeof part === "string" ? `[${JSON.stringify(part)}]` : `[${String(part)}]`;
  }
  field ||= "$";
  throw witValueError(field, message);
}

/** Report a value outside the public WIT result or state profile. */
export function witValueError(path: string, message: string): TembraError {
  return new TembraError(
    { code: Code.Invalid, reason: "wit_value", message },
    `${path}: ${message}`,
    { path },
  );
}

/** Read an own enumerable data property, including on an untrusted local result. */
function property(object: object, key: Key, path: Path, depth: number): unknown {
  const descriptor = Object.getOwnPropertyDescriptor(object, key);
  if (!descriptor?.enumerable || !Object.hasOwn(descriptor, "value"))
    invalid(path, depth, "expected an own data property", key);
  return descriptor.value;
}

/** Declared numeric values must survive the portable representation. */
function finite(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && !Object.is(value, -0);
}

/** Compile exact primitive checks once, including the wire representation of 64-bit integers. */
function scalar(type: string): Read {
  if (type === "bool") return BOOL;
  if (type === "u64" || type === "s64")
    return (value, path, depth, mode) => {
      if (mode !== "wire" && isInteger(type, value)) return value;
      if (typeof value === "string") {
        try {
          return integerValue(type, value);
        } catch {
          // Report the exact consumer field for canonical spelling and range failures.
        }
      }
      return invalid(path, depth, `expected an in-range ${type}`);
    };
  if (type === "string" || type === "char")
    return (value, path, depth) =>
      typeof value === "string" &&
      !LONE_SURROGATE.test(value) &&
      (type === "string" ||
        (value.length > 0 && value.length === (value.codePointAt(0)! > 0xffff ? 2 : 1)))
        ? value
        : invalid(path, depth, `expected ${type}`);
  if (type === "f32" || type === "f64")
    return (value, path, depth) =>
      finite(value) && (type === "f64" || finite(Math.fround(value)))
        ? value
        : invalid(path, depth, `expected a finite ${type}`);
  if (Object.hasOwn(INTEGER_RANGES, type)) {
    const [min, max] = INTEGER_RANGES[type as keyof typeof INTEGER_RANGES];
    return (value, path, depth) =>
      finite(value) && Number.isInteger(value) && value >= min && value <= max
        ? value
        : invalid(path, depth, `expected an in-range ${type}`);
  }
  throw new Error(`Unsupported WIT result type ${type}`);
}

/** Read all list elements or tuple positions, copying only when a shared value changes. */
function sequence(item: Read, tuple?: readonly Read[]): Read {
  return (value, path, depth, mode) => {
    if (!Array.isArray(value) || (tuple && value.length !== tuple.length))
      invalid(path, depth, tuple ? `expected tuple of length ${tuple.length}` : "expected list");
    const length = value.length;
    const direct = mode === "wire" || isProtectedData(value);
    if (!direct) {
      if (Object.getPrototypeOf(value) !== Array.prototype)
        invalid(path, depth, "expected plain array");
      const keys = Reflect.ownKeys(value);
      if (keys.length !== length + 1) {
        for (const key of keys) {
          if (
            key !== "length" &&
            (typeof key !== "string" ||
              String(+key) !== key ||
              !Number.isInteger(+key) ||
              +key < 0 ||
              +key >= length)
          )
            invalid(path, depth, "unexpected property", key);
        }
      }
    }
    let copy: unknown[] | undefined;
    for (let index = 0; index < length; index++) {
      const current: unknown = direct ? value[index] : property(value, index, path, depth);
      path[depth] = index;
      const decoded = (tuple?.[index] ?? item)(current, path, depth + 1, mode);
      if (copy) copy[index] = decoded;
      else if (!Object.is(decoded, current)) {
        if (mode === "wire") value[index] = decoded;
        else (copy = value.slice(0, index))[index] = decoded;
      }
    }
    return copy && mode === "state" ? Object.freeze(copy) : (copy ?? value);
  };
}

/** Check a record or tagged value with exact keys and case-specific payloads. */
function structure(
  fields: ReadonlyMap<string, Read>,
  optional: boolean,
  cases?: ReadonlyMap<string, Read | null>,
): Read {
  return (value, path, depth, mode) => {
    if (typeof value !== "object" || value === null || Array.isArray(value))
      invalid(path, depth, "expected record");
    const object = value as Record<string, unknown>;
    const direct = mode === "wire" || isProtectedData(object);
    if (!direct) {
      const prototype = Object.getPrototypeOf(object);
      if (prototype !== Object.prototype && prototype !== null)
        invalid(path, depth, "expected plain record");
    }
    let payload: Read | null | undefined;
    if (cases) {
      const tag =
        direct && Object.hasOwn(object, "tag") ? object.tag : property(object, "tag", path, depth);
      payload = typeof tag === "string" ? cases.get(tag) : undefined;
      if (payload === undefined) invalid(path, depth, "unknown WIT tag", "tag");
    }
    let changes: Record<string, unknown> | undefined;
    let count = 0;
    const keys = direct ? Object.keys(object) : Reflect.ownKeys(object);
    for (const key of keys) {
      if (cases && key === "tag") continue;
      const read = typeof key === "string" && (cases ? key === "val" && payload : fields.get(key));
      if (!read) invalid(path, depth, "unexpected property", key);
      const current = direct ? object[key as string] : property(object, key, path, depth);
      path[depth] = key;
      const decoded = read(current, path, depth + 1, mode);
      count++;
      if (Object.is(decoded, current)) continue;
      if (mode === "wire") object[key as string] = decoded;
      else (changes ??= Object.create(null) as Record<string, unknown>)[key as string] = decoded;
    }
    if (cases) {
      if (payload && count === 0) invalid(path, depth, "missing payload", "val");
    } else if (!optional && count !== fields.size) {
      for (const name of fields.keys())
        if (!Object.hasOwn(object, name)) invalid(path, depth, "missing field", name);
    }
    if (!changes) return value;
    const copy = { ...object, ...changes };
    return mode === "state" ? Object.freeze(copy) : copy;
  };
}

/** Compile shared type definitions once for both state and result decoding. */
export function witDecoders(graph: TypeGraph): (type: WitType) => WitDecoder {
  const kinds = new Map(graph.types.map(({ id, definition }) => [id, definition.kind]));
  const compiled = new Map<WitType, Read>();
  const noFields = new Map<string, Read>();
  const spelling = (name: string) => {
    const field = graph.javascriptNames[name];
    if (field === undefined) throw new Error(`Missing WIT JavaScript name for ${name}`);
    return field;
  };
  /** Reuse one check for each reference in the acyclic WIT graph. */
  function compile(type: WitType): Read {
    const existing = compiled.get(type);
    if (existing) return existing;
    const decoder = definition(type);
    compiled.set(type, decoder);
    return decoder;
  }
  /** Resolve one definition in the portable client profile. */
  function definition(type: WitType): Read {
    if (type == null)
      return (value, path, depth) =>
        value == null ? undefined : invalid(path, depth, "expected no result");
    if (typeof type === "string") return scalar(type);
    const kind = kinds.get(type);
    if (typeof kind !== "object") throw new Error(`Unsupported WIT result definition ${type}`);
    if (kind.type !== undefined) return compile(kind.type);
    if (kind.handle?.own !== undefined) return compile("u32");
    if (kind.list !== undefined) return sequence(compile(kind.list));
    if (kind.tuple) return sequence(compile(undefined), kind.tuple.types.map(compile));
    if (kind.option !== undefined) {
      const inner = compile(kind.option);
      return (value, path, depth, mode) =>
        value === null ? null : inner(value, path, depth, mode);
    }
    if (kind.enum) {
      const { cases: names } = kind.enum as { cases: readonly Name[] };
      const cases = new Set(names.map(({ name }) => name));
      return (value, path, depth) =>
        typeof value === "string" && cases.has(value)
          ? value
          : invalid(path, depth, "unknown WIT enum case");
    }
    if (kind.record)
      return structure(
        new Map(kind.record.fields.map(({ name, type }) => [spelling(name), compile(type)])),
        false,
      );
    if (kind.flags) {
      const { flags } = kind.flags as { flags: readonly Name[] };
      return structure(new Map(flags.map(({ name }) => [spelling(name), BOOL])), true);
    }
    if (kind.variant || kind.result) {
      const cases = kind.variant?.cases ?? [
        { name: "ok", type: kind.result?.ok },
        { name: "err", type: kind.result?.err },
      ];
      return structure(
        noFields,
        false,
        new Map(cases.map(({ name, type }) => [name, type == null ? null : compile(type)])),
      );
    }
    throw new Error(`Unsupported WIT result definition ${type}`);
  }

  return (type) => {
    const read = compile(type);
    return (value, mode) => read(value, [], 0, mode);
  };
}
