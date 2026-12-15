import type { DynamicReference } from "../../authoring/types.ts";
import { RpcEvent, RpcOp } from "../../bridge/protocol.ts";
import { jsonCodec } from "../../codecs/json.ts";
import { StateObservation } from "../../state/portable.ts";
import { TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";
import type { Host } from "../../host.ts";
import type { Context } from "../../runtime/context.ts";

import { Channel, errorValue, type Limits, type Transport, type Wire } from "./channel.ts";
import { RPC_VERSION, STREAM_PULL, validateRequest } from "./protocol.ts";
import { ServerOutput } from "./server-output.ts";

/** Trusted infrastructure supplies the principal and authorization policy; peers cannot choose it. */
export function serve(
  host: Host,
  transport: Transport,
  options: Limits & {
    principal: string;
    allow?: (service: string, key: readonly string[]) => boolean;
  },
): {
  /** Stop the connection and release its remote claims. */
  close(): void;
} {
  type Claim = {
    reference: DynamicReference;
    methods: ReadonlySet<string>;
    detach?: () => void;
    pending?: unknown;
    sending: boolean;
    closed: boolean;
    active: boolean;
    reservations: number;
  };
  type ReservedCall = { receiver: Claim; method: string; arguments: unknown[] };
  type Request = {
    stopped?: TembraError;
    call: ReservedCall | undefined;
    deadline: number | TembraError | undefined;
  };
  const references = new Map<number, Claim>();
  const calls = new Map<number, Context>();
  const requests = new Map<number, Request>();
  let next = 0;
  let pending = 0;
  let pendingReleases = 0;
  let greeted = false;
  const output = new ServerOutput(() => channel);

  /** Reserve the receiver in frame order before waiting for ordinary output. */
  const reserveCall = (payload: Wire["payload"]): ReservedCall | undefined => {
    const receiver = references.get(payload?.reference);
    if (
      !receiver ||
      typeof payload.method !== "string" ||
      !receiver.methods.has(payload.method) ||
      !Array.isArray(payload.arguments) ||
      typeof receiver.reference[payload.method] !== "function"
    )
      return;
    receiver.reservations++;
    return { receiver, method: payload.method, arguments: payload.arguments };
  };

  /** Convert a relative call budget when the frame arrives, before server-side queueing. */
  const callDeadline = (timeout: unknown): Request["deadline"] => {
    if (timeout === undefined || timeout === null) return undefined;
    if (typeof timeout !== "number" || !Number.isSafeInteger(timeout) || timeout < 0)
      return new TembraError(Errors.Invalid.RpcRequest, "Invalid call timeout");
    return performance.now() + timeout;
  };

  /** Resolve the wire deadline against a cancellation recorded before dispatch. */
  const requestCause = ({ stopped, deadline }: Request): TembraError | undefined =>
    stopped ??
    (typeof deadline === "number" && performance.now() >= deadline
      ? new TembraError(Errors.Expired.Deadline)
      : undefined);

  /** Drop a revoked receiver after its last reserved call settles or is discarded. */
  const unreserve = ({ receiver }: ReservedCall) => {
    receiver.reservations--;
    if (receiver.reservations === 0 && receiver.closed) receiver.reference.release();
  };

  /** Revoke the remote claim while keeping its reference alive for reserved calls. */
  const closeClaim = (record: Claim) => {
    record.closed = true;
    record.detach?.();
    if (record.reservations === 0) record.reference.release();
  };

  const pump = (reference: number, record: Claim) => {
    if (record.sending || !record.active || record.closed) return;
    record.sending = true;
    void (async () => {
      while (Object.hasOwn(record, "pending") && !record.closed) {
        const value = record.pending;
        delete record.pending;
        await output.send({ event: RpcEvent.State, payload: { reference, value } });
      }
    })()
      .catch((error) => channel.close(error))
      .finally(() => {
        record.sending = false;
        if (Object.hasOwn(record, "pending")) pump(reference, record);
      });
  };
  const channel = new Channel(
    transport,
    options,
    (message) => {
      validateRequest(message, channel.frameLimit);
      if (message.op === RpcOp.Hello) {
        if (greeted) throw new TembraError(Errors.Invalid.RpcRequest);
        greeted = true;
        channel.limitSending(message.payload.maxFrame);
        void output
          .send(
            {
              event: RpcEvent.Ready,
              payload: {
                version: RPC_VERSION,
                maxPending: channel.maxPending,
                maxFrame: channel.maxFrame,
              },
            },
            () => output.announce(),
            true,
          )
          .catch((error) => channel.close(error));
        return;
      }
      if (!greeted) {
        channel.close(new TembraError(Errors.Invalid.RpcRequest, "An RPC greeting is required"));
        return;
      }
      if (message.op === RpcOp.Cancel) {
        const request = requests.get(message.payload?.id);
        if (request)
          request.stopped = requestCause(request) ?? new TembraError(Errors.Cancelled.Request);
        calls.get(message.payload?.id)?.cancel();
        return;
      }
      // This server publishes neither provisional owners nor byte streams.
      if (message.op === RpcOp.Accept || message.op === STREAM_PULL) return;
      const id = message.id!;
      const release = message.op === RpcOp.Release;
      if (requests.has(id)) throw new TembraError(Errors.Invalid.RpcRequest);
      if ((release ? pendingReleases : pending) >= channel.maxPending)
        throw new TembraError(Errors.Exhausted.PendingRequests);
      if (release) pendingReleases++;
      else pending++;
      const request: Request = {
        call: message.op === RpcOp.Call ? reserveCall(message.payload) : undefined,
        deadline: message.op === RpcOp.Call ? callDeadline(message.payload?.timeoutMs) : undefined,
      };
      requests.set(id, request);
      const execute = async (call: ReservedCall | undefined) => {
        const payload = message.payload;
        const cause = requestCause(request);
        if (cause) throw cause;
        switch (message.op) {
          case RpcOp.Describe:
            return host.installedOrbs().map(({ describe, ...info }) => info);
          case RpcOp.Get: {
            if (
              typeof payload?.service !== "string" ||
              !Array.isArray(payload.key) ||
              !payload.key.every((key: unknown) => typeof key === "string")
            )
              throw new TembraError(Errors.Invalid.Address);
            if (options.allow && !options.allow(payload.service, payload.key))
              throw new TembraError(Errors.Forbidden.Service);
            if (references.size >= channel.maxPending)
              throw new TembraError(Errors.Exhausted.RemoteReferences);
            const reference = await host.get(payload.service as string, payload.key, {
              principal: options.principal,
            });
            if (channel.closed || request.stopped !== undefined) {
              reference.release();
              throw new TembraError(Errors.Gone.Connection);
            }
            const referenceId = ++next;
            const handle = host.session.handles.reference(reference);
            const methods = new Set(handle.methods);
            const object = host.session.objects.get(handle.object);
            const typed = object?.versions.get(object.orb)?.state?.options.schema !== undefined;
            // Checked WIT state uses Number only for WIT floats; custom codecs keep domain values.
            const observation = (value: unknown) =>
              typed && channel.codec === jsonCodec ? new StateObservation(value) : value;
            const record: Claim = {
              reference,
              methods,
              sending: false,
              closed: false,
              active: false,
              reservations: 0,
            };
            references.set(referenceId, record);
            let snapshot: { state?: unknown } = {};
            try {
              if (!("state" in reference)) return { reference: referenceId, methods: [...methods] };
              snapshot = { state: observation(reference.state.value) };
              let initial = true;
              record.detach = reference.state.subscribe((value) => {
                if (initial) {
                  initial = false;
                  return;
                }
                record.pending = observation(value);
                pump(referenceId, record);
              });
            } catch {
              /* State is optional; method-only services remain portable. */
            }
            return { reference: referenceId, methods: [...methods], ...snapshot };
          }
          case RpcOp.Release: {
            const record = references.get(payload?.reference);
            if (record) {
              references.delete(payload.reference);
              closeClaim(record);
            }
            return null;
          }
          case RpcOp.Call: {
            const deadline = request.deadline;
            if (deadline instanceof TembraError) throw deadline;
            if (!call) throw new TembraError(Errors.Forbidden.Method);
            return host.root(
              async (root) => {
                if (channel.closed) throw new TembraError(Errors.Cancelled.Request);
                const cause = requestCause(request);
                if (cause) throw cause;
                const ctx = deadline === undefined ? root : root.withDeadline(deadline);
                calls.set(id, ctx);
                try {
                  return (
                    (await host.session.calls.invokeSettled(
                      call.receiver.reference,
                      call.method,
                      call.arguments,
                      ctx,
                    )) ?? null
                  );
                } finally {
                  calls.delete(id);
                }
              },
              { principal: options.principal },
            );
          }
          default:
            throw new TembraError(Errors.Invalid.RpcOperation);
        }
      };

      /** Dispatch after admission and retain the request slot through reply handoff. */
      const dispatch = () => {
        const call = request.call;
        request.call = undefined;
        const result = execute(call);
        void (call ? result.finally(() => unreserve(call)) : result)
          .then(
            (ok) => ({ ok }),
            (error: unknown) => ({ error: errorValue(error) }),
          )
          .then(async (reply) => {
            // A synchronous transport can deliver the reply and the next request in this turn.
            const returnCredit = () => {
              requests.delete(id);
              if (release) pendingReleases--;
              else pending--;
            };
            await output.send({ id, ...reply }, returnCredit, release);
            if (message.op === RpcOp.Get && "ok" in reply) {
              const reference = (reply.ok as { reference: number }).reference;
              const record = references.get(reference);
              if (record) {
                record.active = true;
                pump(reference, record);
              }
            }
          })
          .catch((error) => channel.close(error));
      };
      if (release) dispatch();
      // Let the reserved lane apply controls delivered in this receive turn.
      else
        queueMicrotask(() => {
          if (!channel.closed) output.admit(dispatch);
        });
    },
    (error) => {
      output.close(error);
      for (const request of requests.values()) {
        if (request.call) unreserve(request.call);
      }
      requests.clear();
      for (const ctx of calls.values()) {
        try {
          ctx.cancel();
        } catch {}
      }
      for (const record of references.values()) closeClaim(record);
      references.clear();
    },
  );
  return {
    /** Stop the transport and release its remote claims. */
    close: () => channel.close(),
  };
}
