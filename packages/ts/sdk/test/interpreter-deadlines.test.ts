import { expect, spyOn, test } from "bun:test";
import { createHost as createBrowserHost } from "../src/browser.ts";
import { createHost } from "../src/node.ts";
import { TembraError } from "../src/error.ts";
import { Errors } from "../src/errors.ts";
import { Gate } from "../src/interpreter/gate.ts";
import { httpRead, httpReadBudget, httpReadWindow } from "../src/interpreter/http-timeouts.ts";
import { DEFAULT_HTTP_IDLE_TIMEOUT_MS } from "../src/runtime/deadlines.ts";

test("the factory gate observes Store admission and a cancelled waiter leaves the queue", async () => {
  const gate = new Gate();
  const free = await gate.enter();
  const controller = new AbortController();
  const stopped = gate.enter({ signal: controller.signal });
  let admitted = false;
  const factory = gate.enter().then((release) => {
    admitted = true;
    return release;
  });
  const reason = new TembraError(Errors.Cancelled.Root);
  controller.abort(reason);
  await expect(stopped).rejects.toBe(reason);
  expect(admitted).toBe(false);
  free();
  const release = await factory;
  expect(admitted).toBe(true);
  release();
});

test("HTTP read timeout uses the configurable idle budget or the shorter guest timeout", async () => {
  expect(DEFAULT_HTTP_IDLE_TIMEOUT_MS).toBe(300_000);
  expect(httpReadBudget(15)).toBe(15);
  expect(httpReadBudget(15, 20_000_000n)).toBe(15);
  const budget = httpReadBudget(15, 2_000_000n);
  expect(budget).toBe(2);
  const stalled = new Promise<never>(() => {});
  const timer = Promise.withResolvers<() => void>();
  const clock = spyOn(performance, "now").mockReturnValue(0);
  try {
    const pending = httpRead(
      stalled,
      undefined,
      httpReadWindow(budget),
      undefined,
      (at, expire) => {
        expect(at).toBe(budget);
        timer.resolve(expire);
        return () => {};
      },
    );
    (await timer.promise)();
    await expect(pending).rejects.toMatchObject({
      code: { tag: "connection-read-timeout" },
    });
  } finally {
    clock.mockRestore();
  }
});

test("a context records cancellation before anyone checks its deadline", async () => {
  const host = createHost({ now: () => 0 });
  let time = 0;
  const clock = spyOn(performance, "now").mockImplementation(() => time);
  try {
    for (const [cancelAt, code, reason] of [
      [1, "cancelled", "root"],
      [2, "expired", "deadline"],
    ] as const) {
      time = 0;
      await host.root((root) => {
        const deadline = root.withDeadline(2);
        time = cancelAt;
        root.cancel();
        time = 3;
        expect(() => deadline.check()).toThrow(expect.objectContaining({ code, reason }));
      });
    }
  } finally {
    clock.mockRestore();
    await host.close();
  }
});

test("Node and browser reject invalid HTTP idle options with the same code", async () => {
  for (const httpIdleTimeoutMs of [NaN, -1, 0, 1.5, Infinity]) {
    const options = { isolated: { httpIdleTimeoutMs } };
    expect(() => createHost(options)).toThrow(
      expect.objectContaining({ code: "invalid", reason: "deadline" }),
    );
    await expect(createBrowserHost(options)).rejects.toMatchObject({
      code: "invalid",
      reason: "deadline",
    });
  }
});
