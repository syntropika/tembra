import path from "node:path";
import { fileURLToPath } from "node:url";
import { build, type Loader } from "esbuild-wasm";
import type { OrbPackage } from "@syntropika/tembra-engine-node";
import type { ContractPort } from "../interpreter/types.ts";
import { checkModuleNames } from "../tooling/source-syntax.ts";
import { checkStandardImport, sourceImports, standardModule } from "../tooling/standard-module.ts";
import type { OrbPackageManifest } from "./manifest.ts";

/** Trusted guest entrypoints the host makes available during source preparation. */
const sdkEntries = new Map([
  ["@syntropika/tembra-sdk", "guest.ts"],
  ["@syntropika/tembra-sdk/http", "http.ts"],
]);

/** Find a relative module in the archive without touching the application filesystem. */
function relativeModule(archive: OrbPackage, importer: string, specifier: string): string {
  const name = path.posix.normalize(path.posix.join(path.posix.dirname(importer), specifier));
  const candidates = [
    name,
    name.replace(/\.([cm]?)js$/, ".$1ts"),
    ...[".ts", ".js", ".json"].map((extension) => name + extension),
    ...["index.ts", "index.js"].map((entry) => `${name}/${entry}`),
  ];
  const file = candidates.find(
    (candidate) => /\.(?:[cm]?[jt]s|json)$/.test(candidate) && archive.hasFile(candidate),
  );
  if (file === undefined)
    throw new Error(`Module ${specifier} from ${importer} is missing from the Orb package`);
  return file;
}

/** Bundle a closed JS program from ZIP bytes and the trusted guest SDK. */
export async function bundleSource(
  manifest: OrbPackageManifest,
  archive: OrbPackage,
  contract: Pick<ContractPort, "request">,
): Promise<string> {
  const imports = sourceImports(contract);
  // The packed SDK ships its guest TypeScript next to the compiled Node entrypoint's directory.
  const sdk = new URL("../src/", import.meta.resolve("@syntropika/tembra-sdk"));
  const result = await build({
    stdin: {
      contents: `import orb from "orb:entry"; globalThis.__tembraOrb = orb;`,
      sourcefile: "orb-entry.js",
    },
    bundle: true,
    write: false,
    format: "iife",
    platform: "browser",
    target: "es2023",
    tsconfigRaw: { compilerOptions: {} },
    legalComments: "none",
    logLevel: "silent",
    plugins: [
      {
        name: "orb-package",
        /** Resolve code and declared assets from the package or the guest SDK. */
        setup(builder) {
          builder.onResolve({ filter: /^wasi:/ }, ({ path: name, importer }) => {
            checkStandardImport(imports, name, importer);
            return { path: name, namespace: "orb-wasi" };
          });
          builder.onLoad({ filter: /.*/, namespace: "orb-wasi" }, ({ path: name }) => ({
            contents: standardModule(name),
            loader: "js",
          }));
          builder.onResolve({ filter: /^orb:entry$/ }, ({ importer }) => {
            if (importer !== "orb-entry.js") throw new Error("Reserved Orb entry specifier");
            return { path: manifest.entry, namespace: "orb-file" };
          });
          builder.onResolve({ filter: /.*/, namespace: "orb-file" }, (request) => {
            const specifier = request.path;
            if (specifier.startsWith("./") || specifier.startsWith("../"))
              return {
                path: relativeModule(archive, request.importer, specifier),
                namespace: "orb-file",
              };
            if (specifier.startsWith("orb:asset/")) {
              const name = specifier.slice("orb:asset/".length);
              if (!manifest.assets?.includes(name))
                throw new Error(`Undeclared Orb package asset: ${name}`);
              return { path: name, namespace: "orb-asset" };
            }
            const entry = sdkEntries.get(specifier);
            if (entry !== undefined) return { path: fileURLToPath(new URL(entry, sdk)) };
            throw new Error(`Unsupported Orb package import: ${specifier}`);
          });
          builder.onLoad({ filter: /.*/, namespace: "orb-file" }, ({ path: name }) => {
            const loader: Loader = name.endsWith(".json")
              ? "json"
              : name.endsWith("ts")
                ? "ts"
                : "js";
            const contents = new TextDecoder("utf-8", { fatal: true }).decode(archive.file(name)!);
            if (loader !== "json") checkModuleNames(name, contents);
            return { contents, loader };
          });
          builder.onLoad({ filter: /.*/, namespace: "orb-asset" }, ({ path: name }) => ({
            contents: archive.file(name)!,
            loader: "binary",
          }));
        },
      },
    ],
  });
  return result.outputFiles[0]!.text;
}
