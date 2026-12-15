import { expect, spyOn, test } from "bun:test";
import { jsonCodec } from "../src/codec.ts";
import { KernelOp } from "../src/bridge/commands.ts";
import { createHost, readyWithContext } from "../src/node.ts";
import { orb } from "../src/orb.ts";
import { RemoteHost, serve, type Transport } from "../src/rpc.ts";

/** Hold exactly one ordinary reply until the peer reads it. */
function carrier(
  deliver: (bytes: Uint8Array, receive: (bytes: Uint8Array) => void) => void = (bytes, receive) =>
    receive(bytes),
) {
  let serverReceive = (_bytes: Uint8Array) => {};
  let clientReceive = (_bytes: Uint8Array) => {};
  let output: Uint8Array | undefined;
  let readable = Promise.withResolvers<void>();
  const controls: Uint8Array[] = [];
  const requests: unknown[] = [];
  const closed: unknown[] = [];
  const blocked = Promise.withResolvers<void>();
  let capacity = Promise.withResolvers<void>();
  const server: Transport = {
    send(frame) {
      expect(output).toBeUndefined();
      output = frame;
      readable.resolve();
    },
    waitForCapacity() {
      if (!output) return;
      blocked.resolve();
      return capacity.promise;
    },
    sendControl: (frame) => clientReceive(frame),
    listen(receive) {
      serverReceive = receive;
      return () => {
        serverReceive = () => {};
      };
    },
    close(error) {
      closed.push(error);
      capacity.resolve();
    },
  };
  const client: Transport = {
    send(frame) {
      requests.push(jsonCodec.deserialize(frame));
      deliver(frame, serverReceive);
    },
    sendControl(frame) {
      controls.push(frame);
      deliver(frame, serverReceive);
    },
    listen(receive) {
      clientReceive = receive;
      return () => {
        clientReceive = () => {};
      };
    },
    close() {},
  };
  return {
    server,
    client,
    controls,
    requests,
    closed,
    blocked: blocked.promise,
    waitForReply: () => readable.promise,
    async read() {
      await readable.promise;
      const frame = output!;
      output = undefined;
      readable = Promise.withResolvers<void>();
      const returned = capacity;
      capacity = Promise.withResolvers<void>();
      clientReceive(frame);
      returned.resolve();
      return frame;
    },
  };
}

test("ready replies survive saturation, pause admission and leave a path for large cancellation", async () => {
  const wire = carrier();
  const host = createHost();
  const running = Promise.withResolvers<void>();
  const released = Promise.withResolvers<void>();
  const cancelled = Promise.withResolvers<void>();
  const entered: number[] = [];
  await host.install(
    orb({
      name: "held",
      apiVersion: 1,
      services: {
        held: {
          create: () => ({}),
          methods: {
            async run(_value, ctx, index: number) {
              entered.push(index);
              if (index === 3) {
                const abort = Promise.withResolvers<void>();
                ctx.signal.addEventListener("abort", () => abort.resolve(), { once: true });
                running.resolve();
                await abort.promise;
                cancelled.resolve();
                ctx.check();
              } else if (index <= 2) {
                await released.promise;
              }
              return index;
            },
          },
        },
      },
    }),
  );
  const codec = {
    ...jsonCodec,
    serialize(value: unknown) {
      if (typeof value === "object" && value !== null && "op" in value && value.op === "cancel")
        return jsonCodec.serialize({ ...value, padding: "x".repeat(8192) });
      return jsonCodec.serialize(value);
    },
  };
  const server = serve(host, wire.server, { principal: "reader", maxPending: 4 });
  const remote = new RemoteHost(wire.client, { codec });
  try {
    const acquiring = remote.request("get", { service: "held", key: ["main"] });
    await wire.read();
    const { reference } = await acquiring;
    const call = (index: number, signal?: AbortSignal) =>
      remote.request("call", { reference, method: "run", arguments: [index] }, signal);
    const first = call(1);
    const second = call(2);
    const abort = new AbortController();
    const interrupted = call(3, abort.signal);
    await running.promise;
    released.resolve();
    await wire.blocked;
    const fourth = call(4);
    abort.abort();
    await expect(interrupted).rejects.toMatchObject({ name: "AbortError" });
    await cancelled.promise;
    expect(wire.controls.at(-1)!.length).toBeGreaterThan(4096);
    expect(jsonCodec.deserialize(wire.controls.at(-1)!)).toMatchObject({ op: "cancel" });
    await expect(remote.request("release", { reference: 999 })).resolves.toBeNull();
    expect(entered).toEqual([1, 2, 3]);
    expect(wire.closed).toEqual([]);
    for (let count = 0; count < 4; count++) await wire.read();
    expect(await Promise.all([first, second, fourth])).toEqual([1, 2, 4]);
    expect(entered).toEqual([1, 2, 3, 4]);
    expect(wire.closed).toEqual([]);
  } finally {
    released.resolve();
    remote.close();
    server.close();
    await host.close();
  }
});

