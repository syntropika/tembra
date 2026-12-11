/** Generated TypeScript stream results from the real Rust host over binary-safe stdio. */
import { expect, test } from "bun:test";
import { mkdtemp, mkdir, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { client } from "../src/tooling/index.ts";
import { createHost } from "../src/node.ts";
import type { Context } from "../src/runtime/context.ts";
import type { RemoteHost } from "../src/rpc.ts";
import { connect } from "./rpc-resources/connection.ts";

const frame = 65_536;
const length = 16 * 1024 * 1024;
type Stream = AsyncIterableIterator<Uint8Array>;

interface Frames {
  frames(count: number, size: number, mode: number): Promise<Stream>;
  ping(value: number): Promise<number>;
}

interface Files {
  readFile(
    size: number,
    failAfter: number | null,
    pauseAfter: number | null,
    context?: Context,
  ): Promise<Stream>;
}

const nativeWit = new URL(
  "../../../../crates/tembra/tests/support/rpc-streams/streams.wit",
  import.meta.url,
);
const compiledWit = new URL(
  "../../../../crates/executor-wasm/tests/wit/streams/streams.wit",
  import.meta.url,
);
const noCompiled = !process.env.TEMBRA_RPC_HOST || !process.env.TEMBRA_RPC_STREAM_COMPONENT;

/** Generate the checked wrapper for a provider on this connection. */
async function generatedClient<T>(root: string, wit: URL, orb: string, remote: RemoteHost) {
  const [file] = await client({
    wit: wit.pathname,
    out: path.join(root, orb),
    world: orb === "files" ? "provider" : "producer",
  });
  expect(await Bun.file(file!).text()).toContain("Promise<AsyncIterableIterator<Uint8Array>>");
  const { get } = (await import(file!)) as {
    get(remote: RemoteHost, address: { orb: string; key: string }): Promise<T>;
  };
  return get(remote, { orb, key: "main" });
}

async function withClient<T>(
  wit: URL,
  orb: string,
  verify: (client: T, connection: ReturnType<typeof connect>, root: string) => Promise<void>,
  options: {
    maxStreams?: number;
    serverStreams?: number;
    expectedFailure?: string;
  } = {},
) {
  const root = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-rpc-streams-"),
  );
  const { expectedFailure, ...limits } = options;
  const connection = connect("native", {
    maxFrame: frame,
    maxPending: 1,
    serverPending: 1,
    ...limits,
  });
  try {
    await writeFile(path.join(root, "package.json"), '{"type":"module"}');
    await mkdir(path.join(root, "node_modules/@syntropika"), { recursive: true });
    await symlink(
      new URL("../", import.meta.url).pathname,
      path.join(root, "node_modules/@syntropika/tembra-sdk"),
      "dir",
    );
    await verify(await generatedClient<T>(root, wit, orb, connection.remote), connection, root);
  } finally {
    try {
      await connection.close(expectedFailure);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
}

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "a 16 MiB Rust result streams under 64 KiB with ordinary calls between chunks",
  async () => {
    await withClient<Files>(nativeWit, "files", async (files, connection) => {
      const stats = await connection.remote.get("stream-stats", "main");
      const stream = await files.readFile(length, null, null);
      expect(await stats.counts()).toEqual({ started: 1, read: 0, stopped: 0 });
      let offset = 0;
      for await (const chunk of stream) {
        expect(chunk.byteLength).toBeLessThanOrEqual(frame - 9);
        expect(chunk.every((byte, index) => byte === (offset + index) % 251)).toBe(true);
        offset += chunk.byteLength;
        if (offset < frame) {
          expect(await stats.counts()).toEqual({ started: 1, read: 1, stopped: 0 });
          expect(connection.chunkSizes).toEqual([frame]);
        }
      }
      expect(offset).toBe(length);
      expect(await stats.counts()).toEqual({ started: 1, read: 256, stopped: 1 });
      expect(Math.max(...connection.chunkSizes)).toBe(frame);
    });
  },
  15_000,
);

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "the Rust server refuses a client above its stream limit and recovers after cancellation",
  async () => {
    await withClient<Files>(
      nativeWit,
      "files",
      async (files, connection) => {
        const stats = await connection.remote.get("stream-stats", "main");
        const stream = await files.readFile(length, null, frame);
        await expect(files.readFile(1, null, null)).rejects.toMatchObject({
          code: "exhausted",
          reason: "streams",
        });
        expect((await stream.next()).done).toBe(false);
        expect((await stream.next()).done).toBe(false);
        const pending = stream.next();
        expect(await stats.counts()).toEqual({
          started: 1,
          read: 1,
          stopped: 0,
        });
        await stream.return!();
        expect((await pending).done).toBe(true);
        for (let attempt = 0; ; attempt++) {
          if ((await stats.counts()).stopped === 1) break;
          if (attempt === 99) throw new Error("Cancelled producer did not settle");
        }
        const empty = await files.readFile(0, null, null);
        expect((await empty.next()).done).toBe(true);
      },
      { serverStreams: 1 },
    );
  },
);

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "forty concurrent generated calls use the default stream slots in call order",
  async () => {
    await withClient<Files>(nativeWit, "files", async (files, wire) => {
      const stats = await wire.remote.get("stream-stats", "main");
      const calls = Array.from({ length: 40 }, (_, index) => files.readFile(index + 1, null, null));
      const all = Promise.all(calls);
      void all.catch(() => {});
      const opened = await Promise.all(calls.slice(0, 32));
      const sent = () => wire.sent.filter(({ payload }) => payload?.method === "read-file");
      expect(sent()).toHaveLength(32);
      expect(await stats.counts()).toMatchObject({ started: 32, stopped: 0 });
      for (let index = 32; index < calls.length; index++) {
        const previous = opened.pop()!;
        if (index % 2 === 0) {
          expect((await previous.next()).done).toBe(false);
          expect((await previous.next()).done).toBe(true);
        } else {
          await previous.return!();
        }
        const next = await calls[index]!;
        expect(sent()).toHaveLength(index + 1);
        expect((await next.next()).value).toHaveLength(index + 1);
        opened.unshift(next);
      }
      for (const stream of opened) {
        for await (const chunk of stream) expect(chunk.length).toBeGreaterThan(0);
      }
      expect(await all).toHaveLength(40);
      expect(await stats.counts()).toMatchObject({ started: 40, stopped: 40 });
    });
  },
);

