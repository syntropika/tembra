// Execute real source and compiled Orbs on native Rust, Node and Chrome from one set of artifacts.
// The packaged interpreter must already exist; see DEVELOP.md#isolated-orbs.
import { spawnSync } from "node:child_process";
import {
  accessSync,
  constants,
  cpSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { parseArgs } from "node:util";
import { nativeTargets, sourceStreams } from "./acceptance-native-targets.ts";
import { nativeIntegrationShard } from "./acceptance-shards.ts";
import { stagePackage } from "./release/npm.ts";

const suites = ["native", "sdk", "node", "browser", "example", "package"];
const nativeGroups = ["native-core", "native-streams"] as const;
const usage =
  "Usage: bun scripts/test-wasm-acceptance.ts --out <directory> --provider <component.wasm> " +
  `--probe <component.wasm> --consumer <component.wasm> --keyed-router <component.wasm> --contributor <component.wasm> --http-client <component.wasm> --sockets <component.wasm> --system <component.wasm> --filesystem <component.wasm> --http-handler <component.wasm> --http-proxy <component.wasm> --resource-provider <component.wasm> --resource-consumer <component.wasm> --stream-producer <component.wasm> --stream-consumer <component.wasm> [--fixtures <directory>] [--executor-tests-dir <directory>] [--native-fixtures <directory>] [--rpc-host <executable>] [--integration-shard <index/count>] [--parity-component <component.wasm>] [--suite <${[...suites, ...nativeGroups].join("|")}>]...`;
const { values } = parseArgs({
  options: {
    out: { type: "string" },
    provider: { type: "string" },
    probe: { type: "string" },
    consumer: { type: "string" },
    "keyed-router": { type: "string" },
    contributor: { type: "string" },
    "http-client": { type: "string" },
    sockets: { type: "string" },
    system: { type: "string" },
    filesystem: { type: "string" },
    "http-handler": { type: "string" },
    "http-proxy": { type: "string" },
    "resource-provider": { type: "string" },
    "resource-consumer": { type: "string" },
    "stream-producer": { type: "string" },
    "stream-consumer": { type: "string" },
    fixtures: { type: "string" },
    "executor-tests-dir": { type: "string" },
    "native-fixtures": { type: "string" },
    "rpc-host": { type: "string" },
    "integration-shard": { type: "string" },
    "parity-component": { type: "string" },
    suite: { type: "string", multiple: true },
  },
});
if (
  !values.out ||
  !values.provider ||
  !values.probe ||
  !values.consumer ||
  !values["keyed-router"] ||
  !values.contributor ||
  !values["http-client"] ||
  !values.sockets ||
  !values.system ||
  !values.filesystem ||
  !values["http-handler"] ||
  !values["http-proxy"] ||
  !values["resource-provider"] ||
  !values["resource-consumer"] ||
  !values["stream-producer"] ||
  !values["stream-consumer"]
)
  throw new Error(usage);
const selected = values.suite ?? suites;
for (const name of selected)
  if (![...suites, ...nativeGroups].includes(name)) throw new Error(usage);

const root = path.resolve(import.meta.dir, "..");
const executorTests = values["executor-tests-dir"] && path.resolve(values["executor-tests-dir"]);
const nativeFixtures = values["native-fixtures"] && path.resolve(values["native-fixtures"]);
const rpcHost = values["rpc-host"] && path.resolve(values["rpc-host"]);
const rpcEnv: Record<string, string> = {};
if (rpcHost) {
  if (!nativeFixtures) throw new Error("--rpc-host requires --native-fixtures");
  accessSync(rpcHost, constants.X_OK);
  rpcEnv.TEMBRA_RPC_HOST = rpcHost;
  rpcEnv.TEMBRA_RPC_COMPONENT = path.join(nativeFixtures, "import-provider.wasm");
  rpcEnv.TEMBRA_RPC_SHAPES_COMPONENT = path.join(nativeFixtures, "rpc-shapes.wasm");
  accessSync(rpcEnv.TEMBRA_RPC_COMPONENT, constants.R_OK);
  accessSync(rpcEnv.TEMBRA_RPC_SHAPES_COMPONENT, constants.R_OK);
}
const parityComponent = values["parity-component"] && path.resolve(values["parity-component"]);
const shard = values["integration-shard"]?.split("/").map(Number);
if (
  shard &&
  (!/^[1-9]\d*\/[1-9]\d*$/.test(values["integration-shard"]!) ||
    !shard.every(Number.isSafeInteger) ||
    shard[0]! > shard[1]! ||
    !executorTests ||
    selected.length !== 1 ||
    selected[0] !== "native-core")
)
  throw new Error("--integration-shard requires a valid index/count and Bazel native-core tests");
if (executorTests) {
  accessSync(path.join(executorTests, "integration_test"), constants.X_OK);
  accessSync(path.join(executorTests, "unit_test"), constants.X_OK);
}
const out = path.resolve(values.out);
const relative = path.relative(out, root);
// The runner replaces its own subdirectories, so the output cannot contain the checkout.
if (relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative)))
  throw new Error("Choose an output directory that does not contain the checkout");
