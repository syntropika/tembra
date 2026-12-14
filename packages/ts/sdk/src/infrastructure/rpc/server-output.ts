import type { Channel, Wire } from "./channel.ts";

type Write = {
  run(): void | Promise<void>;
  resolve(): void;
  reject(error: unknown): void;
};
type Lane = { writes: Write[]; running: boolean };

/** Serialize ordinary writes and admit peer work only while the carrier has capacity. */
export class ServerOutput {
  readonly #admissions: (() => void)[] = [];
  readonly #ordinary: Lane = { writes: [], running: false };
  readonly #control: Lane = { writes: [], running: false };
  #announced = false;

  /** Attach to the server channel after its listeners are installed. */
  constructor(private readonly channel: () => Channel) {}

  /** Enable ordinary work when the server's receiving window enters the transport. */
  announce(): void {
    this.#announced = true;
    if (this.#admissions.length) queueMicrotask(() => this.#pump());
  }

  /** Queue one request from within the peer's advertised window. */
  admit(run: () => void): void {
    this.#admissions.push(run);
    if (this.#announced) this.#pump();
  }

  /** Retain an encoded reply or observation until the carrier can write it. */
  send(message: Wire, beforeSend?: () => void, control = false): Promise<void> {
    const channel = this.channel();
    const frame = channel.prepare(message);
    const { promise, resolve, reject } = Promise.withResolvers<void>();
    const lane = control ? this.#control : this.#ordinary;
    lane.writes.push({
      run: () => channel.writePrepared(frame, beforeSend, control),
      resolve,
      reject,
    });
    this.#pump(control);
    return promise;
  }

  /** End queued writes and stop admitting requests after transport closure. */
  close(error: unknown): void {
    this.#admissions.length = 0;
    for (const lane of [this.#ordinary, this.#control]) {
      for (const write of lane.writes.splice(0)) write.reject(error);
    }
  }

  /** Prefer ready responses whenever ordinary capacity returns. */
  #pump(control = false): void {
    const lane = control ? this.#control : this.#ordinary;
    if (lane.running) return;
    lane.running = true;
    const channel = this.channel();
    const { writes } = lane;
    void (async () => {
      try {
        while (!channel.closed && (writes.length || (!control && this.#admissions.length))) {
          const capacity = control ? undefined : channel.transport.waitForCapacity?.();
          if (capacity) await capacity;
          if (channel.closed) break;
          const write = writes.shift();
          if (!write) {
            this.#admissions.shift()!();
            continue;
          }
          try {
            const settled = write.run();
            if (settled) await settled;
            write.resolve();
          } catch (error) {
            write.reject(error);
            throw error;
          }
        }
      } catch (error) {
        channel.close(error);
      } finally {
        lane.running = false;
      }
    })();
  }
}
