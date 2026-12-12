import { observedState } from "./state-reference.ts";
import { expect, test } from "bun:test";
import { createHost } from "../src/node.ts";
import { orb } from "../src/orb.ts";
import { RemoteHost, serve } from "../src/rpc.ts";
import type { Transport } from "../src/rpc.ts";
import { messagePackCodec } from "../src/msgpack.ts";
import { jsonCodec } from "../src/codec.ts";
import { bindCaptured } from "../src/runtime/adapters.ts";

function pair(synchronous = false): [Transport, Transport] {
  const endpoints = [0, 1].map(() => ({
    receive: (_frame: Uint8Array) => {},
    ended: (_error?: unknown) => {},
    closed: false,
  }));
  return endpoints.map((endpoint, index) => ({
    send(frame: Uint8Array) {
      const copied = frame.slice();
      const deliver = () => {
        if (!endpoint.closed) endpoints[1 - index]!.receive(copied);
      };
      if (synchronous) deliver();
      else queueMicrotask(deliver);
    },
    listen(receive: (frame: Uint8Array) => void, ended: (error?: unknown) => void) {
      endpoint.receive = receive;
      endpoint.ended = ended;
      return () => {
        endpoint.receive = () => {};
      };
    },
    close() {
      if (endpoint.closed) return;
      for (const endpoint of endpoints) {
        endpoint.closed = true;
        endpoint.ended();
      }
    },
  })) as [Transport, Transport];
}

for (const synchronous of [false, true])
  test(`server announcements admit a FIFO burst without exceeding its window (${synchronous ? "synchronous" : "async"} transport)`, async () => {
    const host = createHost();
    const [server, client] = pair(synchronous);
    const sent: any[] = [];
    const send = client.send.bind(client);
    client.send = (frame) => {
      sent.push(jsonCodec.deserialize(frame));
      return send(frame);
    };
    serve(host, server, { principal: "reader", maxPending: 1 });
    const remote = new RemoteHost(client, { maxPending: 8 });
    try {
      const results = await Promise.all(Array.from({ length: 70 }, () => remote.installedOrbs()));
      expect(results).toEqual(Array.from({ length: 70 }, () => []));
      expect(sent[0]).toEqual({ op: "hello", payload: { version: 2, maxFrame: 1048576 } });
      expect(sent.slice(1).map((value) => value.id)).toEqual(
        Array.from({ length: 70 }, (_, index) => index + 1),
      );
      expect(remote.channel.closed).toBe(false);
    } finally {
      remote.close();
      await host.close();
    }
  });

for (const greeted of [false, true])
  test(`server rejects ${greeted ? "a repeated greeting" : "an application request without a greeting"}`, async () => {
    const host = createHost();
    const [server, client] = pair(true);
    const closed: unknown[] = [];
    const close = server.close.bind(server);
    server.close = (cause) => {
      closed.push(cause);
      close(cause);
    };
    const received: unknown[] = [];
    client.listen(
      (bytes) => received.push(jsonCodec.deserialize(bytes)),
      () => {},
    );
    serve(host, server, { principal: "reader", maxPending: 3, maxFrame: 2048 });
    if (greeted) {
      await client.send(
        jsonCodec.serialize({ op: "hello", payload: { version: 2, maxFrame: 1048576 } }),
      );
      expect(received).toEqual([
        { event: "ready", payload: { version: 2, maxPending: 3, maxFrame: 2048 } },
      ]);
    }
    await client.send(
      jsonCodec.serialize(
        greeted
          ? { op: "hello", payload: { version: 2, maxFrame: 1048576 } }
          : { id: 1, op: "describe" },
      ),
    );
    expect(closed).toEqual([expect.objectContaining({ reason: "rpc_request" })]);
    await host.close();
  });

for (const prepared of [false, true])
  test(`server retains a cancelled request until ${prepared ? "retained backend work" : "its callback"} settles`, async () => {
    const host = createHost();
    let finish!: () => void;
    let started!: () => void;
    const actual = new Promise<void>((resolve) => {
      finish = resolve;
    });
    const entered = new Promise<void>((resolve) => {
      started = resolve;
    });
    const method = prepared
      ? bindCaptured(
          () => {
            throw new Error("prepared data entry required");
          },
          undefined,
          async () => {
            throw new Error("captured entry is not used");
          },
          async (_value, _ctx, _args, retain) => {
            retain(actual);
            started();
            return 7;
          },
        )
      : async () => {
          started();
          await actual;
          return 7;
        };
    await host.install(
      orb({
        name: "held",
        apiVersion: 1,
        services: {
          held: { create: () => ({}), methods: { wait: method } },
        },
      }),
    );
    const [server, client] = pair(true);
    const sent: any[] = [];
    const send = client.send.bind(client);
    client.send = (bytes) => {
      sent.push(jsonCodec.deserialize(bytes));
      return send(bytes);
    };
    serve(host, server, { principal: "reader", maxPending: 1 });
    const remote = new RemoteHost(client);
    try {
      const acquired = await remote.request("get", { service: "held", key: ["main"] });
      const controller = new AbortController();
      const call = remote.request(
        "call",
        { reference: acquired.reference, method: "wait", arguments: [] },
        controller.signal,
      );
      await entered;
      const queued = remote.installedOrbs();
      controller.abort();
      await expect(call).rejects.toMatchObject({ name: "AbortError" });
      await Bun.sleep(0);
      expect(sent.filter((frame) => frame.op === "describe")).toHaveLength(0);
      finish();
      await queued;
      expect(sent.filter((frame) => frame.op === "describe")).toHaveLength(1);
    } finally {
      finish();
      remote.close();
      await host.close();
    }
  });

