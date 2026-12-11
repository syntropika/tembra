import { TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";

interface QueuedRequest {
  frame: Uint8Array;
  stream: boolean;
  start(frame: Uint8Array): void;
}

/** One connection's sending window and FIFO of captured requests that have not entered transport. */
export class RequestWindow {
  readonly #active = new Set<number | symbol>();
  readonly #streams = new Set<number | symbol>();
  #bytes = 0;
  #draining = false;
  readonly #waiting = new Map<symbol, QueuedRequest>();

  /** Fix active request and stream capacity and the shared waiting budgets. */
  constructor(
    private limit: number,
    private readonly maxQueued: number,
    private readonly maxBytes: number,
    private readonly maxStreams = 0,
  ) {
    if (
      !Number.isSafeInteger(maxQueued) ||
      maxQueued < 0 ||
      !Number.isSafeInteger(maxBytes) ||
      maxBytes < 0
    )
      throw new TembraError(
        Errors.Invalid.RpcRequest,
        "RPC queue limits must be nonnegative safe integers",
      );
  }

  /** Adopt the receiving window after its response has been applied to local state. */
  configure(limit: number): void {
    this.limit = limit;
    this.#drain();
  }

  /** Start immediately when capacity is free, otherwise retain the request within both queue budgets. */
  submit(id: symbol, frame: Uint8Array, stream: boolean, start: QueuedRequest["start"]): void {
    if (stream && this.maxStreams === 0) throw new TembraError(Errors.Exhausted.Streams);
    if (this.#active.size < this.limit && this.#canOpen(stream) && this.#next() === undefined) {
      this.#start(id, { frame, stream, start });
      return;
    }
    if (this.#waiting.size >= this.maxQueued)
      throw new TembraError(Errors.Exhausted.PendingRequests);
    if (frame.length > this.maxBytes - this.#bytes)
      throw new TembraError(Errors.Exhausted.FrameSize);
    // Codecs may reuse their output buffer; queued bytes belong to this window.
    this.#waiting.set(id, { frame: new Uint8Array(frame), stream, start });
    this.#bytes += frame.length;
    this.#drain();
  }

  /** Replace the local token after preparation succeeds and before transport can reply. */
  deliver(token: symbol, id: number): void {
    this.#active.delete(token);
    this.#active.add(id);
    if (this.#streams.delete(token)) this.#streams.add(id);
  }

  /** Return request capacity and keep the reservation for a successful stream result. */
  release(id: number | symbol, keepStream = false): void {
    if (typeof id === "symbol" && this.#takeQueued(id)) return;
    if (!keepStream) this.#streams.delete(id);
    if (this.#active.delete(id)) this.#drain();
  }

  /** Return a stream slot only once its producer publishes a terminal frame. */
  finishStream(id: number): void {
    if (this.#streams.delete(id)) this.#drain();
  }

  /** Check additional capacity needed for a stream call. */
  #canOpen(stream: boolean): boolean {
    return !stream || this.#streams.size < this.maxStreams;
  }

  /** Reserve capacity before a synchronous transport can reply. */
  #start(id: symbol, request: QueuedRequest): void {
    this.#active.add(id);
    if (request.stream) this.#streams.add(id);
    request.start(request.frame);
  }

  /** Transfer a queued frame out of the byte budget exactly once. */
  #takeQueued(id: symbol) {
    const queued = this.#waiting.get(id);
    if (!queued) return;
    this.#waiting.delete(id);
    this.#bytes -= queued.frame.length;
    return queued;
  }

  /** Find the oldest eligible request so a full stream window cannot block ordinary calls. */
  #next(): symbol | undefined {
    for (const [id, request] of this.#waiting) {
      if (this.#canOpen(request.stream)) return id;
    }
  }

  /** Send waiting requests, including work queued by a synchronous response handler. */
  #drain(): void {
    if (this.#draining) return;
    this.#draining = true;
    try {
      while (this.#active.size < this.limit) {
        const id = this.#next();
        if (id === undefined) break;
        this.#start(id, this.#takeQueued(id)!);
      }
    } finally {
      this.#draining = false;
    }
  }

  /** Discard unsent frames after their callers have been rejected by connection closure. */
  close(): void {
    this.#waiting.clear();
    this.#active.clear();
    this.#streams.clear();
    this.#bytes = 0;
  }
}
