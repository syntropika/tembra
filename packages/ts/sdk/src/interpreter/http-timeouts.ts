import { atDeadline } from "../runtime/deadlines.ts";
import type { ErrorCode } from "wasi:http/types@0.3.0";
import {
  type HttpProvider,
  HttpProviderError,
  type HttpProviderRequest,
  type HttpProviderResponse,
} from "./http-provider.ts";

interface ReadWindow {
  at: number;
  immediate: boolean;
}

/** Give a zero budget one chance to read a result that is already available. */
export function httpReadWindow(budget: number): ReadWindow {
  return { at: performance.now() + budget, immediate: budget === 0 };
}

/** Refuse to extend an expired budget after receiving an empty chunk. */
export function checkHttpProgress(window: ReadWindow): void {
  if (performance.now() >= window.at)
    throw new HttpProviderError({ tag: "connection-read-timeout" });
}

/** Select the shorter response timeout, converting the optional WIT nanoseconds. */
export function httpReadBudget(idle: number, guest?: bigint): number {
  // WASI durations are in nanoseconds and host timers are in milliseconds.
  return guest === undefined ? idle : Math.min(idle, Number(guest) / 1_000_000);
}

interface Receipt<T> {
  value: T;
  at: number;
}

/** Record completion of the provider read before scheduling the waiting continuation. */
export async function httpRead<T>(
  work: Promise<T>,
  signal: AbortSignal | undefined,
  window?: ReadWindow,
  timeout: ErrorCode = { tag: "connection-read-timeout" },
  schedule = atDeadline,
): Promise<T> {
  const receipt = work.then((value) => ({ value, at: performance.now() }));
  return (await waitForReceipt(receipt, signal, window, timeout, schedule)).value;
}

/** Bound a pending read and classify a delivered result by its receipt time. */
async function waitForReceipt<T>(
  received: Promise<Receipt<T>>,
  signal: AbortSignal | undefined,
  window?: ReadWindow,
  timeout: ErrorCode = { tag: "connection-read-timeout" },
  schedule = atDeadline,
): Promise<Receipt<T>> {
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
        else stop = schedule(window.at, expire);
      }
    }
  });
  try {
    const receipt = await Promise.race([received, ended]);
    if (window && !window.immediate && receipt.at >= window.at)
      throw new HttpProviderError(timeout);
    return receipt;
  } finally {
    signal?.removeEventListener("abort", abort);
    stop?.();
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
  const budget = httpReadBudget(idle, request.timeouts.firstByte);
  const connected = Promise.withResolvers<Receipt<ReadWindow>>();
  const headers = Promise.withResolvers<Receipt<HttpProviderResponse>>();
  // Headers may fail before the observer finishes waiting for the connection.
  void headers.promise.catch(() => {});
  const reportsSent = provider.reportsRequestSent === true;
  const connect = request.timeouts.connect;
  const connection =
    reportsSent && connect !== undefined ? httpReadWindow(Number(connect) / 1_000_000) : undefined;
  let sent = false;
  const markSent = () => {
    if (sent) return;
    sent = true;
    const at = performance.now();
    connected.resolve({ at, value: { at: at + budget, immediate: budget === 0 } });
  };
  const failed = (error: unknown) => {
    connected.reject(error);
    headers.reject(error);
  };
  let actual: Promise<HttpProviderResponse> | undefined;
  try {
    physical(() => {
      if (signal?.aborted) return Promise.reject(signal.reason);
      if (!reportsSent) markSent();
      actual = provider.send(Object.freeze({ ...request, sent: markSent }));
      actual.then((value) => {
        if (!sent) {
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
    const { value: firstByte } = await waitForReceipt(connected.promise, signal, connection, {
      tag: "connection-timeout",
    });
    const { value: head, at } = await waitForReceipt(headers.promise, signal, firstByte);
    return { head, firstByte: Math.max(0, firstByte.at - at) };
  } catch (error) {
    // The host can stop observing before the provider physically settles.
    actual?.then(discard, () => {});
    throw error;
  }
}
