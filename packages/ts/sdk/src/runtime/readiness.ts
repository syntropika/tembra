import { TembraError } from "../error.ts";
import { Errors } from "../errors.ts";
import type { Context } from "./context.ts";

type Wait = (context: Context) => Promise<void>;
const readiness = new WeakMap<object, Wait>();

/** Register readiness without reserving any name on the service interface. */
export function bindReadiness(reference: object, wait: Wait): void {
  readiness.set(reference, wait);
}

/** Wait for an issued reference to be live under the supplied operation's authority. */
export async function readyWithContext(reference: object, context: Context): Promise<void> {
  const wait = readiness.get(reference);
  if (!wait) throw new TembraError(Errors.Invalid.Reference);
  await wait(context);
}
