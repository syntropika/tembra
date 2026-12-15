import { atDeadline } from "../runtime/deadlines.ts";
import type { ErrorCode } from "wasi:http/types@0.3.0";
import {
  type HttpProvider,
  HttpProviderError,
  type HttpProviderRequest,
  type HttpProviderResponse,
} from "./http-provider.ts";

export interface ReadWindow {
  at: number;
  immediate: boolean;
}

/** Give a zero budget one chance to read a result that is already available. */
export function httpReadWindow(budget: number): ReadWindow {
  return { at: performance.now() + budget, immediate: budget === 0 };
}

/** Select the shorter response timeout, converting the optional WIT nanoseconds. */
export function httpReadBudget(idle: number, guest?: bigint): number {
  // WASI durations are in nanoseconds and host timers are in milliseconds.
  return guest === undefined ? idle : Math.min(idle, Number(guest) / 1_000_000);
}

type Receipt<T> = { at: number } & ({ value: T } | { error: unknown });

const readTimeout: ErrorCode = { tag: "connection-read-timeout" };

/** Bound a pending read and classify a delivered result by its receipt time. */
async function waitForReceipt<T>(
  received: Promise<Receipt<T>>,
  signal: AbortSignal | undefined,
  window?: ReadWindow,
  timeout = readTimeout,
): Promise<T> {
  let stop: (() => void) | undefined;
  let abort = () => {};
  const ended = new Promise<never>((_, fail) => {
    abort = () => fail(signal?.reason ?? new Error("HTTP read was cancelled"));
    const expire = () => fail(new HttpProviderError(timeout));
    if (signal?.aborted) abort();
    else {
      signal?.addEventListener("abort", abort, { once: true });
      if (window) {
        if (window.at <= performance.now()) queueMicrotask(expire);
        else stop = atDeadline(window.at, expire);
      }
    }
  });
  try {
    const receipt = await Promise.race([received, ended]);
    if (window && !window.immediate && receipt.at >= window.at)
      throw new HttpProviderError(timeout);
    if ("error" in receipt) throw receipt.error;
    return receipt.value;
  } finally {
    signal?.removeEventListener("abort", abort);
    stop?.();
  }
}

type BodyReceipt = Receipt<Awaited<ReturnType<ReadableStreamDefaultReader<Uint8Array>["read"]>>>;

/** Timestamp delivery into the SDK, with one first-byte read ahead of guest demand. */
export class HttpBodyReader {
  readonly #reader: ReadableStreamDefaultReader<Uint8Array>;
  #first: Promise<BodyReceipt> | undefined;
  #reading: Promise<BodyReceipt> | undefined;

  constructor(body: ReadableStream<Uint8Array>, firstByte: ReadWindow | undefined) {
    this.#reader = body.getReader();
    if (firstByte) this.#first = this.#receive(firstByte);
  }

  /** Use the prefetched byte, or pull under the current read window. */
  read(signal: AbortSignal, window: ReadWindow) {
    this.#reading = this.#first ?? this.#receive(window);
    this.#first = undefined;
    return waitForReceipt(this.#reading, signal, window);
  }

  /** Cancel the provider stream and wait for any outstanding read to settle. */
  async cancel(): Promise<void> {
    try {
      await this.#reader.cancel();
    } finally {
      await (this.#first ?? this.#reading);
    }
  }

  /** Enqueue the receipt at delivery and keep the same budget across empty chunks. */
  async #receive(window: ReadWindow): Promise<BodyReceipt> {
    try {
      for (;;) {
        const value = await this.#reader.read();
        const at = performance.now();
        if (value.done || !(value.value instanceof Uint8Array) || value.value.byteLength)
          return { at, value };
        if (at >= window.at) return { at, error: new HttpProviderError(readTimeout) };
      }
    } catch (error) {
      return { at: performance.now(), error };
    }
  }
}

/** Observe connection setup before spending the budget for headers and the first byte. */
export async function httpSend(
  provider: HttpProvider,
  request: Omit<HttpProviderRequest, "sent">,
  signal: AbortSignal | undefined,
  idle: number,
  physical: (operation: () => Promise<HttpProviderResponse>) => Promise<HttpProviderResponse>,
  discard: (response: HttpProviderResponse) => void,
) {
  const reportsSent = provider.reportsRequestSent === true;
  const { connect, firstByte: requested } = request.timeouts;
  if (!reportsSent && (connect !== undefined || requested !== undefined))
    throw new HttpProviderError(
      { tag: "configuration-error" },
      "the HTTP provider cannot observe when the request was sent",
    );
  const budget = httpReadBudget(idle, requested);
  const connected = Promise.withResolvers<Receipt<ReadWindow>>();
  const headers = Promise.withResolvers<Receipt<HttpProviderResponse>>();
  const connection =
    connect === undefined ? undefined : httpReadWindow(Number(connect) / 1_000_000);
  let sent = false;
  const markSent = () => {
    if (!reportsSent || sent) return;
    sent = true;
    const at = performance.now();
    connected.resolve({ at, value: { at: at + budget, immediate: budget === 0 } });
  };
  const failed = (error: unknown) => {
    const receipt = { at: performance.now(), error };
    connected.resolve(receipt);
    headers.resolve(receipt);
  };
  let actual: Promise<HttpProviderResponse> | undefined;
  try {
    physical(() => {
      if (signal?.aborted) return Promise.reject(signal.reason);
      try {
        actual = provider.send(Object.freeze({ ...request, sent: markSent }));
      } catch (error) {
        failed(error);
        throw error;
      }
      actual.then((value) => {
        if (reportsSent && !sent) {
          failed(
            new HttpProviderError({
              tag: "internal-error",
              val: "the HTTP provider returned headers without calling sent()",
            }),
          );
        } else {
          headers.resolve({ value, at: performance.now() });
        }
      }, failed);
      return actual;
    }).catch(failed);
    const firstByte = reportsSent
      ? await waitForReceipt(connected.promise, signal, connection, {
          tag: "connection-timeout",
        })
      : undefined;
    const head = await waitForReceipt(headers.promise, signal, firstByte);
    return { head, firstByte };
  } catch (error) {
    // The host can stop observing before the provider physically settles.
    actual?.then(discard, () => {});
    throw error;
  }
}
