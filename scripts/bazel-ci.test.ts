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
  ) as {
    on?: Record<string, unknown>;
    jobs: Record<string, Job>;
    permissions?: Record<string, string>;
  };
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

test("cache cleanup runs after main pushes and reconciles late PR cache writes", () => {
  expect(cleanupWorkflow.on).toEqual({
    push: { branches: ["main"] },
    workflow_run: { workflows: ["Tembra CI", "Bazel Node addons"], types: ["completed"] },
  });
  expect(cleanup.if).toBe(
    "github.event_name == 'push' || github.event.workflow_run.event == 'pull_request'",
  );
  expect(cleanupWorkflow.permissions).toEqual({ actions: "write", "pull-requests": "read" });
  expect(cleanup.steps).toHaveLength(1);
});

test("cleanup removes only Bazel cache IDs scoped to PRs merged into main", () => {
  const directory = mkdtempSync(path.join(tmpdir(), "tembra-bazel-cache-cleanup-"));
  const cache = (id: number, ref: string, key: string) => ({ id, ref, key });
  const prRef = "refs/pull/31/merge";
  const scoped = [
    cache(17, prRef, "bazel-pr-actions-v1-31-Linux-X64-pinned-libraries"),
    ...["linux-x64", "darwin-x64", "darwin-arm64", "win32-x64", "win32-arm64"].map(
      (platform, index) => cache(18 + index, prRef, `bazel-pr-node-v1-31-${platform}-pinned`),
    ),
    cache(23, prRef, "bazel-pr-node-cross-v1-31-win32-x64-pinned"),
    cache(24, prRef, "bazel-pr-node-cross-v1-31-win32-arm64-pinned"),
  ];
  const keep = [
    cache(90, "refs/heads/main", "bazel-node-v1-linux-x64-pinned"),
    cache(91, "refs/heads/main", scoped[0]!.key),
    cache(92, "refs/pull/32/merge", "bazel-pr-actions-v1-32-open"),
    cache(93, "refs/pull/33/merge", "bazel-pr-actions-v1-33-closed"),
    cache(94, "refs/pull/34/merge", "bazel-pr-actions-v1-34-other-base"),
    cache(95, prRef, "bazel-pr-node-v1-310-linux-x64-pinned"),
    cache(96, prRef, "interpreter-Linux-X64-pinned"),
  ];
  try {
    const gh = `gh() {
      printf '%s\\n' "$*" >> "$CALLS"
      case "$2" in
        --paginate)
          if [[ " $* " == *" -f ref=$PR_REF "* ]]; then
            if [ ! -e "$SEEN" ]; then
              touch "$SEEN"
              printf '%s\\n' "$OWNED" "$KEEP"
            elif [ "$REMAINING" = true ]; then
              printf '%s\\n' "$OWNED" "$KEEP"
            else
              printf '%s\\n' "$KEEP"
            fi
          else
            printf '%s\\n' "$KEEP" "$OWNED"
          fi
          ;;
        --method)
          if [ "$4" = "repos/syntropika/tembra/actions/caches/19" ]; then
            echo "gh: $DELETE_ERROR" >&2
            return 1
          fi
          ;;
        repos/syntropika/tembra/pulls/*)
          case "\${2##*/}" in
            31) printf '%s\\n' '{"merged":true,"base":{"ref":"main"}}' ;;
            32|33) printf '%s\\n' '{"merged":false,"base":{"ref":"main"}}' ;;
            34) printf '%s\\n' '{"merged":true,"base":{"ref":"release"}}' ;;
            *) return 2 ;;
          esac | jq -r "$4"
          ;;
        *) return 2 ;;
      esac
    }`;
    const invoke = (scenario: string, error: string, remaining = false) => {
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
            REMAINING: String(remaining),
            GITHUB_REPOSITORY: "syntropika/tembra",
            PR_REF: prRef,
            OWNED: JSON.stringify({ actions_caches: scoped }),
            KEEP: JSON.stringify({ actions_caches: keep }),
          },
        },
      );
      return { result, calls: readFileSync(calls, "utf8").trim().split("\n") };
    };

    const evicted = invoke("evicted", "Not Found (HTTP 404)");
    expect(evicted.result.status).toBe(0);
    expect(evicted.result.stdout).toContain("No Bazel caches remain for merged PR #31.");
    expect(evicted.calls.filter((call) => call.startsWith("api --method DELETE"))).toEqual(
      scoped.map(({ id }) => `api --method DELETE repos/syntropika/tembra/actions/caches/${id}`),
    );
    const list = `api --paginate --method GET repos/syntropika/tembra/actions/caches -f ref=${prRef} -f key=bazel-pr- -f per_page=100`;
    expect(evicted.calls.filter((call) => call.includes("-f ref="))).toEqual([list, list]);
    for (const number of [31, 32, 33, 34]) {
      expect(evicted.calls).toContain(
        `api repos/syntropika/tembra/pulls/${number} --jq .merged and .base.ref == "main"`,
      );
    }

    const denied = invoke("denied", "Forbidden (HTTP 403)");
    expect(denied.result.status).toBe(1);
    expect(denied.result.stderr).toContain("Forbidden (HTTP 403)");
    const retained = invoke("retained", "Not Found (HTTP 404)", true);
    expect(retained.result.status).toBe(1);
    expect(retained.result.stderr).toContain("Bazel caches remain for merged PR #31.");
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
