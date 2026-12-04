import type { HostOptions } from "../src/authoring/types.ts";
import type { Host } from "../src/host.ts";
import { orb } from "../src/orb.ts";

/** Exercise standard capabilities and telemetry opt-in on each platform's actual kernel. */
export async function verifyStandardHostCapabilities(
  create: (options: Pick<HostOptions, "telemetry">) => Host | Promise<Host>,
): Promise<void> {
  for (const enabled of [false, true]) {
    const host = await create(enabled ? { telemetry: { capacity: 1, sampleEvery: 2 } } : {});
    try {
      for (const capability of ["hooks", "subscriptions", "views", "telemetry"] as const)
        if (!host.features[capability])
          throw new Error(`Missing standard capability: ${capability}`);
      await host.install(
        orb({
          name: "telemetry-probe",
          apiVersion: 1,
          services: {
            probe: {
              create: () => ({}),
              methods: {
                first() {},

                skipped() {},

                last() {},
              },
            },
          },
        }),
      );
      const ref = await host.get("probe", "main");
      await ref.first();
      await ref.skipped();
      if (enabled) {
        const initial = host.traces();
        if (initial.length !== 1 || initial[0]?.method !== "first")
          throw new Error("Telemetry must sample the first call and skip the second");
      }
      // Two more sampled calls overflow the single-record buffer.
      await ref.first();
      await ref.skipped();
      await ref.last();
      const traces = host.traces();
      if (enabled) {
        if (traces.length !== 1 || traces[0]?.service !== "probe" || traces[0]?.method !== "last")
          throw new Error("Telemetry must retain only the last sampled call within its capacity");
      } else if (traces.length || host.session.telemetry !== undefined) {
        throw new Error("Telemetry must stay disabled without its runtime option");
      }
      if (host.traces().length) throw new Error("Draining telemetry must release buffered samples");
      ref.release();
    } finally {
      await host.close();
    }
  }
}