test("a buffered call keeps its receiver across a later release", async () => {
  const wire = carrier();
  const host = createHost();
  const entered: number[] = [];
  await host.install(
    orb({
      name: "held",
      apiVersion: 1,
      services: {
        held: {
          create: () => ({}),
          methods: {
            run(_value, _ctx, index: number) {
              entered.push(index);
              return index;
            },
          },
        },
      },
    }),
  );
  const server = serve(host, wire.server, { principal: "reader" });
  const remote = new RemoteHost(wire.client);
  try {
    const acquiring = remote.request("get", { service: "held", key: ["main"] });
    await wire.read();
    const { reference } = await acquiring;
    const filler = remote.request("describe", null);
    await wire.waitForReply();

    const calling = (index: number) =>
      remote.request("call", { reference, method: "run", arguments: [index] });
    const first = calling(1);
    await wire.blocked;
    await expect(remote.request("release", { reference })).resolves.toBeNull();
    const later = calling(2);
    expect(entered).toEqual([]);

    await wire.read();
    await filler;
    const results = Promise.allSettled([first, later]);
    await wire.read();
    await wire.read();
    expect(await results).toEqual([
      { status: "fulfilled", value: 1 },
      {
        status: "rejected",
        reason: expect.objectContaining({ code: "forbidden", reason: "method" }),
      },
    ]);
    expect(entered).toEqual([1]);
    expect(host.diagnostics().references).toBe(0);
  } finally {
    remote.close();
    server.close();
    await host.close();
  }
});

for (const [frame, code, reason] of [
  [{ op: "cancel", payload: { id: "3" } }, "invalid", "rpc_request"],
  [{ op: "cancel", id: null, payload: { id: 3 } }, "invalid", "rpc_request"],
  [{ op: "pull", payload: { id: 3, bytes: 65_536 } }, "invalid", "rpc_request"],
  [{ op: "release", id: 3, payload: {} }, "invalid", "rpc_request"],
  [{ op: "cancel", payload: { id: 3 }, padding: "x".repeat(65_536) }, "exhausted", "frame_size"],
] as const) {
  test(`server reports ${code}/${reason} for malformed or oversized ${frame.op}`, async () => {
    const host = createHost();
    const wire = carrier();
    serve(host, wire.server, { principal: "reader", maxFrame: 65_536 });
    wire.client.send(
      jsonCodec.serialize({ op: "hello", payload: { version: 2, maxFrame: 65_536 } }),
    );
    wire.client.send(jsonCodec.serialize(frame));
    expect(wire.closed).toEqual([expect.objectContaining({ code, reason })]);
    await host.close();
  });
}

