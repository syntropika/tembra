import type { Invocation, Snapshot } from "../bridge/kernel.ts";
import type { TembraError } from "../error.ts";

export interface SubscribeOptions {
  /** Receives failures of later values; the value listener is not called for them. */
  onError?: (error: TembraError) => void;
}

export interface Readable<T> {
  readonly value: Readonly<T>;

  /** Derive a cached readable value from this source. */
  select<R>(compute: (value: Readonly<T>) => R): Readable<R>;

  /** Deliver the current value, then changes, until detached. */
  subscribe(listener: (value: Readonly<T>) => void, options?: SubscribeOptions): () => void;
}

export interface StateOptions<T> {
  version?: number;
  /** Structural identity checked before retained state is interpreted. */
  schema?: string;
  validate?: (candidate: Readonly<T>) => boolean | void;
  migrate?: (previous: unknown, fromVersion: number) => T;
}

export interface StateBackend {
  /** Read value identity and revision from the kernel. */
  snapshot(object: number): Snapshot;

  /** Resolve an adapter-owned value identity. */
  value<T>(id: number): T;

  /** Adopt state only under the expected revision and admitted call. */
  adopt(object: number, context: unknown, expected: string, candidate: unknown): Snapshot;

  /** Require a live call that owns this object. */
  check(context: unknown, object: number): Invocation;

  /** Report observer failures without reverting adopted state. */
  report(error: unknown): void;

  /** Queue notifications in adoption order. */
  publish(operation: () => void): void;
}

export interface State<T> extends Readable<T> {
  /** Validate and adopt a synchronous candidate under the supplied context. */
  update(context: unknown, change: (current: Readonly<T>) => T): Readonly<T>;

  /** Refuse stale revisions before invoking the candidate closure. */
  updateAt(context: unknown, expected: string, change: (current: Readonly<T>) => T): Readonly<T>;
}
