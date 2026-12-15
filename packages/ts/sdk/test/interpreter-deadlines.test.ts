import { expect, test } from "bun:test";
import { TembraError } from "../src/error.ts";
import { Errors } from "../src/errors.ts";
import { Gate } from "../src/interpreter/gate.ts";
import { httpRead, httpReadBudget } from "../src/interpreter/http-timeouts.ts";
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
  await expect(httpRead(stalled, undefined, performance.now() + budget)).rejects.toMatchObject({
    code: { tag: "connection-read-timeout" },
  });
});