const provider = path.resolve(values.provider);
const probe = path.resolve(values.probe);
const consumer = path.resolve(values.consumer);
const keyedRouter = path.resolve(values["keyed-router"]);
const contributor = path.resolve(values.contributor);
const httpClient = path.resolve(values["http-client"]);
const sockets = path.resolve(values.sockets);
const system = path.resolve(values.system);
const filesystem = path.resolve(values.filesystem);
const httpHandler = path.resolve(values["http-handler"]);
const httpProxy = path.resolve(values["http-proxy"]);
const resourceProvider = path.resolve(values["resource-provider"]);
const resourceConsumer = path.resolve(values["resource-consumer"]);
const streamProducer = path.resolve(values["stream-producer"]);
const streamConsumer = path.resolve(values["stream-consumer"]);
const engine = path.join(root, "packages/ts/engine-node/dist/interpreter.wasm");
const browserEngine = path.join(root, "packages/ts/engine-wasm/dist/interpreter");
for (const file of [
  engine,
  path.join(browserEngine, "interpreter.wasm"),
  provider,
  probe,
  consumer,
  keyedRouter,
  contributor,
  httpClient,
  sockets,
  system,
  filesystem,
  httpHandler,
  httpProxy,
  resourceProvider,
  resourceConsumer,
  streamProducer,
  streamConsumer,
  ...(parityComponent ? [parityComponent] : []),
])
  if (!existsSync(file)) throw new Error(`Missing acceptance input: ${file}`);
// Native, Node and browser suites must qualify the same packaged interpreter bytes.
if (!readFileSync(engine).equals(readFileSync(path.join(browserEngine, "interpreter.wasm"))))
  throw new Error("The Node and browser packages contain different interpreters");
const temporary = path.join(out, "tmp");
mkdirSync(temporary, { recursive: true });

/** Run one step with inherited output and stop on the first failure. */
function run(
  command: string,
  args: string[],
  env: Record<string, string> = {},
  capture = false,
): string {
  console.log(`\n$ ${[command, ...args].join(" ")}`);
  const result = spawnSync(command, args, {
    cwd: root,
    stdio: capture ? ["ignore", "pipe", "inherit"] : "inherit",
    encoding: "utf8",
    env: { ...process.env, TEMBRA_TEST_ARTIFACTS: temporary, ...env },
  });
  if (result.error) throw result.error;
  if (result.status !== 0)
    throw new Error(`${command} ${args[0]} failed with ${result.status ?? result.signal}`);
  return result.stdout ?? "";
}

/** Replace one runner-owned subdirectory of the output. */
function fresh(name: string): string {
  const directory = path.join(out, name);
  rmSync(directory, { recursive: true, force: true });
  mkdirSync(directory, { recursive: true });
  return directory;
}

/** Return the only artifact that the SDK build wrote for one target. */
function artifact(directory: string): string {
  const files = readdirSync(directory).filter((file) => file.endsWith(".wasm"));
  if (files.length !== 1) throw new Error(`Expected one artifact in ${directory}`);
  return path.join(directory, files[0]!);
}

const bun = process.execPath;
const fixtures = values.fixtures ? path.resolve(values.fixtures) : path.join(out, "fixtures");
if (!values.fixtures)
  run(bun, [
    "scripts/test-wasm-fixtures.ts",
    "--out",
    fixtures,
    "--provider",
    provider,
    "--contributor",
    contributor,
    "--consumer",
    consumer,
    "--keyed-router",
    keyedRouter,
    "--probe",
    probe,
    "--http-client",
    httpClient,
    "--sockets",
    sockets,
    "--system",
    system,
    "--filesystem",
    filesystem,
    "--http-handler",
    httpHandler,
    "--resource-provider",
    resourceProvider,
    "--resource-consumer",
    resourceConsumer,
    "--stream-producer",
    streamProducer,
    "--stream-consumer",
    streamConsumer,
  ]);
