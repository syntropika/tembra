import { observedState } from "./state-reference.ts";
import { expect, test } from "bun:test";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { client } from "../src/tooling/index.ts";
import type { StatefulReference } from "../src/authoring/types.ts";
import { jsonCodec } from "../src/codec.ts";
import { RemoteHost } from "../src/rpc.ts";
import type { Transport } from "../src/rpc.ts";

const COUNTER = "example.counter";
const OWNER = 2n ** 64n - 1n;

/** Carry unmodified RPC bytes over the example's newline-framed standard streams. */
function connect(executable: string) {
  const child = Bun.spawn([executable], { stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  const stderr = new Response(child.stderr).text();
  const sent: any[] = [];
  const received: any[] = [];
  let receive = (_frame: Uint8Array) => {};
  let ended = (_cause?: unknown) => {};
  let closed = false;
  const transport: Transport = {
    async send(frame) {
      sent.push(jsonCodec.deserialize(frame));
      child.stdin.write(frame);
      child.stdin.write("\n");
      await child.stdin.flush();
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
      if (closed) return;
      closed = true;
      child.stdin.end();
    },
  };
  const output = (async () => {
    const reader = child.stdout.getReader();
    let pending = new Uint8Array(0);
    try {
      for (;;) {
        const chunk = await reader.read();
        if (chunk.done) break;
        const combined = new Uint8Array(pending.length + chunk.value.length);
        combined.set(pending);
        combined.set(chunk.value, pending.length);
        let start = 0;
        for (let index = 0; index < combined.length; index++) {
          if (combined[index] !== 10) continue;
          const frame = combined.slice(start, index);
          received.push(jsonCodec.deserialize(frame));
          receive(frame);
          start = index + 1;
        }
        pending = combined.slice(start);
      }
      expect(pending.length).toBe(0);
      ended();
    } catch (error) {
      ended(error);
      throw error;
    } finally {
      reader.releaseLock();
    }
  })();
  return { child, stderr, sent, received, output, remote: new RemoteHost(transport) };
}

/**
 * Fail promptly and clean up the child when a terminal transport path stalls.
 *
 * A provider that sees its terminal cause exits within milliseconds; the two seconds only bound a
 * stall, and leave room for a loaded machine to schedule the child.
 */
async function terminalExit(child: Bun.Subprocess<"pipe", "pipe", "pipe">) {
  const status = await Promise.race([child.exited, Bun.sleep(2000).then(() => undefined)]);
  if (status === undefined) {
    child.kill();
    await child.exited;
    throw new Error("native RPC did not terminate while its stdin remained open");
  }
  expect(status).not.toBe(0);
}

test.skipIf(!process.env.TEMBRA_NATIVE_RPC)(
  "clean input EOF drains accepted replies before the process exits",
  async () => {
    const child = Bun.spawn([process.env.TEMBRA_NATIVE_RPC!], {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
    });
    const stderr = new Response(child.stderr).text();
    const reader = child.stdout.getReader();
    const decoder = new TextDecoder();
    let output = "";
    try {
      child.stdin.write('{"op":"hello","payload":{"version":2,"maxFrame":1048576}}\n');
      await child.stdin.flush();
      while (!output.includes("\n")) {
        const chunk = await reader.read();
        expect(chunk.done).toBe(false);
        output += decoder.decode(chunk.value);
      }
      const greeting = output.indexOf("\n");
      expect(JSON.parse(output.slice(0, greeting)).event).toBe("ready");
      output = output.slice(greeting + 1);
      child.stdin.write(
        jsonCodec.serialize({
          id: 1,
          op: "get",
          payload: { service: COUNTER, key: ["eof-drain"] },
        }),
      );
      child.stdin.write("\n");
      await child.stdin.flush();
      while (!output.includes("\n")) {
        const chunk = await reader.read();
        expect(chunk.done).toBe(false);
        output += decoder.decode(chunk.value);
      }
      const boundary = output.indexOf("\n");
      const acquired = JSON.parse(output.slice(0, boundary)).ok;
      output = output.slice(boundary + 1);
      const payload = "x".repeat(48 * 1024);
      // Four replies fit both application limits, while unread pipe/stream buffers can fill.
      for (const id of [2, 3, 4, 5]) {
        child.stdin.write(
          jsonCodec.serialize({
            id,
            op: "call",
            payload: { reference: acquired.reference, method: "echo", arguments: [payload] },
          }),
        );
        child.stdin.write("\n");
      }
      await child.stdin.flush();
      await Bun.sleep(50);
      await child.stdin.end();
      // Keep output unread across EOF so accepted data must survive writer shutdown.
      await Bun.sleep(25);
      for (;;) {
        const chunk = await reader.read();
        if (chunk.done) break;
        output += decoder.decode(chunk.value);
      }
      expect(output.endsWith("\n")).toBe(true);
      expect(
        output
          .trimEnd()
          .split("\n")
          .map((line) => JSON.parse(line)),
      ).toEqual([
        { id: 2, ok: payload },
        { id: 3, ok: payload },
        { id: 4, ok: payload },
        { id: 5, ok: payload },
      ]);
      expect(await child.exited).toBe(0);
      expect(await stderr).toBe("");
    } finally {
      reader.releaseLock();
      if (child.exitCode === null) {
        child.kill();
        await child.exited;
      }
    }
  },
);

test.skipIf(!process.env.TEMBRA_NATIVE_RPC)(
  "native writer failure terminates with its cause while stdin stays open",
  async () => {
    const child = Bun.spawn([process.env.TEMBRA_NATIVE_RPC!], {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
    });
    const stderr = new Response(child.stderr).text();
    await child.stdout.cancel();
    child.stdin.write('{"op":"hello","payload":{"version":2,"maxFrame":1048576}}\n');
    await child.stdin.flush();
    // Bun may close the cancelled stdout only after the provider has written a reply, which the
    // socket then drops without an error. Ask again until a reply meets the closed end.
    const asking = (async () => {
      for (let id = 1; ; id++) {
        try {
          child.stdin.write(jsonCodec.serialize({ id, op: "describe", payload: null }));
          child.stdin.write("\n");
          await child.stdin.flush();
        } catch (error) {
          if (!(error && typeof error === "object" && "code" in error && error.code === "EPIPE"))
            throw error;
        }
        const ended = await Promise.race([child.exited.then(() => true), Bun.sleep(10)]);
        if (ended) return;
      }
    })();
    await terminalExit(child);
    await asking;
    expect(await stderr).toContain('reason: "stdio"');
  },
);

test.skipIf(!process.env.TEMBRA_NATIVE_RPC)(
  "unread output saturates the bounded writer and ready replies arrive when reads resume",
  async () => {
    const child = Bun.spawn([process.env.TEMBRA_NATIVE_RPC!], {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
    });
    const stderr = new Response(child.stderr).text();
    const reader = child.stdout.getReader();
    child.stdin.write('{"op":"hello","payload":{"version":2,"maxFrame":1048576}}\n');
    await child.stdin.flush();
    let greeting = "";
    while (!greeting.includes("\n")) {
      const chunk = await reader.read();
      if (chunk.done) throw new Error("native provider ended before its announcement");
      greeting += new TextDecoder().decode(chunk.value);
    }
    expect(JSON.parse(greeting.trim()).event).toBe("ready");
    child.stdin.write(
      jsonCodec.serialize({
        id: 1,
        op: "get",
        payload: {
          service: COUNTER,
          key: ["unread-output"],
        },
      }),
    );
    child.stdin.write("\n");
    await child.stdin.flush();
    let acquired = "";
    while (!acquired.includes("\n")) {
      const chunk = await reader.read();
      if (chunk.done) throw new Error("native provider ended before acquisition");
      acquired += new TextDecoder().decode(chunk.value);
    }
    const reference = JSON.parse(acquired.trim()).ok.reference;
    // Large replies exceed unread stream/pipe storage while each request remains within limits.
    const frames = Array.from({ length: 16 }, (_, index) =>
      jsonCodec.serialize({
        id: index + 2,
        op: "call",
        payload: {
          reference,
          method: "echo",
          arguments: ["x".repeat(48 * 1024)],
        },
      }),
    );
    const input = new Uint8Array(frames.reduce((bytes, frame) => bytes + frame.length + 1, 0));
    let offset = 0;
    for (const frame of frames) {
      input.set(frame, offset);
      offset += frame.length;
      input[offset++] = 10;
    }
    try {
      child.stdin.write(input);
      await child.stdin.flush();
      const replies = new Map<number, string>();
      const decoder = new TextDecoder();
      let output = "";
      while (replies.size < frames.length) {
        const chunk = await reader.read();
        if (chunk.done) throw new Error("native provider ended before delivering all replies");
        output += decoder.decode(chunk.value, { stream: true });
        const lines = output.split("\n");
        output = lines.pop()!;
        for (const line of lines) {
          const reply = JSON.parse(line);
          replies.set(reply.id, reply.ok);
        }
      }
      expect([...replies.keys()].sort((a, b) => a - b)).toEqual(
        frames.map((_, index) => index + 2),
      );
      for (const value of replies.values()) expect(value).toBe("x".repeat(48 * 1024));
      await child.stdin.end();
      expect(await child.exited).toBe(0);
      expect(await stderr).toBe("");
    } finally {
      reader.releaseLock();
      if (child.exitCode === null) {
        child.kill();
        await child.exited;
      }
    }
  },
);

test.skipIf(!process.env.TEMBRA_NATIVE_RPC)(
  "live oversized state terminates with its retained frame cause",
  async () => {
    const connection = connect(process.env.TEMBRA_NATIVE_RPC!);
    try {
      const reference = await connection.remote.get(COUNTER, "oversized");
      await expect(reference.oversize()).rejects.toBeDefined();
      await terminalExit(connection.child);
      expect(await connection.stderr).toContain('reason: "frame_size"');
      await connection.output;
    } finally {
      connection.remote.close();
      if (connection.child.exitCode === null) {
        connection.child.kill();
        await connection.child.exited;
      }
    }
  },
);

test.skipIf(!process.env.TEMBRA_NATIVE_RPC)(
  "SDK RemoteHost exchanges describe/get/call/state/release/cancel bytes with native Rust",
  async () => {
    const connection = connect(process.env.TEMBRA_NATIVE_RPC!);
    const { remote } = connection;
    try {
      const catalog = await remote.installedOrbs();
      expect(catalog).toMatchObject([{ name: "rpc-example", apiVersion: 1 }]);
      await expect(remote.get(COUNTER, "denied")).rejects.toMatchObject({
        code: "forbidden",
        reason: "service",
      });
      await expect(remote.get("unknown", "main")).rejects.toMatchObject({
        code: "forbidden",
        reason: "service",
      });
      const reference = await remote.get(COUNTER, "main");
      const states: unknown[] = [];
      const detach = observedState<{
        count: number;
        started: boolean;
        blob: string;
        ownerId: bigint;
      }>(reference).subscribe((value) => states.push(value));
      expect(await reference.set(42)).toBe(42);
      expect(await reference.read()).toBe(42);
      expect(
        observedState<{ count: number; started: boolean; blob: string; ownerId: bigint }>(reference)
          .value,
      ).toEqual({
        count: 42,
        started: false,
        blob: "",
        ownerId: OWNER,
      });
      const initialStates = states.slice();
      expect(
        Object.isFrozen(
          observedState<{ count: number; started: boolean; blob: string; ownerId: bigint }>(
            reference,
          ).value,
        ),
      ).toBe(true);

      const portable = {
        integer: -(1n << 100n),
        bytes: new Uint8Array([0, 10, 127, 128, 255]),
        text: "a frame can contain\na line break and Unicode: λ",
        taggedObject: { $tembra: ["bytes", [42]] },
      };
      expect(await reference.echo(portable)).toEqual(portable);
      const acquired = await remote.request("get", {
        service: COUNTER,
        key: ["main"],
        principal: "forged-client",
        methods: ["hidden"],
      });
      expect(acquired.methods).not.toContain("hidden");
      expect(reference.hidden).toBeUndefined();
      expect(
        await remote.request("call", {
          reference: acquired.reference,
          method: "principal",
          arguments: [],
          principal: "forged-client",
        }),
      ).toBe("trusted-client");
      for (const method of ["hidden", "constructor", "opaque"])
        await expect(
          remote.request("call", {
            reference: acquired.reference,
            method,
            arguments: [],
          }),
        ).rejects.toMatchObject({ code: "forbidden", reason: "method" });

      const waiting = new Promise<void>((resolve) => {
        const detachWaiting = observedState<{
          count: number;
          started: boolean;
          blob: string;
          ownerId: bigint;
        }>(reference).subscribe((value) => {
          if (!value.started) return;
          detachWaiting();
          resolve();
        });
      });
      const controller = new AbortController();
      const cancelled = new Error("cancel native call");
      const call = remote.request(
        "call",
        { reference: acquired.reference, method: "wait", arguments: [] },
        controller.signal,
      );
      const outcome = call.then(
        () => undefined,
        (error: unknown) => error,
      );
      await waiting;
      controller.abort(cancelled);
      expect(await outcome).toBe(cancelled);
      expect(await reference.cancelled()).toBe(1);
      expect(connection.sent.some((frame) => frame.op === "cancel")).toBe(true);

      expect(await remote.request("release", { reference: acquired.reference })).toBeNull();
      expect(await remote.request("release", { reference: acquired.reference })).toBeNull();
      await expect(
        remote.request("call", {
          reference: acquired.reference,
          method: "read",
          arguments: [],
        }),
      ).rejects.toMatchObject({ code: "forbidden", reason: "method" });
      detach();
      reference.release();
      reference.release();
      expect(reference.status).toBe("released");
      await expect(reference.read()).rejects.toMatchObject({ code: "released" });
      // A response after the release notification proves the server processed both in order.
      await remote.installedOrbs();
      const held = await remote.get(COUNTER, "held-until-close");
      remote.close();
      expect(held.status).toBe("gone");
      await expect(held.read()).rejects.toMatchObject({ code: "gone" });
      await connection.output;
      expect(await connection.child.exited).toBe(0);
      expect(await connection.stderr).toBe("");
      expect(connection.received.some((frame) => frame.event === "state")).toBe(true);
      expect(initialStates).toEqual([
        { count: 0, started: false, blob: "", ownerId: OWNER },
        { count: 42, started: false, blob: "", ownerId: OWNER },
      ]);
    } finally {
      remote.close();
      const exited = await Promise.race([
        Promise.all([connection.child.exited, connection.output]).then(([code]) => code),
        Bun.sleep(1000).then(() => undefined),
      ]);
      if (exited === undefined) {
        connection.child.kill();
        await connection.child.exited;
        await connection.output;
      }
    }
  },
  15_000,
);

interface GeneratedCounter {
  reference: StatefulReference<{ count: number; ownerId: bigint }>;
  read(): Promise<number>;
  set(count: number): Promise<number>;
}

/** Exercise a generated client against the native provider over the real RPC transport. */
async function withTypedCounter(
  key: string,
  run: (counter: GeneratedCounter) => Promise<void>,
): Promise<void> {
  const out = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-native-state-"),
  );
  const connection = connect(process.env.TEMBRA_NATIVE_RPC!);
  try {
    const wit = new URL("../../../../crates/tembra/tests/support/rpc-state.wit", import.meta.url);
    const [file] = await client({ wit: wit.pathname, out });
    await writeFile(path.join(out, "package.json"), '{"type":"module"}');
    await mkdir(path.join(out, "node_modules/@syntropika"), { recursive: true });
    await symlink(
      new URL("../", import.meta.url).pathname,
      path.join(out, "node_modules/@syntropika/tembra-sdk"),
      "dir",
    );
    const { get } = (await import(file!)) as {
      get(remote: RemoteHost, address: { orb: string; key: string }): Promise<GeneratedCounter>;
    };
    const counter = await get(connection.remote, { orb: "rpc-example", key });
    try {
      await run(counter);
    } finally {
      counter.reference.release();
    }
  } finally {
    connection.remote.close();
    const code = await connection.child.exited;
    await rm(out, { recursive: true, force: true });
    await connection.output;
    expect(await connection.stderr).toBe("");
    expect(code).toBe(0);
  }
}

test.skipIf(!process.env.TEMBRA_NATIVE_RPC)(
  "a generated client reads the initial state that the create set",
  async () => {
    await withTypedCounter("41", async (counter) => {
      expect(counter.reference.state.value).toMatchObject({ count: 41, ownerId: OWNER });
      expect(await counter.read()).toBe(41);
    });
  },
  15_000,
);

test.skipIf(!process.env.TEMBRA_NATIVE_RPC)(
  "a generated client observes state that a native task updates",
  async () => {
    await withTypedCounter("typed", async (counter) => {
      const seen: [number, bigint][] = [];
      const detach = counter.reference.state.subscribe(({ count, ownerId }) =>
        seen.push([count, ownerId]),
      );
      expect(await counter.set(123)).toBe(123);
      expect(await counter.set(1234)).toBe(1234);
      expect(await counter.read()).toBe(1234);
      expect(seen).toEqual([
        [0, OWNER],
        [123, OWNER],
        [1234, OWNER],
      ]);
      detach();
    });
  },
  15_000,
);