test("RPC deadlines spend time waiting for credit and cancellation bypasses saturated replies", async () => {
  const wire = carrier();
  const host = createHost({ now: () => 0 });
  const entered = Promise.withResolvers<number | undefined>();
  const cancelled = Promise.withResolvers<void>();
  await host.install(
    orb({
      name: "deadline",
      apiVersion: 1,
      services: {
        timed: {
          methods: {
            async block(_state, ctx) {
              const stopped = Promise.withResolvers<void>();
              ctx.signal.addEventListener("abort", () => stopped.resolve(), { once: true });
              entered.resolve(ctx.deadline());
              await stopped.promise;
              cancelled.resolve();
              ctx.check();
            },
            readyWithContext: (_state, ctx) => ctx.deadline(),
          },
        },
      },
    }),
  );
  // One running call and one buffered response exhaust the negotiated ordinary window.
  const server = serve(host, wire.server, { principal: "reader", maxPending: 2 });
  const remote = new RemoteHost(wire.client);
  let now = 0;
  const clock = spyOn(performance, "now").mockImplementation(() => now);
  try {
    const acquiring = remote.get("timed", "main");
    await wire.read();
    const reference = await acquiring;
    await host.root(async (cancelRoot) => {
      await readyWithContext(reference, cancelRoot);
      const running = reference.block(cancelRoot.withDeadline(20));
      expect(await entered.promise).toBe(20);
      const filler = remote.installedOrbs();
      await wire.waitForReply();
      await host.root(async (queuedRoot) => {
        const queued = reference.readyWithContext(queuedRoot.withDeadline(20));
        expect(wire.requests).not.toContainEqual(
          expect.objectContaining({
            payload: expect.objectContaining({ method: "readyWithContext" }),
          }),
        );
        now = 5;
        cancelRoot.cancel();
        await expect(running).rejects.toMatchObject({ code: "cancelled", reason: "root" });
        await cancelled.promise;
        expect(wire.controls.at(-1)).toBeDefined();
        expect(jsonCodec.deserialize(wire.controls.at(-1)!)).toMatchObject({ op: "cancel" });
        await wire.read();
        await filler;
        await wire.read();
        await wire.read();
        expect(await queued).toBe(20);
        expect(wire.requests).toContainEqual(
          expect.objectContaining({
            payload: expect.objectContaining({ method: "readyWithContext", timeoutMs: 15 }),
          }),
        );
      });
    });
    await host.root(async (lateRoot) => {
      const reply = reference.readyWithContext(lateRoot.withDeadline(20));
      await wire.waitForReply();
      now = 20;
      await wire.read();
      await expect(reply).rejects.toMatchObject({ code: "expired", reason: "deadline" });
    });
    reference.release();
    await host.root(async (ctx) => {
      await expect(readyWithContext(reference, ctx)).rejects.toMatchObject({
        code: "released",
        reason: "reference",
      });
    });
  } finally {
    clock.mockRestore();
    remote.close();
    server.close();
    await host.close();
  }
});

test("an expired caller uses reserved control to cancel a just received request", async () => {
  let request: (() => void) | undefined;
  const wire = carrier((bytes, receive) => {
    const { op } = jsonCodec.deserialize(bytes) as { op: string };
    if (op === "call") request = () => receive(bytes);
    else {
      if (op === "cancel") request?.();
      receive(bytes);
    }
  });
  const host = createHost({ now: () => 0 });
  let entered = 0;
  await host.install(
    orb({
      name: "timed",
      apiVersion: 1,
      services: {
        timed: {
          methods: {
            run() {
              return ++entered;
            },
          },
        },
      },
    }),
  );
  const server = serve(host, wire.server, { principal: "reader" });
  const remote = new RemoteHost(wire.client);
  let now = 0;
  const clock = spyOn(performance, "now").mockImplementation(() => now);
  const timers: (() => void)[] = [];
  const original = globalThis.setTimeout;
  const timer = spyOn(globalThis, "setTimeout").mockImplementation(
    new Proxy(original, {
      apply(target, receiver, args: unknown[]) {
        const [callback, ms] = args;
        if (ms === 73 && typeof callback === "function") {
          timers.push(() => Reflect.apply(callback, undefined, args.slice(2)));
          return original(() => {}, 60_000).unref();
        }
        return Reflect.apply(target, receiver, args);
      },
    }),
  );
  try {
    const acquiring = remote.get("timed", "main");
    await wire.read();
    const reference = await acquiring;
    await host.root(async (root) => {
      const outcome = reference.run(root.withDeadline(73));
      expect(request).toBeDefined();
      expect(timers.length).toBe(1);
      expect(wire.controls).toHaveLength(1);
      now = 100;
      timers[0]!();
      expect(wire.controls.map((bytes) => jsonCodec.deserialize(bytes)).at(-1)).toMatchObject({
        op: "cancel",
      });
      await expect(outcome).rejects.toMatchObject({ code: "expired", reason: "deadline" });
      await wire.read();
      expect(entered).toBe(0);
    });
  } finally {
    timer.mockRestore();
    clock.mockRestore();
    remote.close();
    server.close();
    await host.close();
  }
});

