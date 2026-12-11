import { expect, test } from "bun:test";
import type { DynamicReference } from "../src/authoring/types.ts";
import { jsonCodec } from "../src/codec.ts";
import { TembraError } from "../src/error.ts";
import { RemoteState } from "../src/infrastructure/rpc/state.ts";
import { RemoteHost, type Transport } from "../src/rpc.ts";
import { StateObservation } from "../src/state/portable.ts";
import { witClient, type WitClientSchema } from "../src/runtime/wit-client.ts";

const widths = ["u8", "u16", "u32", "u64", "s8", "s16", "s32", "s64"] as const;
const field = (name: string, type: string | number) => ({ name, type });
const fields = [
  field("role", 0),
  field("enabled", "bool"),
  field("message", "string"),
  field("letter", "char"),
  field("ratio", "f32"),
  field("total", "f64"),
  field("choice", 1),
  field("outcome", 2),
  field("option", 3),
  field("pair", 4),
  field("flags", 5),
  ...widths.map((kind) => field(kind, kind)),
];
const type = (id: number, kind: WitClientSchema["types"][number]["definition"]["kind"]) => ({
  id,
  definition: { kind },
});
const schema = {
  identity: "test:orb/counter",
  signature: "test",
  resources: {},
  functions: { read: { params: [], result: 8 } },
  state: 8,
  javascriptNames: Object.fromEntries([
    ...fields.map(({ name }) => [name, name]),
    ["messages", "messages"],
    ["read-only", "readOnly"],
  ]),
  types: [
    type(0, { enum: { cases: [{ name: "speaker" }, { name: "listener" }] } }),
    type(1, { variant: { cases: [{ name: "empty" }, { name: "id", type: "u64" }] } }),
    type(2, { result: { ok: "bool", err: null } }),
    type(3, { option: "s16" }),
    type(4, { tuple: { types: ["u32", "s64"] } }),
    type(5, { flags: { flags: [{ name: "read-only" }] } }),
    type(6, { record: { fields } }),
    type(7, { list: 6 }),
    type(8, { record: { fields: [field("messages", 7)] } }),
  ],
} satisfies WitClientSchema;

const message = Object.freeze({
  role: "speaker",
  enabled: true,
  message: "hello",
  letter: "🪺",
  ratio: 0.1,
  total: 1e100,
  choice: { tag: "id", val: "5" },
  outcome: { tag: "ok", val: false },
  option: null,
  pair: [0xffff_ffff, "-9223372036854775808"],
  flags: { readOnly: true },
  u8: 255,
  u16: 65535,
  u32: 0xffff_ffff,
  u64: "18446744073709551615",
  s8: -128,
  s16: -32768,
  s32: -2147483648,
  s64: "-9223372036854775808",
});

/** Change one field of a record without altering its siblings. */
function withMessage(change: Record<string, unknown> | string) {
  const item: Record<string, unknown> = { ...message };
  if (typeof change === "string") delete item[change];
  else Object.assign(item, change);
  return { messages: [message, message, message, item] };
}

