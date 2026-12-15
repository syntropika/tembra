import { TembraError } from "../error.ts";
import { Errors } from "../errors.ts";
import type { DynamicReference, ReferenceBase } from "../authoring/types.ts";
import type { Readable } from "../state.ts";
import type { WitDecoder } from "./wit-values.ts";

/** Expose only state declared in the client's checked WIT contract. */
export function witReference(reference: DynamicReference, decode?: WitDecoder): ReferenceBase {
  const base: ReferenceBase = {
    /** Check readiness through the original reference. */
    get ready() {
      return reference.ready;
    },
    /** Wait under the caller's deadline and cancellation. */
    readyWithContext: (context) => reference.readyWithContext(context),
    /** Read lifecycle status through the original reference. */
    get status() {
      return reference.status;
    },
    /** Release the underlying claim and detach its observers. */
    release: () => reference.release(),
    /** Read explicitly exposed local resources through the original reference. */
    opaque: (name) => reference.opaque(name),
  };
  if (!decode) return base;

  let state: Readable<unknown> | undefined;
  return Object.defineProperty(base, "state", {
    enumerable: true,
    /** Validate every snapshot using the declared WIT type. */
    get() {
      if (state) return state;
      const source = reference.state;
      if (!source) throw new TembraError(Errors.Invalid.State, "Service does not expose state");
      return (state = source.select((value) => decode(value, "state")));
    },
  });
}
