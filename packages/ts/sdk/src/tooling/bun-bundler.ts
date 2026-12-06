import path from "node:path";
import type { SourceBundleRequest } from "./source.ts";

/** Adapt the source preparation module hooks to Bun's plugin API. */
export function bunResolver(
  request: Pick<SourceBundleRequest, "entry" | "resolve" | "load">,
): Bun.BunPlugin {
  return {
    name: "tembra-platform",
    /** Resolve each dependency and load Tembra's virtual modules. */
    setup(builder) {
      builder.onResolve({ filter: /.*/ }, ({ path: specifier, importer, kind }) => {
        if (kind === "entry-point-build")
          return specifier === request.entry
            ? { path: specifier, namespace: "tembra-source" }
            : undefined;
        const id = request.resolve(specifier, importer);
        return path.isAbsolute(id) ? { path: id } : { path: id, namespace: "tembra-source" };
      });
      builder.onLoad({ filter: /.*/, namespace: "tembra-source" }, async ({ path: id }) => ({
        contents: (await request.load(id))!,
        loader: "js",
      }));
      builder.onLoad({ filter: /\.[cm]?[jt]sx?$/ }, async ({ path: id }) => {
        const contents = await request.load(id);
        return contents === undefined ? undefined : { contents };
      });
    },
  };
}

/** Bundle one source Orb using the default Bun adapter. */
export async function bundleWithBun(request: SourceBundleRequest, name: string): Promise<string> {
  const result = await Bun.build({
    entrypoints: [request.entry],
    root: request.root,
    format: "iife",
    target: "browser",
    splitting: false,
    minify: request.minify,
    ...(request.define ? { define: { ...request.define } } : {}),
    plugins: [bunResolver(request)],
  }).catch((error: unknown) => {
    if (error instanceof AggregateError)
      throw new AggregateError(
        error.errors,
        `Build ${name} failed: ${error.errors.map(String).join("\n")}`,
      );
    throw error;
  });
  if (!result.success) throw new AggregateError(result.logs, `Build ${name} failed`);
  if (result.outputs.length !== 1 || result.outputs[0]?.kind !== "entry-point")
    throw new Error(`Build ${name} requires exactly one closed bundle`);
  return result.outputs[0].text();
}
