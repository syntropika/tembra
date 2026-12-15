import { expect, test } from "bun:test";
import { Code, Reason } from "../src/bridge/identifiers.ts";
import { TembraError } from "../src/error.ts";
import { Scope, type ScopeRevision } from "../src/interpreter/scope.ts";
import { ComponentState, type StateBinding } from "../src/interpreter/component/state.ts";
import type { ContractPort } from "../src/interpreter/types.ts";
import type { Declaration } from "../src/authoring/declaration.ts";
import type { Context } from "../src/runtime/context.ts";
import { decodeHostRequest } from "../src/interpreter/host-protocol.ts";
import type { Shape } from "../src/interpreter/wit-shape.ts";
import { protect } from "../src/values.ts";

const binding: StateBinding = {
  binding: "test:wire/state@1.0.0",
  init: "test:wire/state-init@1.0.0",
  version: 1,
  schema: "checked-structural-schema",
  initial: 1,
  validate: 2,
  current: 3,
  read: 4,
  apply: 5,
};
const service = "test:typed/ledger@1.0.0";
const wide = 18446744073709551615n;
const wire = { amount: String(wide), optional: null, items: [String(wide)], label: String(wide) };
const domain = { amount: wide, optional: null, items: [wide], label: String(wide) };

/** A host table with a checked codec port and an authoritative revision-checked state backend. */
function fixture(onPatch?: () => void) {
  let revision = 1n;
  let value: unknown;
  let contextChecks = 0;
  let patches = 0;
  let validations = 0;
  const contract: ContractPort = {
    bind: () => {
      throw new Error("No dynamic binding expected");
    },
    validate: (slot, _args, text) => {
      if (slot === binding.validate) expect(Array.isArray(JSON.parse(text))).toBe(false);
      validations++;
      return '{"ok":null}';
    },
    request: (text) => {
      const request = JSON.parse(text);
      expect(request.kind).toBe("state");
      expect(request.service).toBe(service);
      expect(request.action).toBe("apply");
      expect(request.value).toEqual(wire);
      onPatch?.();
      patches++;
      return JSON.stringify({ ok: { ...request.value, ...request.patch } });
    },
  };
  const typed = new ComponentState(
    service,
    binding,
    contract,
    new Map([
      [
        // The value's shape is the one parameter of the initializer's `validate`.
        2,
        {
          params: {
            items: [
              {
                fields: new Map<string, Shape | undefined>([
                  ["amount", "u64"],
                  ["optional", { option: "s64" }],
                  ["items", { list: "u64" }],
                  ["label", undefined],
                  ["bytes", undefined],
                  ["ratio", undefined],
                  ["data", undefined],
                ]),
              },
            ],
          },
          result: undefined,
        },
      ],
    ]),
  );
  const context = {
    deadline: () => undefined,
    check: () => {
      contextChecks++;
    },
  } as Context;
  const declaration = {
    environment: { id: 8, object: { id: 91 } },
    session: { snapshot: () => ({ revision: String(revision), version: 1 }) },
    state(initial: unknown, options: { schema?: string }) {
      expect(options.schema).toBe(binding.schema);
      value = protect(initial);
      return {
        get value() {
          return value;
        },
        updateAt(_context: Context, expected: string, change: (previous: unknown) => unknown) {
          if (expected !== String(revision))
            throw new TembraError({
              code: Code.Conflict,
              reason: Reason.StateRevision,
              message: "stale state",
            });
          value = protect(change(value));
          revision++;
          return value;
        },
      };
    },
  } as unknown as Declaration;
  const scope = new Scope(
    {
      states: new Map([[service, typed]]),
      scopes: new Map(),
    } as unknown as ScopeRevision,
    declaration,
    null,
    service,
  );
  const execution = scope.exchange({ declaration });
  const id = execution.sync({
    operation: "state.declare",
    initial: wire,
    version: 1,
    validate: null,
    binding: binding.binding,
  }) as number;
  return {
    scope,
    id,
    context,
    typed,
    value: () => value,
    patches: () => patches,
    validations: () => validations,
    contextChecks: () => contextChecks,
  };
}

