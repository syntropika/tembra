import { expect, test } from "bun:test";
import { createContext, runInContext } from "node:vm";
import { fileURLToPath } from "node:url";
import { portableState } from "../src/state/portable.ts";

/** Run the source guest's state bootstrap in its isolated heap. */
async function guestState() {
  const built = await Bun.build({
    entrypoints: [
      fileURLToPath(
        new URL("../../../../crates/executor-wasm/guest/src/state.ts", import.meta.url),
      ),
    ],
    format: "iife",
    target: "node",
  });
  if (!built.success) throw new AggregateError(built.logs);
  const context = createContext({});
  runInContext(await built.outputs[0]!.text(), context);
  return context;
}

test("portable source snapshots preserve wide integers, literal tags and immutable selections", async () => {
  const context = await guestState();
  const initial = {
    values: [
      0n,
      9007199254740991n,
      9007199254740992n,
      18446744073709551615n,
      -9223372036854775808n,
      9223372036854775807n,
    ],
    text: "18446744073709551615",
    nullable: 18446744073709551615n,
    literal: { $tembra: ["bigint", "42"] },
    float: 1e20,
  };
  context.packet = JSON.stringify({
    value: portableState(initial),
    revision: "1",
    version: 1,
    portable: true,
  });
  runInContext(
    `
    globalThis.reply = JSON.parse(packet);
    globalThis.reads = [];
    globalThis.view = __tembraState.readable((known) => { reads.push(known); return reply; }, true);
    globalThis.first = view.value;
    globalThis.selection = view.select((value) => ({ total: value.values[3] + 1n, list: value.values }));
    globalThis.selected = selection.value;
  `,
    context,
  );
  expect(context.first).toEqual(initial);
  expect(context.selected).toEqual({ total: 18446744073709551616n, list: initial.values });
  expect(
    runInContext(
      "Object.isFrozen(first) && Object.isFrozen(first.values) && Object.isFrozen(selected.list)",
      context,
    ),
  ).toBe(true);
  expect(() => runInContext('"use strict"; first.values[0] = 9n', context)).toThrow();
  expect(() => runInContext('"use strict"; selected.total = 0n', context)).toThrow();
  runInContext('reply = {revision:"1",version:1,portable:true}', context);
  expect(runInContext("view.value === first", context)).toBe(true);
  expect(runInContext("selection.value === selected", context)).toBe(true);
  context.packet = JSON.stringify({
    value: portableState({ ...initial, nullable: null }),
    revision: "2",
    version: 1,
    portable: true,
  });
  runInContext("reply = JSON.parse(packet)", context);
  expect(runInContext("view.value.nullable", context)).toBeNull();
  expect(context.reads).toEqual([undefined, "1", "1", "1", "1"]);
  expect(() => runInContext("view.subscribe(() => {})", context)).toThrow(/not implemented/);
});

test("source own state and untagged references keep the existing JSON policy", async () => {
  const context = await guestState();
  expect(() => runInContext("__tembraState.protect({integer:1n})", context)).toThrow(/finite JSON/);
  expect(() => runInContext("__tembraState.protect({integer:1e20})", context)).toThrow(
    /finite JSON/,
  );
  expect(runInContext('__tembraState.protect({$tembra:["bigint","42"]})', context)).toEqual({
    $tembra: ["bigint", "42"],
  });
  expect(
    runInContext(
      '__tembraState.readable(() => ({value:{$tembra:["bigint","42"]},revision:"1",version:1}), true).value',
      context,
    ),
  ).toEqual({ $tembra: ["bigint", "42"] });
  expect(() =>
    runInContext(
      '__tembraState.readable(() => ({value:null,revision:"1",version:1,portable:true})).value',
      context,
    ),
  ).toThrow(/portable own-state/);
});

