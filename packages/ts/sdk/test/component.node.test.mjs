import { spawn, spawnSync } from "node:child_process";
import { missing } from "./skip-reason.mjs";
import { once } from "node:events";
import { createRequire } from "node:module";
import { test } from "node:test";
import assert from "node:assert/strict";
import { tmpdir } from "node:os";
import path from "node:path";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { createHost, directoryFilesystem } from "../dist/node.js";
import { signature } from "../dist/runtime/adapters.js";
import { Errors, TembraError, skipParticipant } from "../dist/index.js";
import { verifyWitState } from "./component-state-scenario.mjs";
import { dependencies } from "./component-dependencies.mjs";

// The no-std probe component imports WASI 0.3 through its generated WIT bindings.
const probe = process.env.TEMBRA_WASM_PROBE;
// The no-std pipeline component imports two other Orbs, one through P3 async lowering.
const consumer = process.env.TEMBRA_WASM_CONSUMER;
const service = "example:probe/probe@1.0.0";
const wit = path.resolve(import.meta.dirname, "../../../../crates/executor-wasm/tests/wit");
const binding = createRequire(import.meta.url)("@syntropika/tembra-engine-node");

/** Mirror the guest's wrapping u32 checksum. */
function checksum(rounds) {
  let value = 0;
  for (let round = 0; round < rounds; round += 1) value = (Math.imul(value, 31) + round) >>> 0;
  return value;
}

/** Package a raw component or closed source bundle as one Tembra artifact. */
async function artifact(directory, world, name, { component, source } = {}) {
  const resolved = new binding.NodeContract(path.join(wit, directory), world);
  const bytes = component === undefined ? undefined : new Uint8Array(await readFile(component));
  return new Uint8Array(
    source === undefined
      ? resolved.componentArtifact(bytes, name, 1)
      : resolved.sourceArtifact(source, name, 1),
  );
}

/** Package the probe under one Orb name. */
function probeArtifact(name) {
  return artifact("probe", "probe-provider", name, { component: probe });
}

/** Run `operation` in a scratch directory that is always removed. */
async function scratch(operation) {
  const directory = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-node-component-"),
  );
  try {
    return await operation(directory);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}

test(
  "compiled component calls wait on their worker, not on Node's libuv pool",
  { skip: missing("TEMBRA_WASM_PROBE") || process.platform === "win32", timeout: 60000 },
  () =>
    scratch(async (directory) => {
      const fifo = path.join(directory, "pipe");
      await writeFile(path.join(directory, "input.txt"), "initial");
      assert.equal(spawnSync("mkfifo", [fifo]).status, 0);
      const host = createHost({
        isolated: { providers: { filesystem: { data: directoryFilesystem(directory) } } },
      });
      let release;
      try {
        await host.install({
          artifact: await probeArtifact("probe"),
          grants: {
            system: ["clocks"],
            filesystem: [{ provider: "data", mount: "/data", writable: false }],
          },
        });
        const reference = await host.get(`probe::${service}`, "main");
        // Refused input settles without poisoning the Store.
        await assert.rejects(reference.spin("x"));
        assert.equal(await reference.spin(3), checksum(3));

        // Occupy more calls than libuv has threads; the first blocks inside a WASI open.
        const threads = Number(process.env.UV_THREADPOOL_SIZE) || 4;
        let settled = 0;
        const track = (promise) => promise.finally(() => (settled += 1));
        const blocked = track(reference.open("/data/pipe"));
        const queued = Array.from({ length: threads }, (_, index) =>
          track(reference.spin(1000 + index)),
        );
        let timer;
        try {
          const text = await Promise.race([
            readFile(path.join(directory, "input.txt"), "utf8"),
            new Promise((_, reject) => {
              timer = setTimeout(
                () => reject(new Error("component calls blocked Node's worker pool")),
                1000,
              );
            }),
          ]);
          assert.equal(text, "initial");
          assert.equal(settled, 0, "component calls settled before their WASI work was released");
        } finally {
          clearTimeout(timer);
          // A child writer opens the FIFO without using the libuv pool.
          release = spawn("sh", ["-c", ': > "$1"', "release", fifo], { stdio: "ignore" });
        }
        assert.equal((await blocked).tag, "ok");
        const results = await Promise.all(queued);
        results.forEach((value, index) => assert.equal(value, checksum(1000 + index)));
        reference.release();
      } finally {
        if (release && release.exitCode === null) {
          const exited = once(release, "exit");
          const kill = setTimeout(() => release.kill(), 5000);
          await exited;
          clearTimeout(kill);
        }
        await host.close();
      }
    }),
);