for (const maxStreams of [0, 1]) {
  test.skipIf(!process.env.TEMBRA_RPC_HOST)(
    `unsent ${maxStreams === 0 ? "refused" : "aborted"} stream calls leave no gaps in the Rust server's request history`,
    async () => {
      await withClient<Files>(
        nativeWit,
        "files",
        async (files, wire) => {
          const application = createHost();
          try {
            const open = maxStreams === 1 ? await files.readFile(0, null, null) : undefined;
            for (let index = 0; index < 4097; index++) {
              if (open) {
                await application.root(async (context) => {
                  const queued = files.readFile(1, null, null, context);
                  context.cancel();
                  await expect(queued).rejects.toMatchObject({
                    code: "cancelled",
                  });
                });
              } else {
                await expect(files.readFile(1, null, null)).rejects.toMatchObject({
                  code: "exhausted",
                  reason: "streams",
                });
              }
              expect(await wire.remote.installedOrbs()).toBeArray();
            }
            if (open) expect((await open.next()).done).toBe(true);
            const ids = wire.sent.flatMap(({ id }) => (id === undefined ? [] : [id]));
            expect(ids).toEqual(ids.map((_, index) => index + 1));
          } finally {
            await application.close();
          }
        },
        { maxStreams },
      );
    },
    30_000,
  );
}

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "a queued generated call can abort unsent and a disconnect rejects the remaining stream queue",
  async () => {
    await withClient<Files>(
      nativeWit,
      "files",
      async (files, wire) => {
        const application = createHost();
        try {
          const stats = await wire.remote.get("stream-stats", "main");
          const first = await files.readFile(0, null, null);
          await application.root(async (context) => {
            const cancelled = files.readFile(1, null, null, context);
            void cancelled.catch(() => {});
            context.cancel();
            await expect(cancelled).rejects.toMatchObject({
              code: "cancelled",
            });
          });
          const sent = () => wire.sent.filter(({ payload }) => payload?.method === "read-file");
          expect(sent()).toHaveLength(1);
          expect(wire.sent.some(({ op }) => op === "cancel")).toBe(false);
          const replacement = files.readFile(2, null, null);
          expect((await first.next()).done).toBe(true);
          const opened = await replacement;
          const queued = files.readFile(3, null, null);
          void queued.catch(() => {});
          expect(await stats.counts()).toMatchObject({
            started: 2,
            stopped: 1,
          });
          wire.remote.close();
          await expect(queued).rejects.toMatchObject({ code: "gone", reason: "connection" });
          await expect(opened.next()).rejects.toMatchObject({
            code: "gone",
            reason: "connection",
          });
          expect(sent().map(({ payload }) => payload?.input)).toEqual([
            "[0,null,null]",
            "[2,null,null]",
          ]);
        } finally {
          await application.close();
        }
      },
      { maxStreams: 1 },
    );
  },
);

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "a Rust producer error reaches the iterator after its partial bytes",
  async () => {
    await withClient<Files>(nativeWit, "files", async (files) => {
      const stream = await files.readFile(length, frame, null);
      expect((await stream.next()).done).toBe(false);
      expect((await stream.next()).done).toBe(false);
      await expect(stream.next()).rejects.toMatchObject({
        code: "unavailable",
        reason: "file_read",
        message: "fixture read failed",
      });
      expect((await stream.next()).done).toBe(true);
    });
  },
);

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "a Rust producer panic becomes a typed terminal and returns the stream slot",
  async () => {
    await withClient<Files>(nativeWit, "files", async (files, connection) => {
      const stats = await connection.remote.get("stream-stats", "main");
      const stream = await files.readFile(length, 0xffff_ffff, null);
      expect((await stream.next()).done).toBe(false);
      expect((await stream.next()).done).toBe(false);
      await expect(stream.next()).rejects.toMatchObject({
        code: "unavailable",
        reason: "callback",
      });
      expect(await stats.counts()).toMatchObject({ stopped: 1 });
      expect((await stream.next()).done).toBe(true);
      const empty = await files.readFile(0, null, null);
      expect((await empty.next()).done).toBe(true);
    });
  },
);

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "a reused stream ID fails the Rust channel after it ignores late controls",
  async () => {
    await withClient<Files>(
      nativeWit,
      "files",
      async (files, wire) => {
        const stream = await files.readFile(0, null, null);
        const id = wire.sent.at(-1)!.id!;
        expect((await stream.next()).done).toBe(true);
        await wire.send({ op: "cancel", payload: { id } });
        await wire.send({ op: "pull", payload: { id, bytes: 1 } });
        expect(await wire.remote.installedOrbs()).toBeArray();
        await wire.send({ id, op: "describe" });
        await expect(
          Promise.race([wire.child.exited, Bun.sleep(1000).then(() => 0)]),
        ).resolves.not.toBe(0);
      },
      { expectedFailure: "duplicate request id" },
    );
  },
);

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "losing the transport fails a pending stream read and settles the host",
  async () => {
    await withClient<Files>(nativeWit, "files", async (files, connection) => {
      const stream = await files.readFile(length, null, 0);
      const pending = stream.next();
      void pending.catch(() => {});
      connection.child.stdin.end();
      await expect(pending).rejects.toMatchObject({ code: "gone", reason: "connection" });
    });
  },
);

