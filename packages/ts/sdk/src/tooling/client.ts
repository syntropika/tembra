import path from "node:path";
import { NodeContract } from "@syntropika/tembra-engine-node";

export interface ClientOptions {
  /** The contract's entry `.wit` file; its directory and `deps/` resolve as for `build()`. */
  wit: string;
  /** The world whose exported interfaces get clients; the package's only world when omitted. */
  world?: string;
  /** The directory of the generated modules, one `<namespace>-<package>-<interface>.ts` each. */
  out: string;
}

/** Write one typed client module per exported interface; returns every module's path. */
export async function client(options: ClientOptions): Promise<readonly string[]> {
  const wit = path.resolve(options.wit);
  if (!wit.endsWith(".wit")) throw new Error("Client generation requires a .wit entry file");
  const contract = new NodeContract(path.dirname(wit), options.world);
  const source = `${path.basename(wit)}${options.world ? `, world ${options.world}` : ""}`;
  return contract.writeTypescriptClients(path.resolve(options.out), source);
}
