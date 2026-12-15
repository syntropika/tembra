import { TembraError } from "../error.ts";
import { Errors } from "../errors.ts";

export const DEFAULT_CALLBACK_TIMEOUT_MS = 30_000;
export const DEFAULT_HTTP_IDLE_TIMEOUT_MS = 300_000;

const abortTimes = new WeakMap<AbortSignal, { at: number }>();

/** Record cancellation at delivery so a late timer cannot change the first cause. */
function abortTime(signal: AbortSignal): number {
  let time = abortTimes.get(signal);
  if (!time) {
    time = { at: signal.aborted ? performance.now() : Infinity };
    abortTimes.set(signal, time);
    const observed = time;
    if (!signal.aborted)
      signal.addEventListener("abort", () => (observed.at = performance.now()), { once: true });
  }
  return time.at;
}

/** Read the first cause for this absolute monotonic deadline and cancellation signal. */
export function interruption(signal?: AbortSignal, deadline?: number): unknown {
  const cancelled = signal ? abortTime(signal) : Infinity;
  if (deadline !== undefined && performance.now() >= deadline && deadline <= cancelled)
    return new TembraError(Errors.Expired.Deadline);
  if (signal?.aborted) {
    const reason: unknown = signal.reason;
    return reason === undefined || (reason instanceof Error && reason.name === "AbortError")
      ? new TembraError(Errors.Cancelled.Root)
      : reason;
  }
}

/** Schedule against an absolute time, including durations larger than a platform timer. */
export function atDeadline(at: number, expired: () => void): () => void {
  let timer: ReturnType<typeof setTimeout>;
  const arm = () => {
    timer = setTimeout(
      () => {
        if (performance.now() >= at) expired();
        else arm();
      },
      Math.min(0x7fff_ffff, Math.max(0, Math.ceil(at - performance.now()))),
    );
  };
  arm();
  return () => clearTimeout(timer);
}

/** Observe caller authority while leaving shared or physically owned work running. */
export async function waitWithin<T>(
  work: Promise<T>,
  signal?: AbortSignal,
  deadline?: number | (() => number | undefined),
): Promise<T> {
  const current = () => (typeof deadline === "function" ? deadline() : deadline);
  const check = () => {
    const cause = interruption(signal, current());
    if (cause !== undefined) throw cause;
  };
  let abort = () => {};
  let stop: (() => void) | undefined;
  const ended = new Promise<never>((_, reject) => {
    abort = () => reject(interruption(signal, current()));
    if (signal?.aborted) abort();
    else signal?.addEventListener("abort", abort, { once: true });
    const at = current();
    if (at !== undefined) stop = atDeadline(at, abort);
  });
  // Attach handlers before checking, including when work was already rejected.
  try {
    const result = await Promise.race([work, ended]);
    check();
    return result;
  } catch (error) {
    check();
    throw error;
  } finally {
    signal?.removeEventListener("abort", abort);
    stop?.();
  }
}
