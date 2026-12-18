import { checkSignal, combinedSignal } from "../runtime/signals.ts";
import type { CapturedInvocation } from "#tembra-adapters";
import type { Declaration } from "../authoring/declaration.ts";
import type { DynamicReference, Resource } from "../authoring/types.ts";
import { callbackContext, type Context } from "../runtime/context.ts";
import type { State } from "../state.ts";
import { portableState } from "../state/portable.ts";
import { Code, Reason } from "../bridge/identifiers.ts";
import { KernelOp } from "../bridge/protocol.ts";
import { isDescriptor, refuse } from "../error.ts";
import { Errors } from "../errors.ts";
import type { ComponentState } from "./component/state.ts";
import { permissionRequired, type ExecutionScope } from "./types.ts";
import {
  type AsyncHostRequest,
  type HostRequest,
  WAIT_LIMIT_MILLISECONDS,
  survivesCancellation,
} from "./host-protocol.ts";
import type { Revision } from "./revision.ts";
import { check, encode, VALUE_LIMIT } from "./codec.ts";
import { lift } from "./wit-shape.ts";
import { acquireReference } from "./acquire.ts";

const scopeEnded = Object.freeze(new Error("Interpreter callback scope ended"));

/** The host-issued authority one callback's requests are served under. */
export type Authority =
  | { declaration: Declaration }
  | { context: Context; signal?: AbortSignal; declaration?: Declaration }
  | { signal: AbortSignal }
  | { validation: true };

/**
 * The revision tables and callback executor a scope serves requests with. A source revision is
 * one; a prepared browser component lends its own for the kernel interfaces its Orb imports
 * (`component/kernel.ts`), so both answer the same requests with this same code.
 */
export type ScopeRevision = Pick<
  Revision,
  | "contract"
  | "scopes"
  | "views"
  | "imports"
  | "importMethods"
  | "importSignatures"
  | "hooks"
  | "signatures"
> & {
  /** Checked component state roles, absent for source Orbs. */
  readonly states?: ReadonlyMap<string, ComponentState>;
  readonly deniedImports?: ReadonlySet<string>;
  /**
   * Run a resource callback the guest numbered with the scope its `authority` issued. A source
   * revision needs only the scope; a prepared component also admits its dependency calls with
   * the authority itself, which stays on the host.
   */
  execute(command: string, scope: ExecutionScope, authority: Authority): Promise<unknown>;
};

/** Read cancellation from the host-issued authority without transferring it to the guest. */
function authoritySignal(authority: Authority): AbortSignal | undefined {
  if ("context" in authority) return authority.signal ?? authority.context.signal;
  if ("signal" in authority) return authority.signal;
  return undefined;
}

/** Host-owned tables restrict guest numbers to one environment and its explicit Orb parent. */
export class Scope {
  readonly id: number;
  readonly parent: Scope | undefined;
  readonly validators: number[] = [];
  readonly states = new Map<number, State<unknown>>();
  readonly witStates = new Map<number, ComponentState>();
  /**
   * Declared references belong to this environment. A `root` marks a `Context.get` handle: the
   * runtime's root claim list owns it and releases it when that root ends.
   */
  readonly references = new Map<
    number,
    { reference: DynamicReference; binding: string; root?: number }
  >();
  readonly #deniedReferences = new Set<number>();
  readonly resources = new Map<number, Resource<number>>();
  readonly hooks = new Map<
    number,
    {
      handle: ReturnType<Declaration["hook"]>;
      binding: import("./types.ts").HookBinding;
    }
  >();
  #next = 0;

  /** Retain only issued declarations; service scopes inherit their own revision's Orb resources. */
  constructor(
    readonly revision: ScopeRevision,
    readonly declaration: Declaration,
    readonly service: string | null,
    readonly stateService?: string,
  ) {
    this.id = declaration.environment.id;
    const parent = service === null ? undefined : declaration.environment.orb.scope;
    this.parent = service === null || !parent ? undefined : revision.scopes.get(parent.id);
    if (service !== null && !this.parent) throw new Error("Missing interpreter Orb scope");
  }