test(
  "a terminal component failure settles every queued call with the quarantine",
  { skip: missing("TEMBRA_WASM_PROBE"), timeout: 60000 },
  () =>
    scratch(async (directory) => {
      const host = createHost({
        isolated: {
          limits: { timeoutMs: 200, fuel: 2 ** 40 },
          providers: { filesystem: { data: directoryFilesystem(directory) } },
        },
      });
      try {
        await host.install({
          artifact: await probeArtifact("busy"),
          grants: {
            system: ["clocks"],
            filesystem: [{ provider: "data", mount: "/data", writable: false }],
          },
        });
        const reference = await host.get(`busy::${service}`, "main");
        const calls = [reference.spin(4294967295), reference.spin(1), reference.spin(2)];
        for (const result of await Promise.allSettled(calls)) {
          assert.equal(result.status, "rejected");
          assert.match(result.reason.message, /timed out/);
        }
        await assert.rejects(reference.spin(1), /timed out/);
        reference.release();
      } finally {
        await host.close();
      }
    }),
);

test(
  "the published Node host installs the compiled probe with a filesystem grant",
  { skip: missing("TEMBRA_WASM_PROBE"), timeout: 60000 },
  () =>
    scratch(async (directory) => {
      const host = createHost({
        isolated: { providers: { filesystem: { data: directoryFilesystem(directory) } } },
      });
      try {
        await writeFile(path.join(directory, "input.txt"), "initial");
        await host.install({
          artifact: await probeArtifact("probe"),
          grants: {
            system: ["clocks"],
            filesystem: [{ provider: "data", mount: "/data", writable: true }],
          },
        });
        const reference = await host.get(`probe::${service}`, "main");
        assert.equal(await reference.spin(1000), checksum(1000));
        assert.equal((await reference.open("/data/input.txt")).tag, "ok");
        assert.equal((await reference["create-directory"]("/data/made")).tag, "ok");
        assert.equal((await reference.open("/data/../outside.txt")).tag, "err");
        reference.release();
      } finally {
        await host.close();
      }
    }),
);

/** The structured fields of a call's error. */
async function refused(call) {
  try {
    await call();
  } catch ({ code, reason, message }) {
    return { code, reason, message };
  }
  assert.fail("the call succeeded");
}

/**
 * Run `script` on the JS component adapter with `bytes` prepared for it, and read the JSON line
 * it prints per call. The prepared glue needs JSPI: a child Node enables it, and resolves the
 * adapter's SDK import to this package.
 */
async function inAdapter(directory, bytes, script, ...args) {
  const { prepareBrowserComponent } = await import("../dist/tooling/index.js");
  const digest = createHash("sha256").update(bytes).digest("hex");
  const adapter = await prepareBrowserComponent(bytes, digest, path.join(directory, "adapter"));
  // An artifact directory may sit inside another checkout with the same package name.
  // Give the scratch adapter its own package scope before resolving the explicit SDK link.
  await writeFile(
    path.join(directory, "package.json"),
    JSON.stringify({ private: true, type: "module" }),
  );
  await mkdir(path.join(directory, "node_modules/@syntropika"), { recursive: true });
  await symlink(
    path.resolve(import.meta.dirname, ".."),
    path.join(directory, "node_modules/@syntropika/tembra-sdk"),
  );
  const artifactFile = path.join(directory, "artifact.wasm");
  await writeFile(artifactFile, bytes);
  const child = spawnSync(
    process.execPath,
    [
      "--experimental-wasm-jspi",
      path.join(import.meta.dirname, script),
      adapter.module,
      artifactFile,
      ...args,
    ],
    { encoding: "utf8", timeout: 60000 },
  );
  assert.equal(child.status, 0, child.stderr);
  return child.stdout
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
}