const malformed: readonly (readonly [string, unknown])[] = [
  ["$", null],
  ["messages", {}],
  ["messages", { messages: "text" }],
  ["messages[3]", { messages: [message, message, message, []] }],
  ["messages[3].role", withMessage("role")],
  ["messages[3].option", withMessage("option")],
  ["messages[3].extra", withMessage({ extra: 1 })],
  ["messages[3].role", withMessage({ role: "Speaker" })],
  ["messages[3].enabled", withMessage({ enabled: 1 })],
  ["messages[3].message", withMessage({ message: 1 })],
  ["messages[3].letter", withMessage({ letter: "ab" })],
  ["messages[3].letter", withMessage({ letter: "\ud800" })],
  ["messages[3].ratio", withMessage({ ratio: 3.5e38 })],
  ["messages[3].total", withMessage({ total: true })],
  ["messages[3].u8", withMessage({ u8: -1 })],
  ["messages[3].u16", withMessage({ u16: 2 ** 16 })],
  ["messages[3].u32", withMessage({ u32: 2 ** 32 })],
  ["messages[3].u64", withMessage({ u64: "18446744073709551616" })],
  ["messages[3].u64", withMessage({ u64: "01" })],
  ["messages[3].u64", withMessage({ u64: 15 })],
  ["messages[3].s8", withMessage({ s8: -129 })],
  ["messages[3].s16", withMessage({ s16: 2 ** 15 })],
  ["messages[3].s32", withMessage({ s32: -1.5 })],
  ["messages[3].s64", withMessage({ s64: "-9223372036854775809" })],
  ["messages[3].choice.tag", withMessage({ choice: { tag: "unknown", val: "0" } })],
  ["messages[3].choice.val", withMessage({ choice: { tag: "id" } })],
  ["messages[3].choice.val", withMessage({ choice: { tag: "empty", val: null } })],
  ["messages[3].outcome.val", withMessage({ outcome: { tag: "ok", val: 1 } })],
  ["messages[3].outcome.tag", withMessage({ outcome: { val: true } })],
  ["messages[3].outcome.reason", withMessage({ outcome: { tag: "err", reason: "extra" } })],
  ["messages[3].option", withMessage({ option: "none" })],
  ["messages[3].pair", withMessage({ pair: [3] })],
  ["messages[3].pair[1]", withMessage({ pair: [0, false] })],
  ["messages[3].flags.readOnly", withMessage({ flags: { readOnly: 1 } })],
  ["messages[3].flags.other", withMessage({ flags: { other: false } })],
];

/** Deliver adversarial RPC frames through the ordinary generated-client protocol. */
function server(read: () => unknown, initial: () => unknown, report: (error: unknown) => void) {
  let receive: (bytes: Uint8Array) => void;
  let reference = 0;
  const reply = (value: unknown) => receive(jsonCodec.serialize(value));
  const remote = new RemoteHost(
    {
      listen(handle) {
        receive = handle;
        return () => {};
      },
      send(bytes) {
        const { id, op } = jsonCodec.deserialize(bytes) as { id: number; op: string };
        if (op === "hello") {
          reply({ event: "ready", payload: { version: 2, maxPending: 8, maxFrame: 1 << 20 } });
        } else if (op === "get") {
          reply({
            id,
            ok: {
              reference: ++reference,
              methods: ["read"],
              resources: 1,
              signature: schema.signature,
              state: new StateObservation(initial()),
            },
          });
        } else if (op === "call") {
          reply({ id, ok: { output: JSON.stringify(read()), owned: [] } });
        } else {
          reply({ id, ok: null });
        }
      },
      close() {},
    } satisfies Transport,
    { onError: report },
  );
  return {
    remote,
    adopt: (value: unknown) =>
      reply({ event: "state", payload: { reference: 1, value: new StateObservation(value) } }),
  };
}

/** Assert that the public diagnostic identifies the precise position in the value. */
function errorAt(path: string) {
  return { name: "TembraError", code: "invalid", reason: "wit_value", path };
}