test("portable source snapshots reject malformed tags and retain no mutable typed arrays", async () => {
  const context = await guestState();
  expect(
    runInContext(
      '__tembraState.readable(() => ({value:{$tembra:["bytes",[0,255]]},revision:"1",version:1,portable:true}), true).value',
      context,
    ),
  ).toEqual([0, 255]);
  for (const tag of [
    ["bigint", "01"],
    ["bigint", 1],
    ["bytes", [256]],
    ["object", [[1, null]]],
    ["unknown", null],
  ]) {
    context.packet = JSON.stringify({
      value: { $tembra: tag },
      revision: "1",
      version: 1,
      portable: true,
    });
    expect(() =>
      runInContext("__tembraState.readable(() => JSON.parse(packet), true).value", context),
    ).toThrow(/portable state tag/);
  }
  expect(() =>
    runInContext(
      '__tembraState.readable(() => ({value:new BigUint64Array([1n]),revision:"1",version:1,portable:true}), true).value',
      context,
    ),
  ).toThrow();
});

test("portable state projection rejects unsupported values without invoking accessors", () => {
  let calls = 0;
  expect(() =>
    portableState({
      get secret() {
        calls++;
        return 0n;
      },
    }),
  ).toThrow();
  expect(calls).toBe(0);
  for (const value of [undefined, NaN, Infinity, new BigUint64Array([1n]), new Date(), () => 1])
    expect(() => portableState(value)).toThrow();
  const cycle: unknown[] = [];
  cycle.push(cycle);
  expect(() => portableState(cycle)).toThrow();
});

test("cached portable source selections still check the reference on every read", async () => {
  const context = await guestState();
  runInContext(
    `
    globalThis.released = false;
    globalThis.view = __tembraState.readable(() => {
      if (released) throw new Error("Reference has been released");
      return {value:{$tembra:["bigint","18446744073709551615"]},revision:"1",version:1,portable:true};
    }, true);
    globalThis.selected = view.select((value) => value);
  `,
    context,
  );
  expect(runInContext("selected.value", context)).toBe(18446744073709551615n);
  runInContext("released = true", context);
  expect(() => runInContext("view.value", context)).toThrow(/released/);
  expect(() => runInContext("selected.value", context)).toThrow(/released/);
});

test("explicit state float tags preserve large finite floats without broadening the JSON codec", async () => {
  const { jsonCodec, text, utf8 } = await import("../src/codecs/json.ts");
  const { StateObservation } = await import("../src/state/portable.ts");
  const value = {
    positive: 1e20,
    negative: -1e20,
    maximum: Number.MAX_VALUE,
    integer: 18446744073709551615n,
    literal: { $tembra: ["float", "1e20"] },
    text: "1e20",
  };
  expect(() => jsonCodec.serialize(value)).toThrow(/BigInt/);
  expect(() => jsonCodec.serialize(1e20)).toThrow(/BigInt/);
  const bytes = jsonCodec.serialize(new StateObservation(value));
  expect(jsonCodec.deserialize(bytes)).toEqual(value);
  const encoded = JSON.parse(text(bytes));
  expect(encoded.positive).toEqual({ $tembra: ["float", "100000000000000000000"] });
  expect(encoded.literal.$tembra[0]).toBe("object");
  const context = await guestState();
  context.packet = JSON.stringify({ value: encoded, revision: "1", version: 1, portable: true });
  expect(
    runInContext("__tembraState.readable(() => JSON.parse(packet), true).value", context),
  ).toEqual(value);
  for (const spelling of [
    "NaN",
    "Infinity",
    "1e999",
    " 1e20",
    "01e20",
    "+1e20",
    "1e-999",
    "-0",
    "1",
  ])
    expect(() =>
      jsonCodec.deserialize(utf8(JSON.stringify({ $tembra: ["float", spelling] }))),
    ).toThrow(/tag/);
  expect(jsonCodec.deserialize(utf8('{"$tembra":["float","1e+20"]}'))).toBe(1e20);
});
