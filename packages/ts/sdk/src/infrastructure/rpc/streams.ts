import { RpcOp } from "../../bridge/protocol.ts";
import { isDescriptor, TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";
import type { Channel } from "./channel.ts";
import { CHUNK_HEADER, MAX_CHUNK_FRAME, STREAM_PULL } from "./protocol.ts";

/** Route one bounded read at a time for each delivered stream. */
export class RemoteStreams {
  readonly #open = new Map<number, RemoteByteStream>();

  /** Share the existing connection, frame negotiation and cancellation operation. */
  constructor(private readonly channel: Channel) {}

  /** Check even a cancelled call's initial result before waiting for its terminal frame. */
  validateHead(id: number, head: unknown): number {
    if (
      typeof head !== "object" ||
      head === null ||
      Object.keys(head).length !== 1 ||
      !("stream" in head) ||
      head.stream !== id
    )
      throw new TembraError(Errors.Invalid.RpcFrame);
    const bytes = Math.min(this.channel.frameLimit, MAX_CHUNK_FRAME) - CHUNK_HEADER;
    if (bytes <= 0) throw new TembraError(Errors.Invalid.RpcFrame);
    return bytes;
  }

  /** Register the end before the call's request slot is returned to the queue. */
  open(id: number, head: unknown, signal?: AbortSignal): AsyncIterableIterator<Uint8Array> {
    const bytes = this.validateHead(id, head);
    const stream = new RemoteByteStream(
      bytes,
      () => this.#send(STREAM_PULL, { id, bytes }),
      () => {
        this.#open.delete(id);
      },
      () => this.#send(RpcOp.Cancel, { id }),
      signal,
    );
    this.#open.set(id, stream);
    stream.attach();
    return stream;
  }

  /** Deliver raw bytes only against a live grant. Cancelled IDs may have in-flight frames. */
  chunk(frame: Uint8Array, checkOrder: (id: number) => void): void {
    if (
      frame.length <= CHUNK_HEADER ||
      frame.length > Math.min(this.channel.frameLimit, MAX_CHUNK_FRAME)
    )
      throw new TembraError(Errors.Invalid.RpcFrame);
    const id = Number(
      new DataView(frame.buffer, frame.byteOffset, CHUNK_HEADER).getBigUint64(1, true),
    );
    if (!Number.isSafeInteger(id) || id <= 0) throw new TembraError(Errors.Invalid.RpcFrame);
    checkOrder(id);
    const stream = this.#open.get(id);
    if (stream) stream.chunk(frame.subarray(CHUNK_HEADER));
  }

  /** Preserve the terminal outcome and identify the reservation the producer has returned. */
  end(payload: unknown, checkOrder: (id: number) => void): number {
    if (
      typeof payload !== "object" ||
      payload === null ||
      !("id" in payload) ||
      typeof payload.id !== "number" ||
      !Number.isSafeInteger(payload.id) ||
      payload.id <= 0
    )
      throw new TembraError(Errors.Invalid.RpcFrame);
    checkOrder(payload.id);
    const error = "error" in payload ? payload.error : undefined;
    if (error !== undefined && !isDescriptor(error)) throw new TembraError(Errors.Invalid.RpcFrame);
    this.#open.get(payload.id)?.finish(error === undefined ? undefined : new TembraError(error));
    return payload.id;
  }

  /** Reject pending reads and detach all stream cancellation listeners. */
  close(error: unknown): void {
    for (const stream of this.#open.values()) stream.finish(error);
  }

  /** Control traffic bypasses requests, and uncertain delivery closes the connection. */
  #send(op: typeof STREAM_PULL | typeof RpcOp.Cancel, payload: unknown): void {
    void this.channel.sendControl({ op, payload }).catch((error) => this.channel.close(error));
  }
}

class RemoteByteStream implements AsyncIterableIterator<Uint8Array> {
  #pending:
    | {
        resolve(value: IteratorResult<Uint8Array>): void;
        reject(error: unknown): void;
      }
    | undefined;
  #ended = false;
  #error: { cause: unknown } | undefined;

  /** Hold demand and terminal state without buffering unread bytes. */
  constructor(
    private readonly bytes: number,
    private readonly pull: () => void,
    private readonly detach: () => void,
    private readonly cancel: () => void,
    private readonly signal?: AbortSignal,
  ) {}

  /** Keep cancellation attached after the call has delivered its result. */
  attach(): void {
    if (this.signal?.aborted) this.#abort();
    else this.signal?.addEventListener("abort", this.#abort, { once: true });
  }

  /** Grant exactly one chunk in response to an application read. */
  next(): Promise<IteratorResult<Uint8Array>> {
    if (this.#error) {
      const { cause } = this.#error;
      this.#error = undefined;
      return Promise.reject(cause);
    }
    if (this.#ended) return Promise.resolve({ done: true, value: undefined });
    if (this.#pending)
      return Promise.reject(
        new TembraError(Errors.Invalid.RpcRequest, "A stream read is already pending"),
      );
    return new Promise((resolve, reject) => {
      this.#pending = { resolve, reject };
      this.pull();
    });
  }

  /** Stop the producer on iterator disposal or on an early exit from a loop. */
  async return(): Promise<IteratorResult<Uint8Array>> {
    if (!this.#ended) {
      this.finish();
      this.cancel();
    }
    this.#error = undefined;
    return { done: true, value: undefined };
  }

  /** Expose the linear stream to for-await consumers. */
  [Symbol.asyncIterator](): AsyncIterableIterator<Uint8Array> {
    return this;
  }

  /** Deliver the next chunk and return its grant to the consumer. */
  chunk(bytes: Uint8Array): void {
    const pending = this.#pending;
    if (!pending || bytes.byteLength > this.bytes) throw new TembraError(Errors.Invalid.RpcFrame);
    this.#pending = undefined;
    pending.resolve({ done: false, value: new Uint8Array(bytes) });
  }

  /** Release registration before waking a caller with EOF or a failure. */
  finish(error?: unknown): void {
    if (this.#ended) return;
    this.#ended = true;
    const pending = this.#pending;
    this.#pending = undefined;
    this.signal?.removeEventListener("abort", this.#abort);
    this.detach();
    if (error !== undefined) {
      if (pending) pending.reject(error);
      else this.#error = { cause: error };
    } else pending?.resolve({ done: true, value: undefined });
  }

  /** Finish a consumer abort even if the producer is still settling. */
  #abort = () => {
    this.finish(this.signal?.reason ?? new TembraError(Errors.Cancelled.Request));
    this.cancel();
  };
}
