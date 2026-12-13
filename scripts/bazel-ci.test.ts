import { expect, test } from "bun:test";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

interface Job {
  if?: string;
  concurrency: { group: string };
  strategy?: { matrix: { include: Record<string, string>[] } };
  steps: { name?: string; id?: string; if?: string; run: string; with?: Record<string, string> }[];
}

function workflow(name: string) {
  return Bun.YAML.parse(
    readFileSync(new URL(`../.github/workflows/${name}.yml`, import.meta.url), "utf8"),
  ) as { jobs: Record<string, Job>; permissions?: Record<string, string> };
}

const bazel = workflow("quality").jobs.bazel!;
const selectCache = bazel.steps.find((step) => step.id === "bazel-cache-key")!.run;
const cleanupWorkflow = workflow("bazel-cache-cleanup");
const cleanup = cleanupWorkflow.jobs.cleanup!;

test("a fresh Node PR can restore the base archive and move it into its separate cache", () => {
  const native = Bun.YAML.parse(
    readFileSync(new URL("../.github/actions/bazel-node/action.yml", import.meta.url), "utf8"),
  ) as { runs: { steps: Job["steps"] } };
  const cases = [
    {
      steps: native.runs.steps,
      command: ["node", "-e"],
      env: { NODE_PLATFORM: `${process.platform}-${process.arch}` },
    },
    ...["x64", "arm64"].map((arch) => ({
      steps: workflow("bazel-node").jobs["windows-build"]!.steps,
      command: ["bash", "-euo", "pipefail", "-c"],
      env: { TARGET_ARCH: arch },
    })),
  ];
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-node-cache-seed-"));
  try {
    for (const [index, { steps, command, env }] of cases.entries()) {
      const cache = steps.find((step) => step.id === "cache")!;
      const restore = steps.find((step) => step.id === "restore")!;
      const seed = steps.find((step) => step.id === "seed")!;
      const move = steps.find((step) => step.name === "Move the seed into the pull request cache")!;
      expect(restore.with?.path).toBe("${{ steps.cache.outputs.path }}");
      expect(restore.with?.["restore-keys"]).toBe("${{ steps.cache.outputs.prefix }}");
      expect(seed.with?.path).toBe("${{ steps.cache.outputs.main_path }}");
      expect(seed.with?.key).toBe("${{ steps.cache.outputs.main_key }}");
      expect(seed.if).toContain("steps.restore.outputs.cache-matched-key == ''");
      expect(move.if).toContain("steps.seed.outputs.cache-matched-key != ''");
      expect(steps.some((step) => step.run === "sh scripts/check-clean-tree.sh")).toBe(true);

      const output = path.join(directory, "output");
      const runnerEnv = path.join(directory, "env");
      const runner = { ...process.env, ...env, RUNNER_TEMP: path.join(directory, String(index)) };
      const configure = (number: string) => {
        writeFileSync(output, "");
        writeFileSync(runnerEnv, "");
        execFileSync(command[0]!, [...command.slice(1), cache.run], {
          env: {
            ...runner,
            PR_NUMBER: number,
            TOOLCHAIN: "pinned",
            GITHUB_OUTPUT: output,
            GITHUB_ENV: runnerEnv,
          },
        });
        return Object.fromEntries(
          readFileSync(output, "utf8")
            .trim()
            .split("\n")
            .map((line) => line.split("=")),
        );
      };
      const main = configure("");
      const pull = configure("31");
      expect(pull.main_path).toBe(main.path);
      expect(pull.main_key).toBe(main.key);
      expect(pull.path).not.toBe(main.path);
      mkdirSync(main.path!, { recursive: true });
      writeFileSync(path.join(main.path!, "cached"), "base action result");
      execFileSync(command[0]!, [...command.slice(1), move.run], {
        env: { ...runner, MAIN_CACHE: main.path, BAZEL_ACTION_CACHE: pull.path },
      });
      expect(readFileSync(path.join(pull.path!, "cached"), "utf8")).toBe("base action result");
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("pull request commits share a cache path and key scoped to their pull request", () => {
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-bazel-cache-key-"));
  try {
    const output = path.join(directory, "output");
    const environment = path.join(directory, "environment");
    const select = (number: string, commit: string, releaseRef = "") => {
      writeFileSync(output, "");
      writeFileSync(environment, "");
      execFileSync("bash", ["-euo", "pipefail", "-c", selectCache], {
        cwd: directory,
        env: {
          ...process.env,
          HOME: directory,
          GITHUB_OUTPUT: output,
          GITHUB_ENV: environment,
          GITHUB_SHA: commit,
          CACHE_PLATFORM: "Linux-X64-pinned",
          PR_NUMBER: number,
          RELEASE_SOURCE_REF: releaseRef,
        },
      });
      return readFileSync(output, "utf8");
    };
    const main = select("", "main-commit");
    expect(main).toContain("path=~/.cache/tembra/bazel/actions\n");
    expect(main).toMatch(/\nkey=bazel-actions-v1-Linux-X64-pinned-\d{4}-W\d{2}\n/);
    const pull = select("31", "first-commit");
    expect(pull).toContain("path=~/.cache/tembra/bazel/pull/31/actions\n");
    expect(pull).toContain("key=bazel-pr-actions-v1-31-Linux-X64-pinned-libraries\n");
    expect(readFileSync(environment, "utf8")).toBe(
      `BAZEL_ACTION_CACHE=${directory}/.cache/tembra/bazel/pull/31/actions\n`,
    );
    expect(select("31", "second-commit")).toContain(
      "key=bazel-pr-actions-v1-31-Linux-X64-pinned-libraries\n",
    );
    expect(select("32", "first-commit")).toContain("path=~/.cache/tembra/bazel/pull/32/actions\n");
    expect(select("", "legacy-commit", "legacy-commit")).toBe("");
    mkdirSync(path.join(directory, "scripts"));
    writeFileSync(
      path.join(directory, "scripts/test-wasm-acceptance.ts"),
      'const option = "executor-tests-dir";\n',
    );
    const executor = select("31", "executor-tests-commit");
    expect(executor).toContain("executor_tests=true\n");
    expect(executor).toContain(
      "key=bazel-pr-actions-v1-31-Linux-X64-pinned-libraries-executor-tests\n",
    );
    expect(executor).toContain("prefix=bazel-pr-actions-v1-31-Linux-X64-pinned-\n");
    writeFileSync(
      path.join(directory, "scripts/test-wasm-acceptance.ts"),
      'const options = ["executor-tests-dir", "rpc-host"];\n',
    );
    const shared = select("31", "shared-rpc-commit");
    expect(shared).toContain("rpc_host=true\n");
    expect(shared).toContain(
      "key=bazel-pr-actions-v1-31-Linux-X64-pinned-libraries-executor-tests-rpc\n",
    );
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("merged pull request cleanup deletes only matching cache IDs and tolerates eviction", () => {
  expect(cleanup.if).toBe("github.event.pull_request.merged");
  expect(cleanupWorkflow.permissions).toEqual({ actions: "write" });
  expect(bazel.concurrency.group).toContain("bazel-pr-cache-");
  expect(cleanup.concurrency.group).toBe(
    "${{ matrix.group }}-${{ github.event.pull_request.number }}${{ matrix.suffix }}",
  );
  expect(cleanup.strategy?.matrix.include[0]).toEqual({
    group: "bazel-pr-cache",
    prefix: "bazel-pr-actions-v1",
    suffix: "",
  });
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-bazel-cache-cleanup-"));
  try {
    const gh = `gh() {
      printf '%s\\n' "$*" >> "$CALLS"
      case "$2" in
        --paginate)
          if [ ! -e "$SEEN" ]; then
            touch "$SEEN"
            printf '17\\n19\\n'
          fi
          ;;
        --method)
          if [ "$4" = "repos/syntropika/tembra/actions/caches/19" ]; then
            echo "gh: $DELETE_ERROR" >&2
            return 1
          fi
          ;;
        *) return 2 ;;
      esac
    }`;
    const invoke = (scenario: string, error: string, prefix = "bazel-pr-actions-v1-31-") => {
      const calls = path.join(directory, `${scenario}-calls`);
      const result = spawnSync(
        "bash",
        ["-euo", "pipefail", "-c", `${gh}\n${cleanup.steps[0]!.run}`],
        {
          encoding: "utf8",
          env: {
            ...process.env,
            CALLS: calls,
            SEEN: path.join(directory, `${scenario}-seen`),
            DELETE_ERROR: error,
            GITHUB_REPOSITORY: "syntropika/tembra",
            PR_NUMBER: "31",
            CACHE_KEY_PREFIX: prefix,
          },
        },
      );
      return { result, calls: readFileSync(calls, "utf8").trim().split("\n") };
    };
    const evicted = invoke("evicted", "Not Found (HTTP 404)");
    expect(evicted.result.status).toBe(0);
    const list =
      "api --paginate --method GET repos/syntropika/tembra/actions/caches -f ref=refs/pull/31/merge -f key=bazel-pr-actions-v1-31- -f per_page=100 --jq .actions_caches[].id";
    expect(evicted.calls).toEqual([
      list,
      "api --method DELETE repos/syntropika/tembra/actions/caches/17",
      "api --method DELETE repos/syntropika/tembra/actions/caches/19",
      list,
    ]);

    const node = workflow("bazel-node").jobs.node!;
    expect(node.concurrency.group).toBe(
      "bazel-pr-node-cache-${{ github.event.pull_request.number || github.run_id }}-${{ matrix.platform }}",
    );
    expect(node.strategy?.matrix.include.map(({ platform }) => platform)).toEqual([
      "darwin-x64",
      "darwin-arm64",
    ]);
    expect(workflow("quality").jobs["acceptance-node"]?.concurrency.group).toBe(
      "bazel-pr-node-cache-${{ github.event.pull_request.number || github.run_id }}-linux-x64",
    );
    for (const platform of [
      "linux-x64",
      "darwin-x64",
      "darwin-arm64",
      "win32-x64",
      "win32-arm64",
    ]) {
      expect(cleanup.strategy?.matrix.include).toContainEqual({
        group: "bazel-pr-node-cache",
        prefix: "bazel-pr-node-v1",
        suffix: `-${platform}`,
      });
      const prefix = `bazel-pr-node-v1-31-${platform}-`;
      const addon = invoke(platform!, "Not Found (HTTP 404)", prefix);
      expect(addon.result.status).toBe(0);
      expect(addon.calls[0]).toBe(list.replace("bazel-pr-actions-v1-31-", prefix));
    }

    const windows = workflow("bazel-node").jobs["windows-build"]!;
    expect(windows.concurrency.group).toBe(
      "bazel-pr-node-cross-cache-${{ github.event.pull_request.number || github.run_id }}-win32-${{ matrix.arch }}",
    );
    expect(windows.strategy?.matrix.include.map(({ arch }) => arch)).toEqual(["x64", "arm64"]);
    for (const { arch } of windows.strategy!.matrix.include) {
      expect(cleanup.strategy?.matrix.include).toContainEqual({
        group: "bazel-pr-node-cross-cache",
        prefix: "bazel-pr-node-cross-v1",
        suffix: `-win32-${arch}`,
      });
      const prefix = `bazel-pr-node-cross-v1-31-win32-${arch}-`;
      const cross = invoke(`cross-${arch}`, "Not Found (HTTP 404)", prefix);
      expect(cross.result.status).toBe(0);
      expect(cross.calls[0]).toBe(list.replace("bazel-pr-actions-v1-31-", prefix));
    }

    const denied = invoke("denied", "Forbidden (HTTP 403)");
    expect(denied.result.status).toBe(1);
    expect(denied.result.stderr).toContain("Forbidden (HTTP 403)");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("the Cargo acceptance cache points at the target directories used by the builds", () => {
  const script = workflow("quality").jobs["acceptance-build"]!.steps.find(
    (step) => step.id === "acceptance-cargo-paths",
  )!.run;
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-acceptance-cache-"));
  try {
    const workspace = path.join(directory, "checkout");
    const runnerTemp = path.join(directory, "runner-temp");
    const output = path.join(directory, "output");
    const expected = [
      [".", path.join(workspace, "target")],
      ["crates/executor-wasm/rust-provider", path.join(runnerTemp, "provider")],
      ["crates/executor-wasm/rust-http-handler", path.join(runnerTemp, "http-handler/cargo")],
      ["crates/orb-macro/runtime-fixture", path.join(workspace, "target/orb-macro")],
      ["crates/orb-macro/parity-fixture", path.join(workspace, "target/orb-parity")],
    ];
    for (const [root] of expected) mkdirSync(path.join(workspace, root!), { recursive: true });

    execFileSync("bash", ["-euo", "pipefail", "-c", script], {
      cwd: workspace,
      env: {
        ...process.env,
        RUNNER_TEMP: runnerTemp,
        GITHUB_WORKSPACE: workspace,
        GITHUB_OUTPUT: output,
      },
    });

    const targets = readFileSync(output, "utf8").trim().split("\n").slice(1, -1);
    expect(
      targets.map((line) => {
        const [root, target] = line.split(" -> ");
        // rust-cache joins the target to the workspace root.
        return [root, path.join(workspace, root!, target!)];
      }),
    ).toEqual(expected);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("Bazel integration suites register every test source they replace", () => {
  const crates = new URL("../crates/", import.meta.url);
  const paths = new Bun.Glob("**/tests/bazel/integration.rs").scanSync({
    cwd: fileURLToPath(crates),
  });
  const cargoOnly: Record<string, string[]> = {
    "orb-macro/native-fixture": ["flags.rs"],
  };
  for (const file of paths) {
    const suitePath = file.replaceAll("\\", "/");
    const suite = new URL(suitePath, crates);
    const directory = new URL("../", suite);
    const [crate] = suitePath.split("/tests/");
    const excluded = cargoOnly[crate!] ?? [];
    const expected = readdirSync(directory).filter(
      (file) => file.endsWith(".rs") && !excluded.includes(file),
    );
    const registered = [
      ...readFileSync(suite, "utf8").matchAll(/#\[path = "\.\.\/([^"/]+)"\]/g),
    ].map((match) => match[1]);
    expect(registered.sort()).toEqual(expected.sort());
  }
});