for (const rpc of [false, true]) {
  test(`WIT validates results, initial state and updates ${rpc ? "over RPC" : "locally"}`, async () => {
    const valid = withMessage({});
    const errors: unknown[] = [];
    const report = (error: unknown) => errors.push(error);
    let response: unknown = valid;
    let initial: unknown = valid;
    const state = new RemoteState(valid, () => {}, report);
    const connection = rpc
      ? server(
          () => response,
          () => initial,
          report,
        )
      : undefined;
    const acquire = async () => {
      const reference = connection
        ? await connection.remote.get("counter", "main")
        : ({ state, read: () => response, release() {} } as unknown as DynamicReference);
      return witClient<{ messages: { u64: bigint }[] }>(reference, schema);
    };
    try {
      const counter = await acquire();
      const lifted = await counter.call("read", []);
      expect(lifted).toMatchObject({
        messages: [
          expect.objectContaining({
            u64: 2n ** 64n - 1n,
            s64: -(2n ** 63n),
            choice: { tag: "id", val: 5n },
          }),
          expect.anything(),
          expect.anything(),
          expect.anything(),
        ],
      });
      const snapshot = counter.reference.state;
      const selection = snapshot.select((value) => value.messages[3]!.u64);
      const seen: bigint[] = [];
      const receivedErrors: TembraError[] = [];
      const otherErrors: TembraError[] = [];
      const detach = selection.subscribe((value) => seen.push(value), {
        failed: (error) => receivedErrors.push(error),
      });
      const quietlySeen: bigint[] = [];
      selection.subscribe((value) => quietlySeen.push(value));
      snapshot.subscribe(() => {}, { failed: (error) => otherErrors.push(error) });
      expect(snapshot.value).toBe(snapshot.value);
      expect(Object.isFrozen(snapshot.value.messages)).toBe(true);
      expect(seen).toEqual([2n ** 64n - 1n]);

      for (const [path, invalid] of malformed) {
        response = invalid;
        await expect(counter.call("read", [])).rejects.toMatchObject(errorAt(path));
        if (connection) connection.adopt(invalid);
        else state.adopt(invalid);
        expect(errors.at(-1)).toMatchObject(errorAt(path));
        expect(errors.at(-1)).toBeInstanceOf(TembraError);
        expect(() => snapshot.value).toThrow(TembraError);
        expect(errors.at(-1)).toBe(receivedErrors.at(-1));
        expect(errors.at(-1)).toBe(otherErrors.at(-1));
        expect(() => selection.value).toThrow(receivedErrors.at(-1)!);
        expect(() => snapshot.subscribe(() => {})).toThrow(receivedErrors.at(-1)!);
        expect(() => snapshot.select(() => 0)).toThrow(receivedErrors.at(-1)!);
        expect(seen).toHaveLength(1);
      }
      expect(errors).toHaveLength(malformed.length);
      expect(receivedErrors).toHaveLength(malformed.length);
      expect(otherErrors).toHaveLength(malformed.length);
      const recovery = withMessage({});
      if (connection) connection.adopt(recovery);
      else state.adopt(recovery);
      expect(seen).toEqual([2n ** 64n - 1n, 2n ** 64n - 1n]);
      expect(quietlySeen).toEqual([2n ** 64n - 1n]);
      initial = withMessage({ role: "unknown" });
      if (!connection) state.adopt(initial);
      const acquiredWithInvalidState = await acquire();
      expect(() => acquiredWithInvalidState.reference.state.value).toThrow("messages[3].role");
      acquiredWithInvalidState.reference.release();

      const next = withMessage({ u64: "42" });
      if (connection) connection.adopt(next);
      else state.adopt(next);
      expect(seen).toEqual([2n ** 64n - 1n, 2n ** 64n - 1n, 42n]);
      expect(quietlySeen).toEqual([2n ** 64n - 1n, 42n]);
      expect(selection.value).toBe(42n);
      detach();
      counter.reference.release();
    } finally {
      connection?.remote.close();
    }
  });
}

test("a local result rejects accessors, sparse lists and non-finite floats at the affected path", async () => {
  let response: unknown;
  const reference = { read: () => response } as unknown as DynamicReference;
  const client = witClient(reference, schema);
  for (const [path, value] of [
    ["messages[0]", { messages: new Array(1) }],
    [
      "messages[0].role",
      {
        messages: [
          Object.defineProperty({ ...message }, "role", {
            get() {
              throw new Error("accessor was invoked");
            },
          }),
        ],
      },
    ],
    ["messages[3].total", withMessage({ total: Number.NaN })],
    ["messages[3].total", withMessage({ total: -0 })],
  ] as const) {
    response = value;
    await expect(client.call("read", [])).rejects.toMatchObject(errorAt(path));
  }
});

test("large WIT state snapshots retain object identity after validation", () => {
  const row = { ...message, choice: { tag: "empty" }, u64: 1n, s64: -1n, pair: [1, 0n] };
  const initial = { messages: Array.from({ length: 50_000 }, () => ({ ...row })) };
  const state = new RemoteState(
    initial,
    () => {},
    () => {},
  );
  const reference = { state } as unknown as DynamicReference;
  const value = witClient(reference, schema).reference.state;
  expect(value.value).toBe(initial);
  expect(value.value).toBe(value.value);
});
