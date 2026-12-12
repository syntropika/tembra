import { expect, test } from "bun:test";
import { jsonCodec } from "../src/codec.ts";
import { RemoteHost, type Limits, type Transport } from "../src/rpc.ts";
import type { Wire } from "../src/infrastructure/rpc/channel.ts";

/** Hold peer frames explicitly so tests can observe admission independently of replies. */
function connection(options: Limits = {}) {
  let receive = (_bytes: Uint8Array) => {};
  const sent: Wire[] = [];
  const closed: unknown[] = [];
  const transport: Transport = {
    send(bytes) {
      sent.push(jsonCodec.deserialize(bytes) as Wire);
    },
    listen(onFrame) {
      receive = onFrame;
      return () => {
        receive = () => {};
      };
    },
    close(error) {
      closed.push(error);
    },
  };
  const frame = (value: Wire) => receive(jsonCodec.serialize(value));
  const remote = new RemoteHost(transport, options);
  return {
    remote,
    sent,
    closed,
    transport,
    frame,
    announce: (maxPending = 2, maxFrame = 1024 * 1024) =>
      frame({ event: "ready", payload: { version: 2, maxPending, maxFrame } }),
    requests: () => sent.filter((value) => value.id !== undefined),
    reply: (id: number) => frame({ id, ok: id }),
  };
}

test("requests wait for the required announcement, then use the smaller FIFO window", async () => {
  for (const [client, server] of [
    [5, 2],
    [2, 5],
  ] as const) {
    const wire = connection({ maxPending: client });
    const calls = Array.from({ length: 6 }, () => wire.remote.installedOrbs());
    expect(wire.sent).toEqual([{ op: "hello", payload: { version: 2, maxFrame: 1048576 } }]);
    wire.announce(server);
    await wire.remote.ready;
    expect(wire.requests().map((value) => value.id)).toEqual([1, 2]);
    for (let id = 1; id <= 6; id++) {
      wire.reply(id);
      expect(wire.requests().map((value) => value.id)).toEqual(
        Array.from({ length: Math.min(6, id + 2) }, (_, index) => index + 1),
      );
    }
    expect(await Promise.all(calls)).toEqual([1, 2, 3, 4, 5, 6]);
    wire.remote.close();
  }
});

test("queued cancellation removes unsent work and returns its count and byte budgets", async () => {
  const wire = connection({ maxQueued: 1, maxQueuedBytes: 128 });
  wire.announce(1);
  const active = wire.remote.installedOrbs();
  const controller = new AbortController();
  const cause = new Error("cancel before delivery");
  const queued = wire.remote.request("describe", null, controller.signal);
  await expect(wire.remote.installedOrbs()).rejects.toMatchObject({ reason: "pending_requests" });
  controller.abort(cause);
  await expect(queued).rejects.toBe(cause);
  const replacement = wire.remote.installedOrbs();
  expect(wire.requests().map((value) => value.id)).toEqual([1]);
  expect(wire.sent.some((value) => value.op === "cancel")).toBe(false);
  wire.reply(1);
  expect(wire.requests().map((value) => value.id)).toEqual([1, 2]);
  wire.reply(2);
  expect(await active).toBe(1);
  expect(await replacement).toBe(2);
  wire.remote.close();
});

test("a cancelled delivered call keeps its slot until the server replies", async () => {
  const wire = connection();
  wire.announce(1);
  const controller = new AbortController();
  const call = wire.remote.request(
    "call",
    { reference: 1, method: "wait", arguments: [] },
    controller.signal,
  );
  const next = wire.remote.installedOrbs();
  controller.abort();
  await expect(call).rejects.toMatchObject({ name: "AbortError" });
  expect(wire.requests()).toHaveLength(1);
  expect(wire.sent.at(-1)).toEqual({ op: "cancel", payload: { id: 1 } });
  wire.reply(1);
  expect(wire.requests().map((value) => value.id)).toEqual([1, 2]);
  wire.reply(2);
  expect(await next).toBe(2);
  wire.remote.close();
});

test("queued arguments are captured, and queue bytes are bounded independently of frame size", async () => {
  const wire = connection({ maxFrame: 1024, maxQueuedBytes: 128 });
  wire.announce(1, 1024);
  const active = wire.remote.installedOrbs();
  const payload = { value: 1 };
  const queued = wire.remote.request("describe", payload);
  payload.value = 9;
  await expect(wire.remote.request("describe", { text: "x".repeat(200) })).rejects.toMatchObject({
    reason: "frame_size",
  });
  wire.reply(1);
  expect(wire.requests().at(-1)?.payload).toEqual({ value: 1 });
  wire.reply(2);
  await Promise.all([active, queued]);
  expect(wire.remote.channel.closed).toBe(false);
  wire.remote.close();
});

test("frames prepared before readiness are rechecked against the announced size", async () => {
  const wire = connection({ maxFrame: 1024 });
  const oversized = wire.remote.request("describe", "x".repeat(300));
  const valid = wire.remote.installedOrbs();
  wire.announce(1, 128);
  await expect(oversized).rejects.toMatchObject({ reason: "frame_size" });
  expect(wire.requests().map((value) => value.id)).toEqual([1]);
  wire.reply(1);
  expect(await valid).toBe(1);
  wire.remote.close();
});