test(
  "a trap answers the same reasons in the native worker and in the JS component adapter",
  { skip: missing("TEMBRA_WASM_PROBE"), timeout: 120000 },
  () =>
    scratch(async (directory) => {
      const bytes = await probeArtifact("probe");
      const grants = { filesystem: [{ provider: "data", mount: "/data", writable: false }] };
      // The native worker runs the compiled probe in the Node host.
      const host = createHost({
        isolated: { providers: { filesystem: { data: directoryFilesystem(directory) } } },
      });
      let native;
      try {
        await host.install({ artifact: bytes, grants });
        const reference = await host.get(`probe::${service}`, "main");
        native = [await refused(() => reference.trap()), await refused(() => reference.spin(1))];
        reference.release();
      } finally {
        await host.close();
      }
      const adapted = await inAdapter(directory, bytes, "component-trap-adapter.mjs");
      for (const [trap, quarantined] of [native, adapted]) {
        const answer = (reason) => ({ code: "unavailable", reason, message: trap.message });
        assert.deepEqual(trap, answer("wasm_executor"));
        assert.match(trap.message, /^component trap: /);
        // Every later entry is refused with the trap that quarantined the revision.
        assert.deepEqual(quarantined, answer("wasm_executor_quarantined"));
      }
    }),
);

test(
  "a refused entry keeps the Node port's exchange active until its finish",
  { skip: missing("TEMBRA_WASM_PROBE"), timeout: 60000 },
  () =>
    scratch(async (directory) => {
      const artifact = new binding.NodeArtifact(await probeArtifact("probe"));
      const grants = {
        system: ["clocks"],
        filesystem: [{ provider: "data", mount: "/data", writable: false }],
      };
      const plan = JSON.parse(
        artifact.request(
          JSON.stringify({
            kind: "install",
            name: "probe",
            apiVersion: 1,
            requires: {},
            grants,
            filesystem: ["data"],
            network: [],
          }),
        ),
      ).ok;
      const interpreter = new binding.NodeInterpreter(
        JSON.stringify({ filesystem: { data: directory } }),
        () => {},
      );
      const port = interpreter.open(
        artifact,
        JSON.stringify(plan.bindings),
        JSON.stringify(grants),
      );
      const declaration = JSON.stringify({ kind: "create", environment: 1, service: "probe" });
      const expired = port.declare(declaration, () => '{"ok":null}', port.clock());
      assert.equal(JSON.parse(expired).error.reason, "deadline");
      const created = port.declare(declaration, () => '{"ok":null}');
      assert.ok("ok" in JSON.parse(created), created);
      /** Dispatch one call; resolves with its completion once the port finished it. */
      const call = (method, args) =>
        new Promise((resolve) => {
          const fn = artifact.bind(service, method, true);
          port.dispatch(
            JSON.stringify({ kind: "invoke", environment: 1, function: fn, args }),
            (raw) => {
              const event = JSON.parse(raw);
              if (event.event !== "complete") return;
              port.finish();
              resolve(event.result);
            },
          );
        });
      assert.equal((await call("trap", [])).error.reason, "wasm_executor");
      // The quarantined revision refuses the entry; its completion is still queued here.
      const refused = call("spin", [1]);
      assert.throws(() => port.dispatch("{}", () => {}), /already active/);
      assert.throws(() => port.close(), /settlement/);
      assert.equal((await refused).error.reason, "wasm_executor_quarantined");
      port.close();
    }),
);

const pipeline = "example:pipeline/pipeline@1.0.0";
const requires = {
  "example:pipeline/arithmetic@1.0.0": { orb: "arithmetic", apiVersion: 1 },
  "example:pipeline/delayed@1.0.0": { orb: "delayed", apiVersion: 1 },
};

/** A closed source Orb whose single method waits before doubling. */
function delayedSource(world, name, alias) {
  return artifact("pipeline", world, name, {
    source: `globalThis.__tembraOrb={services:{${alias}:{methods:{async double(_e,_c,value){await tembra.wait(40);return value*2;}}}}};`,
  });
}

