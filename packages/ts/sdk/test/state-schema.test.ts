import { observedState } from "./state-reference.ts";
import { expect, test } from "bun:test";
import { createHost } from "../src/node.ts";
import { orb } from "../src/authoring/orb.ts";

/** Retained state cannot be reinterpreted even when the new public methods are unchanged. */
test("state schema refusal preserves retained values and the active implementation", async () => {
  const host = createHost();
  const definition = (schema?: string) =>
    orb({
      name: "schema",
      apiVersion: 1,
      services: {
        ledger: {
          create(self) {
            return self.state(
              { amount: 9007199254740993n },
              schema === undefined ? {} : { schema },
            );
          },
          methods: {
            read(state) {
              return state.value.amount;
            },
          },
        },
      },
    });
  try {
    await host.install(definition("record<u64>"));
    const reference = await host.get("ledger", "main");
    const snapshot = observedState(reference).value;
    await host.reload([definition("record<u64>")]);
    for (const schema of ["record<string>", undefined]) {
      await expect(host.reload([definition(schema)])).rejects.toMatchObject({
        code: "conflict",
        reason: "state",
      });
      expect(observedState(reference).value).toBe(snapshot);
      expect(await reference.read()).toBe(9007199254740993n);
    }
    reference.release();
  } finally {
    await host.close();
  }
});

/** Adding WIT state needs transactional schema adoption; legacy state introduction stays supported. */
test("adding WIT state to a live stateless object refuses without publishing the candidate", async () => {
  const host = createHost();
  try {
    await host.install(
      orb({
        name: "schema",
        apiVersion: 1,
        services: {
          ledger: { methods: { read: () => 0 } },
        },
      }),
    );
    const reference = await host.get("ledger", "main");
    await expect(
      host.reload([
        orb({
          name: "schema",
          apiVersion: 1,
          services: {
            ledger: {
              create(self) {
                return self.state({ amount: 1n }, { schema: "record<u64>" });
              },
              methods: { read: () => 1 },
            },
          },
        }),
      ]),
    ).rejects.toMatchObject({ code: "unsupported", reason: "state_migration" });
    expect(await reference.read()).toBe(0);
    expect("state" in reference).toBe(false);
    reference.release();
  } finally {
    await host.close();
  }
});
