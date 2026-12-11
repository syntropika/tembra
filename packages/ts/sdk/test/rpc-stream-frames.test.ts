import { expect, test } from "bun:test";
import { Buffer } from "node:buffer";
import { jsonCodec } from "../src/codec.ts";
import { RemoteHost, type Limits } from "../src/rpc.ts";
import { witClient, type WitClientSchema } from "../src/runtime/wit-client.ts";

const schema = {
  identity: "test:orb/files",
  signature: "test",
  resources: {},
  functions: { read: { params: [], result: 0 } },
  types: [{ id: 0, definition: { kind: { stream: "u8" } } }],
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
          frame({ event: "ready", payload: { version: 2, maxPending: 1, maxFrame: 65_536 } });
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

test("the receiving stream limit cancels excess heads and recovers after return before reading", async () => {
  const wire = await peer({ maxStreams: 1 });
  try {
    const first = await wire.start();
    wire.frame({ id: first.id, ok: { stream: first.id } });
    const stream = await first.result;
    const excess = await wire.start();
    wire.frame({ id: excess.id, ok: { stream: excess.id } });
    await expect(excess.result).rejects.toMatchObject({ code: "exhausted", reason: "streams" });
    expect(wire.sent.at(-1)).toMatchObject({ op: "cancel", payload: { id: excess.id } });
    await stream.return!();
    expect(wire.sent.at(-1)).toMatchObject({ op: "cancel", payload: { id: first.id } });
    wire.frame({ event: "stream-end", payload: { id: first.id } });
    const next = await wire.start();
    wire.frame({ id: next.id, ok: { stream: next.id } });
    await (
      await next.result
    ).return!();
  } finally {
    wire.remote.close();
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