test(
  "a compiled Orb imports delayed TypeScript Orbs through the Node host",
  { skip: missing("TEMBRA_WASM_CONSUMER"), timeout: 60000 },
  async () => {
    const host = createHost();
    try {
      await host.install([
        { artifact: await delayedSource("arithmetic-provider", "arithmetic", "arithmetic") },
        { artifact: await delayedSource("delayed-provider", "delayed", "delayed") },
        {
          artifact: await artifact("pipeline", "consumer", "pipeline", { component: consumer }),
          requires,
        },
      ]);
      const reference = await host.get(`pipeline::${pipeline}`, "main");
      const started = performance.now();
      // Synchronous WIT imports: the guest blocks while the source provider waits.
      assert.equal(await reference.quadruple(6), 24);
      // P3 async imports awaited from an async export.
      assert.equal(await reference.octuple(3), 24);
      assert.ok(performance.now() - started >= 200, "every dependency result was delayed");
      reference.release();
    } finally {
      await host.close();
    }
  },
);

const denialPackage = "example:denial";
const denialApi = `fixture::${denialPackage}/api@1.0.0`;

/** Package a small compiled fixture with only the imports retained by its core module. */
async function denialFixture(directory, interfaces, world, module, contributes) {
  const { componentEmbed, componentNew, parse } =
    await import("@bytecodealliance/jco-transpile/wasm-tools");
  const wit = `package ${denialPackage}@1.0.0; ${interfaces} world fixture { ${world} }`;
  await writeFile(path.join(directory, "fixture.wit"), wit);
  const component = await componentNew(
    await componentEmbed({ binary: await parse(module), witSource: wit }),
  );
  return new binding.NodeContract(directory, "fixture").componentArtifact(
    component,
    "fixture",
    1,
    contributes,
  );
}

test(
  "a denied retained hook anchor loads without a WIT error result on both hosts",
  { timeout: 120000 },
  (_test) =>
    scratch(async (directory) => {
      const audit = `${denialPackage}/audit@1.0.0`;
      const bytes = await denialFixture(
        directory,
        "interface audit { apply: func(input: s32); } interface api { health: func() -> u32; }",
        "import audit; export audit; export api;",
        `(module
        (import "${audit}" "apply" (func (param i32)))
        (func (export "${audit}#apply") (param i32) unreachable)
        (func (export "${denialPackage}/api@1.0.0#health") (result i32) i32.const 42))`,
        { [audit]: 0 },
      );
      assert.deepEqual(binding.componentImportFunctions(bytes), [`${audit}#apply`]);
      await _test.test("native Wasm", async () => {
        const host = createHost();
        try {
          await host.install({ artifact: bytes, deniedImports: [audit] });
          await assert.rejects(host.get(`fixture::${audit}`, "main"));
          const api = await host.get(denialApi, "main");
          assert.equal(await api.health(), 42);
          api.release();
        } finally {
          await host.close();
        }
      });
      await _test.test("browser adapter", async () => {
        assert.deepEqual(
          await inAdapter(directory, bytes, "component-denial-adapter.mjs", audit, "health"),
          [{ answer: 42, contributionService: false }],
        );
      });
    }),
);

test(
  "legacy adapters explain how to regenerate when a stripped sibling blocks a denial",
  { timeout: 120000 },
  () =>
    scratch(async (directory) => {
      const dependency = `${denialPackage}/dependency@1.0.0`;
      const bytes = await denialFixture(
        directory,
        "interface dependency { read: func() -> result<u32, string>; unused: func() -> u32; } interface api { read: func() -> result<u32, string>; }",
        "import dependency; export api;",
        `(module
        (import "${dependency}" "read" (func $read (param i32)))
        (memory (export "memory") 1)
        (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) i32.const 64)
        (func (export "${denialPackage}/api@1.0.0#read") (result i32) i32.const 16 call $read i32.const 16))`,
      );
      assert.deepEqual(binding.componentImportFunctions(bytes), [`${dependency}#read`]);
      const answer = { tag: "err", val: "forbidden/permission_required" };
      const host = createHost();
      try {
        await host.install({ artifact: bytes, deniedImports: [dependency] });
        const api = await host.get(denialApi, "main");
        assert.deepEqual(await api.read(), answer);
        api.release();
      } finally {
        await host.close();
      }
      const [current, legacy] = await inAdapter(
        directory,
        bytes,
        "component-denial-adapter.mjs",
        dependency,
        "read",
      );
      assert.deepEqual(current, { answer });
      assert.match(
        legacy.message,
        /regenerate the prepared browser adapter.*callable import metadata/i,
      );
    }),
);

