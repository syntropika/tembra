// Run actual source reference.state reads on Node's JavaScript host and prepared JSPI adapter.
import { readFile } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { verifyStateObservationScenario } from "./component-state-observation-scenario.ts";
import { signature } from "../dist/runtime/adapters.js";

const [adapter, artifact, fixtures] = process.argv.slice(2);
const fetched = globalThis.fetch;
globalThis.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : input);
  if (url.protocol !== "file:") return fetched(input, init);
  return new Response(await readFile(url), { headers: { "content-type": "application/wasm" } });
};
const { createHost } = await import("@syntropika/tembra-sdk/browser");
const component = (await import(pathToFileURL(adapter).href)).default;
const host = await createHost({ isolated: { components: [component] } });
try {
  const metadata = JSON.parse(
    await readFile(path.join(fixtures, "state-observation.json"), "utf8"),
  );
  await verifyStateObservationScenario(
    host,
    async (name) =>
      new Uint8Array(
        await readFile(name === "typed-state" ? artifact : path.join(fixtures, `${name}.wasm`)),
      ),
    signature,
    metadata.providerSignature,
  );
} finally {
  await host.close();
}
if (host.diagnostics().references !== 0 || host.diagnostics().values !== 0)
  throw new Error("Source state observation left live references or values");
console.log(JSON.stringify({ ok: true }));