test("queued frames own their bytes when a codec reuses its output buffer", async () => {
  const buffer = new Uint8Array(1024);
  const wire = connection({
    codec: {
      ...jsonCodec,
      serialize(value) {
        const bytes = jsonCodec.serialize(value);
        buffer.set(bytes);
        return buffer.subarray(0, bytes.length);
      },
    },
  });
  wire.announce(1);
  const calls = [1, 2, 3].map((value) => wire.remote.request("describe", { value }));
  for (let id = 1; id <= 3; id++) wire.reply(id);
  expect(wire.requests().map((frame) => [frame.id, frame.payload.value])).toEqual([
    [1, 1],
    [2, 2],
    [3, 3],
  ]);
  await Promise.all(calls);
  wire.remote.close();
});

test("release has its own window while ordinary work is full", async () => {
  const wire = connection();
  wire.announce(1);
  const active = wire.remote.installedOrbs();
  const queued = wire.remote.installedOrbs();
  const released = wire.remote.request("release", { reference: 7 });
  expect(wire.requests().map((value) => value.op)).toEqual(["describe", "release"]);
  wire.reply(2);
  await released;
  expect(wire.requests()).toHaveLength(2);
  wire.reply(1);
  wire.reply(3);
  await Promise.all([active, queued]);
  wire.remote.close();
});

test("closing rejects active and queued requests with the original cause without sending them", async () => {
  for (const announced of [false, true]) {
    const wire = connection();
    if (announced) wire.announce(1);
    const calls = [wire.remote.installedOrbs(), wire.remote.installedOrbs()];
    const outcome = Promise.allSettled(calls);
    const cause = new Error("disconnected");
    wire.remote.channel.close(cause);
    expect(await outcome).toEqual(calls.map(() => ({ status: "rejected", reason: cause })));
    if (!announced) await expect(wire.remote.ready).rejects.toBe(cause);
    expect(wire.requests()).toHaveLength(announced ? 1 : 0);
    expect(wire.closed).toEqual([cause]);
  }
});

for (const payload of [
  null,
  {},
  { maxPending: 2, maxFrame: 128 },
  { version: 1, maxPending: 2, maxFrame: 128 },
  { version: 2, maxPending: 0, maxFrame: 128 },
  { version: 2, maxPending: 2, maxFrame: -1 },
  { version: 2, maxPending: 1.5, maxFrame: 128 },
]) {
  test(`invalid announced limits close the channel: ${JSON.stringify(payload)}`, async () => {
    const wire = connection();
    const call = wire.remote.installedOrbs();
    wire.frame({ event: "ready", payload });
    await expect(call).rejects.toMatchObject({ code: "invalid", reason: "rpc_frame" });
    await expect(wire.remote.ready).rejects.toMatchObject({ reason: "rpc_frame" });
    expect(wire.requests()).toHaveLength(0);
  });
}

test("responses before the announcement and repeated announcements are protocol errors", async () => {
  for (const repeated of [false, true]) {
    const wire = connection();
    if (repeated) wire.announce();
    const call = wire.remote.installedOrbs();
    if (repeated) wire.announce();
    else wire.reply(1);
    await expect(call).rejects.toMatchObject({ reason: "rpc_frame" });
    expect(wire.remote.channel.closed).toBe(true);
  }
});

test("a local preparation failure drains the next request without replaying the failed one", async () => {
  const wire = connection({ maxFrame: 256 });
  wire.announce(1, 128);
  const active = wire.remote.installedOrbs();
  const bad = wire.remote.request("describe", "x".repeat(200));
  const good = wire.remote.installedOrbs();
  await expect(bad).rejects.toMatchObject({ reason: "frame_size" });
  wire.reply(1);
  expect(wire.requests().map((value) => value.id)).toEqual([1, 2]);
  wire.reply(2);
  await Promise.all([active, good]);
  wire.remote.close();
});

test("zero waiting capacity still permits requests after the required announcement", async () => {
  const wire = connection({ maxQueued: 0 });
  wire.announce(1);
  await wire.remote.ready;
  const active = wire.remote.installedOrbs();
  await expect(wire.remote.installedOrbs()).rejects.toMatchObject({ reason: "pending_requests" });
  wire.reply(1);
  expect(await active).toBe(1);
  wire.remote.close();
});

test("a failed cancellation frame closes queued work instead of returning uncertain capacity", async () => {
  const wire = connection();
  wire.announce(1);
  const controller = new AbortController();
  const active = wire.remote.request("describe", null, controller.signal);
  const queued = wire.remote.installedOrbs().catch((error: unknown) => error);
  const cause = new Error("cancel transport failed");
  wire.transport.send = () => {
    throw cause;
  };
  controller.abort();
  await expect(active).rejects.toMatchObject({ name: "AbortError" });
  expect(await queued).toBe(cause);
  expect(wire.closed).toEqual([cause]);
  expect(wire.requests()).toHaveLength(1);
});
