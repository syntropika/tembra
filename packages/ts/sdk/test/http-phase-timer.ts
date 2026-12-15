import type { HttpProviderRequest } from "../src/interpreter/http-provider.ts";

/** Hold the phase timer armed synchronously by sent() until the test delivers it. */
export function holdHttpPhaseTimer(request: HttpProviderRequest): () => void {
  const schedule = globalThis.setTimeout;
  let expire: (() => void) | undefined;
  globalThis.setTimeout = Object.assign((run: () => void) => {
    // Keep a real handle so the host can still clear it on normal settlement.
    const timer = schedule(run, 0x7fff_ffff);
    expire = () => {
      clearTimeout(timer);
      run();
    };
    return timer;
  }, schedule);
  try {
    request.sent();
  } finally {
    globalThis.setTimeout = schedule;
  }
  if (!expire) throw new Error("request.sent() did not arm a phase timer");
  return expire;
}
