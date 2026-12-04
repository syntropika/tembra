/** Source reference.state parity, shared by native Wasmtime and the JavaScript/browser host. */
import type { Host } from "../src/host.ts";
import type { Declaration } from "../src/authoring/declaration.ts";
import type { Context } from "../src/runtime/context.ts";
import type { State } from "../src/state.ts";

const PROVIDER = "example:state-observation/provider@1.0.0";
const LEDGER = "example:typed-state/ledger@1.0.0";
const LABEL = "9007199254740993";

/** Reject accepted probes explicitly; a missing host/guest validation must fail the scenario. */
function accepted(value: string): Record<string, unknown> {
  if (!value.startsWith("accepted:")) throw new Error(`Snapshot unexpectedly refused: ${value}`);
  return JSON.parse(value.slice("accepted:".length));
}

function equal(actual: unknown, expected: unknown, label: string): void {
  if (!Object.is(actual, expected))
    throw new Error(`${label}: expected ${String(expected)}, received ${String(actual)}`);
}

/** Qualify unsafe JSON rejection without weakening exact typed floats or bigint snapshots. */
export async function verifyStateObservationScenario(
  host: Host,
  fixture: (name: string) => Promise<Uint8Array>,
  signature: symbol,
  providerSignature: string,
): Promise<string> {
  const typed = { artifact: await fixture("typed-state") };
  const observer = {
    artifact: await fixture("state-observer"),
    requires: {
      [PROVIDER]: { orb: "observed", apiVersion: 1 },
      [LEDGER]: { orb: "typed-state", apiVersion: 1 },
    },
  };
  await host.install([
    {
      name: "observed",
      apiVersion: 1,
      services: {
        [`observed::${PROVIDER}`]: {
          [signature]: providerSignature,
          create(self: Declaration) {
            return self.state({ n: 7, label: LABEL }, { version: 1 });
          },
          methods: {
            set(state: State<{ n: number; label: string }>, context: Context, n: number) {
              state.update(context, () => ({ n, label: LABEL }));
            },
            ping() {
              return 1;
            },
          },
        },
      },
    },
    typed,
    observer,
  ]);
  const provider = await host.get(`observed::${PROVIDER}`, "main");
  const reader = await host.get("state-observer::example:state-observation/reader@1.0.0", "main");
  const ledger = await host.get(`typed-state::${LEDGER}`, "main");
  try {
    const safe = accepted(String(await reader.repeated()));
    equal(safe.n, 7, "safe JSON snapshot");
    equal(safe.label, LABEL, "numeric strings remain strings");
    equal(safe.stable, true, "known revision retains the safe snapshot");
    const unsafe = async () => {
      await provider.set(2 ** 60);
      for (const method of ["read", "repeated"]) {
        const result = String(await reader[method]!());
        if (!result.startsWith("refused:"))
          throw new Error(`Untyped unsafe integer snapshot was accepted by ${method}: ${result}`);
        if (!/finite JSON|safe integer|unsafe integer/i.test(result))
          throw new Error(`Unexpected untyped snapshot refusal: ${result}`);
      }
    };
    await unsafe();
    await provider.set(8);
    equal(accepted(String(await reader.repeated())).n, 8, "safe snapshot after a refusal");
    await ledger["set-bounds"]!();
    await ledger["large-finite"]!();
    const checkTyped = async () => {
      const state = accepted(String(await reader.typed()));
      equal(state.amountKind, "bigint", "typed source observation bigint kind");
      equal(state.amount, "18446744073709551615", "typed source observation u64 limit");
      equal(state.ratio, 1e20, "typed source observation finite integral float");
      equal(state.stable, true, "known revision retains typed portable snapshots");
    };
    await checkTyped();
    await checkTyped();
    await host.reload([typed]);
    await checkTyped();
    await host.reload([observer]);
    equal(accepted(String(await reader.repeated())).n, 8, "safe JSON after source reload");
    await checkTyped();
    await unsafe();
    await provider.set(9);
    equal(accepted(String(await reader.read())).n, 9, "source remains usable after refusal");
    equal(await provider.ping(), 1, "provider remains usable");
    return "source reference.state: safe JSON, unsafe integer refusal, typed bigint/f64, known revisions and reload";
  } finally {
    provider.release();
    reader.release();
    ledger.release();
  }
}