test(
  "a paused custom waterfall preserves its accumulated value after revocation",
  { skip: missing("TEMBRA_WASM_ENGINE"), timeout: 60000 },
  () =>
    scratch(async (directory) => {
      const guard = `${denialPackage}/guard@1.0.0`;
      const service = "provider::driver";
      await writeFile(
        path.join(directory, "fixture.wit"),
        `package ${denialPackage}@1.0.0;
      interface guard { apply: func(input: s32) -> s32; }
      world fixture { import guard; export guard; }`,
      );
      const contract = new binding.NodeContract(directory, "fixture");
      const artifact = contract.sourceArtifact(
        `globalThis.__tembraOrb = {
      services: {}, contributes: { "${guard}": { handle(_env, _ctx, value) { return value + 100; } } },
    };`,
        "middle",
        1,
      );
      const { ok, error } = JSON.parse(
        contract.request(
          JSON.stringify({
            kind: "implementation",
            name: "middle",
            apiVersion: 1,
            value: { services: {}, contributes: { [guard]: 0 } },
            bindings: { [guard]: { kind: "orb", name: "provider", api_version: 1 } },
          }),
        ),
      );
      assert.ok(ok, error?.message);
      const [contribution] = ok.hooks.contributions;
      const entered = Promise.withResolvers();
      const resume = Promise.withResolvers();
      const observed = [];
      const participant = (name, priority, handle) => ({
        name,
        apiVersion: 1,
        requires: { provider: { apiVersion: 1, hooks: [guard] } },
        contributes: { provider: { [guard]: { priority, handle } } },
      });
      const host = createHost();
      try {
        await host.install([
          {
            name: "provider",
            apiVersion: 1,
            hooks: {
              [guard]: {
                [signature]: contribution.signature,
                async run(ctx, value, participants) {
                  for (const apply of participants) {
                    const result = await apply(ctx, value);
                    if (result === skipParticipant) continue;
                    value = result;
                  }
                  return value;
                },
              },
            },
            services: {
              [service]: {
                create: (self) => self.hook(guard),
                methods: { run: (hook, ctx, input) => hook.run(ctx, input) },
              },
            },
          },
          participant("first", -10, async (_ctx, value) => {
            entered.resolve();
            await resume.promise;
            return value + 4;
          }),
          { artifact, requires: { [guard]: { orb: "provider", apiVersion: 1 } } },
          participant("last", 10, (_ctx, value) => {
            observed.push(value);
            return value * 2;
          }),
        ]);
        const driver = await host.get(service, "main");
        const running = driver.run(3);
        running.catch(entered.reject);
        await entered.promise;
        try {
          await host.replacePermissions({ artifact, deniedImports: [guard] });
        } finally {
          resume.resolve();
        }
        assert.equal(await running, 14);
        assert.equal(await driver.run(3), 14);
        assert.deepEqual(observed, [7, 7]);
        driver.release();
      } finally {
        await host.close();
      }
    }),
);

test(
  "an incompatible compiled denial fails installation in the Node and prepared browser hosts",
  { skip: missing("TEMBRA_WASM_CONSUMER"), timeout: 120000 },
  () =>
    scratch(async (directory) => {
      const bytes = await artifact("pipeline", "consumer", "pipeline", { component: consumer });
      const denied = "example:pipeline/arithmetic@1.0.0";
      const host = createHost();
      const compatibleError = /arithmetic@1\.0\.0#double:.*compatible WIT result error/;
      try {
        await assert.rejects(
          host.install({
            artifact: bytes,
            deniedImports: [denied],
            requires: {
              "example:pipeline/delayed@1.0.0": requires["example:pipeline/delayed@1.0.0"],
            },
          }),
          compatibleError,
        );
      } finally {
        await host.close();
      }
      const [refusal] = await inAdapter(
        directory,
        bytes,
        "component-dependency-adapter.mjs",
        "{}",
        denied,
      );
      assert.match(refusal.message, compatibleError);
    }),
);

