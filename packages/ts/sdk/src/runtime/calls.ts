import { capturedMethod, capturedDataMethod, type CapturedInvocation } from "#tembra-adapters";
import type { Completion, DynamicReference } from "../authoring/types.ts";
import { Code } from "../bridge/identifiers.ts";
import type { Invocation } from "../bridge/kernel.ts";
import { KernelOp, Outcome } from "../bridge/protocol.ts";
import { isDescriptor, TembraError } from "../error.ts";
import { Errors } from "../errors.ts";
import { Context, context, contextDeadline, deriveContext } from "./context.ts";
import type { Environment, ReferenceRecord } from "./records.ts";
import type { Session } from "./session.ts";
import { Encoded } from "../interpreter/codec.ts";
import { interruption, trackCancellation, waitWithin } from "./deadlines.ts";
import { checkSignal } from "./signals.ts";

interface CallObservation {
  abandon?: AbortSignal;
  rpcRequest?: boolean;
  observe?: boolean;
  settled?(completion: Promise<void>): void;
}

/** Execute JS calls. Rust controls admission and physical lifetime. */
export class Calls {
  readonly #invocations = new Map<
    number,
    { controller: AbortController; detach(): void; deadline?: number }
  >();
  readonly #rootCapabilities = new Map<number, Set<{ close(): void }>>();
  /** Connect JS callback execution to the session kernel. */
  constructor(readonly session: Session) {}

  /** Invoke callbacks in a microtask and retain their actual promise until physical settlement. */
  execute<T>(operation: () => Completion<T>): Promise<T> {
    return Promise.resolve().then(operation);
  }

  /** Read the root mirror; foreign-issued roots are checked before its first creation. */
  signal(root: number): AbortSignal {
    const session = this.session;
    let controller = session.controllers.get(root);
    if (!controller) {
      controller = new AbortController();
      trackCancellation(controller.signal);
      try {
        session.kernel.command(KernelOp.CheckRoot, { root });
      } catch (error) {
        if (!(error instanceof TembraError) || error.code !== Code.Cancelled) throw error;
        controller.abort(error);
      }
      session.controllers.set(root, controller);
    }
    return controller.signal;
  }

  /** Observe both the caller's root and a targeted invocation cancellation. */
  invocationSignal(root: number, call: number): AbortSignal {
    let entry = this.#invocations.get(call);
    if (!entry) {
      const controller = new AbortController();
      trackCancellation(controller.signal);
      const owner = this.signal(root);
      if (owner.aborted) return owner;
      try {
        this.session.kernel.check(root, call);
      } catch (error) {
        if (!(error instanceof TembraError) || error.code !== Code.Cancelled) throw error;
        controller.abort(error);
        return controller.signal;
      }
      const cancel = () => controller.abort(owner.reason ?? new TembraError(Errors.Cancelled.Root));
      owner.addEventListener("abort", cancel, { once: true });
      entry = { controller, detach: () => owner.removeEventListener("abort", cancel) };
      this.#invocations.set(call, entry);
    }
    return entry.controller.signal;
  }

  /** Publish the admitted callback's effective deadline to its own observer. */
  callbackDeadline(call: number, at: number): void {
    const entry = this.#invocations.get(call);
    if (entry) entry.deadline = Math.min(entry.deadline ?? at, at);
  }

  /** Mirror a targeted cancellation without cancelling the root or other calls. */
  cancelCall(call: number): void {
    this.#invocations.get(call)?.controller.abort(new TembraError(Errors.Cancelled.Call));
  }

  /** Remove a mirror once its invocation physically ends. */
  finishCall(call: number): void {
    this.#invocations.get(call)?.detach();
    this.#invocations.delete(call);
  }

