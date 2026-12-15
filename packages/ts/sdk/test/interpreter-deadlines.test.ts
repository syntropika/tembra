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
  httpReadWindow,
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

test("HTTP refuses unobservable connection timing before invoking the provider", async () => {
  let sends = 0;
  const pending = httpSend(
    {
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

test("HTTP rejection time determines the phase error when the timer runs late", async () => {
  let now = 0;
  const clock = spyOn(performance, "now").mockImplementation(() => now);
  // Keep the real timer dormant while the monotonic clock advances.
  let armed = Promise.withResolvers<void>();
  const later = setTimeout;
  const timer = spyOn(globalThis, "setTimeout").mockImplementation(
    Object.assign((run: () => void, delay?: number) => {
      expect(delay).toBe(5);
      armed.resolve();
      return later(run, 30_000);
    }, later),
  );
  try {
    for (const [sent, phase, cause] of [
      [false, "connection-timeout", "connection-refused"],
      [true, "connection-read-timeout", "connection-terminated"],
    ] as const) {
      for (const [rejectedAt, expected] of [
        [4, cause],
        [500, phase],
      ] as const) {
        now = 0;
        armed = Promise.withResolvers<void>();
        const answer = Promise.withResolvers<never>();
        const pending = httpSend(
          {
            reportsRequestSent: true,
            send(request) {
              if (sent) request.sent();
              return answer.promise;
            },
          },
          { ...httpRequest, timeouts: sent ? { firstByte: 5_000_000n } : { connect: 5_000_000n } },
          httpRequest.signal,
          10,
          (send) => send(),
          () => {},
        );
        await armed.promise;
        now = rejectedAt;
        answer.reject(new HttpProviderError({ tag: cause }));
        queueMicrotask(() => {
          now = 600;
        });
        await expect(pending).rejects.toMatchObject({
          code: { tag: expected },
        });
      }
    }
  } finally {
    timer.mockRestore();
    clock.mockRestore();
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
  const timer = Promise.withResolvers<() => void>();
  const clock = spyOn(performance, "now").mockReturnValue(0);
  const later = setTimeout;
  const schedule = spyOn(globalThis, "setTimeout").mockImplementation(
    Object.assign((run: () => void, ms?: number) => {
      expect(ms).toBe(budget);
      timer.resolve(run);
      return later(run, 30_000);
    }, later),
  );
  const reader = new HttpBodyReader(new ReadableStream({}), undefined);
  try {
    const pending = reader.read(httpRequest.signal, httpReadWindow(budget));
    clock.mockReturnValue(budget);
    (await timer.promise)();
    await expect(pending).rejects.toMatchObject({
      code: { tag: "connection-read-timeout" },
    });
  } finally {
    await reader.cancel();
    schedule.mockRestore();
    clock.mockRestore();
  }
});

test("HTTP read classifies the byte at read completion before the waiting continuation", async () => {
  let now = 0;
  const clock = spyOn(performance, "now").mockImplementation(() => now);
  try {
    for (const received of [5, 11]) {
      now = 0;
      let source!: ReadableStreamDefaultController<Uint8Array>;
      const body = new ReadableStream<Uint8Array>({
        start: (controller) => {
          source = controller;
        },
      });
      const reader = new HttpBodyReader(body, undefined);
      const pending = reader.read(httpRequest.signal, httpReadWindow(10));
      now = received;
      const byte = Uint8Array.of(42);
      source.enqueue(byte);
      source.close();
      queueMicrotask(() => {
        now = 12;
      });
      if (received === 5) await expect(pending).resolves.toEqual({ done: false, value: byte });
      else
        await expect(pending).rejects.toMatchObject({
          code: { tag: "connection-read-timeout" },
        });
    }
  } finally {
    clock.mockRestore();
  }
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