test("typed host tables retain exact protected domain state and emit checked wire snapshots", () => {
  const state = fixture();
  expect(state.value()).toEqual(domain);
  expect(Object.isFrozen(state.value())).toBe(true);
  expect(Object.isFrozen((state.value() as typeof domain).items)).toBe(true);
  const execution = state.scope.exchange({ context: state.context });
  expect(execution.sync({ operation: "state.current", id: state.id })).toEqual({
    tag: "ok",
    val: { owner: "91", revision: "1" },
  });
  expect(execution.sync({ operation: "state.read", id: state.id })).toEqual({
    value: wire,
    owner: "91",
    revision: "1",
    version: 1,
  });
  const validations = state.validations();
  expect(execution.sync({ operation: "state.read", id: state.id, known: "1" })).toEqual({
    owner: "91",
    revision: "1",
    version: 1,
  });
  expect(state.validations()).toBe(validations);
});

test("patch commits use the actual owner and revision and stale candidates are never applied", () => {
  const state = fixture();
  const execution = state.scope.exchange({ context: state.context });
  const apply = (owner: string, revision: string) =>
    execution.sync({
      operation: "state.apply",
      id: state.id,
      expected: { owner, revision },
      change: { amount: "9007199254740993" },
    });
  expect(apply("91", "1")).toEqual({
    tag: "ok",
    val: { tag: "stored", val: { owner: "91", revision: "2" } },
  });
  expect((state.value() as typeof domain).amount).toBe(9007199254740993n);
  for (const cursor of [
    ["91", "1"],
    ["8", "2"],
  ]) {
    expect(apply(cursor[0]!, cursor[1]!)).toEqual({
      tag: "ok",
      val: {
        tag: "retained",
        val: {
          cursor: { owner: "91", revision: "2" },
          value: { ...wire, amount: "9007199254740993" },
        },
      },
    });
  }
  expect(state.patches()).toBe(1);
  expect(state.contextChecks()).toBeGreaterThan(0);
});

test("the component refusal retains the kernel code, reason and message", () => {
  const descriptor = { code: Code.Conflict, reason: Reason.UpgradeConflict, message: "upgrade" };
  const state = fixture(() => {
    throw new TembraError(descriptor);
  });
  const execution = state.scope.exchange({ context: state.context });
  expect(
    state.typed.serve(
      "apply",
      [{ owner: "91", revision: "1" }, { amount: "9007199254740993" }],
      execution,
      state.id,
    ),
  ).toEqual({ tag: "err", val: { tag: "unavailable", val: descriptor } });
  expect(state.value()).toEqual(domain);
});

test("WIT state cannot be replaced through the legacy JSON update operation", () => {
  const state = fixture();
  expect(() =>
    state.scope
      .exchange({ context: state.context })
      .sync({ operation: "state.update", id: state.id, value: {} }),
  ).toThrow("revision-checked patch");
  expect(state.value()).toEqual(domain);
});

test("state protocol decodes checked role names and strict cursor envelopes", () => {
  expect(
    decodeHostRequest(
      JSON.stringify({ operation: "state.declare", initial: {}, version: 1, binding: service }),
    ),
  ).toEqual({
    operation: "state.declare",
    initial: {},
    version: 1,
    validate: null,
    binding: service,
  });
  for (const expected of [
    { owner: "1" },
    { owner: "1", revision: "2", extra: "3" },
    { owner: 1, revision: "2" },
    { owner: "01", revision: "2" },
    { owner: "18446744073709551616", revision: "2" },
  ])
    expect(() =>
      decodeHostRequest(JSON.stringify({ operation: "state.apply", id: 1, expected, change: {} })),
    ).toThrow("invalid field expected");
});

