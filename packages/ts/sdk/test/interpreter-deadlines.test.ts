import { expect, spyOn, test } from "bun:test";
import { createHost as createBrowserHost } from "../src/browser.ts";
import { createHost } from "../src/node.ts";
import { TembraError } from "../src/error.ts";
import { Errors } from "../src/errors.ts";
import { Gate } from "../src/interpreter/gate.ts";
import { fetchHttpProvider } from "../src/interpreter/fetch-http-provider.ts";
import { HttpProviderError, type HttpProviderRequest } from "../src/interpreter/http-provider.ts";
import {
  HttpBodyReader,
  httpReadBudget,
  ReadDeadline,
  httpSend,
} from "../src/interpreter/http-timeouts.ts";
import { DEFAULT_HTTP_IDLE_TIMEOUT_MS } from "../src/runtime/deadlines.ts";

const httpRequest: Omit<HttpProviderRequest, "sent"> = {
  url: new URL("https://example.test"),
  pathWithQuery: "/",
  method: "GET",
  fields: [],
  body: null,
  trailers: Promise.resolve(undefined),
  timeouts: {},
  signal: new AbortController().signal,
};

test("HTTP refuses connection timing before invoking either kind of browser provider", async () => {
  let sends = 0;
  for (const reportsRequestSent of [false, true]) {
    const pending = httpSend(
      {
        reportsRequestSent,
        async send() {
          sends++;
          return { status: 200, fields: [], body: null };
        },
      },
      { ...httpRequest, timeouts: { connect: 5_000_000n } },
      httpRequest.signal,
      10,
      (send) => send(),
      () => {},
    );
    await expect(pending).rejects.toMatchObject({
      code: { tag: "configuration-error" },
    });
  }
  expect(sends).toBe(0);
});

test("Fetch refuses a first-byte budget and can prepare an upload for 40 ms without it", async () => {
  let now = 0;
  const clock = spyOn(performance, "now").mockImplementation(() => now);
  let fetches = 0;
  let pulls = 0;
  try {
    const provider = fetchHttpProvider(async (_url, init) => {
      expect(init.body).toEqual(Uint8Array.of(42));
      fetches++;
      return new Response(null);
    });
    for (const firstByte of [10_000_000n, undefined]) {
      now = 0;
      const prepared = Promise.withResolvers<void>();
      const body = new ReadableStream<Uint8Array>(
        {
          async pull(controller) {
            pulls++;
            await prepared.promise;
            controller.enqueue(Uint8Array.of(42));
            controller.close();
          },
        },
        { highWaterMark: 0 },
      );
      const pending = httpSend(
        provider,
        { ...httpRequest, method: "POST", body, timeouts: { firstByte } },
        httpRequest.signal,
        10,
        (operation) => operation(),
        () => {},
      );
      await Promise.resolve();
      now = 40;
      prepared.resolve();
      if (firstByte !== undefined) {
        await expect(pending).rejects.toMatchObject({
          code: { tag: "configuration-error" },
        });
        expect(pulls).toBe(0);
        expect(fetches).toBe(0);
      } else {
        expect((await pending).head.status).toBe(200);
      }
    }
    expect(pulls).toBe(1);
    expect(fetches).toBe(1);
  } finally {
    clock.mockRestore();
  }
});

/** Let tests deliver the phase timer independently of the monotonic clock. */
function controlHttpTimer(budget: number) {
  const timer = Promise.withResolvers<() => void>();
  const clock = spyOn(performance, "now").mockReturnValue(0);
  const later = setTimeout;
  const schedule = spyOn(globalThis, "setTimeout").mockImplementation(
    Object.assign((run: () => void, delay?: number) => {
      expect(delay).toBe(budget);
      timer.resolve(run);
      return later(run, 30_000);
    }, later),
  );
  return {
    timer: timer.promise,
    clock,
    restore() {
      schedule.mockRestore();
      clock.mockRestore();
    },
  };
}

