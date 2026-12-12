import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, renameSync, rmSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const destination = fileURLToPath(new URL("./dist/", import.meta.url));
const debug = process.argv.includes("--debug");
const features = process.argv.find((argument) => argument.startsWith("--features="))?.slice(11);
const bazel = process.argv.includes("--bazel");
const windowsTarget = process.argv
  .find((argument) => argument.startsWith("--windows-target="))
  ?.slice("--windows-target=".length);
if (
  windowsTarget !== undefined &&
  (!bazel ||
    process.platform !== "linux" ||
    (process.arch !== "x64" && process.arch !== "arm64") ||
    (windowsTarget !== "x64" && windowsTarget !== "arm64"))
)
  throw new Error("--windows-target=x64 or --windows-target=arm64 requires Bazel on Linux");
const targetOs = windowsTarget ? "win32" : process.platform;
const targetArch = windowsTarget ?? process.arch;
const library = bazel ? buildWithBazel() : buildWithCargo();

/** Run a build tool, preserving its diagnostics and optionally capturing its output. */
function run(command: string, args: string[], capture = false): string {
  const result = spawnSync(command, args, {
    cwd: root,
    encoding: "utf8",
    stdio: capture ? ["ignore", "pipe", "inherit"] : "inherit",
  });
  if (result.error) throw result.error;
  if (result.status !== 0)
    throw new Error(`${command} exited with ${result.status ?? result.signal}`);
  return result.stdout?.trim() ?? "";
}

/** Build with Cargo and return the shared library path. */
function buildWithCargo(): string {
  const args = ["build", "--locked", "-p", "tembra-node-binding"];
  if (!debug) args.push("--release");
  if (features) args.push("--features", features);
  run("cargo", args);

  const filename =
    process.platform === "win32"
      ? "tembra_node_binding.dll"
      : process.platform === "darwin"
        ? "libtembra_node_binding.dylib"
        : "libtembra_node_binding.so";
  const target = path.resolve(root, process.env.CARGO_TARGET_DIR ?? "target");
  return path.join(target, debug ? "debug" : "release", filename);
}

/** Build the release configuration with Bazel and locate its shared library. */
function buildWithBazel(): string {
  if (debug || features)
    throw new Error("--bazel builds the release addon with its default features");

  const targets = {
    darwin: ["apple-darwin", ".dylib"],
    win32: ["pc-windows-msvc", ".dll"],
    linux: ["unknown-linux-gnu", ".so"],
  } as const;
  if (
    (targetArch !== "arm64" && targetArch !== "x64") ||
    (targetOs !== "darwin" && targetOs !== "win32" && targetOs !== "linux")
  ) {
    throw new Error(`Unsupported platform ${targetOs}-${targetArch}`);
  }
  const [tripleSuffix, extension] = targets[targetOs];
  const cpu = targetArch === "arm64" ? "aarch64" : "x86_64";
  const hostCpu = process.arch === "arm64" ? "aarch64" : "x86_64";
  const platform = windowsTarget
    ? `@llvm//platforms:windows_${cpu}_msvc`
    : `@rules_rs//rs/platforms:${cpu}-${tripleSuffix}`;
  const hostPlatform = windowsTarget
    ? `@rules_rs//rs/platforms:${hostCpu}-unknown-linux-gnu`
    : platform;
  const target = "//crates/node-binding:node";
  const args = ["--config=node", `--platforms=${platform}`, `--host_platform=${hostPlatform}`];
  if (targetOs === "darwin")
    args.push(`--macos_minimum_os=${cpu === "aarch64" ? "11.0" : "10.12"}`);

  if (windowsTarget) {
    args.push(
      "--repo_env=BAZEL_MSVC_RUNTIME_VISUAL_STUDIO_EULA",
      "--repo_env=BAZEL_WINDOWS_SDK_EULA",
      "--spawn_strategy=processwrapper-sandbox",
    );
  } else if (targetOs === "win32") {
    args.push(`--experimental_override_platform_cpu_name=${platform}=${targetArch}`);
  }
  const startup = [];
  if (process.env.BAZEL_OUTPUT_BASE) startup.push(`--output_base=${process.env.BAZEL_OUTPUT_BASE}`);
  const cache = process.env.BAZEL_ACTION_CACHE;
  if (cache) args.push("--config=node-ci", `--disk_cache=${cache}`);
  if (cache && windowsTarget) args.push("--experimental_disk_cache_gc_max_size=1536M");
  const bazelisk = process.env.BAZELISK ?? "bazelisk";
  run(bazelisk, [...startup, "build", ...args, target]);
  const files = run(bazelisk, [...startup, "cquery", ...args, "--output=files", target], true);
  const libraries = files.split(/\r?\n/).filter((file) => file.endsWith(extension));
  if (libraries.length !== 1) throw new Error(`Expected one ${extension} output, got ${files}`);
  const executionRoot = run(bazelisk, [...startup, "info", "execution_root"], true);
  return path.resolve(executionRoot, libraries[0]!);
}

mkdirSync(destination, { recursive: true });
// Replace the packaged inode atomically: another process may still map the previous library.
const packaged = path.join(destination, `tembra-${targetOs}-${targetArch}.node`);
const temporary = `${packaged}.${process.pid}.tmp`;
try {
  copyFileSync(library, temporary);
  renameSync(temporary, packaged);
} finally {
  rmSync(temporary, { force: true });
}
