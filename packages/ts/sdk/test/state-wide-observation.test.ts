import { observedState } from "./state-reference.ts";
import { expect, test } from "bun:test";
import { createHost } from "../src/node.ts";
import { orb } from "../src/orb.ts";
import { RemoteHost, serve } from "../src/rpc.ts";
import type { Transport } from "../src/rpc.ts";
import type { Readable } from "../src/state.ts";

/** Deliver copied frames through an in-process transport with the same wire codec as RPC. */
function pair(): [Transport, Transport] {
  const endpoints = [0, 1].map(() => ({
    receive: (_frame: Uint8Array) => {},
    ended: (_cause?: unknown) => {},
    closed: false,
  }));
  return endpoints.map((endpoint, index) => ({
    send(frame: Uint8Array) {
      const copy = frame.slice();
      queueMicrotask(() => {
        if (!endpoint.closed) endpoints[1 - index]!.receive(copy);
      });
    },
    listen(receive: (frame: Uint8Array) => void, ended: (cause?: unknown) => void) {
      endpoint.receive = receive;
      endpoint.ended = ended;
      return () => {
        endpoint.receive = () => {};
      };
    },
    close() {
      if (endpoint.closed) return;
      for (const peer of endpoints) {
        peer.closed = true;
        peer.ended();
      }
    },
  })) as [Transport, Transport];
}

interface Balance {
  limits: readonly bigint[];
  text: string;
  nullable: bigint | null;
  literal: { $tembra: readonly string[] };
}

for (const remoteAccess of [false, true]) {
  test(`${remoteAccess ? "RPC" : "local"} state readables preserve wide integers and release their observers`, async () => {
    const host = createHost();
    const initial: Balance = {
      limits: [
        0n,
        9007199254740991n,
        9007199254740992n,
        18446744073709551615n,
        -9223372036854775808n,
        9223372036854775807n,
      ],
      text: "18446744073709551615",
      nullable: 18446744073709551615n,
      literal: { $tembra: ["bigint", "42"] },
    };
    await host.install(
      orb({
        name: "balances",
        apiVersion: 1,
        services: {
          balance: {
            create(self) {
              return { state: self.state(initial) };
            },
            methods: {
              clear({ state }, context) {
                state.update(context, (value: Balance) => ({ ...value, nullable: null }));
              },
              restore({ state }, context) {
                state.update(context, (value: Balance) => ({
                  ...value,
                  nullable: 18446744073709551615n,
                }));
              },
            },
          },
        },
      }),
    );
    let remote: RemoteHost | undefined;
    if (remoteAccess) {
      const [server, client] = pair();
      serve(host, server, { principal: "reader" });
      remote = new RemoteHost(client);
    }
    const reference = await (remote ?? host).get("balance", "main");
    const updater = await host.get("balance", "main");
    try {
      const view = reference.state as Readable<Balance>;
      const selected = view.select((value) => value.limits[3]!);
      const values: (bigint | null)[] = [];
      const seen: Balance[] = [];
      view.select((value) => value.nullable).subscribe((value) => values.push(value));
      const detach = view.subscribe((value) => seen.push(value));
      expect(view.value).toEqual(initial);
      expect(selected.value).toBe(18446744073709551615n);
      expect(Object.isFrozen(view.value.limits)).toBe(true);
      expect(() => {
        (view.value.limits as bigint[])[0] = 1n;
      }).toThrow();
      expect(() => {
        (view.value as Balance).text = "changed";
      }).toThrow();
      await reference.clear();
      expect(view.value.nullable).toBeNull();
      expect(values).toEqual([18446744073709551615n, null]);
      expect(view.value.text).toBe(initial.text);
      expect(view.value.literal).toEqual(initial.literal);
      detach();
      await reference.restore();
      expect(seen).toHaveLength(2);
      expect(values).toEqual([18446744073709551615n, null, 18446744073709551615n]);
      reference.release();
      expect(() => view.value).toThrow();
      expect(() => selected.value).toThrow();
      expect(() => view.subscribe(() => {})).toThrow();
      await updater.clear();
      expect(values).toHaveLength(3);
    } finally {
      reference.release();
      updater.release();
      remote?.close();
      await host.close();
    }
    expect(host.diagnostics().references).toBe(0);
  });
}

for (const codecName of ["json", "custom"] as const) {
  test(`${codecName} RPC preserves typed finite float snapshots and updates`, async () => {
    const { jsonCodec } = await import("../src/codecs/json.ts");
    const { messagePackCodec } = await import("../src/msgpack.ts");
    const { StateObservation } = await import("../src/state/portable.ts");
    const original: unknown[] = [];
    const codec =
      codecName === "json"
        ? jsonCodec
        : {
            id: "custom-state-observation",
            serialize(value: unknown) {
              original.push(value);
              return messagePackCodec.serialize(value);
            },
            deserialize: messagePackCodec.deserialize,
          };
    const host = createHost();
    await host.install(
      orb({
        name: "finite-floats",
        apiVersion: 1,
        services: {
          ratio: {
            create(self) {
              // Checked component state supplies the same structural schema identity here.
              return {
                state: self.state(
                  {
                    value: 1e20,
                    wide: 18446744073709551615n,
                    literal: { $tembra: ["float", "1e20"] },
                    text: "1e20",
                  },
                  { schema: "checked-f64-observation" },
                ),
              };
            },
            methods: {
              grow({ state }, context) {
                state.update(context, (value: { value: number }) => ({ ...value, value: 2e20 }));
              },
            },
          },
        },
      }),
    );
    const [server, client] = pair();
    serve(host, server, { principal: "reader", codec });
    const remote = new RemoteHost(client, { codec });
    try {
      const reference = await remote.get("ratio", "main");
      const state = observedState<{ value: number; wide: bigint; literal: unknown; text: string }>(
        reference,
      );
      const initial = state.value;
      expect(initial.value).toBe(1e20);
      expect(initial.wide).toBe(18446744073709551615n);
      expect(initial.literal).toEqual({ $tembra: ["float", "1e20"] });
      expect(initial.text).toBe("1e20");
      const values: number[] = [];
      const detach = state
        .select<number>((value) => value.value)
        .subscribe((value) => values.push(value));
      await reference.grow();
      expect(state.value.value).toBe(2e20);
      expect(values).toEqual([1e20, 2e20]);
      expect(state.value.literal).toEqual(initial.literal);
      expect(() => {
        (state.value as { value: number }).value = 0;
      }).toThrow();
      if (codecName === "custom") {
        const snapshots = original.filter(
          (frame: any) => frame?.ok?.state || frame?.event === "state",
        ) as any[];
        expect(snapshots).toHaveLength(2);
        for (const frame of snapshots) {
          const state = frame.ok?.state ?? frame.payload.value;
          expect(state).not.toBeInstanceOf(StateObservation);
          expect(typeof state.value).toBe("number");
          expect(typeof state.wide).toBe("bigint");
        }
      }
      detach();
      reference.release();
    } finally {
      remote.close();
      await host.close();
    }
  });
}
