import { Selection } from "../../state/selection.ts";
import type { Readable, SubscribeOptions } from "../../state/types.ts";
import { protect } from "../../values.ts";

export class RemoteState implements Readable<any> {
  #value: any;
  #listeners = new Set<(value: any) => void>();

  /** Protect the initial remote snapshot and retain its validity check. */
  constructor(
    value: unknown,
    readonly check: () => void,
    readonly report: (error: unknown) => void,
  ) {
    this.#value = protect(value);
  }

  /** Read the snapshot while the remote reference remains valid. */
  get value(): any {
    this.check();
    return this.#value;
  }

  /** Publish a protected remote snapshot to local observers. */
  adopt(value: unknown): void {
    const next = protect(value);
    if (Object.is(this.#value, next)) return;
    this.#value = next;
    for (const listener of [...this.#listeners]) {
      if (this.#listeners.has(listener)) this.#notify(listener, next);
    }
  }

  /** Deliver the current snapshot, then subsequent changes. */
  subscribe(listener: (value: any) => void, _options?: SubscribeOptions): () => void {
    const current = this.value;
    this.#listeners.add(listener);
    this.#notify(listener, current);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  /** Report callback errors without interrupting state delivery. */
  #notify(listener: (value: any) => void, value: unknown): void {
    try {
      listener(value);
    } catch (error) {
      this.report(error);
    }
  }

  /** Release observers when the remote reference becomes invalid. */
  close(): void {
    this.#listeners.clear();
  }

  /** Derive a cached projection over the remote snapshot. */
  select<R>(compute: (value: any) => R): Readable<R> {
    return new Selection(this, compute, this.report);
  }
}
