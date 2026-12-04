/** Build the real source observation probe beside the acceptance artifacts. */
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { NodeContract } from "@syntropika/tembra-engine-node";
import { build } from "../src/tooling/build.ts";
import type { Artifact } from "../src/tooling/types.ts";

export async function buildStateObservationFixture(
  root: string,
  out: string,
  typedWit: string,
): Promise<readonly Artifact[]> {
  const sources = path.join(out, "sources", "state-observation");
  await mkdir(path.join(sources, "deps"), { recursive: true });
  const fixture = path.join(root, "packages/ts/sdk/test/fixtures/wasm-state-observation");
  await writeFile(
    path.join(sources, "contract.wit"),
    await readFile(path.join(fixture, "contract.wit")),
  );
  await writeFile(path.join(sources, "deps/typed-state.wit"), await readFile(typedWit));
  await writeFile(
    path.join(sources, "reader.ts"),
    (await readFile(path.join(fixture, "reader.ts"), "utf8")).replaceAll(
      '"@syntropika/tembra-sdk"',
      JSON.stringify(path.join(root, "packages/ts/sdk/src/guest.ts")),
    ),
  );
  const artifacts = await build({
    root: sources,
    outDir: out,
    builds: {
      "state-observer": {
        entry: "reader.ts",
        wit: "contract.wit",
        world: "observer",
        minify: false,
      },
    },
  });
  await writeFile(path.join(out, "state-observer.wasm"), await readFile(artifacts[0]!.path));
  const contract = new NodeContract(sources, "native-provider");
  const reply = JSON.parse(contract.request(JSON.stringify({ kind: "client-signatures" })));
  if (!reply.ok) throw new Error(`Observation provider signature failed: ${JSON.stringify(reply)}`);
  await writeFile(
    path.join(out, "state-observation.json"),
    JSON.stringify({ providerSignature: reply.ok["example:state-observation/provider@1.0.0"] }),
  );
  return artifacts;
}
