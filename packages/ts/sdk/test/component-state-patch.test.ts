import { expect, test } from "bun:test";
import { StateBinding as RetainedStateBinding } from "../src/state/binding.ts";
import type { StateBackend } from "../src/state/types.ts";
import { TembraError } from "../src/error.ts";
import { Code, Reason } from "../src/bridge/identifiers.ts";
import { ComponentState, type StateBinding } from "../src/interpreter/component/state.ts";
import { VALUE_LIMIT } from "../src/interpreter/codec.ts";
import type { ContractPort } from "../src/interpreter/types.ts";
import type { Shape, Signature } from "../src/interpreter/wit-shape.ts";

const binding: StateBinding = {
  binding: "state",
  init: "init",
  version: 1,
  schema: "schema",
  initial: 1,
  validate: 2,
  current: 3,
  read: 4,
  apply: 5,
};
const row: Shape = {
  fields: new Map([
    ["serial", "u64"],
    ["label", undefined],
  ]),
};
const initialShape: Shape = {
  fields: new Map<string, Shape | undefined>([
    ["amount", "u64"],
    ["label", undefined],
    ["items", { list: row }],
    ["samples", { list: "u64" }],
    ["optional", { option: row }],
  ]),
};
const set = (shape?: Shape): Shape => ({
  cases: new Map([
    ["keep", undefined],
    ["set", shape],
  ]),
});
const list = (shape: Shape): Shape => ({
  cases: new Map<string, Shape | undefined>([
    ["keep", undefined],
    ["replace", { list: shape }],
    [
      "update",
      {
        list: {
          fields: new Map([
            ["index", undefined],
            ["value", shape],
          ]),
        },
      },
    ],
  ]),
});
const patchShape: Shape = {
  fields: new Map([
    ["amount", set("u64")],
    ["label", set()],
    ["items", list(row)],
    ["samples", list("u64")],
    ["optional", set({ option: row })],
  ]),
};
const cursor: Shape = {
  fields: new Map([
    ["owner", "u64"],
    ["revision", "u64"],
  ]),
};
const seed = () => ({
  amount: "0",
  label: "18446744073709551615",
  items: [
    { serial: "1", label: "one" },
    { serial: "2", label: "two" },
  ],
  samples: ["1", "18446744073709551615"],
  optional: null,
});
const patch = (change: object = {}) => ({
  amount: { tag: "keep" },
  label: { tag: "keep" },
  items: { tag: "keep" },
  samples: { tag: "keep" },
  optional: { tag: "keep" },
  ...change,
});
type Book = {
  amount: bigint;
  label: string;
  items: readonly { serial: bigint; label: string }[];
  samples: readonly bigint[];
  optional: unknown;
};

/** A checked contract seam spy; Rust's own tests qualify the patch-only WIT validator. */
function fixture(value = seed()) {
  const requests: Record<string, any>[] = [];
  const validations: number[] = [];
  let refusal: string | undefined;
  let fallback = value;
  const contract: ContractPort = {
    bind: () => {
      throw new Error("No dynamic binding expected");
    },
    validate: (slot, _args, text) => {
      if (slot === binding.validate) expect(Array.isArray(JSON.parse(text))).toBe(false);
      validations.push(slot);
      return '{"ok":null}';
    },
    request: (text) => {
      const request = JSON.parse(text);
      requests.push(request);
      if (refusal)
        return JSON.stringify({
          error: { code: "invalid", reason: "wit_contract", message: refusal },
        });
      return JSON.stringify({ ok: request.action === "patch" ? request.patch : fallback });
    },
  };
  const signatures = new Map<number, Signature>([
    [2, { params: { items: [initialShape] }, result: undefined }],
    [5, { params: { items: [cursor, patchShape] }, result: undefined }],
  ]);
  const typed = new ComponentState("ledger", binding, contract, signatures);
  const current = typed.domain(value) as Book;
  requests.length = 0;
  validations.length = 0;
  return {
    typed,
    current,
    requests,
    validations,
    fallback(value: ReturnType<typeof seed>) {
      fallback = value;
    },
    refuse(message: string) {
      refusal = message;
    },
  };
}

test("issued scalar patches share protected branches and cross only the checked patch seam", () => {
  const state = fixture();
  state.fallback({ ...seed(), amount: "18446744073709551615" });
  const result = state.typed.apply(
    state.current,
    patch({ amount: { tag: "set", val: "18446744073709551615" } }),
  ) as Book;
  expect(result.amount).toBe(18446744073709551615n);
  expect(result.label).toBe("18446744073709551615");
  expect(result).not.toBe(state.current);
  expect(result.items).toBe(state.current.items);
  expect(result.samples).toBe(state.current.samples);
  expect(Object.isFrozen(result)).toBe(true);
  expect(state.requests).toHaveLength(1);
  expect(state.requests[0]!.action).toBe("patch");
  expect(Object.hasOwn(state.requests[0]!, "value")).toBe(false);
  expect(state.validations).toEqual([]);
  state.typed.wire(result);
  expect(state.validations).toEqual([binding.validate]);
});