test.each([
  [9, { code: "cancelled", reason: "request" }],
  [11, { code: "expired", reason: "deadline" }],
] as const)(
  "a queued RPC call keeps the first cause when cancelled at %i ms",
  async (cancelAt, expected) => {
    const wire = carrier();
    const host = createHost({ now: () => 0 });
    let entered = 0;
    await host.install(
      orb({
        name: "queued",
        apiVersion: 1,
        services: { queued: { methods: { run: () => ++entered } } },
      }),
    );
    const server = serve(host, wire.server, { principal: "reader", maxPending: 2 });
    const remote = new RemoteHost(wire.client);
    let now = 0;
    const clock = spyOn(performance, "now").mockImplementation(() => now);
    try {
      const acquiring = remote.get("queued", "main");
      await wire.read();
      await acquiring;
      const describe = remote.request("describe", {});
      await wire.waitForReply();
      const result = remote.request("call", {
        reference: 1,
        method: "run",
        arguments: [],
        timeoutMs: 10,
      });
      void result.catch(() => {});
      await wire.blocked;
      const { id } = wire.requests.at(-1) as { id: number };
      now = cancelAt;
      wire.client.sendControl!(jsonCodec.serialize({ op: "cancel", payload: { id } }));
      now = 12;
      await wire.read();
      await describe;
      expect(jsonCodec.deserialize(await wire.read())).toMatchObject({ error: expected });
      await expect(result).rejects.toMatchObject(expected);
      expect(entered).toBe(0);
    } finally {
      clock.mockRestore();
      remote.close();
      server.close();
      await host.close();
    }
  },
);

/** Verify the server reply as well as the client outcome at the method-entry boundary. */
async function checkEntryAfterAdmission(expired: boolean, cancel = !expired) {
  const wire = carrier();
  const host = createHost({ now: () => 0 });
  let entered = 0;
  await host.install(
    orb({
      name: "cancellable",
      apiVersion: 1,
      services: { cancellable: { methods: { run: () => ++entered } } },
    }),
  );
  const server = serve(host, wire.server, {
    principal: "reader",
    maxPending: 1,
  });
  const remote = new RemoteHost(wire.client);
  const kernel = host.session.kernel;
  const admitted = Promise.withResolvers<void>();
  const original = kernel.command;
  let now = 0;
  const clock = spyOn(performance, "now").mockImplementation(() => now);
  kernel.command = new Proxy(original, {
    apply(target, receiver, args) {
      const result = Reflect.apply(target, receiver, args);
      if (args[0] === KernelOp.AdmitCall)
        queueMicrotask(() => {
          if (expired) now = 11;
          if (cancel)
            wire.client.sendControl!(jsonCodec.serialize({ op: "cancel", payload: { id: 2 } }));
          admitted.resolve();
        });
      return result;
    },
  });
  try {
    const acquiring = remote.get("cancellable", "main");
    await wire.read();
    const reference = await acquiring;
    const result = host.root((ctx) => reference.run(ctx.withDeadline(10)));
    void result.catch(() => {});
    await admitted.promise;
    const reply = jsonCodec.deserialize(await wire.read());
    const expected = expired
      ? { code: "expired", reason: "deadline" }
      : { code: "cancelled", reason: "root" };
    expect(reply).toMatchObject({ error: expected });
    await expect(result).rejects.toMatchObject(expected);
    expect(entered).toBe(0);
    expect(host.diagnostics().calls).toBe(0);
    kernel.command = original;
    const healthy = reference.run();
    await wire.read();
    expect(await healthy).toBe(1);
  } finally {
    kernel.command = original;
    clock.mockRestore();
    remote.close();
    server.close();
    await host.close();
  }
}

