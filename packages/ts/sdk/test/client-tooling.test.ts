import { expect, test } from "bun:test";
import { mkdtemp, readFile, rm, stat, writeFile, symlink, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { client } from "../src/tooling/index.ts";
import { createHost } from "../src/node.ts";
import { RemoteState } from "../src/infrastructure/rpc/state.ts";

const sdk = fileURLToPath(new URL("../", import.meta.url));

/** Every WIT kind of the portable value profile, with kebab-case and reserved names. */
const CONTRACT = `package example:values@1.0.0;
interface shapes {
  enum mode { fast, slow }
  flags access { read, write-all }
  record item { name: string, count: option<u32>, big-number: u64 }
  variant shape { none, size(u32), named(item) }
  type items = list<item>;
  numbers: func(small: s32, wide: f64, byte: u8, signed: s64) -> u64;
  collect: func(values: items) -> list<u8>;
  tagged: func(value: shape, mode: mode, access: access) -> result<item, string>;
  deep: func(value: list<list<u32>>, pair: tuple<u64, string>) -> char;
  nothing: func();
  maybe: func(value: option<string>) -> option<item>;
  plain: func() -> result;
  kebab-name: async func(first-value: u32, delete: bool, context: list<shape>) -> bool;
  check: func(public: bool, %static: u32, let: string, arguments: list<u8>, eval: f32, implements: s8, %await: bool) -> bool;
}
world provider { export shapes; }
`;

/** A call site: the valid calls compile and each wrong argument is a reported error. */
const SITE = `import type { Host } from "@syntropika/tembra-sdk/runtime";
import type { Context } from "@syntropika/tembra-sdk";
import {
  get,
  IDENTITY,
  type Access,
  type Item,
  type Mode,
  type Shape,
  type Shapes,
} from "./example-values-shapes.ts";

export async function check(host: Host, context: Context) {
  const identity: "example:values/shapes@1.0.0" = IDENTITY;
  const fromHost: Shapes = await get(host, { orb: "values", key: "main" });
  const fromContext = await get(context, { orb: "values", key: ["team", "a"] }, { principal: "p" });
  const total: bigint = await fromHost.numbers(1, 2.5, 3, 4n);
  const withContext: bigint = await fromHost.numbers(1, 2.5, 3, 4n, context);
  const bytes: number[] = await fromHost.collect([{ name: "a", count: null, bigNumber: 1n }]);
  const item: Item = { name: "a", count: 2, bigNumber: 3n };
  const shape: Shape = { tag: "named", val: item };
  const mode: Mode = "fast";
  const access: Access = { writeAll: true };
  const tagged = await fromHost.tagged(shape, mode, access);
  const count: number | null = tagged.tag === "ok" ? tagged.val.count : tagged.val.length;
  const char: string = await fromHost.deep([[1], []], [5n, "x"]);
  const nothing: void = await fromHost.nothing();
  const maybe: Item | null = await fromHost.maybe(null);
  const structural: { name: string; count: number | null; bigNumber: bigint } | null = maybe;
  const plain: { tag: "ok" } | { tag: "err" } = await fromHost.plain();
  const flag: boolean = await fromContext.kebabName(1, true, [{ tag: "none" }]);
  const checked: boolean = await fromHost.check(true, 1, "x", [1], 1.5, -1, false);
  fromHost.reference.release();
  // @ts-expect-error The WIT service declares no state.
  fromHost.reference.state;
  // @ts-expect-error A u64 argument is a bigint, not a number.
  fromHost.numbers(1, 2.5, 3, 4);
  // @ts-expect-error A numeric string is not a u64.
  fromHost.numbers(1, 2.5, 3, "4");
  // @ts-expect-error An absent option is null, not undefined.
  fromHost.maybe(undefined);
  // @ts-expect-error Record fields are camelCase.
  fromHost.collect([{ name: "a", count: null, "big-number": 1n }]);
  // @ts-expect-error An enum value is one of its cases.
  fromHost.tagged({ tag: "none" }, "medium", {});
  // @ts-expect-error A variant case carries its own payload.
  fromHost.tagged({ tag: "size", val: "big" }, "fast", {});
  // @ts-expect-error Methods keep the WIT argument count.
  fromHost.nothing(1);
  // @ts-expect-error Kebab-case keys are not methods of the client.
  fromHost["kebab-name"](1, true, []);
  // @ts-expect-error A named record keeps its WIT fields.
  const partial: Item = { name: "a", count: null };
  // @ts-expect-error A named enum is one of its cases.
  const slow: Mode = "medium";
  // @ts-expect-error A result stays tagged, never unwrapped.
  const unwrapped: { name: string } = await fromHost.tagged({ tag: "none" }, "fast", {});
  return { identity, total, withContext, bytes, count, char, nothing, maybe, structural, plain, flag, checked, unwrapped, partial, slow };
}
`;

/** A test that runs the TypeScript checker takes seconds, more on a loaded CI runner. */
const CHECKER = 30_000;

/** Typecheck files under the SDK's project options, with the SDK resolved from source. */
function diagnostics(files: readonly string[]): Map<string, string[]> {
  const config = ts.readConfigFile(path.join(sdk, "tsconfig.json"), ts.sys.readFile);
  const parsed = ts.parseJsonConfigFileContent(config.config, ts.sys, sdk);
  const program = ts.createProgram(files, {
    ...parsed.options,
    noEmit: true,
    baseUrl: sdk,
    paths: {
      "@syntropika/tembra-sdk": [path.join(sdk, "src/index.ts")],
      "@syntropika/tembra-sdk/runtime": [path.join(sdk, "src/host.ts")],
      "@syntropika/tembra-sdk/rpc": [path.join(sdk, "src/rpc.ts")],
    },
  });
  const reported = new Map(files.map((file) => [file, [] as string[]]));
  for (const diagnostic of ts.getPreEmitDiagnostics(program)) {
    const file = diagnostic.file?.fileName;
    if (file !== undefined && reported.has(file))
      reported.get(file)!.push(ts.flattenDiagnosticMessageText(diagnostic.messageText, "\n"));
  }
  return reported;
}

test(
  "a generated client names and types every WIT kind in the host's value form and checks call sites",
  async () => {
    const root = await mkdtemp(
      path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-client-"),
    );
    try {
      await writeFile(path.join(root, "contract.wit"), CONTRACT);
      const out = path.join(root, "clients");
      const files = await client({ wit: path.join(root, "contract.wit"), world: "provider", out });
      expect(files).toEqual([path.join(out, "example-values-shapes.ts")]);
      const generated = await readFile(files[0]!, "utf8");
      expect(generated).toContain('export const IDENTITY = "example:values/shapes@1.0.0";');
      expect(generated).toContain("readonly reference: ReferenceBase;");
      expect(generated).toContain("witClient(reference, schema)");
      expect(generated).toContain(
        "numbers(small: number, wide: number, byte: number, signed: bigint, context?: Context): Promise<bigint>;",
      );
      // Each record, variant, enum and flags is exported under its WIT name; an alias is not.
      expect(generated).toContain(
        "/** The WIT record `item`. */\nexport type Item = { name: string; count: number | null; bigNumber: bigint };",
      );
      expect(generated).toContain(
        '/** The WIT variant `shape`. */\nexport type Shape = { tag: "none" } | { tag: "size"; val: number } | { tag: "named"; val: Item };',
      );
      expect(generated).toContain(
        '/** The WIT enum `mode`. */\nexport type Mode = "fast" | "slow";',
      );
      expect(generated).toContain(
        "/** The WIT flags `access`. */\nexport type Access = { read?: boolean; writeAll?: boolean };",
      );
      expect(generated).not.toContain("Items");
      expect(generated).toContain("collect(values: Item[], context?: Context): Promise<number[]>;");
      expect(generated).toContain(
        'tagged(value: Shape, mode: Mode, access: Access, context?: Context): Promise<{ tag: "ok"; val: Item } | { tag: "err"; val: string }>;',
      );
      expect(generated).toContain(
        "maybe(value: string | null, context?: Context): Promise<Item | null>;",
      );
      expect(generated).toContain(
        "deep(value: number[][], pair: [bigint, string], context?: Context): Promise<string>;",
      );
      expect(generated).toContain("nothing(context?: Context): Promise<void>;");
      expect(generated).toContain(
        'plain(context?: Context): Promise<{ tag: "ok" } | { tag: "err" }>;',
      );
      expect(generated).toContain(
        "kebabName(firstValue: number, delete_: boolean, context_: Shape[], context?: Context): Promise<boolean>;",
      );
      expect(generated).toContain(
        'kebabName: (...args) => calls.call<boolean>("kebab-name", sent(args, 3)),',
      );
      expect(generated).toContain(
        "check(public_: boolean, static_: number, let_: string, arguments_: number[], eval_: number, implements_: number, await_: boolean, context?: Context): Promise<boolean>;",
      );
      // The generated module and the call site typecheck where the signatures agree with the WIT.
      const site = path.join(out, "site.ts");
      const wrong = path.join(out, "wrong.ts");
      await writeFile(site, SITE);
      await writeFile(
        wrong,
        'import { get } from "./example-values-shapes.ts";\nexport const wrong = (scope: Parameters<typeof get>[0]) => get(scope, { orb: "values", key: "main" }).then((shapes) => shapes.numbers(1, 2.5, 3, 4));\n',
      );
      const reported = diagnostics([files[0]!, site, wrong]);
      expect(reported.get(files[0]!)).toEqual([]);
      expect(reported.get(site)).toEqual([]);
      expect(reported.get(wrong)!.join("\n")).toContain(
        "Argument of type 'number' is not assignable to parameter of type 'bigint'",
      );
      // Regeneration leaves an unchanged module untouched.
      const before = await stat(files[0]!, { bigint: true });
      await client({ wit: path.join(root, "contract.wit"), world: "provider", out });
      expect((await stat(files[0]!, { bigint: true })).mtimeNs).toBe(before.mtimeNs);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  },
  CHECKER,
);

test("a generated client forwards context and arguments and returns a checked result", async () => {
  const root = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-client-"),
  );
  try {
    await writeFile(path.join(root, "contract.wit"), CONTRACT);
    const [file] = await client({
      wit: path.join(root, "contract.wit"),
      world: "provider",
      out: root,
    });
    await writeFile(
      path.join(root, "package.json"),
      JSON.stringify({ name: "tembra-data-client-check", type: "module" }),
    );
    await mkdir(path.join(root, "node_modules/@syntropika"), { recursive: true });
    await symlink(sdk, path.join(root, "node_modules/@syntropika/tembra-sdk"), "dir");
    const { get, IDENTITY } = (await import(file!)) as {
      IDENTITY: string;
      get: (scope: unknown, address: unknown, options?: unknown) => Promise<any>;
    };
    expect(IDENTITY).toBe("example:values/shapes@1.0.0");
    const acquisitions: unknown[] = [];
    const calls: unknown[][] = [];
    const reference = {
      "kebab-name": (...args: unknown[]) => {
        calls.push(args);
        return true;
      },
      numbers: (...args: unknown[]) => {
        calls.push(args);
        return "42";
      },
      nothing: (...args: unknown[]) => {
        calls.push(args);
      },
      state: { value: { raw: true } },
      release: () => {},
    };
    const scope = {
      get: (service: string, key: unknown, options: unknown) => {
        acquisitions.push([service, key, options]);
        return Promise.resolve(reference);
      },
    };
    const shapes = await get(scope, { orb: "values", key: ["team", "a"] }, { principal: "p" });
    expect(acquisitions).toEqual([
      ["values::example:values/shapes@1.0.0", ["team", "a"], { principal: "p" }],
    ]);
    expect("state" in shapes.reference).toBe(false);
    expect(await shapes.kebabName(7, true, [{ tag: "none" }])).toBe(true);
    const context = { marker: "a trailing context travels with the arguments" };
    expect(await shapes.numbers(1, 2, 3, 4n, context)).toBe(42n);
    const forward = (context?: unknown) => shapes.numbers(1, 2, 3, 4n, context);
    expect(await forward()).toBe(42n);
    expect(await shapes.nothing(undefined)).toBeUndefined();
    expect(calls).toEqual([
      [7, true, [{ tag: "none" }]],
      [1, 2, 3, 4n, context],
      [1, 2, 3, 4n],
      [],
    ]);
    expect(shapes["kebab-name"]).toBeUndefined();
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test(
  "the WIT emitted by a Rust Orb generates a stateful reference",
  async () => {
    const root = await mkdtemp(
      path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-state-client-"),
    );
    try {
      const wit = new URL(
        "../../../../examples/rust-orb-state/counter/contract/tally.wit",
        import.meta.url,
      );
      const files = await client({ wit: wit.pathname, out: root });
      const file = path.join(root, "example-counter-counter.ts");
      expect(files).toEqual([file]);
      const generated = await readFile(file, "utf8");
      expect(generated).toContain("readonly reference: StatefulReference<Count>;");
      expect(generated).toContain("witClient<Count>(reference, schema)");
      const site = path.join(root, "site.ts");
      await writeFile(
        site,
        `
import type { StatefulReference } from "@syntropika/tembra-sdk";
import { get, type Count } from "./example-counter-counter.ts";
export async function consume(scope: Parameters<typeof get>[0]) {
  const counter = await get(scope, { orb: "calculator", key: "main" });
  const reference: StatefulReference<Count> = counter.reference;
  const total: bigint = reference.state.value.total;
  return { total, steps: reference.state.select(state => state.steps) };
}
`,
      );
      expect([...diagnostics([file, site]).values()]).toEqual([[], []]);

      await mkdir(path.join(root, "node_modules/@syntropika"), { recursive: true });
      await symlink(sdk, path.join(root, "node_modules/@syntropika/tembra-sdk"), "dir");
      const { get } = (await import(file)) as {
        get: (
          scope: unknown,
          address: unknown,
        ) => Promise<{ reference: { state: { value: unknown } } }>;
      };
      const state = new RemoteState(
        { total: "9223372036854775807", steps: 3 },
        () => {},
        () => {},
      );
      const counter = await get(
        {
          get: () => Promise.resolve({ state }),
        },
        { orb: "calculator", key: "main" },
      );
      expect("state" in counter.reference).toBe(true);
      expect(counter.reference.state.value).toEqual({ total: 9223372036854775807n, steps: 3 });
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  },
  CHECKER,
);

test("client generation supports resources and refuses a silent world and a non-WIT entry", async () => {
  const root = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-client-"),
  );
  try {
    await writeFile(
      path.join(root, "contract.wit"),
      "package example:refused; interface sessions { resource session { add: func(value: u32) -> u32; } open: func() -> session; } interface types-only { record value { count: u32 } } world handles { export sessions; } world silent { export types-only; }",
    );
    const files = await client({
      wit: path.join(root, "contract.wit"),
      world: "handles",
      out: root,
    });
    for (const file of files) expect(diagnostics(files).get(file)).toEqual([]);
    await expect(
      client({ wit: path.join(root, "contract.wit"), world: "silent", out: root }),
    ).rejects.toThrow("exports no interface a host can call");
    await expect(client({ wit: path.join(root, "contract.txt"), out: root })).rejects.toThrow(
      "requires a .wit entry file",
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("client generation refuses functions a reference's own members would hide", async () => {
  const root = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-client-"),
  );
  try {
    for (const [declaration, name] of [
      ["release: func(id: u32)", "release"],
      ["then: func()", "then"],
      ["status: func() -> u32", "status"],
      ["state: func() -> string", "state"],
      ["ready: func() -> bool", "ready"],
      ["opaque: func(name: string)", "opaque"],
      ["reference: func()", "reference"],
    ]) {
      await writeFile(
        path.join(root, "contract.wit"),
        `package example:hidden; interface members { ${declaration}; } world app { export members; }`,
      );
      await expect(
        client({ wit: path.join(root, "contract.wit"), world: "app", out: root }),
      ).rejects.toThrow(`${name} collides with a member every client has`);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

/** WIT names TypeScript reads otherwise: `new`, `Object`'s members, the module's own types. */
const NAMES = `package example:names@1.0.0;
interface calls {
  record calls { value: u32 }
  record context { value: u32 }
  wrap: func(value: calls, scope: context) -> calls;
  new: func(value: u32) -> u32;
  %constructor: func() -> string;
  to-string: func() -> string;
  to-locale-string: func() -> string;
  value-of: func() -> u32;
  has-own-property: func(name: string) -> bool;
  is-prototype-of: func() -> bool;
  property-is-enumerable: func() -> bool;
}
interface context { add: func(value: u32) -> u32; }
interface promise { add: func(value: u32) -> u32; }
interface acquisition-options { add: func(value: u32) -> u32; }
interface dynamic-reference { add: func(value: u32) -> u32; }
interface reference-base { add: func(value: u32) -> u32; }
interface stateful-reference { add: func(value: u32) -> u32; }
world app {
  export calls;
  export context;
  export promise;
  export acquisition-options;
  export dynamic-reference;
  export reference-base;
  export stateful-reference;
}
`;

/** A call site of those clients, next to the SDK's own `Context`. */
const NAMES_SITE = `import type { Context } from "@syntropika/tembra-sdk";
import { get, type Calls, type Calls_, type Context_ } from "./example-names-calls.ts";
import * as acquisition from "./example-names-acquisition-options.ts";
import * as context from "./example-names-context.ts";
import * as dynamic from "./example-names-dynamic-reference.ts";
import * as promise from "./example-names-promise.ts";
import * as base from "./example-names-reference-base.ts";

export async function check(scope: Parameters<typeof get>[0], ctx?: Context) {
  const address = { orb: "names", key: "main" };
  const calls: Calls = await get(scope, address);
  const made: number = await calls.new(1, ctx);
  const text: string = await calls.toString();
  const owned: boolean = await calls.hasOwnProperty("name", ctx);
  const scoped: Context_ = { value: 2 };
  const wrapped: Calls_ = await calls.wrap({ value: 1 }, scoped, ctx);
  // @ts-expect-error \`new\` is a method that takes its WIT parameters.
  calls.new("1");
  // @ts-expect-error \`toString\` takes no WIT argument.
  calls.toString(1);
  const services: [
    acquisition.AcquisitionOptions_,
    context.Context_,
    dynamic.DynamicReference_,
    promise.Promise_,
    base.ReferenceBase_,
  ] = await Promise.all([
    acquisition.get(scope, address),
    context.get(scope, address),
    dynamic.get(scope, address),
    promise.get(scope, address),
    base.get(scope, address),
  ]);
  const sum: number = await services[1].add(1, ctx);
  return { made, text, owned, wrapped, services, sum };
}
`;

test(
  "a generated client type-checks for WIT names TypeScript reads otherwise",
  async () => {
    const root = await mkdtemp(
      path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-client-"),
    );
    try {
      await writeFile(path.join(root, "contract.wit"), NAMES);
      const out = path.join(root, "clients");
      const files = await client({ wit: path.join(root, "contract.wit"), world: "app", out });
      // In an interface, `new(..)` would declare a construct signature; the quoted name is a method.
      expect(await readFile(path.join(out, "example-names-calls.ts"), "utf8")).toContain(
        '  "new"(value: number, context?: Context): Promise<number>;',
      );
      // A WIT type takes a `_` where the module or its interface already uses its name.
      expect(await readFile(path.join(out, "example-names-calls.ts"), "utf8")).toContain(
        "  wrap(value: Calls_, scope: Context_, context?: Context): Promise<Calls_>;",
      );
      // An interface's type takes a `_` where the module already uses its name.
      for (const [file, service] of [
        ["acquisition-options", "AcquisitionOptions_"],
        ["context", "Context_"],
        ["dynamic-reference", "DynamicReference_"],
        ["promise", "Promise_"],
        ["reference-base", "ReferenceBase_"],
        ["stateful-reference", "StatefulReference_"],
      ]) {
        const generated = await readFile(path.join(out, `example-names-${file}.ts`), "utf8");
        expect(generated).toContain(`export interface ${service} {`);
        expect(generated).toContain("  add(value: number, context?: Context): Promise<number>;");
      }
      const site = path.join(out, "site.ts");
      await writeFile(site, NAMES_SITE);
      const reported = diagnostics([...files, site]);
      expect([...reported].filter(([, messages]) => messages.length)).toEqual([]);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  },
  CHECKER,
);

/** Types an interface takes with `use`, one renamed, and a type of another interface inside one. */
const USED = (extra: string) => `package example:used@1.0.0;
interface a { record point { x: u32 } record holder { at: point } }
interface b { record point { y: string } record shape { at: point } }
interface s {
  use a.{point};
  use b.{point as spot};
  ${extra}
  f: func(p: spot);
  g: func(p: point);
}
interface u { use a.{holder}; k: func(h: holder); }
interface other { record point { z: bool } m: func(p: point); }
interface both { use a.{holder}; use b.{shape}; n: func(h: holder, s: shape); }
interface fields { use a.{holder}; use b.{shape}; record a-point { w: u8 } r: func(h: holder, s: shape, p: a-point); }
interface renamed { use a.{holder}; use b.{shape}; use b.{point as a-point}; r: func(h: holder, s: shape, p: a-point); }
world app { export s; export u; export other; export both; }
world record-clash { export fields; }
world alias-clash { export renamed; }
`;

test("a generated client names the types its interface takes by their names there", async () => {
  const root = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-client-"),
  );
  try {
    const generate = async (extra: string) => {
      await writeFile(path.join(root, "contract.wit"), USED(extra));
      const out = path.join(root, "clients");
      await rm(out, { recursive: true, force: true });
      await client({ wit: path.join(root, "contract.wit"), world: "app", out });
      const read = (name: string) => readFile(path.join(out, `example-used-${name}.ts`), "utf8");
      return {
        s: await read("s"),
        u: await read("u"),
        other: await read("other"),
        both: await read("both"),
      };
    };
    // The alias names the type it takes; a function rendered first changes no name.
    for (const extra of ["", "e: func(x: point);", "a0: func(x: point, y: spot);"]) {
      const { s } = await generate(extra);
      expect(s).toContain("export type Point = { x: number };");
      expect(s).toContain("export type Spot = { y: string };");
      expect(s).toContain("  f(p: Spot, context?: Context): Promise<void>;");
      expect(s).toContain("  g(p: Point, context?: Context): Promise<void>;");
      expect(s).not.toContain("Point_");
    }
    const { u, other, both } = await generate("");
    // A named type reached only inside another type's declaration is exported too.
    expect(u).toContain("export type Holder = { at: Point };");
    expect(u).toContain("export type Point = { x: number };");
    // Two interfaces with one type name each have their own, in their own module.
    expect(other).toContain("export type Point = { z: boolean };");
    // Two different types of one name in one module are named after the interface of each.
    expect(both).toContain("export type APoint = { x: number };");
    expect(both).toContain("export type BPoint = { y: string };");
    expect(both).toContain("export type Holder = { at: APoint };");
    expect(both).toContain("export type Shape = { at: BPoint };");
    expect(both).not.toMatch(/export type Point\b/);
    // Two different types left with one name after that are refused, each named with the
    // interface where its name is written.
    await expect(
      client({ wit: path.join(root, "contract.wit"), world: "record-clash", out: root }),
    ).rejects.toThrow(
      "example:used/fields@1.0.0: the WIT types a-point of example:used/fields@1.0.0 and " +
        "point of example:used/a@1.0.0 both name APoint",
    );
    await expect(
      client({ wit: path.join(root, "contract.wit"), world: "alias-clash", out: root }),
    ).rejects.toThrow(
      "example:used/renamed@1.0.0: the WIT types a-point of example:used/renamed@1.0.0 and " +
        "point of example:used/a@1.0.0 both name APoint",
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

const fixtures = process.env.TEMBRA_WASM_FIXTURES;
const MAX = (1n << 64n) - 1n;
const MIN = -(1n << 63n);
const SMAX = (1n << 63n) - 1n;

test.skipIf(!fixtures)(
  "Node: a generated client calls a source Orb with the host's values",
  async () => {
    const root = await mkdtemp(
      path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-client-"),
    );
    const engine = process.env.TEMBRA_WASM_ENGINE;
    const host = createHost(
      engine ? { isolated: { engine: new Uint8Array(await readFile(engine)) } } : {},
    );
    try {
      const [file] = await client({
        wit: path.join(sdk, "test/fixtures/wasm-precision/contract.wit"),
        world: "provider",
        out: root,
      });
      await mkdir(path.join(root, "node_modules/@syntropika"), { recursive: true });
      await symlink(sdk, path.join(root, "node_modules/@syntropika/tembra-sdk"), "dir");
      const numbers = (await import(file!)) as {
        get: (scope: unknown, address: { orb: string; key: string }) => Promise<any>;
      };
      await host.install({
        artifact: new Uint8Array(await readFile(path.join(fixtures!, "precision.wasm"))),
      });
      const direct = await numbers.get(host, { orb: "precision", key: "main" });
      try {
        expect(await direct.add(MAX - 1n, 1n)).toBe(MAX);
        const sample = { id: 1n, values: [MIN, -1n, 0n, SMAX], maybe: null, small: 7, label: "x" };
        expect(await direct.echo(sample, { tag: "signed", val: SMAX }, [MAX, "t"])).toEqual({
          tag: "ok",
          val: { id: MAX, values: [SMAX, 0n, -1n, MIN], maybe: SMAX, small: 7, label: "x:t" },
        });
        expect(await direct.echo(sample, { tag: "signed", val: -5n }, [0n, ""])).toEqual({
          tag: "err",
          val: -5n,
        });
        const scoped = await host.root(async (context) => {
          const inner = await numbers.get(context, { orb: "precision", key: "main" });
          return inner.add(2n, 3n, context);
        });
        expect(scoped).toBe(5n);
        // A context forwarded as `undefined` is left out, not sent as a third argument.
        expect(await direct.add(2n, 3n, undefined)).toBe(5n);
      } finally {
        direct.reference.release();
      }
    } finally {
      await host.close();
      await rm(root, { recursive: true, force: true });
    }
    expect(host.diagnostics().references).toBe(0);
  },
);

const RESOURCES = `package example:decoders@1.0.0;
interface codec {
  resource decoder {
    constructor(seed: u64);
    zero: static func() -> decoder;
    total: func() -> u64;
    get-HTTP: func() -> u64;
    next: async func() -> option<u64>;
  }
  record bundle { decoder: decoder, wide: u64 }
  variant selection { missing, found(bundle) }
  type decoder-alias = decoder;
  ping: func() -> u32;
  open: func(seed: u64) -> decoder-alias;
  containers: func() -> tuple<list<option<decoder>>, result<selection, string>>;
  consume: func(value: decoder) -> u64;
}
interface sink {
  use codec.{decoder as imported-decoder};
  accept: func(value: imported-decoder) -> u64;
}
world provider { import codec; export codec; export sink; }
`;

test(
  "generated resource clients type-check and deliver actual SDK owners",
  async () => {
    const { NodeContract } = await import("@syntropika/tembra-engine-node");
    const { query } = await import("../src/interpreter/types.ts");
    const { ResourceOwner } = await import("../src/interpreter/component/resources.ts");
    const { bindCaptured } = await import("../src/runtime/adapters.ts");
    const { encode } = await import("../src/interpreter/codec.ts");
    const root = await mkdtemp(
      path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-resource-client-"),
    );
    const host = createHost();
    let closed = 0;
    const issuer = {};
    const identity = "example:decoders/codec@1.0.0";
    const nominal = { interface: identity, name: "decoder" };
    try {
      const wit = path.join(root, "contract.wit");
      await writeFile(wit, RESOURCES);
      await writeFile(
        path.join(root, "package.json"),
        JSON.stringify({ name: "tembra-local-resource-client-check", type: "module" }),
      );
      const files = await client({ wit, out: root });
      const [file, sinkFile] = files;
      const site = path.join(root, "site.ts");
      await writeFile(
        site,
        `import { get, type Decoder, type DecoderAlias } from "./example-decoders-codec.ts";
import { get as getSink, type ImportedDecoder } from "./example-decoders-sink.ts";
import type { RemoteHost } from "@syntropika/tembra-sdk/rpc";
export const remote = (connection: RemoteHost) => get(connection, { orb: "codec", key: "main" });
export async function check(scope: Parameters<typeof get>[0]) {
  const codec = await get(scope, { orb: "codec", key: "main" });
  const decoder: Decoder = await codec.newDecoder(1n);
  const total: bigint = await decoder.total();
  const http: bigint = await decoder.getHttp();
  const next: bigint | null = await decoder.next();
  const other: Decoder = await codec.decoderZero();
  const alias: DecoderAlias = await codec.open(3n);
  const imported: ImportedDecoder = alias;
  const sink = await getSink(scope, { orb: "codec", key: "main" });
  const transferred: bigint = await sink.accept(imported);
  const [items, selected] = await codec.containers();
  const maybe: Decoder | null = items[0]!;
  if (selected.tag === "ok" && selected.val.tag === "found") {
    const wide: bigint = selected.val.val.wide;
    selected.val.val.decoder.release();
  }
  // @ts-expect-error u64 inputs require bigint.
  codec.newDecoder(1);
  // @ts-expect-error Handles retain their resource type.
  const wrong: Decoder = { release() {} };
  decoder.release(); other.release(); maybe?.release();
  return { total, next, wrong, transferred };
}
`,
      );
      for (const errors of diagnostics([...files, site]).values()) expect(errors).toEqual([]);
      const contract = new NodeContract(root, "provider");
      const signatures = query<Record<string, string>>(contract, { kind: "client-signatures" });
      const signature = signatures[identity]!;
      const graph = query<{ exports: { functions: Record<string, unknown> }[] }>(contract, {
        kind: "describe",
      });
      const owned = (total: bigint) =>
        new ResourceOwner(nominal, issuer, 1, { total }, () => {
          closed++;
        });
      const methods = Object.fromEntries(
        Object.keys(graph.exports[0]!.functions).map((name) => [
          name,
          bindCaptured(
            () => {
              throw new Error("data-only entry");
            },
            signature,
            async (_environment, _context, input, receiver, _retain, arguments_) => {
              const args = JSON.parse(input.text) as unknown[];
              if (name === "ping") return encode(7);
              if (
                name === "[constructor]decoder" ||
                name === "open" ||
                name === "[static]decoder.zero"
              ) {
                return {
                  value: encode(0),
                  capabilities: [
                    owned(name === "[static]decoder.zero" ? 0n : BigInt(args[0] as string)),
                  ],
                };
              }
              if (name === "containers")
                return {
                  value: encode(
                    [
                      [null, 0],
                      {
                        tag: "ok",
                        val: { tag: "found", val: { decoder: 1, wide: 9007199254740993n } },
                      },
                    ],
                    undefined,
                    {
                      items: [
                        undefined,
                        {
                          cases: new Map([
                            [
                              "ok",
                              {
                                cases: new Map([
                                  [
                                    "found",
                                    {
                                      fields: new Map([
                                        ["decoder", undefined],
                                        ["wide", "u64"],
                                      ]),
                                    },
                                  ],
                                ]),
                              },
                            ],
                          ]),
                        },
                      ],
                    },
                  ),
                  capabilities: [owned(4n), owned(5n)],
                };
              if (name === "consume") {
                const owner = arguments_!.owners[0]!;
                arguments_!.accept();
                const raw = owner.take(issuer, nominal) as { total: bigint };
                closed++;
                return encode(raw.total, undefined, "u64");
              }
              const raw = receiver!.redeem(issuer, 1, nominal) as { total: bigint };
              if (name === "[method]decoder.next") {
                await Promise.resolve();
                raw.total++;
              }
              return encode(raw.total, undefined, "u64");
            },
          ),
        ]),
      );
      await host.install({
        name: "codec",
        apiVersion: 1,
        services: {
          [`codec::${identity}`]: { methods },
          "codec::example:decoders/sink@1.0.0": {
            methods: {
              accept: bindCaptured(
                () => {
                  throw new Error("data-only entry");
                },
                signatures["example:decoders/sink@1.0.0"]!,
                async (_environment, _context, _input, _receiver, _retain, arguments_) => {
                  const owner = arguments_!.owners[0]!;
                  arguments_!.accept();
                  const raw = owner.take(issuer, nominal) as { total: bigint };
                  closed++;
                  return encode(raw.total, undefined, "u64");
                },
              ),
            },
          },
        },
      });
      interface Decoder {
        total(context?: import("../src/runtime/context.ts").Context): Promise<bigint>;
        getHttp(): Promise<bigint>;
        next(): Promise<bigint | null>;
        release(): void;
      }
      interface Codec {
        reference: { release(): void };
        ping(): Promise<number>;
        newDecoder(seed: bigint): Promise<Decoder>;
        decoderZero(): Promise<Decoder>;
        open(seed: bigint): Promise<Decoder>;
        containers(): Promise<
          [
            (Decoder | null)[],
            (
              | {
                  tag: "ok";
                  val:
                    | { tag: "missing" }
                    | { tag: "found"; val: { decoder: Decoder; wide: bigint } };
                }
              | { tag: "err"; val: string }
            ),
          ]
        >;
        consume(value: Decoder): Promise<bigint>;
      }
      await mkdir(path.join(root, "node_modules/@syntropika"), { recursive: true });
      await symlink(sdk, path.join(root, "node_modules/@syntropika/tembra-sdk"), "dir");
      const { get } = (await import(file!)) as {
        get(scope: typeof host, address: { orb: string; key: string }): Promise<Codec>;
      };
      const codec = await get(host, { orb: "codec", key: "main" });
      expect(await codec.ping()).toBe(7);
      const decoder = await codec.newDecoder(9007199254740993n);
      expect(await decoder.total()).toBe(9007199254740993n);
      expect(await decoder.getHttp()).toBe(9007199254740993n);
      expect(await decoder.next()).toBe(9007199254740994n);
      const zero = await codec.decoderZero();
      expect(await zero.total(undefined)).toBe(0n);
      zero.release();
      const [items, selected] = await codec.containers();
      expect(items[0]).toBeNull();
      expect(await items[1]!.total()).toBe(4n);
      items[1]!.release();
      expect(selected.tag).toBe("ok");
      if (selected.tag === "ok" && selected.val.tag === "found") {
        expect(selected.val.val.wide).toBe(9007199254740993n);
        expect(await selected.val.val.decoder.total()).toBe(5n);
        selected.val.val.decoder.release();
      }
      expect(await codec.consume(decoder)).toBe(9007199254740994n);
      await expect(decoder.total()).rejects.toThrow("not live");
      decoder.release();
      const { get: getSink } = (await import(sinkFile!)) as {
        get(
          scope: typeof host,
          address: { orb: string; key: string },
        ): Promise<{
          reference: { release(): void };
          accept(value: Decoder): Promise<bigint>;
        }>;
      };
      const sink = await getSink(host, { orb: "codec", key: "main" });
      const transferred = await codec.open(6n);
      expect(await sink.accept(transferred)).toBe(6n);
      await expect(transferred.total()).rejects.toThrow("not live");
      transferred.release();
      expect(closed).toBe(5);
      sink.reference.release();
      codec.reference.release();
    } finally {
      await host.close();
      await rm(root, { recursive: true, force: true });
    }
    expect(host.diagnostics().references).toBe(0);
  },
  CHECKER,
);

test("generated local resource clients refuse unmatched delivery before provider execution", async () => {
  const { bindCaptured } = await import("../src/runtime/adapters.ts");
  const { encode } = await import("../src/interpreter/codec.ts");
  const root = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-refused-client-"),
  );
  let entered = 0;
  try {
    const wit = path.join(root, "contract.wit");
    await writeFile(wit, RESOURCES);
    await writeFile(
      path.join(root, "package.json"),
      JSON.stringify({ name: "tembra-local-resource-client-check", type: "module" }),
    );
    const [file] = await client({ wit, out: root });
    await mkdir(path.join(root, "node_modules/@syntropika"), { recursive: true });
    await symlink(sdk, path.join(root, "node_modules/@syntropika/tembra-sdk"), "dir");
    const { get } = await import(file!);
    for (const mode of ["data", "mismatched", "native"]) {
      const host = createHost(
        mode === "native"
          ? {
              native: {
                hasOrb: () => true,
                async activate() {},
                async invoke() {
                  entered++;
                  return 0;
                },
                async dispose() {},
                async effect() {},
                value() {
                  throw new Error("No native values are used");
                },
              },
            }
          : {},
      );
      try {
        const methods = Object.fromEntries(
          ["ping", "[constructor]decoder", "open"].map((name) => {
            const data = () => {
              entered++;
              return 0;
            };
            return [
              name,
              mode === "mismatched"
                ? bindCaptured(data, "another-signature", async () => {
                    entered++;
                    return encode(0);
                  })
                : data,
            ];
          }),
        );
        await host.install({
          name: mode,
          apiVersion: 1,
          services: { [`${mode}::example:decoders/codec@1.0.0`]: { methods } },
        });
        const codec = await get(host, { orb: mode, key: "main" });
        try {
          for (const call of [
            () => codec.ping(),
            () => codec.newDecoder(1n),
            () => codec.open(2n),
          ]) {
            await expect(call()).rejects.toThrow("matching WIT capability signature");
            expect(entered).toBe(0);
          }
        } finally {
          codec.reference.release();
        }
      } finally {
        await host.close();
      }
      expect(host.diagnostics().references).toBe(0);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
