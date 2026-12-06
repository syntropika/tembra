import path from "node:path";
import { Script } from "node:vm";
import ts from "typescript";
import { sourceModules } from "./resolver.ts";
import { sourceImports } from "./standard-module.ts";
import { typecheck } from "./typecheck.ts";
import { witTypes, type WitTypes } from "./wit.ts";
import type { BuildTarget } from "./types.ts";

export interface PrepareSourceOptions extends Pick<
  BuildTarget,
  "entry" | "wit" | "world" | "minify" | "define"
> {
  /** Resolve the entry, contract and project configuration from this directory. */
  root?: string;
}

export interface SourceBundleRequest {
  readonly root: string;
  /** Virtual entry ID. Load it to obtain Tembra's Orb registration script. */
  readonly entry: string;
  readonly minify: boolean;
  readonly define?: Readonly<Record<string, string>>;
  /** Resolve each runtime import from its importing module ID. */
  resolve(specifier: string, importer: string): string;
  /** Read and check source modules. Other file types use the bundler's normal loaders. */
  load(id: string): Promise<string | undefined>;
}

/** Bundle the supplied entry using its resolver and loader into one closed JavaScript script. */
export type SourceBundler = (request: SourceBundleRequest) => string | Promise<string>;

/** Prepare a source Orb as in-memory Wasm artifact bytes using a trusted host bundler. */
export async function prepareSource(
  options: PrepareSourceOptions,
  bundle: SourceBundler,
): Promise<Uint8Array> {
  const root = path.resolve(options.root ?? process.cwd());
  const types = await witTypes(path.resolve(root, options.wit), options.world, root);
  return prepareSourceArtifact(root, options, types, bundle);
}

/** Apply source preparation rules with the selected WIT declarations. */
export async function prepareSourceArtifact(
  root: string,
  options: PrepareSourceOptions,
  types: WitTypes,
  bundle: SourceBundler,
): Promise<Uint8Array> {
  const entry = path.resolve(root, options.entry);
  const program = typecheck(entry, root, types.files);
  const registration = identity(program, entry);
  const source = await bundle({
    root,
    minify: options.minify ?? true,
    ...(options.define ? { define: { ...options.define } } : {}),
    ...sourceModules(root, entry, sourceImports(types.contract)),
  });
  checkBundle(source);
  return types.contract.sourceArtifact(source, registration.name, registration.apiVersion);
}

/** Require a closed JavaScript script before packaging it. */
function checkBundle(source: string): void {
  if (typeof source !== "string" || !source.trim())
    throw new Error("Source bundler must return one non-empty JavaScript script");
  const file = ts.createSourceFile("bundle.js", source, ts.ScriptTarget.Latest, true);
  /** Reject module operations that cannot resolve in the interpreter. */
  function verify(node: ts.Node): void {
    if (
      ((ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) && node.moduleSpecifier) ||
      (ts.isCallExpression(node) &&
        (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
          (ts.isIdentifier(node.expression) && node.expression.text === "require")))
    )
      throw new Error("Source bundle contains an unresolved import");
    ts.forEachChild(node, verify);
  }
  verify(file);
  new Script(source, { filename: file.fileName });
}

/** Read literal registration metadata from types without evaluating the author module. */
function identity(program: ts.Program, entry: string): { name: string; apiVersion: number } {
  const checker = program.getTypeChecker();
  const file = program.getSourceFile(entry)!;
  const module = checker.getSymbolAtLocation(file);
  const exported =
    module && checker.getExportsOfModule(module).find((symbol) => symbol.name === "default");
  if (!exported) throw new Error("Wasm source must export a default orb");
  const definition = checker.getTypeOfSymbolAtLocation(exported, file);
  /** Find the type of one exported registration field. */
  const property = (name: string) => {
    const symbol = definition.getProperty(name);
    return symbol && checker.getTypeOfSymbolAtLocation(symbol, file);
  };
  const name = property("name");
  const version = property("apiVersion");
  if (
    !name?.isStringLiteral() ||
    !version?.isNumberLiteral() ||
    !name.value ||
    !Number.isInteger(version.value) ||
    version.value <= 0 ||
    version.value > 0xffff_ffff
  )
    throw new Error("Wasm source requires a literal name and a positive u32 apiVersion");
  return { name: name.value, apiVersion: version.value };
}
