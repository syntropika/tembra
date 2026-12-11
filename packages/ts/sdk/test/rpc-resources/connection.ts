/** Real Rust RPC frames travel over bounded length-prefixed standard streams. */
import { readFrames, frameHeader } from "../../../test/rpc-frames.ts";
import { expect } from "bun:test";
import { jsonCodec } from "../../src/codec.ts";
import { RemoteHost, type Transport } from "../../src/rpc.ts";

export interface Frame {
  id?: number;
  op?: string;
  event?: string;
  payload?: Record<string, unknown>;
  ok?: unknown;
  error?: { code: string; reason: string };
}

/** Connect a generated SDK client to one actual native Rust host process. */
export function connect(
  mode: string,
  limits: {
    maxReferences?: number;
    maxFrame?: number;
    maxPending?: number;
    maxQueued?: number;
    serverPending?: number;
    serverStreams?: number;
    maxStreams?: number;
  } = {},
) {
  const child = Bun.spawn([process.env.TEMBRA_RPC_HOST!, mode], {
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
    env: {
      ...process.env,
      ...(limits.serverStreams === undefined
        ? {}
        : { TEMBRA_RPC_MAX_STREAMS: String(limits.serverStreams) }),
      ...(limits.maxReferences ? { TEMBRA_RPC_MAX_REFERENCES: String(limits.maxReferences) } : {}),
      ...(limits.maxFrame ? { TEMBRA_RPC_MAX_FRAME: String(limits.maxFrame) } : {}),
      ...(limits.serverPending ? { TEMBRA_RPC_MAX_PENDING: String(limits.serverPending) } : {}),
    },
  });
  const stderr = new Response(child.stderr).text();
  const sent: Frame[] = [];
  const received: Frame[] = [];
  const held: Uint8Array[] = [];
  const chunkSizes: number[] = [];
  let filter: ((frame: Frame) => boolean) | undefined;
  let receive = (_frame: Uint8Array) => {};
  let ended = (_error?: unknown) => {};
  let closed = false;
  let sending: ((frame: Frame) => Promise<void> | undefined) | undefined;
  const transport: Transport = {
    async send(bytes) {
      const frame = jsonCodec.deserialize(bytes) as Frame;
      sent.push(frame);
      child.stdin.write(frameHeader(bytes));
      child.stdin.write(bytes);
      await child.stdin.flush();
      await sending?.(frame);
    },
    listen(onFrame, onClosed) {
      receive = onFrame;
      ended = onClosed;
      return () => {
        receive = () => {};
        ended = () => {};
      };
    },
    close() {
      if (!closed) {
        closed = true;
        try {
          child.stdin.end();
        } catch {
          /* The peer may have closed the pipe. */
        }
      }
    },
  };
  const output = (async () => {
    try {
      await readFrames(child.stdout, (frame) => {
        if (frame[0] === 0xff) {
          chunkSizes.push(frame.length);
          receive(frame);
          return;
        }
        const value = jsonCodec.deserialize(frame) as Frame;
        received.push(value);
        if (filter?.(value)) held.push(frame);
        else receive(frame);
      });
      ended();
    } catch (error) {
      ended(error);
      throw error;
    }
  })();
  const remote = new RemoteHost(transport, {
    ...(limits.maxPending === undefined ? {} : { maxPending: limits.maxPending }),
    ...(limits.maxStreams === undefined ? {} : { maxStreams: limits.maxStreams }),
    ...(limits.maxQueued === undefined ? {} : { maxQueued: limits.maxQueued }),
    ...(limits.maxFrame === undefined ? {} : { maxFrame: limits.maxFrame }),
  });
  return {
    remote,
    child,
    sent,
    received,
    chunkSizes,
    output,
    stderr,
    /** Send a raw control or request without the SDK's identity allocator. */
    send(frame: Frame) {
      return transport.send(jsonCodec.serialize(frame));
    },
    /** Reject one real write only after its bytes were delivered and cancellation can race it. */
    failSend(predicate: (frame: Frame) => boolean) {
      let reject!: (error: unknown) => void;
      let admitted!: () => void;
      const started = new Promise<void>((resolve) => {
        admitted = resolve;
      });
      const failed = new Promise<void>((_resolve, refuse) => {
        reject = refuse;
      });
      sending = (frame) => {
        if (!predicate(frame)) return;
        sending = undefined;
        admitted();
        return failed;
      };
      return { started, reject };
    },
    /** Delay selected replies without changing bytes or faking provider execution. */
    hold(predicate: (frame: Frame) => boolean) {
      filter = predicate;
    },
    /** Deliver replies after cancellation to exercise normal late-result disposal. */
    flush() {
      filter = undefined;
      for (const frame of held.splice(0)) receive(frame);
    },
    /** Close and require the real host to account for all its kernel claims and calls. */
    async close(expectedFailure?: string) {
      remote.close();
      const status = await Promise.race([child.exited, Bun.sleep(5000).then(() => undefined)]);
      if (status === undefined) {
        child.kill();
        await child.exited;
        throw new Error("RPC host did not settle on disconnect");
      }
      await output;
      const log = await stderr;
      if (expectedFailure) {
        expect(status).not.toBe(0);
        expect(log).toContain(expectedFailure);
      } else if (status !== 0) throw new Error(log);
      const diagnostics = log.split("\n").find((line) => line.startsWith("{"));
      expect(JSON.parse(diagnostics ?? "null")).toEqual({ references: 0, calls: 0, roots: 0 });
    },
  };
}
