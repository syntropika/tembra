import { ContextKey, ContextKind, readContextValue } from "../context-key.ts";
import { Code } from "../bridge/identifiers.ts";
import { KernelOp } from "../bridge/protocol.ts";
import { Errors } from "../errors.ts";

import type {
  AcquisitionOptions,
  DynamicReference,
  ServiceDefinition,
  ServiceReference,
} from "../authoring/types.ts";
import type { Invocation } from "../bridge/kernel.ts";
import { TembraError } from "../error.ts";
import { interruption, trackCancellation } from "./deadlines.ts";
import type { Session } from "./session.ts";

const issued = new WeakMap<object, Context>();
const deadlines = new WeakMap<Context, number>();

/** An issued operation scope. Keeping this object does not extend its root or invocation. */
export class Context {
  /** Issue a context for an existing root and optional admitted call. */
  constructor(
    readonly session: Session,
    readonly root: number,
    readonly invocation?: Invocation,
    readonly frame: number = 0,
  ) {
    issued.set(this, this);
  }

  /** Derive one binding without changing identity or lifetime. */
  with<T>(key: ContextKey<T>, value: T): Context {
    this.check();
    const source = key.source(value, this);
    const frame = this.session.kernel.command(KernelOp.ContextDerive, {
      root: this.root,
      context: this.frame,
      call: this.invocation?.id,
      key,
      // Rust checks that the scalar matches the key kind.
      ...(key.kind === ContextKind.Opaque
        ? { source }
        : { value: value as string | number | boolean }),
    });
    return deriveContext(this, frame);
  }

  /** Read the absolute deadline in milliseconds on the performance.now() clock. */
  deadline(): number | undefined {
    this.session.kernel.check(this.root, this.invocation?.id);
    return contextDeadline(this);
  }

  /** Derive a deadline while retaining any earlier inherited deadline. */
  withDeadline(deadline: number): Context {
    this.check();
    if (!Number.isFinite(deadline)) throw new TypeError("Deadline must be finite");
    const derived = new Context(this.session, this.root, this.invocation, this.frame);
    trackCancellation(derived.signal);
    deadlines.set(derived, Math.min(contextDeadline(this) ?? deadline, deadline));
    return derived;
  }

  /** Read the nearest binding of this typed key. */
  value<T>(key: ContextKey<T>): T | undefined {
    this.check();
    return readContextValue(this, key, this.frame);
  }

  /** Export only explicitly allowed scalar metadata. */
  exportValues(keys: readonly ContextKey<unknown>[]): Record<string, unknown> {
    const result: Record<string, unknown> = {};
    for (const key of keys) {
      if (key.kind === ContextKind.Opaque)
        throw new TypeError("Local opaque references cannot be exported");
      const value = this.value(key);
      if (value !== undefined) result[`${key.name}@${key.version}`] = value;
    }
    return result;
  }

  /** Read the root identity from the kernel. */
  get principal(): string {
    return this.session.kernel.command(KernelOp.RootPrincipal, { root: this.root });
  }

  /** Read the shared cancellation signal for this root. */
  get signal(): AbortSignal {
    return this.invocation
      ? this.session.calls.invocationSignal(this.root, this.invocation.id)
      : this.session.calls.signal(this.root);
  }

  /** Reject a cancelled root or expired invocation. */
  check(): void {
    const at = contextDeadline(this);
    try {
      this.session.kernel.check(this.root, this.invocation?.id);
    } catch (error) {
      if (at === undefined || !(error instanceof TembraError) || error.code !== Code.Cancelled)
        throw error;
      throw interruption(this.signal, at) ?? error;
    }
    if (at !== undefined) {
      const cause = interruption(this.signal, at);
      if (cause !== undefined) throw cause;
    }
  }

  /** Cancel the root and dispatch its cancellation actions. */
  cancel(): void {
    this.session.kernel.command(KernelOp.CancelRoot, { root: this.root });
    this.session.lifecycle.flush();
  }

  /** Acquire a reference whose claim ends with this root. */
  get<const Service extends ServiceDefinition>(
    service: Service,
    key: string | readonly string[],
    options?: AcquisitionOptions,
  ): Promise<ServiceReference<Service>>;
  get(
    service: string,
    key: string | readonly string[],
    options?: AcquisitionOptions,
  ): Promise<DynamicReference>;
  get(
    service: string | ServiceDefinition,
    key: string | readonly string[],
    options: AcquisitionOptions = {},
  ): Promise<DynamicReference> {
    this.check();
    return this.session.handles.get(service, key, options, this);
  }

  /** Read a named host resource while the context remains valid. */
  resource<T>(name: string): import("../authoring/types.ts").Resource<T> {
    this.check();
    return this.session.scopes.hostResource<T>(name);
  }
}

/** Read the captured deadline for a physical observer that can outlive kernel authority. */
export function contextDeadline(context: Context): number | undefined {
  return deadlines.get(context);
}

/** Retain the deadline when changing the kernel frame or invocation. */
export function deriveContext(
  context: Context,
  frame: number,
  invocation = context.invocation,
): Context {
  const derived = new Context(context.session, context.root, invocation, frame);
  const at = contextDeadline(context);
  if (at !== undefined) {
    trackCancellation(derived.signal);
    deadlines.set(derived, at);
  }
  return derived;
}

/** Derive the admitted callback's deadline and publish it to its result observer. */
export function callbackContext(context: Context, at: number): Context {
  const deadline = contextDeadline(context) ?? at;
  const derived = context.withDeadline(deadline);
  if (derived.invocation) context.session.calls.callbackDeadline(derived.invocation.id, deadline);
  return derived;
}

/** Require a context issued by the same host without checking cancellation or expiry. */
export function issuedContext(value: unknown, session: Session): Context {
  if (typeof value !== "object" || value === null || issued.get(value)?.session !== session) {
    throw new TembraError(Errors.Forbidden.Context, "An issued context from this host is required");
  }
  return issued.get(value)!;
}

/** Require a live context issued by the same host. */
export function context(value: unknown, session: Session): Context {
  const result = issuedContext(value, session);
  result.check();
  return result;
}

/** Recognize an issued context without extending its lifetime. */
export function isContext(value: unknown): value is Context {
  return typeof value === "object" && value !== null && issued.has(value);
}