test("sparse patches retain untouched element identities and thread issued snapshots", () => {
  const state = fixture();
  const result = state.typed.apply(
    state.current,
    patch({
      items: {
        tag: "update",
        val: [{ index: 1, value: { serial: "18446744073709551615", label: "updated" } }],
      },
    }),
  ) as Book;
  expect(result.items).not.toBe(state.current.items);
  expect(result.items[0]).toBe(state.current.items[0]);
  expect(result.items[1]).toEqual({ serial: 18446744073709551615n, label: "updated" });
  expect(result.samples).toBe(state.current.samples);
  const next = state.typed.apply(
    result,
    patch({ optional: { tag: "set", val: { serial: "9007199254740993", label: "text" } } }),
  ) as Book;
  expect(next.items).toBe(result.items);
  expect(next.optional).toEqual({ serial: 9007199254740993n, label: "text" });
  expect(state.requests.map((request) => request.action)).toEqual(["patch", "patch"]);
  expect(state.validations).toEqual([]);
});

test("unissued and foreign snapshots use full validation, including shallow-frozen forgeries", () => {
  const state = fixture();
  const mutable = { ...state.current, items: [{ serial: 2n, label: "mutable" }] };
  const forged = Object.freeze(mutable);
  state.typed.apply(forged, patch());
  expect(state.requests[0]!.action).toBe("apply");
  expect(Object.hasOwn(state.requests[0]!, "value")).toBe(true);
  const foreign = fixture();
  state.typed.apply(foreign.current, patch());
  expect(state.requests[1]!.action).toBe("apply");
  expect(Object.isFrozen(state.current.items[0])).toBe(true);
  expect(() => {
    (state.current.items[0] as { serial: bigint }).serial = 9n;
  }).toThrow();
});

test("patch-only validation errors and invalid list indices never mutate the retained snapshot", () => {
  const state = fixture();
  for (const updates of [
    [
      { index: 0, value: { serial: "9", label: "x" } },
      { index: 0, value: { serial: "8", label: "y" } },
    ],
    [
      { index: 0, value: { serial: "9", label: "x" } },
      { index: 9, value: { serial: "8", label: "y" } },
    ],
  ]) {
    expect(() =>
      state.typed.apply(state.current, patch({ items: { tag: "update", val: updates } })),
    ).toThrow();
    expect(state.current.items.map((row) => row.serial)).toEqual([1n, 2n]);
  }
  state.refuse("wrong patch WIT payload");
  expect(() =>
    state.typed.apply(state.current, patch({ amount: { tag: "set", val: "01" } })),
  ).toThrow("wrong patch WIT payload");
  expect(state.current.amount).toBe(0n);
});

test("hostile patch properties are refused without invoking their accessors", () => {
  const state = fixture();
  let reads = 0;
  const hostile = patch();
  Object.defineProperty(hostile, "amount", {
    enumerable: true,
    get() {
      reads++;
      return { tag: "keep" };
    },
  });
  expect(() => state.typed.apply(state.current, hostile)).toThrow("accessors");
  expect(() => state.typed.apply(Object.freeze({ ...state.current }), hostile)).toThrow(
    "accessors",
  );
  expect(reads).toBe(0);
  expect(state.requests).toHaveLength(0);
});

test("incremental UTF16 accounting accepts the exact budget and rejects one escaped code unit more", () => {
  const empty = { ...seed(), label: "" };
  const overhead = JSON.stringify(empty).length;
  const exact = { ...empty, label: "x".repeat(VALUE_LIMIT - overhead) };
  const state = fixture(exact);
  const exactResult = state.typed.apply(
    state.current,
    patch({ amount: { tag: "set", val: "1" } }),
  ) as Book;
  expect(exactResult.items).toBe(state.current.items);
  expect(() => {
    state.typed.apply(exactResult, patch({ amount: { tag: "set", val: "10" } }));
  }).toThrow("size bound");
  const escapedSeed = { ...empty, items: [{ serial: "1", label: "a" }, seed().items[1]!] };
  const escaped = fixture({
    ...escapedSeed,
    label: "x".repeat(VALUE_LIMIT - JSON.stringify(escapedSeed).length - 1),
  });
  const fits = escaped.typed.apply(
    escaped.current,
    patch({ items: { tag: "update", val: [{ index: 0, value: { serial: "1", label: "😀" } }] } }),
  ) as Book;
  expect(fits.items[0]!.label).toBe("😀");
  expect(() => {
    escaped.typed.apply(
      fits,
      patch({
        items: { tag: "update", val: [{ index: 0, value: { serial: "1", label: "😀\n" } }] },
      }),
    );
  }).toThrow("size bound");
});