  /** Adapt an issued host authority to the interpreter transport without serializing it. */
  exchange(authority: Authority): ExecutionScope {
    let ended: AbortController | undefined;
    let cancelled = false;
    const signal = authoritySignal(authority);
    // Keep the admitted root's signal through physical completion, including after logical cleanup.
    let issued = "context" in authority && signal ? { ...authority, signal } : authority;
    let deadline = "context" in authority ? authority.context.deadline() : undefined;
    return {
      get deadline() {
        return deadline;
      },
      start: (timeout) => {
        deadline ??= performance.now() + timeout;
        if ("context" in issued)
          issued = { ...issued, context: callbackContext(issued.context, deadline) };
      },
      cancel: () => {
        if (cancelled) return;
        cancelled = true;
        ended?.abort(scopeEnded);
      },
      ...(signal ? { signal } : {}),
      check: () => {
        if ("context" in issued) issued.context.check();
        if ("signal" in issued) checkSignal(issued.signal);
      },
      sync: (request) => this.sync(request, issued),
      async: (request) => {
        if (cancelled) return Promise.reject(scopeEnded);
        ended ??= new AbortController();
        return this.async(request, issued, ended.signal);
      },
      deliver: (request, value, publish) => {
        let accepted = false;
        try {
          accepted = publish(value);
        } finally {
          // The worker may cancel an import while this host is awaiting readiness. Never
          // leave a ready but undelivered view owned by an otherwise long-lived root.
          if (
            !accepted &&
            request.operation === "reference.acquire" &&
            this.revision.views.has(request.service) &&
            typeof value === "number"
          ) {
            const table = this.parent ?? this;
            const slot = table.references.get(value);
            const root = "context" in authority ? authority.context.root : undefined;
            if (slot?.binding === request.service && slot.root === root) {
              table.references.delete(value);
              slot.reference.release();
            }
          }
        }
      },
    };
  }

  /** Require the actual admitted call for writes and dependent invocations. */
  private context(authority: Authority): Context {
    if (!("context" in authority)) throw new Error("Operation requires an admitted invocation");
    authority.context.check();
    return authority.context;
  }

  /** Reject declarations outside the original synchronous pass. */
  private factory(authority: Authority): Declaration {
    if (!("declaration" in authority) || !authority.declaration)
      throw new Error("Operation requires an active declaration");
    return authority.declaration;
  }

  /** Select this table or the issued parent's; a scope is a table selector, never an authority. */
  private selected(scope: number | undefined): Scope {
    if (scope === undefined || scope === this.id) return this;
    if (this.parent !== undefined && scope === this.parent.id) return this.parent;
    throw new Error("Foreign environment handle");
  }

  /** Resolve only handles issued from the selected host table. */
  private handle<T>(table: Map<number, T>, id: number, kind: string): T {
    const value = table.get(id);
    if (value === undefined) throw new Error(`Unknown ${kind} handle`);
    return value;
  }

