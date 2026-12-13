import { expect, test } from "bun:test";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { nativeTargets } from "./acceptance-native-targets.ts";
import { nativeIntegrationShard } from "./acceptance-shards.ts";
import { interpreterFingerprint, readEmbeddedInterpreter } from "./embedded-interpreter.ts";
import { checkArtifacts } from "./release/npm.ts";
import { nodePlatforms } from "./release/metadata.ts";

interface Step {
  name?: string;
  id?: string;
  uses?: string;
  if?: string;
  run?: string;
  with?: Record<string, string | boolean>;
}

interface Job {
  needs?: string | string[];
  strategy?: { matrix: { include: { suites: string }[] } };
  steps?: Step[];
  with?: Record<string, string>;
}

const root = fileURLToPath(new URL("../", import.meta.url));
const workflow = Bun.YAML.parse(
  readFileSync(path.join(root, ".github/workflows/release.yml"), "utf8"),
) as {
  jobs: Record<string, Job>;
};

const quality = Bun.YAML.parse(
  readFileSync(path.join(root, ".github/workflows/quality.yml"), "utf8"),
) as { on: Record<string, unknown>; jobs: Record<string, Job> };

test("quality runs once for PR updates and is callable by releases", () => {
  expect(quality.on.push).toEqual({ branches: ["main"] });
  expect(quality.on).toHaveProperty("pull_request");
  expect(quality.on).toHaveProperty("workflow_call.inputs.source_ref");
});

