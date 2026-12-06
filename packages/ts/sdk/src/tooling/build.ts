import { createHash } from "node:crypto";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import path from "node:path";
import { NodeContract } from "@syntropika/tembra-engine-node";
import { witTypes } from "./wit.ts";
import { bundleWithBun } from "./bun-bundler.ts";
import { prepareSourceArtifact, type SourceBundler } from "./source.ts";
import { prepareBrowserComponent } from "./component.ts";
import type { Artifact, BuildConfig } from "./types.ts";

/** Resolve dependencies and WIT types, then emit one closed Wasm artifact per Orb. */
export async function build(
  config: BuildConfig,
  bundle?: SourceBundler,
): Promise<readonly Artifact[]> {
  if (!bundle && typeof Bun === "undefined")
    throw new Error("Tembra build requires Bun or a source bundler");
  const root = path.resolve(config.root ?? process.cwd());
  const outDir = path.resolve(root, config.outDir ?? "dist/tembra");
  const artifacts: Artifact[] = [];
  const declarations = new Map<string, Awaited<ReturnType<typeof witTypes>>>();
  const worlds = new Map<string, string | undefined>();
  for (const target of Object.values(config.builds)) {
    if (target.entry.endsWith(".wasm")) continue;
    const file = path.resolve(root, target.wit);
    if (worlds.has(file) && worlds.get(file) !== target.world)
      throw new Error(`Source builds for ${target.wit} must select the same WIT world`);
    worlds.set(file, target.world);
  }
  const identities = new Map<string, string>();
  const editorFiles = new Map<string, string>();
  for (const [wit, world] of worlds) {
    const types = await witTypes(wit, world, root);
    declarations.set(wit, types);
    for (const [identity, digest] of types.imports) {
      const previous = identities.get(identity);
      if (previous !== undefined && previous !== digest)
        throw new Error(`Conflicting WIT declarations for ${identity} in one project`);
      identities.set(identity, digest);
    }
    for (const [file, contents] of types.files) editorFiles.set(file, contents);
  }
  // Reject conflicting contracts before publishing any editor declaration.
  for (const [file, contents] of editorFiles) {
    const previous = await readFile(file, "utf8").catch((error: NodeJS.ErrnoException) => {
      if (error.code === "ENOENT") return undefined;
      throw error;
    });
    if (previous === contents) continue;
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, contents);
  }
  for (const [name, target] of Object.entries(config.builds)) {
    if (!/^[\w-]+$/.test(name)) throw new Error("Invalid build name");
    const entry = path.resolve(root, target.entry);
    const wit = path.resolve(root, target.wit);
    const compiled = entry.endsWith(".wasm");
    let bytes: Uint8Array;
    if (compiled) {
      if (!target.apiVersion)
        throw new Error(`Build ${name} requires apiVersion for a compiled Orb`);
      const contract = new NodeContract(path.dirname(wit), target.world);
      bytes = contract.componentArtifact(
        await readFile(entry),
        name,
        target.apiVersion,
        target.contributes,
        target.references,
      );
    } else {
      if (target.browser !== undefined)
        throw new Error(`Build ${name} is a source Orb; browsers run it without preparation`);
      if (target.apiVersion !== undefined)
        throw new Error(`Build ${name} declares apiVersion in its source Orb`);
      if (target.contributes !== undefined)
        throw new Error(`Build ${name} declares contributions in its source Orb`);
      if (target.references !== undefined)
        throw new Error(`Build ${name} declares reference views in its source Orb`);
      bytes = await prepareSourceArtifact(
        root,
        target,
        declarations.get(wit)!,
        bundle ?? ((request) => bundleWithBun(request, name)),
      );
    }
    const hash = createHash("sha256").update(bytes).digest("hex");
    const directory = path.join(outDir, name);
    const destination = path.join(directory, `orb.${hash}.wasm`);
    await mkdir(directory, { recursive: true });
    const temporary = `${destination}.${process.pid}.tmp`;
    await writeFile(temporary, bytes);
    await rename(temporary, destination);
    const browser =
      compiled && target.browser
        ? (await prepareBrowserComponent(bytes, hash, path.join(directory, "browser"))).module
        : undefined;
    artifacts.push({
      name,
      path: destination,
      sha256: hash,
      bytes: bytes.length,
      ...(browser ? { browser } : {}),
    });
  }
  return artifacts;
}
