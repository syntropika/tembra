import { checkSignal } from "../../runtime/signals.ts";
import type { DynamicReference } from "../../authoring/types.ts";
import { Status } from "../../bridge/identifiers.ts";
import { RpcEvent, RpcOp } from "../../bridge/protocol.ts";
import { isDescriptor, TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";
import { isContext } from "../../runtime/context.ts";
import { atDeadline, interruption } from "../../runtime/deadlines.ts";
import { bindReadiness } from "../../runtime/readiness.ts";

import { Channel, DEFAULT_MAX_FRAME, type Limits, type Transport, type Wire } from "./channel.ts";
import { RPC_VERSION, STREAM_END } from "./protocol.ts";
import { RemoteStreams } from "./streams.ts";
import { RemoteState } from "./state.ts";
import { RequestWindow } from "./window.ts";
import { bindWitReference } from "../../runtime/wit-client.ts";
import { resourceBackend, resource, type RpcResource } from "./resources.ts";
import type { CapturedInvocation } from "../../runtime/adapters.ts";
import type { AcquisitionOptions } from "../../authoring/types.ts";

/** Encode the remaining budget without changing the caller's payload. */
function timedPayload(payload: unknown, deadline: number | undefined): unknown {
  if (deadline === undefined) return payload;
  const remaining = Math.floor(deadline - performance.now());
  return {
    ...(payload as object),
    timeoutMs: Math.max(0, Math.min(Number.MAX_SAFE_INTEGER, remaining)),
  };
}

/** A lost connection revokes its references. Reconnect by creating a peer and acquiring current state. */
export class RemoteHost {
  readonly channel: Channel;
  /** Resolves after the server announces valid receiving limits; rejects if negotiation fails. */
  readonly ready: Promise<void>;
  #next = 0;
  #pending = new Map<
    number | symbol,
    {
      readonly window: RequestWindow;
      /** Deliver the response to its pending caller. */
      resolve(id: number, value: any): void;
      /** Reject the caller when its request or connection fails. */
      reject(error: unknown): void;
    }
  >();
  #states = new Map<number, RemoteState>();
  readonly #ordinary: RequestWindow;
  readonly #releases: RequestWindow;
  #ready = false;
  #greeted = false;
  readonly #streams: RemoteStreams;

  /** Attach response routing and revoke state on disconnect. */
  constructor(transport: Transport, options: Limits = {}) {
    let ready!: () => void;
    let failed!: (error: unknown) => void;
    this.ready = new Promise((resolve, reject) => {
      ready = resolve;
      failed = reject;
    });
    // Callers can issue requests immediately; they need not observe readiness separately.
    void this.ready.catch(() => {});
    const maxFrame = options.maxFrame ?? DEFAULT_MAX_FRAME;
    const maxStreams = options.maxStreams ?? 32;
    if (!Number.isSafeInteger(maxStreams) || maxStreams < 0)
      throw new TembraError(
        Errors.Invalid.RpcRequest,
        "The stream limit must be a nonnegative safe integer",
      );
    this.#ordinary = new RequestWindow(
      0,
      options.maxQueued ?? 1024,
      options.maxQueuedBytes ?? 8 * maxFrame,
      maxStreams,
    );
    this.#releases = new RequestWindow(0, Number.MAX_SAFE_INTEGER, maxFrame, 0, true);
    this.channel = new Channel(
      transport,
      { ...options, maxPending: options.maxPending ?? 64 },
      (message) => {
        const hasEvent = Object.hasOwn(message, "event");
        const event = hasEvent ? message.event : undefined;
        if (hasEvent && ["id", "op", "ok", "error"].some((key) => Object.hasOwn(message, key)))
          throw new TembraError(Errors.Invalid.RpcFrame);
        if (event === RpcEvent.Ready) {
          const window = message.payload;
          if (
            !this.#greeted ||
            this.#ready ||
            !window ||
            window.version !== RPC_VERSION ||
            !Number.isSafeInteger(window.maxPending) ||
            window.maxPending <= 0 ||
            !Number.isSafeInteger(window.maxFrame) ||
            window.maxFrame <= 0
          )
            throw new TembraError(Errors.Invalid.RpcFrame);
          this.#ready = true;
          this.channel.limitSending(window.maxFrame);
          ready();
          const limit = Math.min(this.channel.maxPending, window.maxPending);
          const refuse = (token: symbol) => {
            const pending = this.#pending.get(token);
            this.#pending.delete(token);
            pending?.reject(new TembraError(Errors.Exhausted.FrameSize));
          };
          this.#releases.configure(limit, this.channel.frameLimit, refuse);
          this.#ordinary.configure(limit, this.channel.frameLimit, refuse);
          return;
        }
        if (!this.#ready)
          throw new TembraError(
            Errors.Invalid.RpcFrame,
            "The server must announce its RPC window first",
          );
        if (event === STREAM_END) {
          const id = this.#streams.end(message.payload, this.#checkStreamOrder);
          this.#ordinary.finishStream(id);
          return;
        }
        if (event === RpcEvent.State) {
          const state = message.payload;
          if (
            !Number.isSafeInteger(state?.reference) ||
            state.reference <= 0 ||
            !Object.hasOwn(state, "value")
          )
            throw new TembraError(Errors.Invalid.RpcFrame);
          this.#states.get(state.reference)?.adopt(state.value);
          return;
        }
        const { id, ok } = message;
        const success = Object.hasOwn(message, "ok");
        const failure = Object.hasOwn(message, "error");
        const error = failure ? message.error : undefined;
        if (
          hasEvent ||
          !Object.hasOwn(message, "id") ||
          id === undefined ||
          !Number.isSafeInteger(id) ||
          id <= 0 ||
          Object.hasOwn(message, "op") ||
          Object.hasOwn(message, "payload") ||
          success === failure ||
          (failure && !isDescriptor(error))
        )
          throw new TembraError(Errors.Invalid.RpcFrame);
        const pending = this.#pending.get(id);
        if (!pending) return;
        this.#pending.delete(id);
        if (error) pending.reject(new TembraError(error));
        else pending.resolve(id, ok);
        pending.window.release(id, success);
      },
      (error) => {
        failed(error);
        for (const pending of this.#pending.values()) pending.reject(error);
        this.#pending.clear();
        this.#ordinary.close();
        this.#releases.close();
        for (const state of this.#states.values()) state.close();
        this.#states.clear();
        this.#streams?.close(error);
      },
      (frame) => {
        if (!this.#ready) throw new TembraError(Errors.Invalid.RpcFrame);
        this.#streams.chunk(frame, this.#checkStreamOrder);
      },
    );
    this.#streams = new RemoteStreams(this.channel);
    this.#greeted = true;
    void this.channel
      .sendControl({ op: RpcOp.Hello, payload: { version: RPC_VERSION, maxFrame } })
      .catch((error) => this.channel.close(error));
  }

  /** Reject stream frames for calls that have not yet received their initial reply. */
  #checkStreamOrder = (id: number): void => {
    if (this.#pending.has(id))
      throw new TembraError(Errors.Invalid.RpcFrame, "A stream frame preceded its initial result");
  };

  /** Correlate one bounded remote request with optional cancellation. */
  request(op: RpcOp, payload: unknown, signal?: AbortSignal): Promise<any> {
    if (op !== RpcOp.Describe && op !== RpcOp.Get && op !== RpcOp.Call && op !== RpcOp.Release)
      return Promise.reject(
        new TembraError(Errors.Invalid.RpcRequest, "Invalid RPC data operation"),
      );
    return this.#request(op, payload, signal);
  }

  /** Apply a response before resolving its caller so following frames see acquired state. */
  async #request(
    op: RpcOp,
    payload: unknown,
    signal?: AbortSignal,
    received?: (value: any) => void,
    stream = false,
    deadline?: number,
  ): Promise<any> {
    const check = () => {
      if (deadline === undefined && signal) return checkSignal(signal);
      const cause = interruption(signal, deadline);
      if (cause !== undefined) throw cause;
    };
    check();
    if (this.channel.closed) throw new TembraError(Errors.Gone.Connection);
    const release = op === RpcOp.Release;
    const window = release ? this.#releases : this.#ordinary;
    const resources =
      op === RpcOp.Call &&
      typeof payload === "object" &&
      payload !== null &&
      "capabilities" in payload;
    const token = Symbol();
    let key: number | symbol = token;
    let abort: (() => void) | undefined;
    let stop: (() => void) | undefined;
    /** Reclaim a result whose caller stopped waiting after delivery. */
    const discard = (id: number, value: any) => {
      if (stream) this.#streams.validateHead(id, value);
      else if (op === RpcOp.Get) this.#release(value?.reference);
      else if (resources) this.#releaseResult(value);
    };
    /** Cancel delivered work through the transport's reserved control credit. */
    const cancel = (id: number) => {
      void this.channel
        .sendControl({ op: RpcOp.Cancel, payload: { id } })
        .catch((error) => this.channel.close(error));
    };
    const result = new Promise((resolve, reject) => {
      const pending = {
        window,
        resolve: (id: number, value: any) => {
          try {
            const cause = deadline === undefined ? undefined : interruption(signal, deadline);
            if (cause !== undefined) {
              cancel(id);
              discard(id, value);
              reject(cause);
              return;
            }
            if (stream) {
              resolve(this.#streams.open(id, value, signal));
              return;
            }
            received?.(value);
            if (resources && Array.isArray(value?.owned) && value.owned.length > 0) {
              void this.channel
                .sendControl({ op: RpcOp.Accept, payload: { id } })
                .catch((error) => this.channel.close(error));
            }
            resolve(value);
          } catch (error) {
            if (op === RpcOp.Get) this.#release(value?.reference);
            else if (op === RpcOp.Call) this.channel.close(error);
            reject(error);
          }
        },
        reject: (error: unknown) =>
          reject(deadline === undefined ? error : (interruption(signal, deadline) ?? error)),
      };
      this.#pending.set(token, pending);
      abort = () => {
        if (this.#pending.get(key) !== pending) return;
        if (typeof key === "number") {
          const id = key;
          this.#pending.set(id, {
            window,
            resolve: discard,
            reject: () => {},
          });
        } else {
          this.#pending.delete(token);
          window.release(token);
        }
        const cause = deadline === undefined ? signal?.reason : interruption(signal, deadline);
        if (typeof key === "number") cancel(key);
        reject(cause ?? new TembraError(Errors.Cancelled.Request));
      };
      signal?.addEventListener("abort", abort, { once: true });
      if (deadline !== undefined) stop = atDeadline(deadline, abort);
      /** Return only slots whose frame never reached the transport; uncertain writes close the peer. */
      const failed = (error: unknown) => {
        if (typeof key === "number") this.channel.close(error);
        if (this.#pending.get(key) !== pending) return;
        this.#pending.delete(key);
        reject(error);
        window.release(key);
      };
      void (async () => {
        const provisional = this.#nextId();
        const request = { id: provisional, op, payload: timedPayload(payload, deadline) };
        const frame = this.channel.prepare(request);
        // A codec may synchronously cancel while preparing the frame.
        check();
        window.submit(token, frame, stream, (captured) => {
          try {
            const { id, frame } = this.#bindRequestId(provisional, captured, deadline);
            const write = this.channel.writePrepared(
              frame,
              () => {
                check();
                this.#next = id;
                key = id;
                window.deliver(token, id);
                this.#pending.delete(token);
                this.#pending.set(id, pending);
              },
              release,
            );
            return write && Promise.resolve(write).catch(failed);
          } catch (error) {
            failed(error);
          }
        });
      })().catch(failed);
    });
    try {
      return await result;
    } finally {
      if (abort) signal?.removeEventListener("abort", abort);
      stop?.();
    }
  }

  /** Peek at the next protocol ID without spending it on unsent work. */
  #nextId(): number {
    const id = this.#next + 1;
    if (!Number.isSafeInteger(id)) throw new TembraError(Errors.Exhausted.RequestIds);
    return id;
  }

  /** Rebind captured bytes and spend time queued before taking ordinary write credit. */
  #bindRequestId(provisional: number, frame: Uint8Array, deadline?: number) {
    let id = this.#nextId();
    if (id !== provisional || deadline !== undefined) {
      const captured = this.channel.codec.deserialize(frame) as Wire;
      // A custom codec can reenter the client while it decodes or encodes.
      do {
        id = this.#nextId();
        frame = this.channel.prepare({
          ...captured,
          id,
          payload: timedPayload(captured.payload, deadline),
        });
      } while (id !== this.#nextId());
    }
    return { id, frame };
  }

  /** Release a service reference, including late or unusable acquisitions, within its reserved budget. */
  #release(reference: unknown): void {
    if (!Number.isSafeInteger(reference) || (reference as number) <= 0 || this.channel.closed)
      return;
    void this.request(RpcOp.Release, { reference }).catch((error) => this.channel.close(error));
  }

  /** Close a late resource result that its cancelled caller can no longer accept. */
  #releaseResult(value: unknown): void {
    try {
      if (
        typeof value === "object" &&
        value !== null &&
        "owned" in value &&
        Array.isArray(value.owned)
      )
        for (const item of value.owned) this.#releaseResource(resource(item));
    } catch (error) {
      this.channel.close(error);
    }
  }

  /** Release one checked resource through the same RPC claim operation as service references. */
  #releaseResource(item: RpcResource): void {
    if (this.channel.closed) return;
    void this.request(RpcOp.Release, { reference: item.reference, resource: item }).catch((error) =>
      this.channel.close(error),
    );
  }

  /** Request remote orb metadata without service activation. */
  installedOrbs(): Promise<unknown> {
    return this.request(RpcOp.Describe, null);
  }

  /** Acquire a remote reference and its current state snapshot. */
  async get(
    service: string,
    key: string | readonly string[],
    options: AcquisitionOptions & { signal?: AbortSignal } = {},
  ): Promise<DynamicReference> {
    let released = false;
    const check = () => {
      if (released) throw new TembraError(Errors.Released.Reference);
      if (this.channel.closed) throw new TembraError(Errors.Gone.Connection);
    };
    let state: RemoteState | undefined;
    const acquired = await this.#request(
      RpcOp.Get,
      { service, key: typeof key === "string" ? [key] : key, resources: 1 },
      options.signal,
      (value) => {
        if (
          !value ||
          !Number.isSafeInteger(value.reference) ||
          value.reference <= 0 ||
          !Array.isArray(value.methods) ||
          !value.methods.every((method: unknown) => typeof method === "string")
        )
          throw new TembraError(Errors.Invalid.RpcFrame);
        if (Object.hasOwn(value, "state")) {
          state = new RemoteState(value.state, check, (error) => this.channel.report(error));
          this.#states.set(value.reference, state);
        }
      },
    );
    const id = acquired.reference as number;
    const target = {
      ready: Promise.resolve(),
      /** Read connection-aware status without sending a request. */
      get status() {
        return released ? Status.Released : peer.channel.closed ? Status.Gone : Status.Live;
      },
      /** Read the local mirror while the remote reference remains valid. */
      get state() {
        check();
        if (!state) throw new TembraError(Errors.Invalid.State);
        return state;
      },
      /** Release the remote claim once and stop retaining its state. */
      release: () => {
        if (released) return;
        released = true;
        state?.close();
        this.#states.delete(id);
        this.#release(id);
      },
      /** Reject opaque resources that cannot cross the transport. */
      opaque() {
        throw new TembraError(
          Errors.Unsupported.RemoteOpaque,
          "Opaque resources are local to their language environment",
        );
      },
    };
    const peer = this;
    const reference = new Proxy(target, {
      /** Report whether the server supplied observable state when the reference was acquired. */
      has: (target, property) =>
        property === "state" ? state !== undefined : Reflect.has(target, property),
      /** Expose only methods included in the acquired remote contract. */
      get: (target, property, receiver) => {
        if (property === "then") return undefined;
        if (Object.hasOwn(target, property)) return Reflect.get(target, property, receiver);
        if (typeof property !== "string" || !acquired.methods.includes(property)) return undefined;
        return async (...arguments_: unknown[]) => {
          check();
          const last = arguments_.at(-1);
          const context = isContext(last) ? last : undefined;
          if (context) arguments_.pop();
          context?.check();
          return this.#request(
            RpcOp.Call,
            { reference: id, method: property, arguments: arguments_ },
            context?.signal,
            undefined,
            false,
            context?.deadline(),
          );
        };
      },
    }) as DynamicReference;
    bindReadiness(reference, async (context) => {
      if (!isContext(context)) throw new TembraError(Errors.Forbidden.Context);
      context.check();
      check();
    });
    bindWitReference(reference, (schema) =>
      resourceBackend(
        {
          identity: this,
          reference: id,
          resources: acquired.resources as unknown,
          signature: acquired.signature as unknown,
          check,
          request: async (payload, _capture: CapturedInvocation, received, context, stream) =>
            this.#request(
              RpcOp.Call,
              payload,
              context?.signal,
              received,
              stream,
              context?.deadline(),
            ),
          release: (item) => this.#releaseResource(item),
        },
        schema,
      ),
    );
    return reference;
  }

  /** Close the connection and reject pending requests. */
  close(): void {
    this.channel.close();
  }
}