test("release acceptance checks the checkout even when the candidate predates the helper", () => {
  const cleanTree = ({ steps }: Job) =>
    steps?.find((step) => step.name === "Verify the build kept the checkout clean")?.run;
  const check = cleanTree(quality.jobs["acceptance-node"]!);
  expect(typeof check).toBe("string");
  expect(cleanTree(quality.jobs["acceptance-fixtures"]!)).toBe(check);
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-release-clean-tree-"));
  try {
    execFileSync("git", ["init", "--quiet"], { cwd: directory });
    const verify = () =>
      spawnSync("bash", ["-euo", "pipefail", "-c", check!], {
        cwd: directory,
        encoding: "utf8",
      });
    expect(verify().status).toBe(0);
    writeFileSync(path.join(directory, "untracked"), "unexpected output");
    const dirty = verify();
    expect(dirty.status).toBe(1);
    expect(dirty.stderr).toContain("?? untracked");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("acceptance exercises the interpreter that the release ships", () => {
  const steps = quality.jobs["acceptance-build"]!.steps!;
  const build = steps.findIndex((step) => step.run?.includes("just build-interpreter"));
  const packaged = steps.findIndex((step) => step.run === "just package-embedded-interpreter");
  const upload = steps.findIndex((step) => step.with?.name === "orb-acceptance-inputs");
  expect(build).toBeGreaterThanOrEqual(0);
  expect(packaged).toBeGreaterThan(build);
  expect(upload).toBeGreaterThan(packaged);
  expect(steps.some((step) => step.run?.includes("just check-stream-adapter"))).toBe(false);
  expect(quality.jobs.part!.steps).toContainEqual(
    expect.objectContaining({
      if: expect.stringContaining("matrix.recipe == 'test-orb-both-ways'"),
      run: expect.stringContaining("just check-stream-adapter"),
    }),
  );
  const fixtures = quality.jobs["acceptance-fixtures"]!;
  expect(fixtures.needs).toEqual(["acceptance-build", "acceptance-node"]);
  const buildFixtures = fixtures.steps!.findIndex((step) =>
    step.run?.includes("bun scripts/test-wasm-fixtures.ts"),
  );
  const downloadAddon = fixtures.steps!.findIndex(
    (step) => step.with?.name === "orb-acceptance-node-addon",
  );
  expect(buildFixtures).toBeGreaterThan(downloadAddon);
  const checks = quality.jobs.acceptance!;
  const jobs = checks.strategy!.matrix.include.map(({ suites }) => suites.split(" "));
  expect(jobs).toEqual([
    ["native"],
    ["native"],
    ["native-streams"],
    ["sdk", "example", "package"],
    ["node", "browser"],
  ]);
  expect(checks.needs).toEqual(["acceptance-fixtures", "bazel"]);
  expect(quality.jobs["acceptance-node"]!.steps).toContainEqual(
    expect.objectContaining({
      uses: "./.github/actions/bazel-node",
      with: { platform: "linux-x64" },
    }),
  );
  expect(checks.steps).toContainEqual(
    expect.objectContaining({
      with: { name: "orb-acceptance-node-addon", path: "packages/ts/engine-node/dist" },
    }),
  );
  const download = checks.steps!.findIndex((step) => step.with?.name === "orb-acceptance-inputs");
  expect(checks.steps![download]?.uses).toStartWith("actions/download-artifact@");
  const executor = checks.steps!.findIndex(
    (step) => step.with?.name === "orb-acceptance-executor-tests",
  );
  expect(checks.steps![executor]?.uses).toStartWith("actions/download-artifact@");
  expect(
    quality.jobs.bazel?.steps?.find((step) => step.with?.name === "orb-acceptance-executor-tests")
      ?.uses,
  ).toStartWith("actions/upload-artifact@");
  const accept = checks.steps!.findIndex((step) => step.run?.includes("just test-wasm-acceptance"));
  expect(accept).toBeGreaterThan(download);
  expect(accept).toBeGreaterThan(executor);
  expect(checks.steps![accept]!.run).toContain('--fixtures "$inputs/fixtures"');
  expect(checks.steps![accept]!.run).toContain(
    '--executor-tests-dir "$RUNNER_TEMP/executor-tests"',
  );
  expect(checks.steps![accept]!.run).toContain("SUITES=native-core");
  expect(checks.steps![accept]!.run).toContain('--integration-shard "$SHARD"');
  expect(checks.steps![accept]!.run).toContain('--rpc-host "$RUNNER_TEMP/rpc-host/rpc_resources"');
  const mobile = checks.steps!.find((step) => step.run?.includes("just test-mobile-wasm"));
  expect(mobile?.if).toBe("matrix.mobile");
});

test("native acceptance shards preserve every core test and leave streams to their own job", () => {
  const listing = [
    "test_z::last: test",
    "test_a::first: test",
    "test_source_stream_imports::consumer: test",
    "test_a::first_extra: test",
    "test_source_streams::producer: test",
    "test_a::benchmark: benchmark",
  ].join("\n");
  expect(nativeIntegrationShard(listing, 1, 2)).toEqual(["test_a::first", "test_z::last"]);
  expect(nativeIntegrationShard(listing, 2, 2)).toEqual(["test_a::first_extra"]);
});

test("the native acceptance groups cover test targets once and include unit tests", () => {
  const targets = [
    { name: "tembra_executor_wasm", kind: ["lib"], test: true },
    { name: "orb_macro_runtime", kind: ["test"], test: true },
    { name: "source_stream_imports", kind: ["test"], test: true },
    { name: "source_streams", kind: ["test"], test: true },
    { name: "rpc_resources", kind: ["example"], test: false },
  ];
  expect(nativeTargets(targets, "native-core")).toEqual(["--lib", "--test", "orb_macro_runtime"]);
  expect(nativeTargets(targets, "native-streams")).toEqual([
    "--test",
    "source_stream_imports",
    "--test",
    "source_streams",
  ]);
  expect(() =>
    nativeTargets(
      targets.filter(({ name }) => name !== "source_streams"),
      "native-core",
    ),
  ).toThrow("Missing native stream test target: source_streams");
});

test("bundled interpreter verification rejects changed sources and bytes", () => {
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-interpreter-stamp-"));
  try {
    const guest = path.join(directory, "crates/executor-wasm/guest");
    const source = path.join(guest, "runtime.ts");
    const protocol = path.join(guest, "../src/protocol.rs");
    const asset = path.join(guest, "../interpreter.wasm");
    const stamp = path.join(guest, "../interpreter.sha256");
    const bytes = Buffer.from("qualified interpreter");
    mkdirSync(guest, { recursive: true });
    mkdirSync(path.dirname(protocol), { recursive: true });
    writeFileSync(source, "export const version = 1;");
    writeFileSync(protocol, "const LIMIT: u32 = 1;");
    writeFileSync(path.join(directory, "justfile"), 'nightly := "nightly-2026-10-15"\n');
    writeFileSync(
      path.join(directory, "bun.lock"),
      '{"packages":{"typescript":["typescript@5.9.3"]}}',
    );
    execFileSync("git", ["init", "--quiet"], { cwd: directory });
    execFileSync("git", ["add", "crates"], { cwd: directory });
    writeFileSync(asset, bytes);
    writeFileSync(stamp, interpreterFingerprint(directory, bytes));
    expect(readEmbeddedInterpreter(directory)).toEqual(bytes);

    writeFileSync(source, "export const version = 2;");
    expect(() => readEmbeddedInterpreter(directory)).toThrow("build inputs changed");
    writeFileSync(source, "export const version = 1;");
    writeFileSync(protocol, "const LIMIT: u32 = 2;");
    expect(() => readEmbeddedInterpreter(directory)).toThrow("build inputs changed");
    writeFileSync(protocol, "const LIMIT: u32 = 1;");
    writeFileSync(asset, "different interpreter");
    expect(() => readEmbeddedInterpreter(directory)).toThrow("build inputs changed");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("mobile builds consume the shared interpreter before packaging", () => {
  const producer = workflow.jobs.interpreter!;
  expect(
    producer.steps!.some((step) => step.run?.includes("just package-embedded-interpreter")),
  ).toBe(true);
  const upload = producer.steps!.find((step) => step.with?.name === "interpreter")!;
  expect(upload.uses).toStartWith("actions/upload-artifact@");
  for (const directory of [
    "engine-node/dist/interpreter.wasm",
    "engine-wasm/dist/interpreter",
    "react-native/native/interpreter",
  ])
    expect(upload.with!.path).toContain(`packages/ts/${directory}`);

  for (const name of ["ios", "android", "package"]) {
    const job = workflow.jobs[name]!;
    expect(job.needs).toContain("interpreter");
    const download = job.steps!.findIndex((step) => step.with?.name === "interpreter");
    const build = job.steps!.findIndex((step) =>
      step.run?.includes(name === "package" ? "scripts/release.ts pack" : `build:${name}`),
    );
    expect(download).toBeGreaterThanOrEqual(0);
    expect(download).toBeLessThan(build);
    expect(job.steps![download]!.with!.path).toBe("packages/ts");
  }
});

test("release builds and quality checks use the candidate commit resolved by validation", () => {
  for (const name of ["interpreter", "node", "ios", "android", "package", "publish"]) {
    const checkout = workflow.jobs[name]!.steps!.find((step) =>
      step.uses?.startsWith("actions/checkout@"),
    )!;
    expect(checkout.with!.ref).toBe("${{ needs.validate.outputs.ref }}");
  }
  expect(workflow.jobs.quality!.with!.source_ref).toBe("${{ needs.validate.outputs.ref }}");
});

test("SDK declaration generation receives the native engine before it executes", () => {
  const steps = workflow.jobs.package!.steps!;
  const download = steps.findIndex((step) => step.with?.pattern === "node-*");
  const build = steps.findIndex((step) => step.run === "bun run --cwd packages/ts/sdk build");
  expect(download).toBeGreaterThanOrEqual(0);
  expect(build).toBeGreaterThan(download);
  expect(steps[download]!.with!.path).toBe("packages/ts/engine-node/dist");
  expect(steps[download]!.with!["merge-multiple"]).toBe(true);
});

test("tag recovery checks the exact tag and main ancestry before version validation", () => {
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-release-tag-"));
  try {
    const git = (...args: string[]): string =>
      execFileSync("git", args, {
        cwd: directory,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      }).trim();
    git("init", "--initial-branch=main");
    git("config", "user.email", "release-test@example.invalid");
    git("config", "user.name", "release test");
    writeFileSync(path.join(directory, "file"), "base");
    git("add", "file");
    git("commit", "-m", "test: create release fixture");
    git("update-ref", "refs/remotes/origin/main", "HEAD");
    git("tag", "v1.2.3");
    const ref = git("rev-parse", "HEAD");
    const bin = path.join(directory, "bin");
    mkdirSync(bin);
    writeFileSync(path.join(bin, "bun"), '#!/bin/sh\nprintf "%s\\n" "$*" >> "$CALLS"\n', {
      mode: 0o755,
    });
    const run = workflow.jobs.validate!.steps!.find((step) => step.id === "tag")!.run!;
    const output = path.join(directory, "output");
    const calls = path.join(directory, "calls");
    const invoke = (githubRef = "refs/heads/main") =>
      spawnSync("bash", ["-euo", "pipefail", "-c", run], {
        cwd: directory,
        encoding: "utf8",
        env: {
          ...process.env,
          PATH: `${bin}${path.delimiter}${process.env.PATH}`,
          GITHUB_REF: githubRef,
          RELEASE_EVENT: "workflow_dispatch",
          RELEASE_REF: "v1.2.3",
          RELEASE_TAG_INPUT: "v1.2.3",
          GITHUB_OUTPUT: output,
          CALLS: calls,
        },
      });
    expect(invoke().status).toBe(0);
    expect(readFileSync(output, "utf8")).toContain(`ref=${ref}`);
    expect(readFileSync(calls, "utf8")).toBe("scripts/release.ts validate v1.2.3\n");
    rmSync(calls);
    expect(invoke("refs/heads/feature").status).not.toBe(0);
    expect(() => readFileSync(calls)).toThrow();
    writeFileSync(path.join(directory, "file"), "next");
    git("commit", "-am", "test: advance release fixture");
    expect(invoke().status).not.toBe(0);
    expect(() => readFileSync(calls)).toThrow();
    git("tag", "-f", "v1.2.3");
    expect(invoke().status).not.toBe(0);
    expect(() => readFileSync(calls)).toThrow();
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("release packaging requires the same interpreter for Rust and npm", () => {
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-release-assets-"));
  const packages = path.join(directory, "packages/ts");
  const mobile = path.join(packages, "react-native/native/interpreter/tembra/interpreter.wasm");
  const embedded = path.join(directory, "crates/executor-wasm/interpreter.wasm");
  try {
    const files = [
      ...nodePlatforms.map((platform) => `engine-node/dist/tembra-${platform}.node`),
      "engine-node/dist/interpreter.wasm",
      "engine-wasm/dist/interpreter/interpreter.wasm",
      "engine-wasm/dist/assets.js",
      "engine-wasm/dist/assets.d.ts",
      "engine-wasm/dist/contracts.js",
      "engine-wasm/dist/contracts_bg.wasm",
      "engine-wasm/dist/tembra.js",
      "engine-wasm/dist/tembra_bg.wasm",
      "sdk/dist/index.js",
      "sdk/dist/node.js",
      "sdk/dist/browser.js",
      "react-native/native/swift/TembraFFI.xcframework/Info.plist",
      "react-native/native/swift/Sources/TembraNative/Generated/TembraNative.swift",
      "react-native/native/maven/dev/tembra/tembra-kotlin/1.2.3/tembra-kotlin-1.2.3.aar",
      "react-native/native/maven/dev/tembra/tembra-kotlin/1.2.3/tembra-kotlin-1.2.3.pom",
    ];
    for (const file of files) {
      const destination = path.join(packages, file);
      mkdirSync(path.dirname(destination), { recursive: true });
      writeFileSync(destination, "qualified interpreter");
    }
    expect(() => checkArtifacts(directory, "1.2.3")).toThrow("react-native/native/interpreter");
    mkdirSync(path.dirname(mobile), { recursive: true });
    writeFileSync(mobile, "qualified interpreter");
    expect(() => checkArtifacts(directory, "1.2.3")).toThrow(
      "crates/executor-wasm/interpreter.wasm",
    );
    mkdirSync(path.dirname(embedded), { recursive: true });
    writeFileSync(embedded, "different interpreter");
    expect(() => checkArtifacts(directory, "1.2.3")).toThrow(
      "Release interpreter differs: engine-node/dist/interpreter.wasm",
    );
    writeFileSync(embedded, "qualified interpreter");
    writeFileSync(mobile, "different interpreter");
    expect(() => checkArtifacts(directory, "1.2.3")).toThrow("Release interpreter differs");
    writeFileSync(mobile, "qualified interpreter");
    const aar = path.join(
      packages,
      files.find((file) => file.endsWith(".aar"))!,
    );
    rmSync(aar);
    for (const abi of ["arm64-v8a", "armeabi-v7a", "x86", "x86_64"]) {
      const library = path.join(directory, "jni", abi, "libtembra_mobile.so");
      mkdirSync(path.dirname(library), { recursive: true });
      writeFileSync(library, "fixture library");
    }
    execFileSync("zip", ["-qr", aar, "jni"], { cwd: directory });
    expect(() => checkArtifacts(directory, "1.2.3")).not.toThrow();
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
