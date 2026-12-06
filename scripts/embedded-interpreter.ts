import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { checkEngine, packageEngine } from "../crates/executor-wasm/guest/check-engine.ts";

const interpreter = "crates/executor-wasm/interpreter.wasm";
const stamp = "crates/executor-wasm/interpreter.sha256";
const wasiSdkVersion = "34.0";
const sources = [
  ".bun-version",
  "rust-toolchain.toml",
  "crates/executor-wasm/guest",
  "crates/executor-wasm/src/abi.rs",
  "crates/executor-wasm/src/protocol.rs",
  "packages/ts/sdk/src/bridge/protocol.ts",
  "packages/ts/sdk/src/interpreter",
  "packages/ts/tsconfig.json",
];

/** Bind the bundled bytes to the tracked inputs used to build the interpreter. */
export function interpreterFingerprint(root: string, bytes: Uint8Array): string {
  const files = execFileSync("git", ["ls-files", "-z", "--", ...sources], {
    cwd: root,
    encoding: "utf8",
  })
    .split("\0")
    .filter(Boolean)
    .sort();
  const nightly = execFileSync("just", ["--evaluate", "nightly"], {
    cwd: root,
    encoding: "utf8",
  }).trim();
  // Only TypeScript from the Bun lockfile is used to build the interpreter.
  const lock = Bun.JSONC.parse(readFileSync(path.join(root, "bun.lock"), "utf8")) as {
    packages: { typescript?: unknown };
  };
  if (!lock.packages.typescript)
    throw new Error("Missing locked interpreter build dependency: typescript");
  const digest = (data: Uint8Array) => createHash("sha256").update(data).digest("hex");
  const inputs = files.map((file) => [file, digest(readFileSync(path.join(root, file)))]);
  return createHash("sha256")
    .update(
      JSON.stringify([digest(bytes), nightly, wasiSdkVersion, lock.packages.typescript, inputs]),
    )
    .digest("hex");
}

/** Read the checked-in interpreter only if its bytes and build inputs still match. */
export function readEmbeddedInterpreter(root: string): Uint8Array {
  const bytes = readFileSync(path.join(root, interpreter));
  const expected = readFileSync(path.join(root, stamp), "utf8").trim();
  if (interpreterFingerprint(root, bytes) !== expected)
    throw new Error(
      "The embedded interpreter or its build inputs changed. Run just refresh-embedded-interpreter.",
    );
  return bytes;
}

if (import.meta.main) {
  const root = path.resolve(import.meta.dir, "..");
  const [command, input] = process.argv.slice(2);
  const bunVersion = readFileSync(path.join(root, ".bun-version"), "utf8").trim();
  if (Bun.version !== bunVersion)
    throw new Error(`The embedded interpreter tooling requires Bun ${bunVersion}`);
  if (command === "check") {
    readEmbeddedInterpreter(root);
  } else if (command === "package") {
    await packageEngine(readEmbeddedInterpreter(root));
  } else if (command === "check-sdk" && input) {
    const version = readFileSync(path.join(input, "VERSION"), "utf8").split("\n")[0]?.trim();
    if (version !== wasiSdkVersion)
      throw new Error(`Refreshing the embedded interpreter requires WASI SDK ${wasiSdkVersion}`);
  } else if (command === "refresh" && input) {
    const bytes = readFileSync(input);
    await checkEngine(bytes);
    const fingerprint = interpreterFingerprint(root, bytes);
    writeFileSync(path.join(root, interpreter), bytes);
    writeFileSync(path.join(root, stamp), `${fingerprint}\n`);
  } else {
    throw new Error(
      "Usage: bun scripts/embedded-interpreter.ts check | package | check-sdk <directory> | refresh <interpreter.wasm>",
    );
  }
}
