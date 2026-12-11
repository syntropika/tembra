import { checkSignal } from "../../runtime/signals.ts";
import type { DynamicReference } from "../../authoring/types.ts";
import { Status } from "../../bridge/identifiers.ts";
import { RpcEvent, RpcOp } from "../../bridge/protocol.ts";
import { TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";
import type { Context } from "../../runtime/context.ts";

import { Channel, DEFAULT_MAX_FRAME, type Limits, type Transport } from "./channel.ts";
import { RPC_VERSION, STREAM_END } from "./protocol.ts";
import { RemoteStreams } from "./streams.ts";
import { RemoteState } from "./state.ts";
import { RequestWindow } from "./window.ts";
import { bindWitReference } from "../../runtime/wit-client.ts";
import { resourceBackend, resource, type RpcResource } from "./resources.ts";
import type { CapturedInvocation } from "../../runtime/adapters.ts";
import type { AcquisitionOptions } from "../../authoring/types.ts";

/** A lost connection revokes its references. Reconnect by creating a peer and acquiring current state. */
export class RemoteHost {
  readonly channel: Channel;
  /** Resolves after the server announces valid receiving limits; rejects if negotiation fails. */
  readonly ready: Promise<void>;
  #next = 0;
  #pending = new Map<
    number,
    {
      readonly window: RequestWindow;
      started: boolean;
      /** Deliver the response to its pending caller. */
      resolve(value: any): void;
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
    this.#ordinary = new RequestWindow(
      0,
      options.maxQueued ?? 1024,
      options.maxQueuedBytes ?? 8 * maxFrame,
    );
    this.#releases = new RequestWindow(0, Number.MAX_SAFE_INTEGER, maxFrame);
    this.channel = new Channel(
      transport,
      options,
      (message) => {
        if (message.event === RpcEvent.Ready) {
          const window = message.payload;
          if (
            !this.#greeted ||
            this.#ready ||
            message.id !== undefined ||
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
          this.#ordinary.configure(limit);
          this.#releases.configure(limit);
          return;
        }
        if (!this.#ready)
          throw new TembraError(
            Errors.Invalid.RpcFrame,
            "The server must announce its RPC window first",
          );
        if (message.event === STREAM_END) {
          this.#streams.end(message.payload);
          return;
        }
        if (message.event === RpcEvent.State) {
          this.#states.get(message.payload.reference)?.adopt(message.payload.value);
          return;
        }
        const pending = message.id && this.#pending.get(message.id);
        if (!pending || !pending.started) return;
        this.#pending.delete(message.id!);
        if (message.error) pending.reject(new TembraError(message.error));
        else pending.resolve(message.ok);
        pending.window.release(message.id!);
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
        this.#streams.chunk(frame);
      },
    );
    this.#streams = new RemoteStreams(this.channel);
    this.#greeted = true;
    void this.channel
      .send({ op: RpcOp.Hello, payload: { version: RPC_VERSION, maxFrame } })
      .catch((error) => this.channel.close(error));
  }

  /** Correlate one bounded remote request with optional cancellation. */
  request(op: RpcOp, payload: unknown, signal?: AbortSignal): Promise<any> {
    return this.#request(op, payload, signal);
  }

  /** Apply a response before resolving its caller so following frames see acquired state. */
  async #request(
    op: RpcOp,
    payload: unknown,
    signal?: AbortSignal,
    received?: (value: any) => void,
    stream = false,
  ): Promise<any> {
    if (signal) checkSignal(signal);
    if (this.channel.closed) throw new TembraError(Errors.Gone.Connection);
    // Releases use a separate, equally bounded window so ordinary work cannot block cleanup.
    const window = op === RpcOp.Release ? this.#releases : this.#ordinary;
    const resources =
      op === RpcOp.Call &&
      typeof payload === "object" &&
      payload !== null &&
      "capabilities" in payload;
    const id = ++this.#next;
    if (!Number.isSafeInteger(id)) throw new TembraError(Errors.Exhausted.RequestIds);
    let abort: (() => void) | undefined;
    let deliveryStarted = false;
    const result = new Promise((resolve, reject) => {
      const pending = {
        window,
        started: false,
        resolve: (value: any) => {
          try {
            if (stream) {
              resolve(this.#streams.open(id, value, signal));
              return;
            }
            received?.(value);
            if (resources && Array.isArray(value?.owned) && value.owned.length > 0) {
              void this.channel
                .send({ op: RpcOp.Accept, payload: { id } })
                .catch((error) => this.channel.close(error));
            }
            resolve(value);
          } catch (error) {
            if (op === RpcOp.Get) this.#release(value?.reference);
            else if (op === RpcOp.Call) this.channel.close(error);
            reject(error);
          }
        },
        reject,
      };
      this.#pending.set(id, pending);
      abort = () => {
        if (this.#pending.get(id) !== pending) return;
        if (deliveryStarted) {
          this.#pending.set(id, {
            window,
            started: true,
            resolve: (value) => {
              if (op === RpcOp.Get) this.#release(value?.reference);
              else if (resources) this.#releaseResult(value);
            },
            reject: () => {},
          });
        } else {
          this.#pending.delete(id);
          window.release(id);
        }
        reject(signal?.reason ?? new TembraError(Errors.Cancelled.Request));
        if (deliveryStarted)
          void this.channel
            .send({ op: RpcOp.Cancel, payload: { id } })
            .catch((error) => this.channel.close(error));
      };
      signal?.addEventListener("abort", abort, { once: true });
      /** Return only slots whose frame never reached the transport; uncertain writes close the peer. */
      const failed = (error: unknown) => {
        if (deliveryStarted) this.channel.close(error);
        if (this.#pending.get(id) !== pending) return;
        this.#pending.delete(id);
        reject(error);
        window.release(id);
      };
      void (async () => {
        const frame = this.channel.prepare({ id, op, payload });
        // A codec may synchronously cancel while preparing the frame.
        if (signal) checkSignal(signal);
        window.submit(id, frame, (captured) => {
          pending.started = true;
          void this.channel
            .sendPrepared(captured, () => {
              if (signal) checkSignal(signal);
              deliveryStarted = true;
            })
            .catch(failed);
        });
      })().catch(failed);
    });
    try {
      return await result;
    } finally {
      if (abort) signal?.removeEventListener("abort", abort);
    }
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
          const last = arguments_.at(-1) as Context | undefined;
          const signal =
            last && typeof last.check === "function" && "signal" in last
              ? (arguments_.pop() as Context).signal
              : undefined;
          return this.request(
            RpcOp.Call,
            { reference: id, method: property, arguments: arguments_ },
            signal,
          );
        };
      },
    }) as DynamicReference;
    bindWitReference(reference, (schema) =>
      resourceBackend(
        {
          identity: this,
          reference: id,
          resources: acquired.resources as unknown,
          signature: acquired.signature as unknown,
          check,
          request: async (payload, _capture: CapturedInvocation, received, signal, stream) =>
            this.#request(RpcOp.Call, payload, signal, received, stream),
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
