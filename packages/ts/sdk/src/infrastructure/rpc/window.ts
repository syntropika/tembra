import { TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";
import { CONTROL_WRITES } from "./channel.ts";

interface Submission {
  frame: Uint8Array;
  stream: boolean;
  start(frame: Uint8Array): void | Promise<void>;
}

/** One connection's request and write credit, with a FIFO for unsent work. */
export class RequestWindow {
  readonly #active = new Set<number | symbol>();
  readonly #streams = new Set<number | symbol>();
  readonly #waiting = new Map<symbol, Submission>();
  readonly #blocked = new Map<symbol, Submission>();
  #bytes = 0;
  #writes = 0;
  #draining = false;

  /** Fix active request and stream capacity and the shared waiting budgets. */
  constructor(
    private limit: number,
    private readonly maxQueued: number,
    private readonly maxBytes: number,
    private readonly maxStreams = 0,
    private readonly control = false,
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

  /** Refuse frames captured before negotiation before offering any request credit. */
  configure(limit: number, maxFrame: number, refuse: (id: symbol) => void): void {
    for (const [id, { frame }] of this.#waiting) {
      if (frame.length <= maxFrame) continue;
      this.#takeQueued(id);
      refuse(id);
    }
    for (const [id, { frame }] of this.#blocked) {
      if (frame.length <= maxFrame) continue;
      this.#blocked.delete(id);
      refuse(id);
    }
    this.limit = limit;
    this.#drain();
  }

  /** Capture the submission and wait for request or queue credit. */
  submit(id: symbol, frame: Uint8Array, stream: boolean, start: Submission["start"]): void {
    if (stream && this.maxStreams === 0) throw new TembraError(Errors.Exhausted.Streams);
    const submission = { frame, stream, start };
    if (this.control) {
      const canWrite =
        this.#active.size + this.#waiting.size < this.limit &&
        this.#writes + this.#waiting.size < this.#writeLimit();
      if (!canWrite && frame.length > this.maxBytes - this.#bytes)
        throw new TembraError(Errors.Exhausted.FrameSize);
      this.#enqueue(id, submission);
    } else {
      this.#blocked.set(id, submission);
    }
    this.#drain();
  }

  /** Replace the local token after preparation succeeds and before transport can reply. */
  deliver(token: symbol, id: number): void {
    this.#active.delete(token);
    this.#active.add(id);
    if (this.#streams.delete(token)) this.#streams.add(id);
  }

  /** Return only the credit held by this request, keeping a successful stream reservation. */
  release(id: number | symbol, keepStream = false): void {
    if (typeof id === "symbol" && (this.#blocked.delete(id) || this.#takeQueued(id))) {
      this.#drain();
      return;
    }
    if (!keepStream) this.#streams.delete(id);
    if (this.#active.delete(id)) this.#drain();
  }

  /** Return a stream slot only once its producer publishes a terminal frame. */
  finishStream(id: number): void {
    if (this.#streams.delete(id)) this.#drain();
  }

  /** Fill the queue in submission order, allowing an oversized frame to occupy it alone. */
  #admit(): void {
    for (const [id, submission] of this.#blocked) {
      if (this.#waiting.size >= this.maxQueued) break;
      if (this.#waiting.size > 0 && submission.frame.length > this.maxBytes - this.#bytes) break;
      this.#blocked.delete(id);
      this.#enqueue(id, submission);
    }
  }

  /** Charge queue credit only when a submission enters the queue. */
  #enqueue(id: symbol, submission: Submission): void {
    this.#waiting.set(id, submission);
    this.#bytes += submission.frame.length;
  }

  /** Transfer a queued frame out of the byte budget exactly once. */
  #takeQueued(id: symbol): Submission | undefined {
    const queued = this.#waiting.get(id);
    if (queued) {
      this.#waiting.delete(id);
      this.#bytes -= queued.frame.length;
    }
    return queued;
  }

  /** Find the oldest eligible request so a full stream window cannot block ordinary calls. */
  #next(submissions: ReadonlyMap<symbol, Submission>): symbol | undefined {
    for (const [id, request] of submissions) {
      if (!request.stream || this.#streams.size < this.maxStreams) return id;
    }
  }

  /** Leave part of the control reserve available for one-way frames while release writes stall. */
  #writeLimit(): number {
    return this.control ? Math.min(this.limit, CONTROL_WRITES / 2) : this.limit;
  }

  /** Keep a write slot until the transport returns ownership or settles its asynchronous write. */
  #written = (): void => {
    this.#writes--;
    this.#drain();
  };

  /** Reserve request, write and stream capacity before a synchronous transport can reply. */
  #start(id: symbol, request: Submission): void {
    this.#active.add(id);
    if (request.stream) this.#streams.add(id);
    this.#writes++;
    const write = request.start(request.frame);
    if (write) void write.then(this.#written, this.#written);
    else this.#written();
  }

  /** Send admitted work first, then eligible callers that can use request credit directly. */
  #drain(): void {
    if (this.#draining) return;
    this.#draining = true;
    try {
      for (;;) {
        this.#admit();
        if (this.#active.size >= this.limit || this.#writes >= this.#writeLimit()) break;
        const queued = this.#next(this.#waiting);
        if (queued !== undefined) {
          this.#start(queued, this.#takeQueued(queued)!);
          continue;
        }
        const blocked = this.#next(this.#blocked);
        if (blocked === undefined) break;
        const submission = this.#blocked.get(blocked)!;
        this.#blocked.delete(blocked);
        this.#start(blocked, submission);
      }
    } finally {
      this.#draining = false;
    }
  }

  /** Discard unsent frames after their callers have been rejected by connection closure. */
  close(): void {
    this.#blocked.clear();
    this.#waiting.clear();
    this.#active.clear();
    this.#streams.clear();
    this.#bytes = 0;
  }
}
