// Qualify typed state on the real prepared JavaScript adapter under Node's JSPI support.
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { verifyTypedState } from "./component-state-scenario.mjs";

const [adapter, artifact] = process.argv.slice(2);
const fetched = globalThis.fetch;
globalThis.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : input);
  if (url.protocol !== "file:") return fetched(input, init);
  return new Response(await readFile(url), { headers: { "content-type": "application/wasm" } });
};
const { createHost } = await import("@syntropika/tembra-sdk/browser");
const component = (await import(pathToFileURL(adapter).href)).default;
const host = await createHost({ isolated: { components: [component] } });
await verifyTypedState(host, new Uint8Array(await readFile(artifact)), component.orb.name);
console.log(JSON.stringify({ ok: true }));