test("cancelled typed patches answer cancelled without running the patch", () => {
  const state = fixture();
  const signal = AbortSignal.abort(new Error("cancelled"));
  const context = {
    deadline: () => undefined,
    signal,
    check: () => {
      throw signal.reason;
    },
  } as unknown as Context;
  const execution = state.scope.exchange({ context });
  expect(execution.sync({ operation: "state.current", id: state.id })).toEqual({
    tag: "err",
    val: { tag: "cancelled" },
  });
  expect(execution.sync({ operation: "state.read", id: state.id })).toEqual({
    value: wire,
    owner: "91",
    revision: "1",
    version: 1,
  });
  expect(() => execution.sync({ operation: "context.check" })).toThrow("cancelled");
  expect(
    execution.sync({
      operation: "state.apply",
      id: state.id,
      expected: { owner: "91", revision: "1" },
      change: { amount: "4" },
    }),
  ).toEqual({ tag: "err", val: { tag: "cancelled" } });
  expect(state.patches()).toBe(0);
  expect(state.value()).toEqual(domain);
});

test("wide state positions refuse Number values and ordinary strings stay strings", () => {
  const state = fixture();
  expect(() => state.typed.wire({ ...domain, amount: 9007199254740992 })).toThrow(
    "u64 requires a bigint",
  );
  expect(state.typed.domain(wire)).toEqual(domain);
  expect((state.typed.domain(wire) as typeof domain).label).toBe(String(wide));
});

test("trusted numeric binding lists normalize to ordinary wire arrays without retaining buffers", () => {
  const state = fixture();
  const source = new BigUint64Array([wide]);
  const bytes = new Uint8Array([0, 255]);
  const value = state.typed.initial({
    ...domain,
    items: source,
    bytes,
    ratio: -0,
  }) as typeof wire & { bytes: number[]; ratio: number };
  expect(value.items).toEqual([String(wide)]);
  expect(value.bytes).toEqual([0, 255]);
  expect(Object.is(value.ratio, 0)).toBe(true);
  source[0] = 0n;
  bytes[0] = 1;
  expect(value.items).toEqual([String(wide)]);
  expect(value.bytes).toEqual([0, 255]);
  expect(() => state.typed.initial({ ...domain, data: new DataView(new ArrayBuffer(8)) })).toThrow(
    "DataView",
  );
});

test("cancelled physical state work retains its admitted signal after logical root cleanup", () => {
  const state = fixture();
  const cancelled = new AbortController();
  let ended = false;
  const context = {
    deadline: () => undefined,
    get signal() {
      if (ended) throw new Error("expired root signal lookup");
      return cancelled.signal;
    },
    check: () => {
      if (ended) throw new Error("expired root");
    },
  } as unknown as Context;
  const execution = state.scope.exchange({ context });
  cancelled.abort(new Error("cancelled"));
  ended = true;
  expect(execution.sync({ operation: "signal.cancelled" })).toBe(true);
  expect(execution.sync({ operation: "state.current", id: state.id })).toEqual({
    tag: "err",
    val: { tag: "cancelled" },
  });
  expect(
    execution.sync({
      operation: "state.apply",
      id: state.id,
      expected: { owner: "91", revision: "1" },
      change: { amount: "0" },
    }),
  ).toEqual({ tag: "err", val: { tag: "cancelled" } });
  expect(state.patches()).toBe(0);
  expect(() => execution.sync({ operation: "context.check" })).toThrow("expired root");
});

test("cancellation during a rejected patch does not hide an unrelated structured failure", () => {
  const cancelled = new AbortController();
  const refusal = new TembraError({
    code: Code.Invalid,
    reason: Reason.StateValue,
    message: "patch was refused",
  });
  const state = fixture(() => {
    cancelled.abort(new Error("cancelled"));
    throw refusal;
  });
  const context = {
    signal: cancelled.signal,
    deadline: () => undefined,
    check() {},
  } as unknown as Context;
  const execution = state.scope.exchange({ context });
  expect(() =>
    execution.sync({
      operation: "state.apply",
      id: state.id,
      expected: { owner: "91", revision: "1" },
      change: { amount: "0" },
    }),
  ).toThrow(refusal);
  expect(state.value()).toEqual(domain);
  expect(state.patches()).toBe(0);
});
