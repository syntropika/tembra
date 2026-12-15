import { atDeadline, interruption } from "../runtime/deadlines.ts";

/** Serialize one VM while allowing independent VMs and host callbacks to make progress. */
export class Gate {
  #busy = false;
  #queue: (() => void)[] = [];

  /** Wait for ownership under the caller's authority when admission has a caller. */
  enter(scope?: {
    readonly signal?: AbortSignal;
    readonly deadline?: number | undefined;
  }): Promise<() => void> {
    return new Promise((resolve, reject) => {
      const { signal, deadline } = scope ?? {};
      let stop: (() => void) | undefined;
      const detach = () => {
        stop?.();
        signal?.removeEventListener("abort", cancel);
      };
      const remove = (error: unknown) => {
        const index = this.#queue.indexOf(acquire);
        if (index < 0) return;
        this.#queue.splice(index, 1);
        detach();
        reject(error);
      };
      const cancel = () => remove(interruption(signal, deadline));
      const acquire = () => {
        detach();
        this.#busy = true;
        let released = false;
        resolve(() => {
          if (released) return;
          released = true;
          const next = this.#queue.shift();
          if (next) next();
          else this.#busy = false;
        });
      };
      const cause = interruption(signal, deadline);
      if (cause !== undefined) {
        reject(cause);
        return;
      }
      if (!this.#busy) acquire();
      else {
        this.#queue.push(acquire);
        signal?.addEventListener("abort", cancel, { once: true });
        if (deadline !== undefined) stop = atDeadline(deadline, cancel);
      }
    });
  }
}
