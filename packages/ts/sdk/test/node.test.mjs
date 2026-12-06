import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { NodeArtifact } from "@syntropika/tembra-engine-node";
import { build as bundle } from "esbuild-wasm";
import { createHost } from "../dist/node.js";
import { orb, Code, Reason, Errors, TembraError } from "../dist/index.js";
import { RemoteHost, serve } from "../dist/rpc.js";

test("published JS entrypoints execute on Node with the actual Node-API addon", async () => {
  const host = createHost();
  await host.install(
    orb({
      name: "counter",
      apiVersion: 1,
      services: {
        counter: {
          create(self) {
            return { state: self.state({ value: 0 }) };
          },
          methods: {
            add({ state }, ctx, value) {
              return state.update(ctx, (current) => ({ value: current.value + value })).value;
            },
          },
        },
      },
    }),
  );
  const reference = await host.get("counter", "main");
  assert.equal(await reference.add(2), 2);
  assert.equal(reference.state.value.value, 2);
  reference.release();
  await host.close();
  assert.equal(host.diagnostics().values, 0);
});

test("published entrypoints preserve structured failures across RPC and engine effects", async () => {
  const endpoints = [0, 1].map(() => ({ receive() {}, ended() {} }));
  const transports = endpoints.map((endpoint, index) => ({
    send(frame) {
      const copy = frame.slice();
      queueMicrotask(() => endpoints[1 - index].receive(copy));
    },
    listen(receive, ended) {
      Object.assign(endpoint, { receive, ended });
      return () => {
        endpoint.receive = () => {};
      };
    },
    close() {
      for (const endpoint of endpoints) endpoint.ended();
    },
  }));
  const descriptor = {
    ...Errors.Invalid.StateValidation,
    reason: "quota",
    message: "Quota exceeded",
  };
  const host = createHost();
  const server = serve(host, transports[0], { principal: "authenticated" });
  const remote = new RemoteHost(transports[1]);
  try {
    await host.install(
      orb({
        name: "errors",
        apiVersion: 1,
        services: {
          errors: {
            methods: {
              reject() {
                throw new TembraError(descriptor);
              },
            },
          },
        },
      }),
    );
    await assert.rejects(remote.get("missing", "main"), (error) => {
      assert.ok(error instanceof TembraError);
      assert.equal(error.code, Code.Unavailable);
      assert.equal(error.reason, Reason.UnknownService);
      return true;
    });
    const ref = await remote.get("errors", "main");
    await assert.rejects(ref.reject(), descriptor);
    await assert.rejects(
      host.install(
        orb({
          name: "failed-effect",
          apiVersion: 1,
          create(self) {
            self.resource("connection", {
              open() {
                throw new TembraError(descriptor);
              },
            });
            return {};
          },
        }),
      ),
      descriptor,
    );
  } finally {
    remote.close();
    server.close();
    await host.close();
  }
});

test("published SDK tooling exports its build interface", async () => {
  const tooling = await import("../dist/tooling/index.js");
  assert.equal(typeof tooling.build, "function");
  if (typeof Bun === "undefined")
    await assert.rejects(tooling.build({ builds: {} }), /Tembra build requires Bun/);
  assert.equal("Platform" in tooling, false);
  const config = { builds: {} };
  assert.equal(tooling.defineConfig(config), config);
});

