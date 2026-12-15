import { atDeadline } from "../runtime/deadlines.ts";
import type { ErrorCode } from "wasi:http/types@0.3.0";
import { HttpProviderError } from "./http-provider.ts";

/** Select the shorter response timeout, converting the optional WIT nanoseconds. */
export function httpReadBudget(idle: number, guest?: bigint): number {
  // WASI durations are in nanoseconds and host timers are in milliseconds.
  return guest === undefined ? idle : Math.min(idle, Number(guest) / 1_000_000);
}

/** Bound one pending read, including a provider that ignores cancellation or returns late. */
export async function httpRead<T>(
  work: Promise<T>,
  signal: AbortSignal | undefined,
  at: number,
  timeout: ErrorCode = { tag: "connection-read-timeout" },
  schedule = atDeadline,
): Promise<T> {
  let stop: (() => void) | undefined;
  let abort = () => {};
  const ended = new Promise<never>((_, fail) => {
    abort = () => fail(signal?.reason ?? new Error("HTTP read was cancelled"));
    stop = schedule(at, () => fail(new HttpProviderError(timeout)));
    if (signal?.aborted) abort();
    else signal?.addEventListener("abort", abort, { once: true });
  });
  try {
    return await Promise.race([work, ended]);
  } finally {
    signal?.removeEventListener("abort", abort);
    stop?.();
  }
}