const environment = {
  TEMBRA_WASM_ENGINE: engine,
  TEMBRA_WASM_FIXTURES: fixtures,
  TEMBRA_WASM_ORB: path.join(fixtures, "calculator.wasm"),
  TEMBRA_WASM_ORB_PACKAGE: path.join(fixtures, "calculator.orb"),
  TEMBRA_WASM_WIT_STATE: path.join(fixtures, "wit-state.wasm"),
  TEMBRA_WASM_PROVIDER: provider,
  TEMBRA_WASM_PROBE: probe,
  TEMBRA_WASM_CONSUMER: consumer,
  TEMBRA_WASM_KEYED_ROUTER: keyedRouter,
  TEMBRA_WASM_CONTRIBUTOR: contributor,
  TEMBRA_WASM_HTTP_CLIENT: httpClient,
  TEMBRA_WASM_SOCKETS: sockets,
  TEMBRA_WASM_SYSTEM: system,
  TEMBRA_WASM_FILESYSTEM: filesystem,
  TEMBRA_WASM_HTTP_HANDLER: httpHandler,
  TEMBRA_WASM_HTTP_PROXY: httpProxy,
  TEMBRA_WASM_RESOURCE_PROVIDER: resourceProvider,
  TEMBRA_WASM_RESOURCE_CONSUMER: resourceConsumer,
  TEMBRA_WASM_STREAM_PRODUCER: streamProducer,
  TEMBRA_WASM_STREAM_CONSUMER: streamConsumer,
  TEMBRA_WASM_SOURCE_HANDLER: path.join(fixtures, "ingress-carrier.wasm"),
};

/** Execute the native acceptance cases with their real fixture paths. */
function testExecutor(
  suite: "native" | "native-core" | "native-streams",
  scope: Record<string, string>,
) {
  for (const [name, file] of Object.entries(scope))
    if (!existsSync(file)) throw new Error(`Missing acceptance input ${name}: ${file}`);

  if (executorTests) {
    const integration = path.join(executorTests, "integration_test");
    const streamModules = sourceStreams.map((name) => `test_${name}::`);
    if (shard) {
      const listing = run(integration, ["--list", "--format", "terse"], scope, true);
      const names = nativeIntegrationShard(listing, shard[0]!, shard[1]!);
      console.log(`Running ${names.length} native integration tests in shard ${shard.join("/")}`);
      if (shard[0] === 1) run(path.join(executorTests, "unit_test"), ["--include-ignored"], scope);
      run(integration, ["--include-ignored", "--exact", ...names], scope);
      return;
    }
    const filters =
      suite === "native-streams"
        ? streamModules
        : suite === "native-core"
          ? streamModules.flatMap((name) => ["--skip", name])
          : [];
    if (suite !== "native-streams")
      run(path.join(executorTests, "unit_test"), ["--include-ignored"], scope);
    run(integration, ["--include-ignored", ...filters], scope);
    return;
  }
  const packageName = "tembra-executor-wasm";
  let targets = ["--tests"];
  if (suite !== "native") {
    const metadata = JSON.parse(
      run("cargo", ["metadata", "--locked", "--no-deps", "--format-version", "1"], {}, true),
    ) as {
      packages: { name: string; targets: Parameters<typeof nativeTargets>[0] }[];
    };
    const executor = metadata.packages.find(({ name }) => name === packageName);
    if (!executor) throw new Error(`Cargo metadata is missing ${packageName}`);
    targets = nativeTargets(executor.targets, suite);
  }
  run(
    "cargo",
    ["test", "--locked", "-p", packageName, ...targets, "--", "--include-ignored"],
    scope,
  );
}

