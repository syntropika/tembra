// Run a generated browser adapter with JSPI. Exercise its previous metadata format as well.
import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";

const [adapter, artifact, denied, method] = process.argv.slice(2);
const fetched = globalThis.fetch;
globalThis.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : input);
  if (url.protocol !== "file:") return fetched(input, init);
  return new Response(await readFile(url), { headers: { "content-type": "application/wasm" } });
};
const { createHost } = await import("@syntropika/tembra-sdk/browser");
const bytes = new Uint8Array(await readFile(artifact));
const url = pathToFileURL(adapter);

async function call(module) {
  const host = await createHost({
    isolated: { components: [(await import(module.href)).default] },
  });
  try {
    await host.install({ artifact: bytes, deniedImports: [denied] });
    const api = await host.get("fixture::example:denial/api@1.0.0", "main");
    const result = { answer: await api[method]() };
    api.release();
    if (method === "health") {
      const contribution = await host.get(`fixture::${denied}`, "main").catch(() => undefined);
      result.contributionService = contribution !== undefined;
      contribution?.release();
    }
    return result;
  } catch ({ message }) {
    return { message };
  } finally {
    await host.close();
  }
}

console.log(JSON.stringify(await call(url)));
if (method === "read") {
  const source = await readFile(url, "utf8");
  const legacy = source.replace(/^  callableImports: .*,\n/m, "");
  assert.notEqual(legacy, source);
  const module = new URL("legacy.js", url);
  await writeFile(module, legacy);
  console.log(JSON.stringify(await call(module)));
}
