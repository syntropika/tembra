import type { DynamicReference, ReferenceBase } from "../authoring/types.ts";
import { refuse } from "../error.ts";
import { Errors } from "../errors.ts";
import type { Readable } from "../state.ts";
import type { WitDecoder } from "./wit-values.ts";

/** Project immutable snapshots once per identity across reads, listeners and selections. */
function mapState<T, R>(source: Readable<T>, compute: (value: Readonly<T>) => R): Readable<R> {
  let cached = false;
  let previous: Readonly<T>;
  let value: R;
  /** Cache only successful projections so every observation of malformed state fails. */
  const project = (input: Readonly<T>) => {
    if (!cached || !Object.is(previous, input)) {
      value = compute(input);
      previous = input;
      cached = true;
    }
    return value;
  };
  const view: Readable<R> = {
    /** Check the source lifetime and validate the current snapshot before exposing it. */
    get value(): Readonly<R> {
      return project(source.value);
    },
    /** Start a projection from an already validated snapshot. */
    select<S>(select: (value: Readonly<R>) => S): Readable<S> {
      const result = mapState(view, select);
      void result.value;
      return result;
    },
    /** Report later shape errors through the source's observer error handler. */
    subscribe(listener: (value: Readonly<R>) => void): () => void {
      project(source.value);
      let initial = true;
      let last: R;
      return source.subscribe((input) => {
        const next = project(input);
        if (initial || !Object.is(last, next)) {
          initial = false;
          last = next;
          listener(next);
        }
      });
    },
  };
  return view;
}

/** Expose only state declared in the client's checked WIT contract. */
export function witReference<State>(
  reference: DynamicReference,
  decode?: WitDecoder,
): ReferenceBase<State> {
  let state: Readable<State> | undefined;
  return {
    /** Check readiness through the original reference. */
    get ready() {
      return reference.ready;
    },
    /** Read lifecycle status through the original reference. */
    get status() {
      return reference.status;
    },
    /** Validate every snapshot using the declared WIT type. */
    get state() {
      if (!decode) refuse(Errors.Invalid.State, "The WIT service declares no state");
      return (state ??= mapState(reference.state, (value) => decode(value, "state") as State));
    },
    /** Release the underlying claim and detach its observers. */
    release: () => reference.release(),
    /** Read explicitly exposed local resources through the original reference. */
    opaque: (name) => reference.opaque(name),
  };
}
