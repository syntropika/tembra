import path from "node:path";
import { bundleOrbPackage } from "../../packages/ts/sdk/src/package/load.ts";
import { packOrbFixture } from "./orb-package.ts";

const manifest = {
  formatVersion: 1,
  name: "doubler",
  apiVersion: 1,
  kind: "source",
  entry: "orb.ts",
  wit: { entry: "contract.wit", world: "doubler" },
};

const files = [
  [
    "contract.wit",
    `package example:doubler@1.0.0;
interface arithmetic { double: func(value: s32) -> s32; }
world doubler { export arithmetic; }
`,
  ],
  [
    "orb.ts",
    `import { orb } from "@syntropika/tembra-sdk";

export default orb({
  name: "doubler",
  apiVersion: 1,
  services: {
    arithmetic: {
      methods: {
        double(_environment: unknown, _context: unknown, value: number) {
          return value * 2;
        },
      },
    },
  },
});
`,
  ],
] as const;

const bundle = await bundleOrbPackage(packOrbFixture(manifest, files));
const out = path.resolve(import.meta.dir, "../../crates/tembra/tests/fixtures/doubler.orb");
await Bun.write(
  out,
  packOrbFixture({ ...manifest, bundle: "orb.js" }, [...files, ["orb.js", bundle]]),
);
