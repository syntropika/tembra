import assert from "node:assert/strict";
import { EventEmitter, once } from "node:events";
import { readFile, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import { bundleOrbPackage, createHost, loadOrbPackage } from "../dist/node.js";
import { packOrbFixture as pack } from "../../../../scripts/fixtures/orb-package.ts";
import { KernelOp } from "../src/bridge/commands.ts";
import { missing } from "./skip-reason.mjs";

const identity = {
  formatVersion: 1,
  name: "relay",
  apiVersion: 1,
  kind: "source",
  entry: "orb.js",
};

test("Node rejects invalid Orb manifests, archive paths and host imports", async () => {
  const code = 'export default { name: "relay", apiVersion: 1 };';
  const files = [["orb.js", code]];
  await assert.rejects(
    loadOrbPackage(pack({ ...identity, formatVersion: 2 }, files)),
    /format version/,
  );
  await assert.rejects(loadOrbPackage(pack(identity, [])), /Missing Orb package file: orb.js/);
  await assert.rejects(
    loadOrbPackage(pack(identity, [...files, ["../escape", "bad"]])),
    /Invalid Orb package path/,
  );
  await assert.rejects(
    loadOrbPackage(pack(identity, [...files, ["ORB.js", code]])),
    /Conflicting ZIP path/,
  );
  await assert.rejects(loadOrbPackage(pack(identity, [...files, ...files])), /Duplicate ZIP path/);
  await assert.rejects(
    loadOrbPackage(pack(identity, [["orb.js", "target", 0o120777]])),
    /ZIP entry type/,
  );
  await assert.rejects(
    loadOrbPackage(pack(identity, [["orb.js", 'import "./outside.js"; ' + code]])),
    /missing from the Orb package/,
  );
  await assert.rejects(
    loadOrbPackage(pack(identity, [["orb.js", 'import "node:fs"; ' + code]])),
    /Unsupported Orb package import/,
  );
  await assert.rejects(
    loadOrbPackage(pack(identity, [["orb.js", 'import "orb:asset/data.txt"; ' + code]])),
    /Undeclared Orb package asset/,
  );
  await assert.rejects(
    loadOrbPackage(
      pack(identity, [["orb.js", "const name = './external.js'; import(name); " + code]]),
    ),
    /dynamic module names/,
  );
});

test("Node prepares a ZIP with a JS entry and returns a defensive copy of declared assets", async () => {
  const manifest = { ...identity, assets: ["data.txt"] };
  const orb = await loadOrbPackage(
    pack(manifest, [
      [
        "orb.js",
        'import { orb } from "@syntropika/tembra-sdk"; export default orb({ name: "relay", apiVersion: 1 });',
      ],
      ["data.txt", "hello"],
      ["private.txt", "other"],
    ]),
  );
  assert.equal(orb.manifest.entry, "orb.js");
  assert.equal(orb.readAsset("private.txt"), undefined);
  const bytes = orb.readAsset("data.txt");
  assert.equal(new TextDecoder().decode(bytes), "hello");
  bytes.fill(0);
  assert.equal(new TextDecoder().decode(orb.readAsset("data.txt")), "hello");
});

const providerWit = new URL("../../../../examples/wasm-orb/contract.wit", import.meta.url);
const sourceWit = `
package test:packages@1.0.0;
interface relay { read: async func(input: s32) -> s32; }
world plugin {
  import example:integrated/arithmetic@1.0.0;
  export relay;
}
`;

/** Put the same TypeScript Orb identity into two independent source packages. */
function sourcePackage(wit, version, name = "relay", bundle) {
  return pack(
    {
      ...identity,
      entry: "src/orb.ts",
      wit: { entry: "wit/plugin.wit" },
      assets: ["data/version.bin"],
      ...(bundle === undefined ? {} : { bundle: "bundle.js" }),
    },
    [
      [
        "src/orb.ts",
        `
      import { orb, type Declaration } from "@syntropika/tembra-sdk";
      import version from "orb:asset/data/version.bin";
      import { label } from "./label.js";
      type Arithmetic = { double(value: number): number };
      const create = (self: Declaration) => ({
        math: self.get<Arithmetic>("example:integrated/arithmetic@1.0.0", "main"),
        value: self.resource("value", {
          version: version[0],
          open: () => version[0],
          close: (value: number) => console.log(label + value),
        }),
      });
      export default orb({
        name: ${JSON.stringify(name)}, apiVersion: 1,
        services: { relay: { create, methods: {
          async read(environment: ReturnType<typeof create>, context, input: number) {
            return await environment.math.double(input, context) + environment.value.value;
          },
        } } },
      });
    `,
      ],
      ["src/label.ts", 'export const label: string = "close:";'],
      ["wit/plugin.wit", sourceWit],
      ["wit/deps/integrated.wit", wit],
      ["data/version.bin", Uint8Array.of(version)],
      ...(bundle === undefined ? [] : [["bundle.js", bundle]]),
    ],
  );
}

/** Reload a real package while its old revision still has an active caller. */
function verifyReload(closeAt) {
  return async (testContext) => {
    const testRoot = await mkdtemp(
      path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-orb-package-"),
    );
    const closed = [];
    const events = new EventEmitter();
    let retiredResource;
    let closing;
    const engine = await readFile(process.env.TEMBRA_WASM_ENGINE);
    const host = createHost({
      isolated: {
        engine,
        onLog(record) {
          closed.push(record.message);
          if (record.message === "close:1") {
            if (closeAt === "log") {
              closing = host.close();
              void closing.catch(() => {});
            }
            events.emit("retired-log");
          }
        },
      },
    });
    const kernel = host.session.kernel;
    const command = kernel.command;
    kernel.command = function (op, payload) {
      const result = command.call(this, op, payload);
      if (op === KernelOp.ResourceClosed && payload.resource === retiredResource)
        events.emit("retired-settlement");
      return result;
    };
    const [wit, component] = await Promise.all([
      readFile(providerWit),
      readFile(process.env.TEMBRA_WASM_PROVIDER),
    ]);
    const arithmetic = {
      formatVersion: 1,
      name: "arithmetic",
      apiVersion: 1,
      kind: "component",
      entry: "plugin.wasm",
    };
    const provider = pack(
      {
        ...arithmetic,
        wit: { entry: "contract.wit", world: "arithmetic-provider" },
      },
      [
        ["plugin.wasm", component],
        ["contract.wit", wit],
      ],
    );
    const providerPath = path.join(testRoot, "arithmetic.orb");
    const requires = {
      "example:integrated/arithmetic@1.0.0": {
        orb: "arithmetic",
        apiVersion: 1,
      },
    };
    const sourcePath = path.join(testRoot, "relay.orb");
    const entered = Promise.withResolvers();
    const resume = Promise.withResolvers();
    let previous;
    try {
      await writeFile(providerPath, provider);
      await host.load(providerPath);

      const prepared = await loadOrbPackage(provider);
      const built = pack(arithmetic, [["plugin.wasm", prepared.artifact]]);
      const wrapped = await loadOrbPackage(built);
      assert.deepEqual(new Uint8Array(wrapped.artifact), new Uint8Array(prepared.artifact));
      await assert.rejects(
        loadOrbPackage(pack({ ...arithmetic, name: "wrong" }, [["plugin.wasm", wrapped.artifact]])),
        /identity or kind/,
      );
      await host.reload([wrapped]);

      const plain = await loadOrbPackage(
        pack({ ...identity, name: "plain" }, [
          ["orb.js", 'export default { name: "plain", apiVersion: 1 };'],
        ]),
      );
      await host.install(plain);
      assert.equal(host.diagnostics().orbs, 2);
      await host.remove(["plain"]);

      await writeFile(sourcePath, sourcePackage(wit, 1));
      await assert.rejects(
        host.load(sourcePath),
        (error) =>
          error.reason === "wit_binding" &&
          error.message.includes("missing Orb provider requirement"),
      );
      await host.load(sourcePath, { requires });
      const reference = await host.get("relay::test:packages/relay@1.0.0", "main");
      assert.equal(await reference.read(20), 41);
      const old = [...host.session.resources.records.values()].find(
        (resource) => resource.name === "value" && resource.options.version === 1,
      );
      assert.ok(old, "the current revision owns the resource that will retire");
      retiredResource = old.id;

      previous = host.root(async (context) => {
        assert.equal(await reference.read(20, context), 41);
        entered.resolve();
        await resume.promise;
        return reference.read(20, context);
      });
      await Promise.race([entered.promise, previous]);

      const wrongIdentity = await loadOrbPackage(sourcePackage(wit, 2, "wrong"), { requires });
      await assert.rejects(host.reload([wrongIdentity]), /identity/i);
      assert.equal(await reference.read(20), 41);

      const bundle = await bundleOrbPackage(sourcePackage(wit, 2));
      await writeFile(sourcePath, sourcePackage(wit, 2, "relay", bundle));
      await host.reload([await loadOrbPackage(sourcePath, { requires })]);
      assert.equal(await reference.read(20), 42);
      assert.deepEqual(closed, []);
      const retired = Promise.all([
        once(events, "retired-log", { signal: testContext.signal }),
        once(events, "retired-settlement", { signal: testContext.signal }),
      ]);
      void retired.catch(() => {});
      resume.resolve();
      assert.equal(await previous, 41);
      await retired;
      if (closeAt === "settlement") {
        assert.deepEqual(closed, ["close:1"]);
        reference.release();
      } else {
        assert.ok(closing);
      }
    } finally {
      resume.resolve();
      await previous?.catch(() => undefined);
      try {
        await (closing ?? host.close());
      } finally {
        await rm(testRoot, { recursive: true, force: true });
      }
    }
    assert.deepEqual(closed, ["close:1", "close:2"]);
    assert.equal(host.diagnostics().resources, 0);
  };
}

for (const closeAt of ["settlement", "log"])
  test(
    `Node reloads a TS Orb from ZIPs and closes after retired cleanup ${closeAt}`,
    { skip: missing("TEMBRA_WASM_PROVIDER") || missing("TEMBRA_WASM_ENGINE"), timeout: 60000 },
    verifyReload(closeAt),
  );
