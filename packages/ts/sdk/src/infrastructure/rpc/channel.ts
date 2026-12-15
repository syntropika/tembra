import { Code } from "../../bridge/identifiers.ts";
import { RpcEvent, RpcOp } from "../../bridge/protocol.ts";
import type { Codec } from "../../codecs/json.ts";
import { jsonCodec } from "../../codecs/json.ts";
import { failure, TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";

import { CHUNK_TAG, type STREAM_END, type STREAM_PULL } from "./protocol.ts";

export const DEFAULT_MAX_FRAME = 1024 * 1024;
export const CONTROL_WRITES = 16;

/** Adapters for WebSocket, MessagePort, or an application channel implement this byte boundary. */
export interface Transport {
  /** Accept an encoded frame in order and settle once its write capacity is free. */
  send(frame: Uint8Array): void | Promise<void>;
  /**
   * Wait for ordinary output capacity before the server admits work or attempts a write.
   * Return void if capacity is available. Settle outstanding waits when the transport closes.
   * A buffered send must also wait for capacity for the entire frame.
   */
  waitForCapacity?(): void | Promise<void>;
  /**
   * Send using independently reserved output capacity, preserving frame submission order.
   * If omitted, send must also accept control frames during ordinary saturation.
   */
  sendControl?(frame: Uint8Array): void | Promise<void>;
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
  /** Maximum active ordinary requests (default 64 for clients and 128 for servers). */
  maxPending?: number;
  /** Maximum pending or open byte streams on a client (default 32; zero refuses all stream calls). */
  maxStreams?: number;
  /** Maximum ordinary requests admitted to the client queue (default 1,024). */
  maxQueued?: number;
  /** Client queue byte budget (default eight times maxFrame). An empty queue can admit one larger frame. */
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
/** Capture arguments before queueing a request whose wire fields will change. */
export function capture(channel: Channel, message: Wire): Uint8Array {
  if (channel.closed) throw new TembraError(Errors.Gone.Connection);
  const frame = channel.codec.serialize(message);
  if (frame[0] === CHUNK_TAG) throw new TembraError(Errors.Invalid.RpcFrame);
  // A custom codec can reuse its output buffer while a frame waits or is being written.
  return channel.codec === jsonCodec ? frame : new Uint8Array(frame);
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
  #controlWrites = 0;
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
          let message: unknown;
          try {
            message = this.codec.deserialize(frame);
          } catch (error) {
            throw error instanceof TembraError ? error : new TembraError(Errors.Invalid.RpcFrame);
          }
          if (!message || typeof message !== "object" || Array.isArray(message))
            throw new TembraError(Errors.Invalid.RpcFrame);
          receive(message as Wire);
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

  /** Encode and validate a frame whose wire fields are final. */
  prepare(message: Wire): Uint8Array {
    const frame = capture(this, message);
    if (frame.length > this.#sendLimit) throw new TembraError(Errors.Exhausted.FrameSize);
    return frame;
  }

  /** Recheck a captured frame and use the selected output capacity through write settlement. */
  writePrepared(
    frame: Uint8Array,
    beforeDelivery?: () => void,
    control = false,
  ): void | Promise<void> {
    if (this.closed) throw new TembraError(Errors.Gone.Connection);
    if (frame.length > this.#sendLimit) throw new TembraError(Errors.Exhausted.FrameSize);
    if (!control) {
      beforeDelivery?.();
      return this.transport.send(frame);
    }
    if (this.#controlWrites >= CONTROL_WRITES) {
      const error = new TembraError(
        Errors.Exhausted.PendingRequests,
        "Control write reserve is full",
      );
      this.close(error);
      throw error;
    }
    this.#controlWrites++;
    try {
      beforeDelivery?.();
      const write = (this.transport.sendControl ?? this.transport.send).call(this.transport, frame);
      if (write) {
        return Promise.resolve(write).finally(() => {
          this.#controlWrites--;
        });
      }
    } catch (error) {
      this.#controlWrites--;
      throw error;
    }
    this.#controlWrites--;
  }

  /** Recheck a captured frame before writing through ordinary transport capacity. */
  async sendPrepared(frame: Uint8Array, beforeDelivery?: () => void): Promise<void> {
    await this.writePrepared(frame, beforeDelivery);
  }

  /** Encode and size-check before entering ordinary transport capacity. */
  async send(message: Wire, beforeDelivery?: () => void): Promise<void> {
    await this.sendPrepared(this.prepare(message), beforeDelivery);
  }

  /** Send negotiation and one-way control independently of ordinary writes. */
  async sendControl(message: Wire): Promise<void> {
    await this.writePrepared(this.prepare(message), undefined, true);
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
