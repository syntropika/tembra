import { orb, type Declaration, type Readable } from "@syntropika/tembra-sdk";

/** Retain real imported references so repeated reads send a known revision. */
function create(self: Declaration) {
  return {
    ordinary: self.get<unknown>("example:state-observation/provider@1.0.0", "main"),
    ledger: self.get<unknown>("example:wit-state/ledger@1.0.0", "main"),
  };
}

/** Keep the probe catchable so a refused snapshot cannot hide a quarantined interpreter. */
function observe(readable: Readable<unknown>, repeated: boolean): string {
  try {
    const first = readable.value;
    const value = (repeated ? readable.value : first) as {
      n?: number;
      amount?: bigint;
      ratio?: number;
      label?: string;
    };
    return `accepted:${JSON.stringify({
      n: value.n,
      amount: value.amount === undefined ? undefined : String(value.amount),
      amountKind: typeof value.amount,
      ratio: value.ratio,
      label: value.label,
      stable: !repeated || first === value,
    })}`;
  } catch (error) {
    return `refused:${(error as Error).message}`;
  }
}

export default orb({
  name: "state-observer",
  apiVersion: 1,
  services: {
    reader: {
      create,
      methods: {
        read(environment: ReturnType<typeof create>) {
          return observe(environment.ordinary.state, false);
        },
        repeated(environment: ReturnType<typeof create>) {
          return observe(environment.ordinary.state, true);
        },
        typed(environment: ReturnType<typeof create>) {
          return observe(environment.ledger.state, true);
        },
      },
    },
  },
});
