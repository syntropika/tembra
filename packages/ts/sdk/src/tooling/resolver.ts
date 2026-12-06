import resolve from "enhanced-resolve";
import fs from "node:fs";
import { readFile } from "node:fs/promises";
import { builtinModules } from "node:module";
import path from "node:path";

import { checkModuleNames } from "./source-syntax.ts";
import type { SourceBundleRequest } from "./source.ts";
import { checkStandardImport, standardModule } from "./standard-module.ts";

/** Supply Orb registration, guest dependency resolution and checked module contents. */
export function sourceModules(
  root: string,
  orb: string,
  imports: ReadonlySet<string>,
): Pick<SourceBundleRequest, "entry" | "resolve" | "load"> {
  const entry = "tembra:entry";
  const resolveModule = resolve.create.sync({
    fileSystem: fs,
    conditionNames: ["tembra-wasm", "source", "import", "default"],
    extensions: [".ts", ".tsx", ".mts", ".js", ".jsx", ".mjs", ".cjs", ".json"],
    extensionAlias: { ".js": [".ts", ".tsx", ".js"], ".mjs": [".mts", ".mjs"] },
    mainFields: ["module", "main"],
    aliasFields: [],
  });
  return {
    entry,
    /** Select a guest implementation or a declared standard interface. */
    resolve(specifier, importer) {
      if (specifier.startsWith("wasi:")) {
        checkStandardImport(imports, specifier, importer);
        return specifier;
      }
      if (
        specifier.startsWith("node:") ||
        specifier.startsWith("bun:") ||
        builtinModules.includes(specifier)
      )
        throw new Error(`${importer}: ${specifier} requires its host runtime`);
      const directory = path.isAbsolute(importer) ? path.dirname(importer) : root;
      const resolved = resolveModule(directory, specifier);
      if (!resolved) throw new Error(`${importer}: no compatible implementation for ${specifier}`);
      if (resolved.endsWith(".node"))
        throw new Error("Native Node packages cannot run inside an Orb");
      return resolved;
    },
    /** Load virtual modules and validate JS and TS before the bundler transforms them. */
    async load(id) {
      if (id === entry)
        return `import orb from ${JSON.stringify(orb)}; globalThis.__tembraOrb = orb;`;
      if (id.startsWith("wasi:")) {
        checkStandardImport(imports, id, entry);
        return standardModule(id);
      }
      if (!/\.[cm]?[jt]sx?$/.test(id)) return undefined;
      const source = await readFile(id, "utf8");
      checkModuleNames(id, source);
      return source;
    },
  };
}