  /** Match the native u32 handle space and never reuse an expired handle's identity. */
  private allocate(): number {
    if (this.#next >= 0xffff_ffff) throw new Error("Scope handle space exhausted");
    return ++this.#next;
  }

  /**
   * Return the kernel's snapshot revision rather than inventing guest state identities. When the
   * guest already retains the current revision, only the identity crosses back; the protected value
   * is omitted because a revision never names two different values.
   */
  private snapshot(value: unknown, object: number, known?: string) {
    const snapshot = this.declaration.session.snapshot(object);
    return snapshot.revision === known
      ? { revision: snapshot.revision, version: snapshot.version }
      : { value, revision: snapshot.revision, version: snapshot.version };
  }

  /** Read an authoritative cursor using the kernel object identity, never a table handle. */
  private cursor(): { owner: string; revision: string } {
    const object = this.declaration.environment.object!.id;
    return {
      owner: String(object),
      revision: this.declaration.session.snapshot(object).revision,
    };
  }

  /** Service synchronous requests against one immutable authority selected by the host callback. */
  private sync(request: HostRequest, authority: Authority): unknown {
    if (request.operation === "console")
      throw new Error("Console records are consumed by the interpreter port");
    if ("validation" in authority && !["state.read", "state.current"].includes(request.operation))
      throw new Error("Validators may only read retained state");
    if (!survivesCancellation(request)) {
      if ("context" in authority) authority.context.check();
      if ("signal" in authority) checkSignal(authority.signal);
    }
    switch (request.operation) {
      case "address": {
        const declaration = this.factory(authority);
        return {
          key: this.service === null ? [] : declaration.key,
          principal: declaration.principal,
        };
      }
      case "orb":
        this.factory(authority);
        // The root Orb environment has no parent; the guest observes `undefined`.
        return this.parent?.id ?? null;
      case "state.declare": {
        const declaration = this.factory(authority);
        const id = this.allocate();
        const typed =
          this.stateService === undefined
            ? undefined
            : this.revision.states?.get(this.stateService);
        if (request.binding !== undefined && request.binding !== typed?.binding.binding)
          throw new Error("State binding is not the checked state role of this service");
        if (typed && typed.binding.version !== request.version)
          throw new Error("State version differs from the checked state role");
        const state = declaration.state(typed ? typed.domain(request.initial) : request.initial, {
          version: request.version,
          ...(typed ? { schema: typed.binding.schema } : {}),
        });
        if (typed) this.witStates.set(id, typed);
        this.states.set(id, state);
        if (request.validate !== null) this.validators.push(request.validate);
        return id;
      }
      case "state.read": {
        // Check ownership and lifetime even when an unchanged value does not cross the boundary.
        const selected = this.selected(request.scope);
        const value = this.handle(selected.states, request.id, "state").value;
        const snapshot = selected.snapshot(
          value,
          selected.declaration.environment.object!.id,
          request.known,
        );
        const typed = selected.witStates.get(request.id);
        return {
          ...snapshot,
          ...(typed
            ? {
                owner: selected.cursor().owner,
                ...(Object.hasOwn(snapshot, "value") ? { value: typed.wire(value) } : {}),
              }
            : {}),
        };
      }
      case "state.current": {
        const selected = this.selected(request.scope);
        void selected.handle(selected.states, request.id, "state").value;
        return authoritySignal(authority)?.aborted
          ? { tag: "err", val: { tag: "cancelled" } }
          : { tag: "ok", val: selected.cursor() };
      }
      case "state.apply": {
        const selected = this.selected(request.scope);
        const state = this.handle(selected.states, request.id, "state");
        const typed = this.handle(selected.witStates, request.id, "WIT state");
        // The answer is the import's `result<commit, refusal>`.
        const retained = () => ({
          tag: "ok",
          val: {
            tag: "retained",
            val: { cursor: selected.cursor(), value: typed.wire(state.value) },
          },
        });
        const cancelled = { tag: "err", val: { tag: "cancelled" } };
        // Logical root cleanup can precede physical completion; a cancelled callback only reads.
        if (authoritySignal(authority)?.aborted) return cancelled;
        if (selected.cursor().owner !== request.expected.owner) return retained();
        try {
          state.updateAt(this.context(authority), request.expected.revision, (current) =>
            typed.apply(current, request.change),
          );
          return { tag: "ok", val: { tag: "stored", val: selected.cursor() } };
        } catch (error) {
          if (isDescriptor(error) && error.code === Code.Cancelled) return cancelled;
          if (
            isDescriptor(error) &&
            error.code === Code.Conflict &&
            error.reason === Reason.StateRevision
          )
            return retained();
          throw error;
        }
      }
      case "state.update": {
        const selected = this.selected(request.scope);
        if (selected.witStates.has(request.id))
          throw new Error("state requires a revision-checked patch");
        const state = this.handle(selected.states, request.id, "state");
        const value = state.update(this.context(authority), () => request.value);
        return selected.snapshot(value, selected.declaration.environment.object!.id);
      }
      case "hook.declare": {
        const binding = this.revision.hooks.get(request.name);
        if (!binding) throw new Error("Hook is absent from the checked WIT declaration");
        const handle = this.factory(authority).hook(binding.name);
        const id = this.allocate();
        this.hooks.set(id, { handle, binding });
        return id;
      }
      case "reference.declare": {
        const declaration = this.factory(authority);
        if (this.revision.deniedImports?.has(request.service)) {
          const id = this.allocate();
          this.#deniedReferences.add(id);
          return id;
        }
        const service = this.revision.imports.get(request.service);
        if (!service) throw new Error("Reference is not a selected WIT Orb import");
        const reference = declaration.get(service, request.key);
        const id = this.allocate();
        this.references.set(id, { reference, binding: request.service });
        return id;
      }
      case "reference.release": {
        if (this.selected(request.scope).#deniedReferences.delete(request.id)) return null;
        const slot = this.reference(request, authority);
        slot.reference.release();
        if (this.revision.views.has(slot.binding))
          this.selected(request.scope).references.delete(request.id);
        return null;
      }
      case "reference.status":
        return this.reference(request, authority).reference.status;
      case "reference.state": {
        const reference = this.reference(request, authority).reference;
        const record = this.declaration.session.handles.reference(reference);
        if (!("state" in reference)) refuse(Errors.Invalid.State, "Service does not expose state");
        const snapshot = this.snapshot(reference.state.value, record.object, request.known);
        const typed = this.declaration.session.kernel.command(KernelOp.StateTyped, {
          object: record.object,
        });
        if (!typed) return snapshot;
        return {
          ...snapshot,
          ...(Object.hasOwn(snapshot, "value") ? { value: portableState(snapshot.value) } : {}),
          portable: true,
        };
      }
      case "resource.declare": {
        const declaration = this.factory(authority);
        const dependencies = request.dependencies.map((dependency) =>
          this.handle(
            this.selected(dependency.scope).resources,
            dependency.id,
            "resource dependency",
          ),
        );
        const { open, close } = request;
        const run = (callback: number, value: number | null, authority: Authority) =>
          this.revision.execute(
            JSON.stringify({ kind: "callback", callback, value }),
            this.exchange(authority),
            authority,
          );
        const options = {
          version: request.version,
          deps: dependencies,
          open: (signal: AbortSignal) => run(open, null, { signal }) as Promise<number>,
          close: (value: number, context: Context) => run(close, value, { context }),
        };
        const resource = declaration.resource<number>(request.name, options);
        const id = this.allocate();
        this.resources.set(id, resource);
        return id;
      }
      case "resource.read":
        return this.handle(this.selected(request.scope).resources, request.id, "resource").value;
      case "context.check":
        if (!("context" in authority)) throw new Error("Operation requires an admitted invocation");
        return null;
      case "context.cancel":
        this.context(authority).cancel();
        return null;
      case "context.principal":
        return "context" in authority
          ? authority.context.principal
          : "declaration" in authority
            ? authority.declaration.principal
            : "host";
      case "signal.cancelled":
        return authoritySignal(authority)?.aborted ?? false;
    }
  }

  /**
   * Resolve a reference handle and its WIT binding for the current callback. Declared handles come
   * from this table or the issued parent's. A `Context.get` handle resolves only in the table that
   * issued it, for a callback of the root owning its claim, and only while that root lasts.
   */
  private reference(request: { scope?: number; id: number }, authority: Authority) {
    const selected = this.selected(request.scope);
    if (selected.#deniedReferences.has(request.id)) refuse(permissionRequired);
    const slot = this.handle(selected.references, request.id, "reference");
    if (slot.root === undefined) return slot;
    const current = "context" in authority ? authority.context.root : undefined;
    const issued =
      selected === this || (this.revision.views.has(slot.binding) && selected === this.parent);
    if (!issued || current !== slot.root) throw new Error("Reference belongs to another root");
    if (!this.declaration.session.rootReferences.has(slot.root))
      throw new Error("Reference expired with its root");
    return slot;
  }

  /**
   * `Context.get`: acquire a selected WIT Orb import for the active invocation (see
   * `acquire.ts`). Only a ready claim receives a handle, filed with the root owning it.
   */
  private async acquire(
    request: { service: string; key: readonly string[] },
    authority: Authority,
    ended: AbortSignal,
  ): Promise<number> {
    const context = this.context(authority);
    if (this.revision.deniedImports?.has(request.service)) refuse(permissionRequired);
    const binding = this.revision.imports.get(request.service);
    if (!binding) throw new Error("Reference is not a selected WIT Orb import");
    const session = this.declaration.session;
    const table = this.revision.views.has(request.service) ? (this.parent ?? this) : this;
    const { id, reference } = await acquireReference(
      this.declaration,
      binding,
      request.key,
      context,
      ended,
      (reference) => ({ id: table.allocate(), reference }),
    );
    // Root claims are released by the runtime; forget the names of those whose roots have ended.
    for (const [handle, slot] of table.references)
      if (slot.root !== undefined && !session.rootReferences.has(slot.root))
        table.references.delete(handle);
    table.references.set(id, { reference, binding: request.service, root: context.root });
    return id;
  }

  /** Await only issued references and bounded cooperative timers. */
  private async async(
    request: AsyncHostRequest,
    authority: Authority,
    ended: AbortSignal,
  ): Promise<unknown> {
    checkSignal(ended);
    switch (request.operation) {
      case "hook.run": {
        const context = this.context(authority);
        const { handle, binding } = this.handle(
          this.selected(request.scope).hooks,
          request.id,
          "hook",
        );
        // The guest's wire text is checked as is; host participants then receive bigint values.
        check(this.revision.contract, binding.slot, true, encode([request.value]));
        const shape = this.revision.signatures.get(binding.slot);
        const [input] = lift(shape?.params, [request.value]) as [unknown];
        const result = (await handle.run(context, input)) ?? null;
        return check(
          this.revision.contract,
          binding.slot,
          false,
          encode(result, VALUE_LIMIT, shape?.result),
        );
      }
      case "reference.ready": {
        const session = this.declaration.session;
        const { reference } = this.reference(request, authority);
        if ("context" in authority) {
          await session.handles.waitForActivation(
            session.handles.reference(reference),
            authority.context,
            ended,
          );
        } else {
          const owner = authoritySignal(authority);
          await session.calls.observe(
            reference.ready,
            owner ? combinedSignal(owner, ended) : ended,
          );
        }
        return null;
      }
      case "reference.acquire":
        return this.acquire(request, authority, ended);
      case "reference.call": {
        const context = this.context(authority);
        const { reference, binding } = this.reference(request, authority);
        const bound = this.revision.importMethods.get(binding)?.get(request.method);
        if (!bound) throw new Error("Unknown prepared import method");
        const method = bound.name;
        // The importing heap is untrusted: check its decoded arguments under its own signature.
        const input = check(this.revision.contract, bound.slot, true, encode(request.args));
        const signature = this.revision.importSignatures.get(binding);
        const capture: CapturedInvocation | undefined = signature
          ? { signature, input, dataResult: true }
          : undefined;
        // The WIT check above already rejects non-list arguments; this narrows the payload.
        if (!Array.isArray(request.args)) throw new Error("Import arguments must be a list");
        const record = this.declaration.session.handles.reference(reference);
        if (!record.methods.has(method)) throw new Error("Reference does not expose this method");
        // Whether the captured route runs is decided by the provider at invocation, not by the
        // existence of a signature. Every non-captured route (a native adapter or a host handler)
        // takes the JavaScript domain form, WIT 64-bit positions as bigint; the captured route
        // ignores these arguments and splices the checked wire text `input` instead.
        const shape = this.revision.signatures.get(bound.slot);
        const result =
          (await this.declaration.session.calls.invokePhysical(
            record,
            method,
            lift(shape?.params, request.args) as unknown[],
            context,
            capture,
            { abandon: ended },
          )) ?? null;
        // The provider may be an ordinary host implementation returning hostile JavaScript. Reply
        // with the checked capture, never with the original object graph.
        return (
          capture?.output ??
          check(
            this.revision.contract,
            bound.slot,
            false,
            encode(result, VALUE_LIMIT, shape?.result),
          )
        );
      }
      case "wait": {
        const { milliseconds } = request;
        if (milliseconds > WAIT_LIMIT_MILLISECONDS)
          throw new Error("Timer exceeds the callback wait limit");
        if ("context" in authority) this.context(authority);
        const ownerSignal = authoritySignal(authority);
        if (!ownerSignal) throw new Error("Timer requires an active callback");
        const signal = combinedSignal(ownerSignal, ended);
        checkSignal(signal);
        await new Promise<void>((resolve, reject) => {
          const cancel = () => {
            clearTimeout(timer);
            signal.removeEventListener("abort", cancel);
            reject(new Error("Operation cancelled"));
          };
          const timer = setTimeout(() => {
            signal.removeEventListener("abort", cancel);
            resolve();
          }, milliseconds);
          signal.addEventListener("abort", cancel, { once: true });
        });
        return null;
      }
    }
  }
}