test("a call cancelled after kernel admission settles without entering the method", () =>
  checkEntryAfterAdmission(false));
test("a call expired after kernel admission settles without entering the method", () =>
  checkEntryAfterAdmission(true));
test("a late cancel after kernel admission preserves expiration", () =>
  checkEntryAfterAdmission(true, true));

test.each([
  [9, { code: "cancelled", reason: "root" }],
  [11, { code: "expired", reason: "deadline" }],
] as const)(
  "an entered RPC call keeps the first cause when cancelled at %i ms",
  async (cancelAt, expected) => {
    const wire = carrier();
    const host = createHost({ now: () => 0 });
    const entered = Promise.withResolvers<void>();
    const finish = Promise.withResolvers<number>();
    await host.install(
      orb({
        name: "entered",
        apiVersion: 1,
        services: {
          entered: {
            methods: {
              run: () => {
                entered.resolve();
                return finish.promise;
              },
            },
          },
        },
      }),
    );
    const server = serve(host, wire.server, { principal: "reader" });
    const remote = new RemoteHost(wire.client);
    let now = 0;
    const clock = spyOn(performance, "now").mockImplementation(() => now);
    try {
      const acquiring = remote.get("entered", "main");
      await wire.read();
      await acquiring;
      const result = remote.request("call", {
        reference: 1,
        method: "run",
        arguments: [],
        timeoutMs: 10,
      });
      void result.catch(() => {});
      await entered.promise;
      const { id } = wire.requests.at(-1) as { id: number };
      now = cancelAt;
      wire.client.sendControl!(jsonCodec.serialize({ op: "cancel", payload: { id } }));
      finish.resolve(42);
      expect(jsonCodec.deserialize(await wire.read())).toMatchObject({ error: expected });
      await expect(result).rejects.toMatchObject(expected);
    } finally {
      finish.resolve(42);
      clock.mockRestore();
      remote.close();
      server.close();
      await host.close();
    }
  },
);

test("a call uses the exact negotiated limit with its actual timeout field", async () => {
  const wire = carrier();
  const host = createHost({ now: () => 0 });
  await host.install(
    orb({
      name: "timed",
      apiVersion: 1,
      services: { timed: { methods: { measure: (_state, _ctx, value: string) => value.length } } },
    }),
  );
  const server = serve(host, wire.server, { principal: "reader", maxFrame: 1024, maxPending: 1 });
  const remote = new RemoteHost(wire.client);
  const clock = spyOn(performance, "now").mockReturnValue(0);
  try {
    const acquiring = remote.get("timed", "main");
    await wire.read();
    const reference = await acquiring;
    await host.root(async (root) => {
      const base = {
        id: 2,
        op: "call",
        payload: { reference: 1, method: "measure", arguments: [""], timeoutMs: 99 },
      };
      const length = 1024 - jsonCodec.serialize(base).byteLength;
      const result = reference.measure("x".repeat(length), root.withDeadline(99));
      void result.catch(() => {});
      const oversized = [length + 1, 5 * 1024].map((size) =>
        reference.measure("x".repeat(size), root.withDeadline(99)),
      );
      const refused = await Promise.race([
        Promise.allSettled(oversized),
        new Promise((resolve) => setImmediate(resolve)),
      ]);
      const sizeError = expect.objectContaining({ code: "exhausted", reason: "frame_size" });
      expect(refused).toEqual([
        { status: "rejected", reason: sizeError },
        { status: "rejected", reason: sizeError },
      ]);
      expect(wire.requests).toHaveLength(2);
      await wire.read();
      expect(await result).toBe(length);
      expect(jsonCodec.serialize(wire.requests.at(-1)).byteLength).toBe(1024);
    });
    const unset = remote.request("call", {
      reference: 1,
      method: "measure",
      arguments: ["abc"],
      timeoutMs: null,
    });
    await wire.read();
    expect(await unset).toBe(3);
  } finally {
    clock.mockRestore();
    remote.close();
    server.close();
    await host.close();
  }
});