const timings: string[] = [];
for (const suite of selected) {
  const started = performance.now();
  if (suite === "native-streams") {
    testExecutor(suite, environment);
  } else if (suite === "native" || suite === "native-core") {
    const macro =
      nativeFixtures ?? path.resolve(root, process.env.CARGO_TARGET_DIR ?? "target", "orb-macro");
    const parity = path.resolve(root, process.env.CARGO_TARGET_DIR ?? "target", "orb-parity");
    if (!nativeFixtures) {
      run("just", ["build-orb-macro", macro]);
      run("just", ["build-import-resources", macro]);
      run("just", ["build-wit-state", macro]);
      if (!parityComponent) run("just", ["build-orb-parity", parity]);
    }
    // Acceptance runs both self-contained components and tests requiring these real artifacts.
    testExecutor(suite, {
      ...environment,
      TEMBRA_WASM_ORB_WIT_STATE: path.join(macro, "wit-state.wasm"),
      TEMBRA_WASM_CODEC_PROVIDER: path.join(macro, "codec-provider.wasm"),
      TEMBRA_WASM_CODEC_CONSUMER: path.join(macro, "codec-consumer.wasm"),
      TEMBRA_WASM_IMPORT_PROVIDER: path.join(macro, "import-provider.wasm"),
      TEMBRA_WASM_IMPORT_CONSUMER: path.join(macro, "import-consumer.wasm"),
      TEMBRA_WASM_PACKET_READER: path.join(macro, "packet-reader.wasm"),
      TEMBRA_WASM_ORB_MACRO_ASYNC: path.join(
        macro,
        nativeFixtures
          ? "async.wasm"
          : "wasm32-unknown-unknown/release/tembra_orb_macro_async_fixture.wasm",
      ),
      TEMBRA_WASM_ORB_MACRO_STD: path.join(macro, "std.wasm"),
      TEMBRA_WASM_ORB_MACRO_NO_STD: path.join(macro, "no-std.wasm"),
      TEMBRA_WASM_ORB_PARITY:
        parityComponent ??
        (nativeFixtures
          ? path.join(nativeFixtures, "parity.wasm")
          : path.join(parity, "wasm32-unknown-unknown/release/tembra_orb_parity_fixture.wasm")),
      TEMBRA_WASM_SCRATCH: fresh("scratch"),
    });
  } else if (suite === "sdk") {
    run(bun, ["run", "--cwd", "packages/ts/sdk", "test"], environment);
    if (rpcHost) run("just", ["test-rpc-resources"], { ...environment, ...rpcEnv });
    run("just", ["test-rpc-compiled-streams", streamProducer], { ...environment, ...rpcEnv });
  } else if (suite === "node") {
    run(bun, ["run", "--cwd", "packages/ts/sdk", "test:node"], {
      ...environment,
      UV_THREADPOOL_SIZE: "1",
    });
  } else if (suite === "browser") {
    // The packaged default runs the full suite, then a copied override directory runs it again.
    run(bun, ["scripts/test-wasm-browser.ts"], environment);
    const alternate = fresh("browser-engine");
    cpSync(browserEngine, alternate, { recursive: true });
    run(bun, ["scripts/test-wasm-browser.ts"], {
      ...environment,
      TEMBRA_WASM_BROWSER_ENGINE: alternate,
    });
    run(bun, ["run", "test:browser"]);
    run("just", ["test-rpc-browser"], rpcEnv);
  } else if (suite === "example") {
    const example = fresh("example");
    run(bun, ["examples/wasm-orb/build.ts", "--provider", provider, "--out", example]);
    const consumer = spawnSync(
      bun,
      [
        "examples/wasm-orb/consumer.ts",
        artifact(path.join(example, "calculator")),
        artifact(path.join(example, "arithmetic")),
      ],
      { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] },
    );
    if (consumer.error) throw consumer.error;
    process.stdout.write(consumer.stdout);
    const lines = consumer.stdout.trim().split("\n");
    if (
      consumer.status !== 0 ||
      lines[0] !== "24" ||
      !/resource: 42\b/.test(consumer.stdout) ||
      !/fetched: 120\b/.test(consumer.stdout)
    )
      throw new Error("The Wasm Orb example did not print its documented results");
  } else {
    const output = fresh("packed");
    const archives = path.join(output, "npm");
    mkdirSync(archives);
    const version = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")).version;
    const packages = [];
    for (const name of ["engine-node", "engine-wasm", "sdk"]) {
      const staged = stagePackage(root, name, output, version);
      const [packed] = JSON.parse(
        run(
          "npm",
          ["pack", staged, "--ignore-scripts", "--json", "--pack-destination", archives],
          {},
          true,
        ),
      );
      packages.push({ name: packed.name, filename: packed.filename });
    }
    writeFileSync(path.join(archives, "packages.json"), JSON.stringify(packages));
    run(bun, [
      "scripts/release/smoke.ts",
      archives,
      path.join(output, "consumer"),
      "--provider",
      provider,
      "--browser-orb",
      path.join(fixtures, "arithmetic-source.wasm"),
    ]);
  }
  timings.push(`${suite}: ${((performance.now() - started) / 1000).toFixed(1)}s`);
}
console.log(`\nIsolated Orb acceptance passed (${timings.join(", ")})`);