test("HTTP keeps the first observed cause when a rejection and expiry compete", async () => {
  for (const expiresFirst of [false, true]) {
    const timing = controlHttpTimer(5);
    try {
      const answer = Promise.withResolvers<never>();
      const pending = httpSend(
        {
          reportsRequestSent: true,
          send(request) {
            request.sent();
            return answer.promise;
          },
        },
        { ...httpRequest, timeouts: { firstByte: 5_000_000n } },
        httpRequest.signal,
        10,
        (send) => send(),
        () => {},
      );
      const expire = await timing.timer;
      timing.clock.mockReturnValue(500);
      if (expiresFirst) expire();
      answer.reject(new HttpProviderError({ tag: "connection-terminated" }));
      await expect(pending).rejects.toMatchObject({
        code: { tag: expiresFirst ? "connection-read-timeout" : "connection-terminated" },
      });
    } finally {
      timing.restore();
    }
  }
});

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
  const timing = controlHttpTimer(budget);
  const reader = new HttpBodyReader(new ReadableStream({}), httpRequest.signal, undefined, budget);
  try {
    const pending = reader.read();
    const expire = await timing.timer;
    timing.clock.mockReturnValue(budget);
    expire();
    await expect(pending).rejects.toMatchObject({
      code: { tag: "connection-read-timeout" },
    });
  } finally {
    await reader.cancel();
    timing.restore();
  }
});

test("HTTP holds the first observed byte or expiry until the guest pulls", async () => {
  for (const expiresFirst of [false, true]) {
    const timing = controlHttpTimer(10);
    let source!: ReadableStreamDefaultController<Uint8Array>;
    let pulls = 0;
    const body = new ReadableStream<Uint8Array>(
      {
        start(controller) {
          source = controller;
        },
        pull() {
          pulls++;
        },
      },
      { highWaterMark: 0 },
    );
    const deadline = new ReadDeadline(10);
    timing.clock.mockReturnValue(8);
    const reader = new HttpBodyReader(body, httpRequest.signal, deadline, 10);
    try {
      const expire = await timing.timer;
      expect(pulls).toBe(1);
      const byte = Uint8Array.of(42);
      if (expiresFirst) {
        timing.clock.mockReturnValue(10);
        expire();
      }
      source.enqueue(byte);
      // The clock passes the deadline before the read continuation gets a turn.
      timing.clock.mockReturnValue(40);
      await Promise.resolve();
      if (expiresFirst) {
        await expect(reader.read()).rejects.toMatchObject({
          code: { tag: "connection-read-timeout" },
        });
      } else {
        expect(pulls).toBe(1);
        await expect(reader.read()).resolves.toEqual({ done: false, value: byte });
      }
    } finally {
      await reader.cancel();
      timing.restore();
    }
  }
});

test("empty HTTP read-ahead yields to cancellation before making another provider read", async () => {
  const controller = new AbortController();
  const stopped = new Error("cancelled");
  let reads = 0;
  let cancels = 0;
  const reader = new HttpBodyReader(
    new ReadableStream<Uint8Array>(
      {
        pull(source) {
          reads++;
          source.enqueue(new Uint8Array());
        },
        cancel() {
          cancels++;
        },
      },
      { highWaterMark: 0 },
    ),
    controller.signal,
    new ReadDeadline(100),
    100,
  );
  try {
    await new Promise<void>((resolve) =>
      setTimeout(() => {
        controller.abort(stopped);
        resolve();
      }, 0),
    );
    await expect(reader.read()).rejects.toBe(stopped);
    expect(reads).toBe(1);
  } finally {
    await reader.cancel();
  }
  expect(cancels).toBe(1);
});

test("HTTP rejects headers from a reporting provider that omitted sent", async () => {
  const head = { status: 200, fields: [], body: null };
  const discarded = Promise.withResolvers<void>();
  const pending = httpSend(
    { reportsRequestSent: true, send: async () => head },
    httpRequest,
    httpRequest.signal,
    10,
    (send) => send(),
    (response) => {
      expect(response).toBe(head);
      discarded.resolve();
    },
  );
  expect(await pending.catch((error: unknown) => error)).toBeInstanceOf(HttpProviderError);
  await expect(pending).rejects.toMatchObject({
    code: { tag: "internal-error" },
  });
  await discarded.promise;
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
