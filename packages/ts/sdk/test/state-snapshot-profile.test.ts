import { expect, test } from "bun:test";
import { createHost } from "../src/node.ts";
import { orb } from "../src/orb.ts";
import { Declaration } from "../src/authoring/declaration.ts";
import { Scope, type ScopeRevision } from "../src/interpreter/scope.ts";

for (const typed of [false, true]) {
  test(`reference snapshots select the ${typed ? "typed portable" : "untyped JSON"} profile`, async () => {
    const host = createHost();
    try {
      await host.install(
        orb({
          name: "snapshot",
          apiVersion: 1,
          services: {
            counter: {
              create(self) {
                return self.state({ n: 2 ** 60 }, typed ? { schema: "record<f64>" } : {});
              },
              methods: { ping: () => 0 },
            },
          },
        }),
      );
      const reference = await host.get("counter", "main");
      const declaration = new Declaration(host.session, host.session.hostScope);
      const scope = new Scope(
        { scopes: new Map(), views: new Map() } as unknown as ScopeRevision,
        declaration,
        null,
      );
      scope.references.set(1, { reference, binding: "counter" });
      const execution = scope.exchange({ declaration });
      const snapshot = execution.sync({ operation: "reference.state", id: 1 }) as {
        revision: string;
        value: unknown;
        portable?: boolean;
      };
      if (typed) {
        expect(snapshot.portable).toBe(true);
        expect(snapshot.value).toEqual({ n: { $tembra: ["float", String(2 ** 60)] } });
      } else {
        expect(snapshot).not.toHaveProperty("portable");
        expect(snapshot.value).toEqual({ n: 2 ** 60 });
      }
      const unchanged = execution.sync({
        operation: "reference.state",
        id: 1,
        known: snapshot.revision,
      });
      expect(unchanged).not.toHaveProperty("value");
      if (typed) expect(unchanged).toHaveProperty("portable", true);
      else expect(unchanged).not.toHaveProperty("portable");
      reference.release();
    } finally {
      await host.close();
    }
  });
}