  /** Revoke claims and cancellation mirrors when either language ends a root. */
  releaseRoot(root: number): void {
    for (const capability of this.#rootCapabilities.get(root) ?? []) capability.close();
    this.#rootCapabilities.delete(root);
    for (const reference of this.session.rootReferences.get(root) ?? [])
      this.session.handles.release(reference);
    this.session.rootReferences.delete(root);
    this.session.controllers.delete(root);
  }

  /** Release root-owned references after the callback settles. */
  async root<T>(
    operation: (context: Context) => Completion<T>,
    cleanup = false,
    issuedRoot?: number,
    principal = this.session.principal,
  ): Promise<T> {
    const session = this.session;
    const root =
      issuedRoot ??
      session.kernel.command(cleanup ? KernelOp.CleanupRoot : KernelOp.Root, {
        principal,
      });
    // A newly issued root is live and uncancelled on this synchronous path. Register its
    // cancellation mirror before user code runs; admission still rechecks after every wait.
    if (issuedRoot === undefined) {
      const controller = new AbortController();
      trackCancellation(controller.signal);
      session.controllers.set(root, controller);
    }
    const ctx = new Context(session, root);
    try {
      return await operation(ctx);
    } finally {
      this.releaseRoot(root);
      session.options.native?.rootEnded?.(root);
      if (!session.lifecycle.closedDiagnostics) session.lifecycle.endRoot(root);
      session.controllers.delete(root);
    }
  }

  /** Let an application stop observing a call while its actual work remains owned. */
  async invoke(
    reference: ReferenceRecord,
    method: string,
    arguments_: unknown[],
    ctx: Context,
    capture?: CapturedInvocation,
  ): Promise<unknown> {
    context(ctx, this.session);
    checkSignal(ctx.signal);
    return this.invokePhysical(reference, method, arguments_, ctx, capture, { observe: true });
  }

  /** Keep an RPC request's slot and root until its admitted callback and retained work settle. */
  async invokeSettled(
    reference: DynamicReference,
    method: string,
    arguments_: unknown[],
    ctx: Context,
  ): Promise<unknown> {
    let completion: Promise<void> | undefined;
    try {
      return await this.invokePhysical(
        this.session.handles.reference(reference),
        method,
        arguments_,
        ctx,
        undefined,
        {
          rpcRequest: true,
          settled: (actual) => {
            completion = actual;
          },
        },
      );
    } finally {
      await completion;
    }
  }

  /** Foreign callbacks retain their dependency until it physically settles, including on cancellation. */
  async invokePhysical(
    reference: ReferenceRecord,
    method: string,
    arguments_: unknown[],
    ctx: Context,
    capture?: CapturedInvocation,
    { abandon, rpcRequest, settled, observe }: CallObservation = {},
  ): Promise<unknown> {
    const session = this.session;
    try {
      context(ctx, session);
      if (reference.released) throw new TembraError(Errors.Released.Reference);
      await session.handles.waitForActivation(reference, ctx, abandon);
      if (abandon) checkSignal(abandon);
      const admission = session.options.native?.admit?.(reference.id, method, ctx);
      let invocation: Invocation;
      if (admission) invocation = admission.call;
      else
        // One bounded exchange rechecks the caller's context, then admits the call.
        invocation = session.kernel.command(KernelOp.AdmitCall, {
          reference: reference.id,
          root: ctx.root,
          parent: ctx.invocation?.id,
          context: ctx.frame || undefined,
          method,
        });
      const entered = deriveContext(ctx, ctx.frame, invocation);
      const signal = entered.signal;
      const admitted = this.#invocations.get(invocation.id);
      const deadline = () => admitted?.deadline ?? contextDeadline(entered);
      const cancel = () => {
        session.kernel.command(KernelOp.CancelCall, { call: invocation.id });
        session.lifecycle.flush();
      };
      abandon?.addEventListener("abort", cancel, { once: true });
      const physical = session.track(
        (async () => {
          const sampled = session.telemetry?.sample();
          const started = sampled ? session.now() : 0;
          let outcome: Outcome = Outcome.Ok;
          let retainedSource: Promise<void> | undefined;
          let retained: Promise<void> | undefined;
          let physicalFailure: { error: unknown } | undefined;
          let published = false;
          let capabilities: NonNullable<CapturedInvocation["capabilities"]> = [];
          let reported = false;
          const reportFailure = (error: unknown) => {
            outcome = Outcome.Error;
            if (
              reported ||
              (signal.aborted && isDescriptor(error) && error.code === Code.Cancelled)
            )
              return;
            reported = true;
            const stream = capabilities.find((capability) => capability.kind === "bytes");
            if (stream?.kind === "bytes")
              stream.reportFailure(error, (cause) => session.report(cause));
            else session.report(error);
          };
          const retain = (actual: Promise<void>) => {
            if (retainedSource) {
              if (retainedSource !== actual)
                throw new Error(
                  "One prepared invocation cannot retain different physical operations",
                );
              return;
            }
            retainedSource = actual;
            // Observe rejection immediately, while keeping the invocation and any resource loan
            // until both provider completion and processing of its bounded head are finished.
            retained = actual.then(
              () => {},
              (error: unknown) => {
                outcome = Outcome.Error;
                physicalFailure = { error };
              },
            );
          };
          const finish = () => {
            abandon?.removeEventListener("abort", cancel);
            if (sampled)
              session.telemetry!.record({
                service: reference.address.service,
                method,
                root: invocation.root,
                codeVersion: invocation.codeVersion,
                duration: session.now() - started,
                outcome,
              });
            session.lifecycle.finishCall(invocation.id);
          };
          const checkCompletion = () => {
            const at = deadline();
            if (
              !rpcRequest &&
              (at === undefined || (admitted?.deadline === undefined && performance.now() < at))
            )
              return;
            const cause = interruption(signal, at);
            if (cause !== undefined) throw cause;
          };
          const checkMethodEntry = () => {
            if (!rpcRequest) return;
            const cause = interruption(signal, deadline());
            if (cause !== undefined) throw cause;
          };
          let unlend: (() => void) | undefined;
          try {
            const loan = capture?.receiver?.lend();
            unlend = loan;
            const native = session.options.native;
            if (native && (admission?.native ?? native.hasOrb(invocation.orb))) {
              if (
                capture &&
                (!capture.dataResult || capture.receiver || capture.arguments?.owners.length)
              )
                throw new Error("Provider does not support the matching WIT capability signature");
              checkMethodEntry();
              const result = await native.invoke(invocation, arguments_, entered);
              checkCompletion();
              return result;
            }
            const object = session.objects.get(invocation.object);
            const environment = object?.versions.get(invocation.orb);
            const handle =
              environment?.orb.definition.services?.[reference.address.service]?.methods[method];
            if (!environment || !handle) throw new TembraError(Errors.Gone.Implementation);
            const prepared = capture && capturedMethod(handle, capture.signature);
            if (prepared) {
              // This channel never enters user arguments. A trusted intermediary cannot forward it.
              const output = await this.execute(() => {
                checkMethodEntry();
                return prepared.invoke(
                  environment.value,
                  entered,
                  capture!.input,
                  loan?.receiver,
                  retain,
                  capture!.arguments,
                );
              });
              if (output instanceof Encoded) {
                checkCompletion();
                capture!.output = output;
              } else {
                capabilities = output.capabilities ?? [];
                published = true;
                // The bounded outcome reports failures promptly; it never substitutes for
                // actual task exit once the prepared backend registered physical retention.
                if (output.finished) {
                  session.track(
                    output.finished.catch((error: unknown) => {
                      reportFailure(error);
                      throw error;
                    }),
                  );
                  if (!retainedSource) {
                    for (const capability of capabilities) capability.close();
                    throw new Error(
                      "A prepared continuation must retain its actual physical operation",
                    );
                  }
                }
                try {
                  checkCompletion();
                  for (const capability of capabilities) {
                    if (capability.kind === "resource") capability.anchor(session, reference);
                    else {
                      capability.bind(entered);
                      let owned = this.#rootCapabilities.get(entered.root);
                      if (!owned) this.#rootCapabilities.set(entered.root, (owned = new Set()));
                      owned.add(capability);
                    }
                  }
                  capture!.output = output.value;
                  capture!.capabilities = capabilities;
                } catch (error) {
                  for (const capability of capabilities) capability.close();
                  throw error;
                }
              }
              return undefined;
            }
            if (
              capture &&
              (!capture.dataResult || capture.receiver || capture.arguments?.owners.length)
            )
              throw new Error("Provider does not support the matching WIT capability signature");
            const data = capturedDataMethod(handle);
            const result = await this.execute(() => {
              checkMethodEntry();
              return data
                ? data(environment.value, entered, arguments_, retain)
                : handle(environment.value, entered, ...arguments_);
            });
            checkCompletion();
            return result;
          } catch (error) {
            outcome = Outcome.Error;
            checkCompletion();
            throw error;
          } finally {
            if (retained) {
              const completion = retained
                .then(() => {
                  if (published && physicalFailure) reportFailure(physicalFailure.error);
                })
                .finally(() => {
                  unlend?.();
                  finish();
                });
              session.track(completion);
              settled?.(completion);
            } else {
              unlend?.();
              finish();
            }
          }
        })(),
      );
      return observe ? await waitWithin(physical, signal, deadline) : await physical;
    } finally {
      if (capture?.arguments && !capture.arguments.accepted)
        for (const owner of capture.arguments.owners) owner.close();
    }
  }

  /** Fresh callback roots inherit owner identity; supplied roots retain the caller's authority. */
  async owned<T>(
    environment: Environment,
    operation: number,
    handle: (ctx: Context) => Completion<T>,
    root?: number | Context,
  ): Promise<T> {
    const session = this.session;
    const execute = async (ctx: Context) => {
      const invocation = session.kernel.command(KernelOp.BeginOperation, {
        orb: environment.orb.info.id,
        root: ctx.root,
        context: ctx.frame || undefined,
        operation,
        ...(environment.object ? { object: environment.object.id } : {}),
      });
      try {
        return await this.execute(() => handle(deriveContext(ctx, ctx.frame, invocation)));
      } finally {
        this.finishCall(invocation.id);
        session.kernel.command(KernelOp.FinishCall, { call: invocation.id });
        session.lifecycle.flush();
      }
    };
    return root === undefined
      ? this.root(execute, false, undefined, session.principalFor(environment.object?.id ?? 0))
      : execute(typeof root === "number" ? new Context(session, root) : root);
  }

  /** Stop waiting on cancellation while physical work remains tracked. */
  async observe<T>(physical: Promise<T>, signal: AbortSignal): Promise<T> {
    if (signal.aborted) throw signal.reason ?? new TembraError(Errors.Cancelled.Root);
    let abort!: () => void;
    const cancelled = new Promise<never>((_, reject) => {
      abort = () => reject(signal.reason ?? new TembraError(Errors.Cancelled.Root));
      signal.addEventListener("abort", abort, { once: true });
    });
    try {
      return await Promise.race([physical, cancelled]);
    } finally {
      signal.removeEventListener("abort", abort);
    }
  }
}
