import { atDeadline } from "../runtime/deadlines.ts";
import {
  type HttpProvider,
  HttpProviderError,
  type HttpProviderRequest,
  type HttpProviderResponse,
} from "./http-provider.ts";

/** Select the shorter response timeout, converting the optional WIT nanoseconds. */
export function httpReadBudget(idle: number, guest?: bigint): number {
  return guest === undefined ? idle : Math.min(idle, Number(guest) / 1_000_000);
}

/** Keep one expiry observation across headers and the first body frame. */
export class ReadDeadline {
  readonly #expired = new AbortController();
  readonly signal = this.#expired.signal;
  readonly stop: () => void;

  constructor(budget: number) {
    this.stop = atDeadline(performance.now() + budget, () =>
      this.#expired.abort(new HttpProviderError({ tag: "connection-read-timeout" })),
    );
  }
}

type BodyFrame = Awaited<ReturnType<ReadableStreamDefaultReader<Uint8Array>["read"]>>;
type BodyResult = { frame: BodyFrame } | { error: unknown };

/** Read ahead during the first-byte phase and take other reads on guest demand. */
export class HttpBodyReader {
  readonly #reader: ReadableStreamDefaultReader<Uint8Array>;
  readonly #closed = new AbortController();
  readonly #signal: AbortSignal;
  #next: Promise<BodyResult> | undefined;
  #queue: Promise<unknown> = Promise.resolve();
  #reading: Promise<BodyFrame> | undefined;

  constructor(
    body: ReadableStream<Uint8Array>,
    signal: AbortSignal,
    firstByte: ReadDeadline | undefined,
    readonly betweenBytes: number,
  ) {
    this.#reader = body.getReader();
    this.#signal = AbortSignal.any([signal, this.#closed.signal]);
    if (firstByte) this.#next = this.#receive(firstByte);
  }

  /** Consume the held result or queue a subsequent pull behind the active read. */
  read(): Promise<BodyFrame> {
    const next = this.#queue.then(async () => {
      const reading = this.#next ?? this.#receive(new ReadDeadline(this.betweenBytes));
      const result = await reading;
      if ("error" in result) {
        this.#next = reading;
        throw result.error;
      }
      this.#next = result.frame.done ? reading : undefined;
      return result.frame;
    });
    this.#queue = next.catch(() => {});
    return next;
  }

  /** Stop read-ahead and wait for physical stream cancellation. */
  async cancel(): Promise<void> {
    this.#closed.abort();
    try {
      await this.#reader.cancel();
    } finally {
      await this.#reading?.catch(() => {});
    }
  }

  /** Settle on the first observation of a frame, failure, expiry or cancellation. */
  #receive(deadline: ReadDeadline): Promise<BodyResult> {
    const result = Promise.withResolvers<BodyResult>();
    let settled = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const abort = () => finish({ error: this.#signal.reason });
    const expire = () => finish({ error: deadline.signal.reason });
    const finish = (value: BodyResult) => {
      settled = true;
      clearTimeout(retry);
      deadline.stop();
      deadline.signal.removeEventListener("abort", expire);
      this.#signal.removeEventListener("abort", abort);
      result.resolve(value);
    };
    const read = () => {
      this.#reading = this.#reader.read();
      this.#reading.then(
        (frame) => {
          this.#reading = undefined;
          if (settled) return;
          if (!frame.done && frame.value instanceof Uint8Array && frame.value.byteLength === 0) {
            // Yield a task turn so an empty stream cannot starve expiry or cancellation.
            retry = setTimeout(read, 0);
          } else {
            finish({ frame });
          }
        },
        (error) => {
          this.#reading = undefined;
          if (!settled) finish({ error });
        },
      );
    };
    if (this.#signal.aborted) abort();
    else if (deadline.signal.aborted) expire();
    else {
      this.#signal.addEventListener("abort", abort, { once: true });
      deadline.signal.addEventListener("abort", expire, { once: true });
      read();
    }
    return result.promise;
  }
}

/** Observe headers and transfer the first-byte phase to the body reader. */
export function httpSend(
  provider: HttpProvider,
  request: Omit<HttpProviderRequest, "sent">,
  signal: AbortSignal | undefined,
  idle: number,
  physical: (operation: () => Promise<HttpProviderResponse>) => Promise<HttpProviderResponse>,
  discard: (response: HttpProviderResponse) => void,
): Promise<{ head: HttpProviderResponse; firstByte: ReadDeadline | undefined }> {
  const reportsSent = provider.reportsRequestSent === true;
  const { connect, firstByte: requested } = request.timeouts;
  if (connect !== undefined)
    return Promise.reject(
      new HttpProviderError(
        { tag: "configuration-error" },
        "the browser HTTP route cannot observe connection setup",
      ),
    );
  if (!reportsSent && requested !== undefined)
    return Promise.reject(
      new HttpProviderError(
        { tag: "configuration-error" },
        "the HTTP provider cannot observe when the request was sent",
      ),
    );
  const headers = Promise.withResolvers<{
    head: HttpProviderResponse;
    firstByte: ReadDeadline | undefined;
  }>();
  let firstByte: ReadDeadline | undefined;
  let settled = false;
  const abort = () => fail(signal?.reason ?? new Error("HTTP send was cancelled"));
  const expire = () => fail(firstByte?.signal.reason);
  const finish = () => {
    if (settled) return false;
    settled = true;
    signal?.removeEventListener("abort", abort);
    firstByte?.signal.removeEventListener("abort", expire);
    return true;
  };
  const fail = (error: unknown) => {
    if (!finish()) return;
    firstByte?.stop();
    headers.reject(error);
  };
  const sent = () => {
    if (!reportsSent || settled || firstByte) return;
    firstByte = new ReadDeadline(httpReadBudget(idle, requested));
    firstByte.signal.addEventListener("abort", expire, { once: true });
  };
  const receive = (head: HttpProviderResponse) => {
    if (reportsSent && !firstByte)
      fail(
        new HttpProviderError({
          tag: "internal-error",
          val: "the HTTP provider returned headers without calling sent()",
        }),
      );
    if (finish()) headers.resolve({ head, firstByte });
    else discard(head);
  };
  if (signal?.aborted) abort();
  else {
    signal?.addEventListener("abort", abort, { once: true });
    try {
      physical(() => {
        if (signal?.aborted) return Promise.reject(signal.reason);
        const actual = provider.send(Object.freeze({ ...request, sent }));
        actual.then(receive, fail);
        return actual;
      }).catch(fail);
    } catch (error) {
      fail(error);
    }
  }
  return headers.promise;
}
