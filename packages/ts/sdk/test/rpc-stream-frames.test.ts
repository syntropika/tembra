import { expect, spyOn, test } from "bun:test";
import { Buffer } from "node:buffer";
import { createHost } from "../src/node.ts";
import type { Context } from "../src/runtime/context.ts";
import { jsonCodec } from "../src/codec.ts";
import { RemoteHost, type Limits } from "../src/rpc.ts";
import { witClient, type WitClientSchema, type WitResource } from "../src/runtime/wit-client.ts";

const identity = "test:orb/files";
const schema = {
  identity,
  signature: "test",
  resources: { file: 1 },
  functions: {
    read: { params: [], result: 0 },
    "read-sized": { params: [{ name: "size", type: "u32" }], result: 0 },
    "read-owned": { params: [{ name: "file", type: 2 }], result: 0 },
    open: { params: [], result: 2 },
  },
  types: [
    { id: 0, definition: { kind: { stream: "u8" } } },
    { id: 1, definition: { kind: "resource", owner: identity, name: "file" } },
    { id: 2, definition: { kind: { handle: { own: 1 } } } },
  ],
  javascriptNames: {},
} satisfies WitClientSchema;

/** Negotiate normally and leave stream replies under the test's control. */
async function peer(options: Limits = {}) {
  let receive = (_bytes: Uint8Array) => {};
  const sent: { id: number; op: string; payload: unknown }[] = [];
  const frame = (value: unknown) => receive(jsonCodec.serialize(value));
  const remote = new RemoteHost(
    {
      listen(onFrame) {
        receive = onFrame;
        return () => {};
      },
      send(bytes) {
        const request = jsonCodec.deserialize(bytes) as (typeof sent)[number];
        const { id, op } = request;
        sent.push(request);
        if (op === "hello")
          frame({ event: "ready", payload: { version: 2, maxPending: 64, maxFrame: 65_536 } });
        else if (op === "get")
          frame({ id, ok: { reference: 1, methods: ["read"], resources: 1, signature: "test" } });
      },
      close() {},
    },
    { maxPending: 1, ...options },
  );
  const client = witClient(await remote.get(schema.identity, "main"), schema);
  return {
    remote,
    sent,
    frame,
    /** Submit a checked stream call even when the frame must wait in the window. */
    call: (context?: Context) => client.call<AsyncIterableIterator<Uint8Array>>("read", [context]),
    client,
    chunk(id: number) {
      const buffer = Buffer.alloc(10);
      buffer[0] = 0xff;
      buffer.writeBigUInt64LE(BigInt(id), 1);
      buffer[9] = 42;
      receive(buffer);
      return buffer;
    },
    /** Start a call and provide its wire ID after it enters the transport. */
    async start() {
      const result = client.call<AsyncIterableIterator<Uint8Array>>("read", []);
      void result.catch(() => {});
      await Promise.resolve();
      const request = sent.at(-1)!;
      expect(request.op).toBe("call");
      return { result, id: request.id };
    },
  };
}

test("stream reservations cover pending heads, cancellation settlement and initial refusals", async () => {
  const wire = await peer({ maxStreams: 1, maxPending: 4 });
  try {
    const first = await wire.start();
    const waiting = wire.call();
    const afterRefusal = wire.call();
    void waiting.catch(() => {});
    void afterRefusal.catch(() => {});
    const calls = () => wire.sent.filter(({ op }) => op === "call").map(({ id }) => id);
    expect(calls()).toEqual([first.id]);
    wire.frame({ id: first.id, ok: { stream: first.id } });
    const stream = await first.result;
    await stream.return!();
    expect(wire.sent.at(-1)).toMatchObject({ op: "cancel", payload: { id: first.id } });
    expect(calls()).toEqual([first.id]);
    wire.frame({ event: "stream-end", payload: { id: first.id } });
    expect(calls()).toEqual([first.id, first.id + 1]);
    wire.frame({
      id: first.id + 1,
      error: { code: "exhausted", reason: "streams", message: "server stream limit" },
    });
    await expect(waiting).rejects.toMatchObject({ code: "exhausted", reason: "streams" });
    expect(calls()).toEqual([first.id, first.id + 1, first.id + 2]);
    wire.frame({ id: first.id + 2, ok: { stream: first.id + 2 } });
    wire.frame({ event: "stream-end", payload: { id: first.id + 2 } });
    await expect((await afterRefusal).next()).resolves.toMatchObject({ done: true });
  } finally {
    wire.remote.close();
  }
});

