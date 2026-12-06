import ts from "typescript";
import path from "node:path";
import { fileURLToPath } from "node:url";

/** Check orb source types before bundling an artifact. */
export function typecheck(
  entry: string,
  root: string,
  virtual: ReadonlyMap<string, string> = new Map(),
): ts.Program {
  const configFile = ts.findConfigFile(root, ts.sys.fileExists);
  const loaded = configFile ? ts.readConfigFile(configFile, ts.sys.readFile) : { config: {} };
  if (loaded.error)
    throw new Error(ts.flattenDiagnosticMessageText(loaded.error.messageText, "\n"));
  const parsed = ts.parseJsonConfigFileContent(
    loaded.config,
    ts.sys,
    configFile ? path.dirname(configFile) : root,
  );
  const javascript = /\.[cm]?jsx?$/.test(entry);
  const options: ts.CompilerOptions = {
    ...parsed.options,
    allowJs: parsed.options.allowJs ?? (javascript || parsed.options.checkJs === true),
    checkJs: parsed.options.checkJs ?? (javascript && parsed.options.allowJs !== false),
    target: ts.ScriptTarget.ES2023,
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    allowImportingTsExtensions: true,
    noEmit: true,
    strict: true,
    skipLibCheck: true,
    lib: ["lib.es2023.d.ts", "lib.esnext.disposable.d.ts"],
    types: [],
    allowArbitraryExtensions: true,
    customConditions: ["tembra-wasm", "source"],
  };
  const host = ts.createCompilerHost(options);
  const readFile = host.readFile;
  const fileExists = host.fileExists;
  const getSourceFile = host.getSourceFile;
  const directoryExists = host.directoryExists;
  const directories = new Set<string>();
  for (const file of virtual.keys()) {
    let directory = path.dirname(file);
    while (!directories.has(directory)) {
      directories.add(directory);
      const parent = path.dirname(directory);
      if (parent === directory) break;
      directory = parent;
    }
  }
  host.directoryExists = (directory) =>
    directories.has(directory) || directoryExists?.(directory) === true;
  host.readFile = (file) => virtual.get(file) ?? readFile(file);
  host.fileExists = (file) => virtual.has(file) || fileExists(file);
  host.getSourceFile = (file, language, onError, create) => {
    const source = virtual.get(file);
    return source === undefined
      ? getSourceFile(file, language, onError, create)
      : ts.createSourceFile(
          file,
          source,
          typeof language === "object" ? language.languageVersion : language,
          true,
        );
  };
  // Use the compiler's guest conditions for explicit SDK imports and ambient guest globals.
  const sdk = "@syntropika/tembra-sdk";
  const environment =
    ts.resolveModuleName(sdk, entry, options, host).resolvedModule?.resolvedFileName ??
    ts.resolveModuleName(sdk, fileURLToPath(import.meta.url), options, host).resolvedModule
      ?.resolvedFileName;
  if (!environment) throw new Error("Cannot locate the Tembra guest declarations");
  // Include selected ambient declarations without typechecking unrelated build entrypoints.
  const ambient = parsed.fileNames.filter((file) => /\.d\.[cm]?ts$/.test(file));
  const aliases = [...virtual.keys()].filter((file) => file.endsWith(".d.wit.ts"));
  const program = ts.createProgram([entry, environment, ...ambient, ...aliases], options, host);
  const diagnostics = ts.getPreEmitDiagnostics(program);
  if (diagnostics.length)
    throw new Error(
      ts.formatDiagnosticsWithColorAndContext(diagnostics, {
        /** Resolve diagnostics relative to the configured project root. */
        getCurrentDirectory: () => root,
        /** Keep file names unchanged when formatting diagnostics. */
        getCanonicalFileName: (name) => name,
        /** Use portable line endings in build diagnostics. */
        getNewLine: () => "\n",
      }),
    );
  return program;
}