test.skipIf(!process.env.TEMBRA_RPC_HOST)(
  "a context can cancel after the Rust stream result arrives",
  async () => {
    await withClient<Files>(nativeWit, "files", async (files, connection) => {
      const application = createHost();
      try {
        await application.root(async (context) => {
          const stream = await files.readFile(length, null, frame, context);
          expect((await stream.next()).done).toBe(false);
          expect((await stream.next()).done).toBe(false);
          const pending = stream.next();
          void pending.catch(() => {});
          context.cancel();
          await expect(pending).rejects.toMatchObject({ code: "cancelled" });
          expect((await stream.next()).done).toBe(true);
          expect(connection.sent.some((frame) => frame.op === "cancel")).toBe(true);
        });
      } finally {
        await application.close();
      }
    });
  },
);

test.skipIf(noCompiled)(
  "a compiled component streams to the same generated TypeScript client",
  async () => {
    await withClient<Frames>(compiledWit, "frames", async (provider) => {
      const count = 32;
      const size = 16_384;
      let offset = 0;
      for await (const chunk of await provider.frames(count, size, 0)) {
        expect(
          chunk.every((byte, index) => {
            const position = offset + index;
            return byte === (Math.floor(position / size) + (position % size)) % 256;
          }),
        ).toBe(true);
        offset += chunk.byteLength;
      }
      expect(offset).toBe(count * size);
    });
  },
  15_000,
);