test("replacing a retained large scalar does not encode the previous scalar again", () => {
  const old = "unchanged scalar ".repeat(4096);
  const state = fixture({ ...seed(), label: old });
  const serialize = JSON.stringify;
  JSON.stringify = ((value: unknown) => {
    if (value === old) throw new Error("retained scalar was encoded again");
    return serialize(value);
  }) as typeof JSON.stringify;
  try {
    const result = state.typed.apply(
      state.current,
      patch({ label: { tag: "set", val: "tiny" } }),
    ) as Book;
    expect(result.label).toBe("tiny");
    expect(result.items).toBe(state.current.items);
  } finally {
    JSON.stringify = serialize;
  }
});

test("shared branches preserve selections while reentrant adoption still uses the kernel revision", () => {
  const state = fixture();
  let current = state.current;
  let revision = 1;
  const snapshot = () => ({ value: 1, revision: String(revision), version: 1 });
  const backend: StateBackend = {
    snapshot,
    value: <T>() => current as T,
    check: () => ({}) as ReturnType<StateBackend["check"]>,
    report: (error) => {
      throw error;
    },
    publish: (operation) => operation(),
    adopt: (_object, _context, expected, candidate) => {
      if (expected !== String(revision))
        throw new TembraError({
          code: Code.Conflict,
          reason: Reason.StateRevision,
          message: "state revision changed",
        });
      current = candidate as Book;
      revision++;
      return snapshot();
    },
  };
  const retained = new RetainedStateBinding<Book>(backend, 17, current).view({ version: 1 });
  const lists: unknown[] = [];
  const roots: unknown[] = [];
  retained.select((value) => value.items).subscribe((value) => lists.push(value));
  retained.subscribe((value) => roots.push(value));
  retained.updateAt(
    undefined,
    "1",
    (value) => state.typed.apply(value, patch({ amount: { tag: "set", val: "1" } })) as Book,
  );
  expect(lists).toHaveLength(1);
  expect(roots).toHaveLength(2);
  let calls = 0;
  expect(() =>
    retained.updateAt(undefined, "2", (value) => {
      calls++;
      retained.update(
        undefined,
        (inner) => state.typed.apply(inner, patch({ label: { tag: "set", val: "inner" } })) as Book,
      );
      return state.typed.apply(value, patch({ amount: { tag: "set", val: "3" } })) as Book;
    }),
  ).toThrow("state revision changed");
  expect(calls).toBe(1);
  expect(retained.value.amount).toBe(1n);
  expect(retained.value.label).toBe("inner");
  expect(retained.value.items).toBe(state.current.items);
  expect(revision).toBe(3);
  expect(lists).toHaveLength(1);
  expect(roots).toHaveLength(3);
});

test("a read during publication reuses the latest projection without skipping a queued notice", () => {
  const unexpected = () => {
    throw new Error("Unexpected backend call");
  };
  const backend: StateBackend = {
    snapshot: unexpected,
    value: unexpected,
    adopt: unexpected,
    check: unexpected,
    publish: unexpected,
    report(error: unknown) {
      throw error;
    },
  };
  const binding = new RetainedStateBinding<{ value: number }>(backend, 17, { value: 0 });
  const computed: number[] = [];
  const selected = binding.select(({ value }) => {
    computed.push(value);
    return { value };
  });
  let latest!: Readonly<{ value: number }>;
  binding.subscribe(({ value }) => {
    if (value === 1) latest = selected.value;
  });
  const seen: number[] = [];
  selected.subscribe(({ value }) => {
    seen.push(value);
    if (value === 1) expect(selected.value).toBe(latest);
  });
  const alsoSeen: number[] = [];
  selected.subscribe(({ value }) => alsoSeen.push(value));

  const publishFirst = binding.adopt({ value: 1 });
  const publishSecond = binding.adopt({ value: 2 });
  publishFirst();
  publishSecond();
  expect(computed).toEqual([0, 2, 1]);
  expect(seen).toEqual([0, 1, 2]);
  expect(alsoSeen).toEqual(seen);
  expect(selected.value).toBe(latest);
});

test("one component keeps independent issued roots and list bounds for alternating objects", () => {
  const state = fixture();
  const second = state.typed.domain({
    ...seed(),
    label: "another owner",
    items: [...seed().items, { serial: "3", label: "three" }],
  }) as Book;
  const sparse = patch({
    items: {
      tag: "update",
      val: [{ index: 2, value: { serial: "18446744073709551615", label: "updated" } }],
    },
  });
  expect(() => state.typed.apply(state.current, sparse)).toThrow("out of range");
  const result = state.typed.apply(second, sparse) as Book;
  expect(result.label).toBe("another owner");
  expect(result.items[2]!.serial).toBe(18446744073709551615n);
  expect(result.items[0]).toBe(second.items[0]);
  expect(state.current.items).toHaveLength(2);
  expect(second.items[2]!.serial).toBe(3n);
  const firstResult = state.typed.apply(
    state.current,
    patch({ amount: { tag: "set", val: "9" } }),
  ) as Book;
  expect(firstResult.label).toBe(state.current.label);
  expect(firstResult.items).toBe(state.current.items);
  expect(result.items[2]!.serial).toBe(18446744073709551615n);
});
