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

type BodyFrame = Awaited<ReturnType<ReadableStreamDefaultReader<Uint8Array>["read"]>>;

/** Pull directly from the provider and bound each guest read. */
export class HttpBodyReader {
  readonly #reader: ReadableStreamDefaultReader<Uint8Array>;
  readonly #closed = new AbortController();
  readonly #signal: AbortSignal;
  #budget: number;
  #reading: Promise<BodyFrame> | undefined;

  constructor(
    body: ReadableStream<Uint8Array>,
    signal: AbortSignal,
    firstByte: number,
    readonly betweenBytes: number,
  ) {
    this.#reader = body.getReader();
    this.#signal = AbortSignal.any([signal, this.#closed.signal]);
    this.#budget = firstByte;
  }

  /** Wait for a non-empty frame, EOF, or the first failure observed by this read. */
  read(): Promise<BodyFrame> {
    if (this.#signal.aborted) return Promise.reject(this.#signal.reason);
    const result = Promise.withResolvers<BodyFrame>();
    const at = performance.now() + this.#budget;
    let settled = false;
    let stop: (() => void) | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const finish = () => {
      settled = true;
      stop?.();
      clearTimeout(retry);
      this.#signal.removeEventListener("abort", abort);
    };
    const fail = (error: unknown) => {
      if (settled) return;
      finish();
      result.reject(error);
    };
    const abort = () => fail(this.#signal.reason);
    const pull = () => {
      this.#reading = this.#reader.read();
      this.#reading.then(
        (frame) => {
          this.#reading = undefined;
          if (settled) return;
          if (!frame.done && frame.value instanceof Uint8Array && frame.value.byteLength === 0) {
            // Yield a task turn so an empty stream cannot starve expiry or cancellation.
            retry = setTimeout(pull, 0);
          } else {
            this.#budget = this.betweenBytes;
            finish();
            result.resolve(frame);
          }
        },
        (error) => {
          this.#reading = undefined;
          fail(error);
        },
      );
    };
    this.#signal.addEventListener("abort", abort, { once: true });
    pull();
    // A buffered frame settles in a microtask. Arm a timer only if the read is still pending.
    queueMicrotask(() => {
      if (!settled)
        stop = atDeadline(at, () =>
          fail(new HttpProviderError({ tag: "connection-read-timeout" })),
        );
    });
    return result.promise;
  }

  /** Cancel the provider stream and wait for any outstanding read to settle. */
  async cancel(): Promise<void> {
    this.#closed.abort();
    try {
      await this.#reader.cancel();
    } finally {
      await this.#reading?.catch(() => {});
    }
  }
}

/** Wait for the response head, timing it from the provider's send notification. */
export function httpSend(
  provider: HttpProvider,
  request: Omit<HttpProviderRequest, "sent">,
  signal: AbortSignal | undefined,
  idle: number,
  physical: (operation: () => Promise<HttpProviderResponse>) => Promise<HttpProviderResponse>,
  discard: (response: HttpProviderResponse) => void,
): Promise<HttpProviderResponse> {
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
  const headers = Promise.withResolvers<HttpProviderResponse>();
  let stop: (() => void) | undefined;
  let settled = false;
  const abort = () => fail(signal?.reason ?? new Error("HTTP send was cancelled"));
  const finish = () => {
    if (settled) return false;
    settled = true;
    signal?.removeEventListener("abort", abort);
    stop?.();
    return true;
  };
  const fail = (error: unknown) => {
    if (!finish()) return;
    headers.reject(error);
  };
  const sent = () => {
    if (!reportsSent || settled || stop) return;
    stop = atDeadline(performance.now() + httpReadBudget(idle, requested), () =>
      fail(new HttpProviderError({ tag: "connection-read-timeout" })),
    );
  };
  const receive = (head: HttpProviderResponse) => {
    if (reportsSent && !stop)
      fail(
        new HttpProviderError({
          tag: "internal-error",
          val: "the HTTP provider returned headers without calling sent()",
        }),
      );
    if (finish()) headers.resolve(head);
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