test.skipIf(noCompiled)(
  "a compiled stream refuses a call to its busy revision without blocking another revision",
  async () => {
    await withClient<Frames>(compiledWit, "frames", async (provider, wire) => {
      const stats = await wire.remote.get("stream-stats", "main");
      const stream = await provider.frames(32, 16_384, 0);
      const first = await stream.next();
      expect(first.done).toBe(false);
      const ping = Promise.allSettled([provider.ping(41)]);
      const other = stats.counts();
      expect(await ping).toMatchObject([
        {
          status: "rejected",
          reason: { code: "unavailable", reason: "wasm_executor_busy" },
        },
      ]);
      expect(await other).toMatchObject({ started: 0 });
      let received = first.value.byteLength;
      for await (const chunk of stream) {
        received += chunk.byteLength;
      }
      expect(received).toBe(32 * 16_384);
      expect(await provider.ping(41)).toBe(42);
    });
  },
);

test.skipIf(noCompiled)(
  "a compiled stream trap returns its slot without waiting for another pull",
  async () => {
    await withClient<Frames>(
      compiledWit,
      "frames",
      async (provider, wire, root) => {
        const native = await generatedClient<Files>(root, nativeWit, "files", wire.remote);
        const control = await wire.remote.get("control", "main");
        const trapped = await provider.frames(2, frame, 1);
        const id = wire.sent.at(-1)!.id;
        expect((await trapped.next()).done).toBe(false);
        const deadline = Date.now() + 3000;
        while (
          !wire.received.some(
            (message) => message.event === "stream-end" && message.payload?.id === id,
          )
        ) {
          if (Date.now() >= deadline)
            throw new Error("The producer did not publish its terminal between pulls");
          await Bun.sleep(5);
        }
        const replacement = await native.readFile(0, null, null);
        expect((await replacement.next()).done).toBe(true);
        expect(await control.errors()).toMatchObject([
          { code: "unavailable", reason: "wasm_executor" },
        ]);
        await expect(trapped.next()).rejects.toMatchObject({
          code: "unavailable",
          reason: "wasm_executor",
        });
        expect((await trapped.next()).done).toBe(true);
        expect(
          wire.sent.filter((message) => message.op === "pull" && message.payload?.id === id),
        ).toHaveLength(1);
      },
      { maxStreams: 1, serverStreams: 1 },
    );
  },
);
