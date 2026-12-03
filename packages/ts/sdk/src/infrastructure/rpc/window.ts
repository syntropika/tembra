import { TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";

/** One connection's sending window and FIFO of captured requests that have not entered transport. */
export class RequestWindow {
  readonly #active = new Set<number>();
  #bytes = 0;
  #draining = false;
  readonly #waiting = new Map<number, { frame: Uint8Array; start: (frame: Uint8Array) => void }>();

  /** Fix active capacity and the count and byte budgets for requests waiting to enter transport. */
  constructor(
    private limit: number,
    private readonly maxQueued: number,
    private readonly maxBytes: number,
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
  submit(id: number, frame: Uint8Array, start: (frame: Uint8Array) => void): void {
    if (!this.#waiting.size && this.#active.size < this.limit) {
      this.#active.add(id);
      start(frame);
      return;
    }
    if (this.#waiting.size >= this.maxQueued)
      throw new TembraError(Errors.Exhausted.PendingRequests);
    if (frame.length > this.maxBytes - this.#bytes)
      throw new TembraError(Errors.Exhausted.FrameSize);
    // Codecs may reuse their output buffer; queued bytes belong to this window.
    this.#waiting.set(id, { frame: frame.slice(), start });
    this.#bytes += frame.length;
  }

  /** Remove unsent work or return its active slot after a reply or failure known to precede delivery. */
  release(id: number): void {
    if (this.#takeQueued(id)) return;
    if (this.#active.delete(id)) this.#drain();
  }

  /** Transfer a queued frame out of the byte budget exactly once. */
  #takeQueued(id: number) {
    const queued = this.#waiting.get(id);
    if (!queued) return;
    this.#waiting.delete(id);
    this.#bytes -= queued.frame.length;
    return queued;
  }

  /** Send waiting requests in order, including requests queued by a synchronous response handler. */
  #drain(): void {
    if (this.#draining) return;
    this.#draining = true;
    try {
      while (this.#active.size < this.limit && this.#waiting.size) {
        const id = this.#waiting.keys().next().value!;
        const queued = this.#takeQueued(id)!;
        this.#active.add(id);
        queued.start(queued.frame);
      }
    } finally {
      this.#draining = false;
    }
  }

  /** Discard unsent frames after their callers have been rejected by connection closure. */
  close(): void {
    this.#waiting.clear();
    this.#active.clear();
    this.#bytes = 0;
  }
}