for (const codec of [undefined, messagePackCodec])
  test(`remote calls, immutable state and disconnect using ${codec?.id ?? "json"}`, async () => {
    const host = createHost();
    await host.install(
      orb({
        name: "counter",
        apiVersion: 1,
        services: {
          counter: {
            create(self) {
              return { state: self.state({ value: 0n }) };
            },
            methods: {
              add({ state }, ctx, amount: bigint) {
                return state.update(ctx, (value: { value: bigint }) => ({
                  value: value.value + amount,
                })).value;
              },
              increment(
                _local,
                _ctx,
                values: { positive: number; negative: number; timestamp: number; big: bigint },
              ) {
                return {
                  positive: values.positive + 1,
                  negative: values.negative - 1,
                  timestamp: values.timestamp + 1,
                  big: values.big + 1n,
                };
              },
            },
          },
        },
      }),
    );
    const [server, client] = pair();
    const options = codec ? { codec } : {};
    serve(host, server, { ...options, principal: "authenticated" });
    const remote = new RemoteHost(client, options);
    const ref = await remote.get("counter", "main");
    const state = observedState<{ value: bigint }>(ref);
    const values: bigint[] = [];
    const detach = state
      .select<bigint>((value) => value.value)
      .subscribe((value) => values.push(value));
    expect(await ref.add(1n << 100n)).toBe(1n << 100n);
    expect(
      await ref.increment({
        positive: 2 ** 32,
        negative: -(2 ** 31) - 1,
        timestamp: 1_760_000_000_123,
        big: 1n,
      }),
    ).toEqual({
      positive: 2 ** 32 + 1,
      negative: -(2 ** 31) - 2,
      timestamp: 1_760_000_000_124,
      big: 2n,
    });
    await Promise.resolve();
    expect(state.value.value).toBe(1n << 100n);
    expect(values).toEqual([0n, 1n << 100n]);
    expect(Object.isFrozen(state.value)).toBe(true);
    detach();
    remote.close();
    expect(ref.status).toBe("gone");
    await expect(ref.add(1n)).rejects.toMatchObject({ code: "gone" });
    await host.close();
    expect(host.diagnostics().references).toBe(0);
  });

test("raw RPC calls expose only the reference's declared allowed methods", async () => {
  const host = createHost();
  await host.install(
    orb({
      name: "private",
      apiVersion: 1,
      services: {
        private: {
          create(self) {
            self.resource("db", { opaque: true, open: () => ({ secret: "opaque-secret" }) });
            return {};
          },
          access: () => ({ methods: ["read"] }),
          methods: { read: () => "public", admin: () => "private" },
        },
      },
    }),
  );
  const [server, client] = pair();
  const sent: unknown[] = [];
  const send = server.send.bind(server);
  server.send = (frame) => {
    sent.push(jsonCodec.deserialize(frame));
    return send(frame);
  };
  serve(host, server, { principal: "authenticated" });
  const remote = new RemoteHost(client);
  try {
    const acquired = await remote.request("get", { service: "private", key: ["main"] });
    const outcomes = await Promise.allSettled(
      ["opaque", "hasOwnProperty", "constructor", "valueOf", "toString", "admin"].map((method) =>
        remote.request("call", {
          reference: acquired.reference,
          method,
          arguments: method === "opaque" ? ["db"] : [],
        }),
      ),
    );
    for (const outcome of outcomes)
      expect(outcome).toMatchObject({
        status: "rejected",
        reason: { code: "forbidden", reason: "method" },
      });
    expect(acquired.methods).toEqual(["read"]);
    expect(JSON.stringify(sent)).not.toContain("opaque-secret");
    expect(
      await remote.request("call", {
        reference: acquired.reference,
        method: "read",
        arguments: [],
      }),
    ).toBe("public");
  } finally {
    remote.close();
    await host.close();
  }
});
