import { failure, type TembraError } from "../error.ts";
import { protect } from "../values.ts";
import type { Readable, SubscribeOptions } from "./types.ts";

type Projection<T, R> = { input: Readonly<T> } & (
  | { value: Readonly<R> }
  | { error: TembraError; reported: boolean }
);

export class Selection<T, R> implements Readable<R> {
  #cached?: Projection<T, R>;
  #noticed?: Projection<T, R>;

  /** Validate the current input before exposing the selection. */
  constructor(
    readonly source: Readable<T>,
    readonly compute: (value: Readonly<T>) => R,
    readonly report: (error: unknown) => void,
  ) {
    void this.value;
    // The projection can release its source.
    void source.value;
  }

  /** Read the current projection after checking the source's lifetime. */
  get value(): Readonly<R> {
    const next = (this.#cached = this.#project(this.source.value));
    if ("error" in next) throw next.error;
    return next.value;
  }

  /** Reuse either outcome for the same input across reads and subscribers. */
  #project(input: Readonly<T>): Projection<T, R> {
    // A listener can read newer adopted state while an earlier notice is still being delivered.
    if (this.#noticed && Object.is(this.#noticed.input, input)) return this.#noticed;
    if (this.#cached && Object.is(this.#cached.input, input)) return this.#cached;
    try {
      return { input, value: protect(this.compute(input)) };
    } catch (error) {
      return { input, error: failure(error), reported: false };
    }
  }

  /** Compose a selection over this one. */
  select<S>(compute: (value: Readonly<R>) => S): Readable<S> {
    return new Selection(this, compute, this.report);
  }

  /** Deliver changes and recoveries through a subscription tied to the source. */
  subscribe(
    listener: (value: Readonly<R>) => void,
    { onError }: SubscribeOptions = {},
  ): () => void {
    let previous = this.value;
    let initial = true;
    let failed = false;

    /** Forward a projection failure when the observer requested it. */
    const deliverError = (error: TembraError) => {
      if (!onError) return;
      failed = true;
      onError(error);
    };

    return this.source.subscribe(
      (input) => {
        if (initial) {
          initial = false;
          listener(previous);
          return;
        }
        const next = (this.#noticed = this.#project(input));
        if ("error" in next) {
          if (!next.reported) {
            next.reported = true;
            this.report(next.error);
          }
          deliverError(next.error);
          return;
        }
        if (failed || !Object.is(previous, next.value)) {
          failed = false;
          previous = next.value;
          listener(next.value);
        }
      },
      { onError: deliverError },
    );
  }
}