test(
  "a TypeScript dependency's refusal traps its compiled caller alike in both hosts",
  { skip: missing("TEMBRA_WASM_CONSUMER"), timeout: 120000 },
  () =>
    scratch(async (directory) => {
      const bytes = await artifact("pipeline", "consumer", "pipeline", { component: consumer });
      // The WIT digest the pipeline requires of each dependency.
      const plan = JSON.parse(
        new binding.NodeArtifact(bytes).request(
          JSON.stringify({
            kind: "install",
            name: "pipeline",
            apiVersion: 1,
            requires,
            grants: {},
            filesystem: [],
            network: [],
          }),
        ),
      ).ok.plan;
      const signatures = Object.fromEntries(
        plan.orb.requires.map(({ orb, signatures }) => [orb, Object.values(signatures)[0]]),
      );
      const host = createHost();
      let native;
      try {
        const observed = [];
        let reject = false;
        const providers = dependencies(signatures, signature, (_environment, context, value) => {
          if (reject) throw new TembraError(Errors.Released.Reference);
          observed.push(context.deadline());
          return value * 2;
        });
        await host.install([...providers, { artifact: bytes, requires }]);
        const reference = await host.get(`pipeline::${pipeline}`, "main");
        const before = performance.now();
        assert.equal(await reference.quadruple(1), 4);
        const after = performance.now();
        assert.equal(observed.length, 2);
        assert.equal(observed[0], observed[1]);
        assert.ok(observed[0] >= before + 30_000 && observed[0] <= after + 30_000);
        observed.length = 0;
        const earlier = performance.now() + 2_000;
        await host.root(async (context) => {
          const scoped = context.withDeadline(earlier).withDeadline(earlier + 100);
          assert.equal(await reference.quadruple(1, scoped), 4);
        });
        assert.deepEqual(observed, [earlier, earlier]);
        reject = true;
        native = [
          await refused(() => reference.quadruple(1)),
          await refused(() => reference.quadruple(1)),
        ];
        reference.release();
      } finally {
        await host.close();
      }
      const adapted = await inAdapter(
        directory,
        bytes,
        "component-dependency-adapter.mjs",
        JSON.stringify(signatures),
      );
      // The native worker's trap text names the Wasm frame first; both end with the refusal.
      const refusal = "dependency call failed: released/reference: The reference has been released";
      for (const [trap, quarantined] of [native, adapted]) {
        assert.equal(trap.reason, "wasm_executor", trap.message);
        assert.match(trap.message, /^component trap: /);
        assert.ok(trap.message.endsWith(refusal), trap.message);
        assert.deepEqual(quarantined, { ...trap, reason: "wasm_executor_quarantined" });
      }
      assert.equal(adapted[0].message, `component trap: ${refusal}`);
    }),
);

test(
  "WIT state keeps exact values, patches, observers and reload in both executors",
  { skip: missing("TEMBRA_WASM_WIT_STATE"), timeout: 120000 },
  () =>
    scratch(async (directory) => {
      const bytes = new Uint8Array(await readFile(process.env.TEMBRA_WASM_WIT_STATE));
      const identity = JSON.parse(new binding.NodeArtifact(bytes).description());
      await verifyWitState(createHost(), bytes, identity.name);
      assert.deepEqual(await inAdapter(directory, bytes, "component-state-adapter.mjs"), [
        { ok: true },
      ]);
    }),
);

test(
  "source reference snapshots preserve numeric policies in the Node JavaScript host",
  { skip: missing("TEMBRA_WASM_FIXTURES"), timeout: 120000 },
  () =>
    scratch(async (directory) => {
      const fixtures = process.env.TEMBRA_WASM_FIXTURES;
      const bytes = new Uint8Array(await readFile(path.join(fixtures, "wit-state.wasm")));
      assert.deepEqual(
        await inAdapter(directory, bytes, "component-state-observation-adapter.mjs", fixtures),
        [{ ok: true }],
      );
    }),
);
