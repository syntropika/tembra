import type { DynamicReference, Readable } from "../src/index.ts";

/** Assert that a fixture reference exposes the state shape declared by its test. */
export function observedState<T = unknown>(reference: DynamicReference): Readable<T> {
  if (!("state" in reference)) throw new Error("The fixture did not expose state");
  return reference.state as Readable<T>;
}
