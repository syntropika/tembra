import { atDeadline } from "../runtime/deadlines.ts";
import { HttpProviderError } from "./http-provider.ts";

/** Select the shorter response timeout, converting the optional WIT nanoseconds. */
export function httpReadBudget(idle: number, guest?: bigint): number {
  return guest === undefined ? idle : Math.min(idle, Number(guest) / 1_000_000);
}

/** Bound one pending read, including a provider that ignores cancellation or returns late. */
export async function httpRead<T>(
  work: Promise<T>,
  signal: AbortSignal | undefined,
  at: number,
): Promise<T> {
  const timedOut = () => new HttpProviderError({ tag: "connection-read-timeout" });
  let stop: (() => void) | undefined;
  let abort = () => {};
  const ended = new Promise<never>((_, fail) => {
    abort = () => fail(signal?.reason ?? new Error("HTTP read was cancelled"));
    stop = atDeadline(at, () => fail(timedOut()));
    if (signal?.aborted) abort();
    else signal?.addEventListener("abort", abort, { once: true });
  });
  try {
    const value = await Promise.race([work, ended]);
    if (performance.now() >= at) throw timedOut();
    return value;
  } finally {
    signal?.removeEventListener("abort", abort);
    stop?.();
  }
}