test("stream headers end the caller deadline while the consumer still controls cancellation", async () => {
  const wire = await peer({ maxStreams: 1 });
  const host = createHost({ now: () => 0 });
  let now = 0;
  const clock = spyOn(performance, "now").mockImplementation(() => now);
  try {
    await host.root(async (context) => {
      const opening = wire.call(context.withDeadline(20));
      const { id } = wire.sent.at(-1)!;
      expect(wire.sent.at(-1)).toMatchObject({ op: "call", payload: { timeoutMs: 20 } });
      wire.frame({ id, ok: { stream: id } });
      const stream = await opening;

      now = 21;
      const reading = stream.next();
      expect(wire.sent.at(-1)).toMatchObject({ op: "pull", payload: { id } });
      wire.chunk(id);
      await expect(reading).resolves.toEqual({ done: false, value: new Uint8Array([42]) });
      const queued = wire.call();
      expect(wire.sent.filter(({ op }) => op === "call")).toHaveLength(1);
      context.cancel();
      expect(wire.sent.at(-1)).toMatchObject({ op: "cancel", payload: { id } });
      wire.frame({ event: "stream-end", payload: { id } });
      const replacement = wire.sent.at(-1)!.id;
      wire.frame({ id: replacement, ok: { stream: replacement } });
      wire.frame({ event: "stream-end", payload: { id: replacement } });
      await expect((await queued).next()).resolves.toMatchObject({ done: true });
    });
  } finally {
    clock.mockRestore();
    wire.remote.close();
    await host.close();
  }
});

test("stream calls wait for ordinary request queue credit", async () => {
  for (const options of [{ maxQueued: 1 }, { maxQueuedBytes: 0 }]) {
    const wire = await peer({ maxStreams: 1, ...options });
    try {
      const { result, id } = await wire.start();
      wire.frame({ id, ok: { stream: id } });
      await result;
      const queued = wire.call();
      const blocked = wire.call();
      const outcomes = Promise.allSettled([queued, blocked]);
      expect(wire.sent.filter(({ op }) => op === "call")).toHaveLength(1);
      const ordinary = wire.remote.installedOrbs();
      const request = wire.sent.at(-1)!;
      expect(request.op).toBe("describe");
      wire.frame({ id: request.id, ok: [] });
      await expect(ordinary).resolves.toEqual([]);
      wire.remote.close();
      for (const outcome of await outcomes) {
        expect(outcome).toMatchObject({
          status: "rejected",
          reason: { code: "gone", reason: "connection" },
        });
      }
    } finally {
      wire.remote.close();
    }
  }
});

for (const binary of [false, true]) {
  test(`a premature ${binary ? "chunk" : "terminal"} rejects the pending stream call`, async () => {
    const wire = await peer();
    try {
      const { result, id } = await wire.start();
      if (binary) wire.chunk(id);
      else wire.frame({ event: "stream-end", payload: { id } });
      wire.frame({ id, ok: { stream: id } });
      await expect(result).rejects.toMatchObject({ code: "invalid", reason: "rpc_frame" });
    } finally {
      wire.remote.close();
    }
  });
}

test("a chunk owns its data even when the transport reuses its Node Buffer", async () => {
  const wire = await peer();
  try {
    const { result, id } = await wire.start();
    wire.frame({ id, ok: { stream: id } });
    const stream = await result;
    const read = stream.next();
    wire.chunk(id).fill(0);
    expect((await read).value).toEqual(new Uint8Array([42]));
    await stream.return!();
  } finally {
    wire.remote.close();
  }
});

for (const [label, fields] of [
  ["unknown event", { event: "unrecognized", payload: {} }],
  ["known event with response fields", { event: "state", payload: { reference: 1 }, ok: null }],
  ["response with both outcomes", { ok: null, error: { code: "gone", reason: "x", message: "x" } }],
  ["response without an outcome", {}],
  ["response with a malformed error", { error: { code: "bogus", reason: 7, message: "x" } }],
] as const) {
  test(`a ${label} fails the connection before admitting queued work`, async () => {
    const wire = await peer();
    try {
      const running = wire.remote.installedOrbs();
      const waiting = wire.remote.installedOrbs();
      const outcomes = Promise.allSettled([running, waiting]);
      const id = wire.sent.at(-1)!.id;
      wire.frame({ id, ...fields });
      expect(wire.sent.filter(({ op }) => op === "describe")).toHaveLength(1);
      wire.frame({ id, ok: [] });
      wire.remote.close();
      for (const outcome of await outcomes)
        expect(outcome).toMatchObject({
          status: "rejected",
          reason: { code: "invalid", reason: "rpc_frame" },
        });
    } finally {
      wire.remote.close();
    }
  });
}

