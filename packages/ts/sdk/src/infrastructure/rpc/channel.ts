import { Code } from "../../bridge/identifiers.ts";
import { RpcEvent, RpcOp } from "../../bridge/protocol.ts";
import type { Codec } from "../../codecs/json.ts";
import { jsonCodec } from "../../codecs/json.ts";
import { failure, TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";

import { CHUNK_TAG, type STREAM_END, type STREAM_PULL } from "./protocol.ts";

export const DEFAULT_MAX_FRAME = 1024 * 1024;

/** Adapters for WebSocket, MessagePort, or an application channel implement this byte boundary. */
export interface Transport {
  /** Send one encoded frame through the application transport. */
  send(frame: Uint8Array): void | Promise<void>;
  /** Register frame and connection callbacks until detached. */
  listen(receive: (frame: Uint8Array) => void, closed: (error?: unknown) => void): () => void;
  /**
   * Close after channel listeners detach, handling or ignoring the supplied terminal cause.
   * Wrap platform methods; do not forward this cause to WebSocket.close(code), destroy(error), or end.
   */
  close(cause?: unknown): void;
}
export interface Limits {
  codec?: Codec;
  maxFrame?: number;
  maxPending?: number;
  /** Maximum pending or open byte streams on a client (default 32; zero refuses all stream calls). */
  maxStreams?: number;
  /** Maximum ordinary requests, including stream calls, waiting in the client (default 1,024). */
  maxQueued?: number;
  /** Maximum encoded bytes waiting in the client (default eight times maxFrame). */
  maxQueuedBytes?: number;
  onError?: (error: unknown) => void;
}
export interface Wire {
  id?: number;
  op?: RpcOp | typeof STREAM_PULL;
  payload?: any;
  ok?: any;
  error?: { code: Code; reason: string; message: string };
  event?: RpcEvent | typeof STREAM_END;
}
/** Produce the portable fields of a structured error. */
export function errorValue(error: unknown) {
  const value = failure(error);
  return { code: value.code, reason: value.reason, message: value.message };
}

export class Channel {
  readonly codec: Codec;
  readonly maxFrame: number;
  readonly maxPending: number;
  closed = false;
  #sendLimit: number;
  #detach: () => void;

  /** Attach the transport with frame limits and the chosen codec. */
  constructor(
    readonly transport: Transport,
    readonly options: Limits,
    receive: (message: Wire) => void,
    readonly ended: (error: unknown) => void,
    chunk?: (frame: Uint8Array) => void,
  ) {
    this.codec = options.codec ?? jsonCodec;
    this.maxFrame = options.maxFrame ?? DEFAULT_MAX_FRAME;
    this.maxPending = options.maxPending ?? 128;
    this.#sendLimit = this.maxFrame;
    if (
      !Number.isSafeInteger(this.maxPending) ||
      this.maxPending <= 0 ||
      !Number.isSafeInteger(this.maxFrame) ||
      this.maxFrame <= 0
    )
      throw new TembraError(Errors.Invalid.RpcRequest, "RPC limits must be positive safe integers");
    this.#detach = transport.listen(
      (frame) => {
        if (this.closed) return;
        try {
          if (frame.length > this.#sendLimit) throw new TembraError(Errors.Exhausted.FrameSize);
          if (frame[0] === CHUNK_TAG) {
            if (!chunk) throw new TembraError(Errors.Invalid.RpcFrame);
            chunk(frame);
            return;
          }
          const message = this.codec.deserialize(frame);
          if (!message || typeof message !== "object" || Array.isArray(message))
            throw new TembraError(Errors.Invalid.RpcFrame);
          receive(message);
        } catch (error) {
          this.report(error);
          this.close(error);
        }
      },
      (error) => this.close(error),
    );
    if (this.closed) {
      try {
        this.#detach();
      } catch (error) {
        this.report(error);
      }
    }
  }

  /** Report adapter failures without letting a reporter prevent connection cleanup. */
  report(error: unknown): void {
    try {
      this.options.onError?.(error);
    } catch {}
  }

  /** Respect the peer's advertised frame size without changing the incoming frame limit. */
  limitSending(maxFrame: number): void {
    this.#sendLimit = Math.min(this.maxFrame, maxFrame);
  }

  /** Read the negotiated frame limit in both directions. */
  get frameLimit(): number {
    return this.#sendLimit;
  }

  /** Capture encoded bytes before a request waits, so later mutations cannot change its arguments. */
  prepare(message: Wire): Uint8Array {
    if (this.closed) throw new TembraError(Errors.Gone.Connection);
    const frame = this.codec.serialize(message);
    if (frame.length > this.#sendLimit) throw new TembraError(Errors.Exhausted.FrameSize);
    if (frame[0] === CHUNK_TAG) throw new TembraError(Errors.Invalid.RpcFrame);
    return frame;
  }

  /** Recheck a captured frame against any limit learned while it waited, then enter the transport. */
  async sendPrepared(frame: Uint8Array, beforeDelivery?: () => void): Promise<void> {
    if (this.closed) throw new TembraError(Errors.Gone.Connection);
    if (frame.length > this.#sendLimit) throw new TembraError(Errors.Exhausted.FrameSize);
    beforeDelivery?.();
    await this.transport.send(frame);
  }

  /** Encode and size-check before invoking the delivery guard and entering the transport. */
  async send(message: Wire, beforeDelivery?: () => void): Promise<void> {
    await this.sendPrepared(this.prepare(message), beforeDelivery);
  }

  /** Detach the transport and reject connection work once. */
  close(error: unknown = new TembraError(Errors.Gone.Connection)): void {
    if (this.closed) return;
    this.closed = true;
    try {
      this.#detach?.();
    } catch (detachError) {
      this.report(detachError);
    }
    try {
      this.transport.close(error);
    } catch (closeError) {
      this.report(closeError);
    } finally {
      this.ended(error);
    }
  }
}
