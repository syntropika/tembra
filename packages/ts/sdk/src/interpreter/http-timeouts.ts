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

/** Bound one pending read, including a provider that ignores cancellation or returns late. */
export async function httpRead<T>(
  work: Promise<T>,
  signal: AbortSignal | undefined,
  window?: ReadWindow,
  timeout: ErrorCode = { tag: "connection-read-timeout" },
  schedule = atDeadline,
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
        if (window.at <= performance.now()) expire();
        else stop = schedule(window.at, expire);
      }
    }
  });
  try {
    const result = await Promise.race([work, ended]);
    if (window && !window.immediate && performance.now() >= window.at)
      throw new HttpProviderError(timeout);
    return result;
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
  const connected = Promise.withResolvers<void>();
  const connect = request.timeouts.connect;
  const connection =
    connect === undefined ? undefined : httpReadWindow(Number(connect) / 1_000_000);
  let firstByte: ReadWindow | undefined;
  const sent = () => {
    firstByte ??= httpReadWindow(budget);
    connected.resolve();
  };
  let actual: Promise<HttpProviderResponse> | undefined;
  const pending = physical(() => {
    if (signal?.aborted) return Promise.reject(signal.reason);
    if (!provider.reportsRequestSent) sent();
    return (actual = provider.send(Object.freeze({ ...request, sent })));
  });
  try {
    if (!firstByte) {
      await httpRead(
        Promise.race([connected.promise, pending]),
        signal,
        provider.reportsRequestSent ? connection : undefined,
        {
          tag: "connection-timeout",
        },
      );
    }
    const head = await httpRead(pending, signal, firstByte);
    return {
      head,
      firstByte: firstByte ? Math.max(0, firstByte.at - performance.now()) : budget,
    };
  } catch (error) {
    // The host can stop observing before the provider physically settles.
    actual?.then(discard, () => {});
    throw error;
  }
}
