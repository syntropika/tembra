import { query, type ContractPort } from "../interpreter/types.ts";
import { METHODS, RESOURCES } from "../interpreter/standard.ts";
import { resourceClassName } from "../interpreter/standard-codec.ts";

/** Interfaces with generated standard WASI source bindings. */
const STANDARD_INTERFACES: ReadonlySet<string> = new Set([
  ...METHODS.map((method) => method.interface),
  ...RESOURCES.map((name) => name.split("#")[0]!),
]);

/** Read callable WIT imports for source module resolution. */
export function sourceImports(contract: Pick<ContractPort, "request">): ReadonlySet<string> {
  const description = query<{ imports: { contract?: string; type_only?: boolean }[] }>(contract, {
    kind: "describe",
  });
  return new Set(
    description.imports.flatMap((item) =>
      item.type_only === false && item.contract ? [item.contract] : [],
    ),
  );
}

/** Require a declared, supported WASI interface before bundling its source bindings. */
export function checkStandardImport(
  imports: ReadonlySet<string>,
  contract: string,
  importer: string,
): void {
  if (!imports.has(contract))
    throw new Error(`${importer}: the Orb contract does not import ${contract}`);
  if (!STANDARD_INTERFACES.has(contract))
    throw new Error(`${importer}: ${contract} has no source binding yet`);
}

/** Re-export the interpreter's generated module for one imported standard interface. */
export function standardModule(contract: string): string {
  const names = new Set(
    METHODS.filter((method) => method.interface === contract && method.resource === undefined).map(
      (method) => method.name,
    ),
  );
  for (const name of RESOURCES)
    if (name.startsWith(`${contract}#`)) names.add(resourceClassName(name));
  return [
    `const module = globalThis.__tembraStandard[${JSON.stringify(contract)}];`,
    `if (!module) throw new Error(${JSON.stringify(`The Orb contract does not import ${contract}`)});`,
    ...[...names].map((name) => `export const ${name} = module.${name};`),
  ].join("\n");
}