test("Node prepares source artifact bytes with a host bundler", async () => {
  const { build, prepareSource } = await import("../dist/tooling/index.js");
  const root = await mkdtemp(path.join(tmpdir(), "tembra-prepare-source-"));
  const options = {
    root,
    entry: "orb.ts",
    wit: "contract.wit",
    world: "app",
    minify: false,
    define: { BUILD_VALUE: "40" },
  };
  const orbFile = path.join(root, options.entry);
  const source = `
    import { orb } from "@syntropika/tembra-sdk";
    import { getRandomU64 } from "wasi:random/random@0.3.0";
    import type { probe } from "./contract.wit";
    import { offset } from "./offset.js";
    const input: probe.Input = { value: BUILD_VALUE + offset };
    export default orb({
      name: "host-bundled", apiVersion: 3,
      services: { probe: { methods: {
        read() { getRandomU64(); return input.value; }
      } } }
    });
  `;
  /** Adapt esbuild to the module hooks supplied by Tembra. */
  async function bundleSource(request) {
    const result = await bundle({
      stdin: { contents: await request.load(request.entry), sourcefile: request.entry },
      absWorkingDir: request.root,
      bundle: true,
      write: false,
      format: "iife",
      platform: "browser",
      target: "es2023",
      minify: request.minify,
      define: request.define,
      logLevel: "silent",
      plugins: [
        {
          name: "tembra",
          setup(builder) {
            builder.onResolve({ filter: /.*/ }, ({ path: specifier, importer }) => {
              const id = request.resolve(specifier, importer);
              return path.isAbsolute(id) ? { path: id } : { path: id, namespace: "tembra" };
            });
            builder.onLoad({ filter: /.*/, namespace: "tembra" }, async ({ path: id }) => ({
              contents: await request.load(id),
              loader: "js",
            }));
            builder.onLoad({ filter: /\.[jt]s$/ }, async ({ path: id }) => ({
              contents: await request.load(id),
              loader: id.endsWith(".ts") ? "ts" : "js",
            }));
          },
        },
      ],
    });
    assert.equal(result.outputFiles.length, 1);
    return result.outputFiles[0].text;
  }
  try {
    const scope = path.join(root, "node_modules/@syntropika");
    await mkdir(scope, { recursive: true });
    await symlink(
      fileURLToPath(new URL("../", import.meta.url)),
      path.join(scope, "tembra-sdk"),
      "junction",
    );
    await writeFile(
      path.join(root, options.wit),
      `package example:prepare@1.0.0;
       interface probe { record input { value: u32 } read: func() -> u32; }
       world app { import wasi:random/random@0.3.0; export probe; }`,
    );
    await writeFile(path.join(root, "tsconfig.json"), JSON.stringify({ include: ["*.ts"] }));
    await writeFile(
      path.join(root, "environment.d.ts"),
      `declare const BUILD_VALUE: number;
       declare module "node:fs" {}
       declare module "wasi:clocks/system-clock@0.3.0" {}`,
    );
    await writeFile(path.join(root, "offset.ts"), "export const offset = 2;");
    await writeFile(orbFile, source);
    const bytes = await prepareSource(options, bundleSource);
    assert.ok(bytes instanceof Uint8Array);
    const identity = JSON.parse(new NodeArtifact(bytes).description());
    assert.equal(identity.name, "host-bundled");
    assert.equal(identity.apiVersion, 3);
    assert.equal(identity.kind, "source");
    assert.deepEqual((await readdir(root)).sort(), [
      "contract.wit",
      "environment.d.ts",
      "node_modules",
      "offset.ts",
      "orb.ts",
      "tsconfig.json",
    ]);

    if (process.env.TEMBRA_WASM_ENGINE) {
      const engine = await readFile(process.env.TEMBRA_WASM_ENGINE);
      const host = createHost({ isolated: { engine } });
      try {
        await host.install({ artifact: bytes, grants: { system: ["random"] } });
        const probe = await host.get("host-bundled::example:prepare/probe@1.0.0", "main");
        assert.equal(await probe.read(), 42);
        probe.release();
      } finally {
        await host.close();
      }
    }

    await assert.rejects(
      prepareSource(options, () => "import('left-out')"),
      /unresolved import/,
    );
    await assert.rejects(
      prepareSource(options, () => "const = ;"),
      SyntaxError,
    );
    for (const [prefix, error] of [
      ['import "node:fs";', /requires its host runtime/],
      ['import "wasi:clocks/system-clock@0.3.0";', /contract does not import/],
      ['const name = "./offset.js"; import(name);', /dynamic module names/],
    ]) {
      await writeFile(orbFile, prefix + source);
      await assert.rejects(prepareSource(options, bundleSource), error);
    }
    const unexpectedBundle = () => assert.fail("Bundling started before source checks passed");
    await writeFile(orbFile, source.replace("BUILD_VALUE + offset", '"wrong"'));
    await assert.rejects(prepareSource(options, unexpectedBundle), /not assignable/);
    await writeFile(orbFile, source.replace("apiVersion: 3", "apiVersion: Number(3)"));
    await assert.rejects(prepareSource(options, unexpectedBundle), /positive u32 apiVersion/);

    await writeFile(orbFile, source);
    const [artifact] = await build({ root, builds: { orb: options } }, bundleSource);
    assert.deepEqual(await readFile(artifact.path), Buffer.from(bytes));

    await writeFile(
      path.join(root, "orb.js"),
      `export default /** @type {const} */ ({
        name: "javascript", apiVersion: 1, services: { probe: { methods: { read: () => 42 } } }
      });`,
    );
    const js = await prepareSource({ ...options, entry: "orb.js" }, bundleSource);
    assert.equal(JSON.parse(new NodeArtifact(js).description()).name, "javascript");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("published host failures retain the exported error constructor identity", async () => {
  const host = createHost();
  try {
    await assert.rejects(
      host.get("missing-service", "main"),
      (error) => error instanceof TembraError && error.reason === Reason.UnknownService,
    );
  } finally {
    await host.close();
  }
});
