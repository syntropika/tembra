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

async function withClient<T>(
  wit: URL,
  orb: string,
  verify: (client: T, connection: ReturnType<typeof connect>) => Promise<void>,
) {
  const root = await mkdtemp(
    path.join(process.env.TEMBRA_TEST_ARTIFACTS ?? tmpdir(), "tembra-rpc-streams-"),
  );
  const connection = connect("native", {
    maxFrame: frame,
    maxPending: 1,
    serverPending: 1,
    maxStreams: 1,
  });
  try {
    const [file] = await client({
      wit: wit.pathname,
      out: root,
      world: orb === "files" ? "provider" : "producer",
    });
    expect(await Bun.file(file!).text()).toContain("Promise<AsyncIterableIterator<Uint8Array>>");
    await writeFile(path.join(root, "package.json"), '{"type":"module"}');
    await mkdir(path.join(root, "node_modules/@syntropika"), { recursive: true });
    await symlink(
      new URL("../", import.meta.url).pathname,
      path.join(root, "node_modules/@syntropika/tembra-sdk"),
      "dir",
    );
    const { get } = (await import(file!)) as {
      get(remote: RemoteHost, address: { orb: string; key: string }): Promise<T>;
    };
    await verify(await get(connection.remote, { orb, key: "main" }), connection);
  } finally {
    try {
      await connection.close();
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
  "a stream slot is refused before execution and reused after a partial cancellation",
  async () => {
    await withClient<Files>(nativeWit, "files", async (files, connection) => {
      const stats = await connection.remote.get("stream-stats", "main");
      const stream = await files.readFile(length, null, frame);
      await expect(files.readFile(1, null, null)).rejects.toMatchObject({
        code: "exhausted",
        reason: "streams",
      });
      expect((await stream.next()).done).toBe(false);
      expect((await stream.next()).done).toBe(false);
      const pending = stream.next();
      expect(await stats.counts()).toEqual({ started: 1, read: 1, stopped: 0 });
      await stream.return!();
      expect((await pending).done).toBe(true);
      for (let attempt = 0; ; attempt++) {
        if ((await stats.counts()).stopped === 1) break;
        if (attempt === 99) throw new Error("Cancelled producer did not settle");
      }
      const empty = await files.readFile(0, null, null);
      expect((await empty.next()).done).toBe(true);
    });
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

test.skipIf(!process.env.TEMBRA_RPC_HOST || !process.env.TEMBRA_RPC_STREAM_COMPONENT)(
  "a compiled component streams to the same generated TypeScript client",
  async () => {
    const wit = new URL(
      "../../../../crates/executor-wasm/tests/wit/streams/streams.wit",
      import.meta.url,
    );
    await withClient<{ frames(count: number, size: number, mode: number): Promise<Stream> }>(
      wit,
      "frames",
      async (provider) => {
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
      },
    );
  },
  15_000,
);
