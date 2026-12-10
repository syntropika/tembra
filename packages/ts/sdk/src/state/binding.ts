import { Errors } from "../errors.ts";

import { TembraError, refuse } from "../error.ts";
import { protect } from "../values.ts";

import { Selection } from "./selection.ts";
import type { Readable, State, StateBackend, StateOptions, SubscribeOptions } from "./types.ts";

/** One object-owned state binding, shared by compatible implementation versions. */
export class StateBinding<T = unknown> implements Readable<T> {
  closed = false;
  #value: Readonly<T>;
  #listeners = new Set<(value: Readonly<T>) => void>();

  /** Bind an object's current state, optionally using a staged initial value. */
  constructor(
    readonly backend: StateBackend,
    readonly object: number,
    initial?: Readonly<T>,
  ) {
    this.#value =
      arguments.length >= 3 ? initial! : backend.value<T>(backend.snapshot(object).value);
  }

  /** Reject state access after object cleanup. */
  check(): void {
    if (this.closed) throw new TembraError(Errors.Gone.State, "State owner is gone");
  }

  /** Read current state while its owner remains live. */
  get value(): Readonly<T> {
    this.check();
    return this.#value;
  }

  /** Expose validated updates under the declaring orb's state contract. */
  view(options: StateOptions<T>): State<T> {
    const binding = this;
    const updateAt = (
      context: unknown,
      expected: string | undefined,
      change: (current: Readonly<T>) => T,
    ): Readonly<T> => {
      binding.check();
      binding.backend.check(context, binding.object);
      const previous = binding.backend.snapshot(binding.object);
      if (expected !== undefined && previous.revision !== expected)
        refuse(Errors.Conflict.StateRevision);
      const current = binding.backend.value<T>(previous.value);
      const candidate = change(current);
      validate(candidate, options);
      binding.backend.check(context, binding.object);
      if (Object.is(candidate, current)) return current;
      binding.backend.adopt(binding.object, context, previous.revision, candidate);
      const publish = binding.adopt(candidate);
      binding.backend.publish(publish);
      return candidate;
    };

    return {
      /** Read adopted state while its owner remains live. */
      get value() {
        return binding.value;
      },
      /** Validate a synchronous candidate before revision-checked adoption. */
      update: (context, change) => updateAt(context, undefined, change),
      /** Check the cached revision before running author code. */
      updateAt: (context, expected, change) => updateAt(context, expected, change),
      /** Derive a selection over the object's state. */
      select: (compute) => binding.select(compute),
      /** Attach an observer to the object's state. */
      subscribe: (listener, options) => binding.subscribe(listener, options),
    };
  }

  /** Derive a selection over the adopted state. */
  select<R>(compute: (value: Readonly<T>) => R): Readable<R> {
    return new Selection(this, compute, (error) => this.backend.report(error));
  }

  /** Deliver current state immediately and report listener failures. */
  subscribe(listener: (value: Readonly<T>) => void, _options?: SubscribeOptions): () => void {
    this.check();
    this.#listeners.add(listener);
    try {
      listener(this.value);
    } catch (error) {
      this.backend.report(error);
    }
    return () => {
      this.#listeners.delete(listener);
    };
  }

  /** Replace state and return its deferred notification pass. */
  adopt(candidate: Readonly<T>): () => void {
    if (Object.is(candidate, this.#value)) return () => {};
    this.#value = candidate;
    const listeners = [...this.#listeners];
    return () => {
      for (const listener of listeners) {
        if (!this.#listeners.has(listener)) continue;
        try {
          listener(candidate);
        } catch (error) {
          this.backend.report(error);
        }
      }
    };
  }

  /** Release state and detach all tracked observers. */
  close(): void {
    this.closed = true;
    this.#value = undefined as T;
    this.#listeners.clear();
  }
}

/** Protect plain data and apply the orb's synchronous guard. */
export function validate<T>(candidate: T, options: StateOptions<T>): Readonly<T> {
  if (candidate && typeof (candidate as { then?: unknown }).then === "function")
    refuse(Errors.Invalid.AsyncState, "State updates and migrations must be synchronous");
  const protectedValue = protect(candidate);
  const result = options.validate?.(protectedValue);
  if (result !== undefined && result !== true)
    refuse(Errors.Invalid.StateValidation, "Orb rejected the candidate state");
  return protectedValue;
}