test("two queued stream calls own their encoded bytes when a codec reuses a Node Buffer", async () => {
  const scratch = Buffer.alloc(4096);
  const wire = await peer({
    maxStreams: 1,
    codec: {
      ...jsonCodec,
      serialize(value) {
        const bytes = jsonCodec.serialize(value);
        scratch.set(bytes);
        return scratch.subarray(0, bytes.length);
      },
    },
  });
  const calls = () =>
    wire.sent.filter(({ op }) => op === "call") as {
      id: number;
      payload: { input: string };
    }[];
  try {
    const { result, id } = await wire.start();
    wire.frame({ id, ok: { stream: id } });
    await result;
    const queued = [12, 34].map((size) =>
      wire.client.call<AsyncIterableIterator<Uint8Array>>("read-sized", [size]),
    );
    const settled = Promise.all(queued);
    void settled.catch(() => {});
    expect(calls()).toHaveLength(1);
    wire.frame({ event: "stream-end", payload: { id } });
    for (const [offset, input] of ["[12]", "[34]"].entries()) {
      const current = calls().at(-1)!;
      expect(current).toMatchObject({
        id: id + offset + 1,
        payload: { input },
      });
      wire.frame({ id: current.id, ok: { stream: current.id } });
      wire.frame({ event: "stream-end", payload: { id: current.id } });
    }
    expect(await settled).toHaveLength(2);
  } finally {
    wire.remote.close();
  }
});

for (const valid of [false, true]) {
  test(`an aborted stream call validates its late ${valid ? "valid" : "invalid"} head`, async () => {
    const wire = await peer({ maxStreams: 1 });
    const application = createHost();
    try {
      await application.root(async (context) => {
        const cancelled = wire.call(context);
        const id = wire.sent.at(-1)!.id;
        expect(wire.sent.at(-1)?.op).toBe("call");
        const queued = wire.call();
        void queued.catch(() => {});
        context.cancel();
        await expect(cancelled).rejects.toMatchObject({ code: "cancelled" });
        wire.frame({ id, ok: valid ? { stream: id } : null });
        const calls = () => wire.sent.filter(({ op }) => op === "call");
        expect(calls()).toHaveLength(1);
        if (valid) {
          expect(wire.remote.channel.closed).toBe(false);
          wire.frame({ event: "stream-end", payload: { id } });
          expect(calls()).toHaveLength(2);
          const next = calls()[1]!.id;
          wire.frame({ id: next, ok: { stream: next } });
          wire.frame({ event: "stream-end", payload: { id: next } });
          await expect((await queued).next()).resolves.toMatchObject({
            done: true,
          });
        } else {
          expect(wire.remote.channel.closed).toBe(true);
          await expect(queued).rejects.toMatchObject({
            code: "invalid",
            reason: "rpc_frame",
          });
        }
      });
    } finally {
      wire.remote.close();
      await application.close();
    }
  });
}

test("aborting a queued stream call releases its consumed own argument through the cleanup window", async () => {
  const wire = await peer({ maxStreams: 1 });
  const application = createHost();
  try {
    const opening = wire.client.call<WitResource>("open", []);
    const descriptor = {
      reference: 2,
      token: "a".repeat(64),
      interface: schema.identity,
      name: "file",
      revision: "1",
    };
    wire.frame({
      id: wire.sent.at(-1)!.id,
      ok: { output: "0", owned: [descriptor] },
    });
    const owned = await opening;
    const first = await wire.start();
    wire.frame({ id: first.id, ok: { stream: first.id } });
    await first.result;
    // Keep the ordinary request window full as well as the stream window.
    const ordinary = wire.remote.installedOrbs();
    const ordinaryId = wire.sent.at(-1)!.id;
    const before = wire.sent.length;
    await application.root(async (context) => {
      const queued = wire.client.call("read-owned", [owned, context]);
      context.cancel();
      await expect(queued).rejects.toMatchObject({ code: "cancelled" });
    });
    expect(wire.sent.slice(before)).toEqual([
      {
        id: ordinaryId + 1,
        op: "release",
        payload: { reference: 2, resource: descriptor },
      },
    ]);
    wire.frame({ id: ordinaryId + 1, ok: null });
    wire.frame({ id: ordinaryId, ok: [] });
    await ordinary;
    wire.frame({ event: "stream-end", payload: { id: first.id } });
    expect(wire.sent).toHaveLength(before + 1);
  } finally {
    wire.remote.close();
    await application.close();
  }
});
