import { observedState } from "./state-reference.ts";
import { KernelOp } from "../src/protocol.ts";
import { expect, mock, spyOn, test } from "bun:test";
import { TembraError, type SubscribeOptions } from "../src/index.ts";
import { createHost } from "../src/node.ts";
import { orb } from "../src/orb.ts";

const counter = () =>
  orb({
    name: "counter",
    apiVersion: 1,
    services: {
      counter: {
        create(self) {
          return { state: self.state({ count: 0 }) };
        },
        methods: {
          increment({ state }, ctx) {
            return state.update(ctx, (value: { count: number }) => ({ count: value.count + 1 }));
          },
        },
      },
    },
  });

test("local selections share failed inputs and recover without detaching", async () => {
  const host = createHost();
  await host.install(counter());
  const reference = await host.get("counter", "main");
  const state = observedState<{ count: number }>(reference);
  const cause = new Error("Consumer selector failed");
  const compute = mock((value: Readonly<{ count: number }>) => {
    if (value.count === 1) throw cause;
    return value.count < 3 ? 0 : value.count;
  });
  const selected = state.select(compute);
  const withErrors = mock((_value: number) => {});
  const withoutErrors = mock((_value: number) => {});
  const onError = mock((_error: TembraError) => {});
  const options: SubscribeOptions = { onError };
  selected.subscribe(withErrors, options);
  selected.subscribe(withoutErrors);
  try {
    expect(compute).toHaveBeenCalledTimes(1);
    await reference.increment();
    expect(state.value.count).toBe(1);
    expect(compute).toHaveBeenCalledTimes(2);
    expect(withErrors.mock.calls).toEqual([[0]]);
    expect(withoutErrors.mock.calls).toEqual([[0]]);
    expect(onError).toHaveBeenCalledTimes(1);
    const error = onError.mock.calls[0]![0];
    expect(error).toBeInstanceOf(TembraError);
    expect(error.cause).toBe(cause);
    expect(host.errors()).toEqual([error]);
    const skipped = mock(() => {});
    expect(() => selected.value).toThrow(error);
    expect(() => selected.value).toThrow(error);
    expect(() => selected.subscribe(skipped, options)).toThrow(error);
    expect(() => selected.select(skipped)).toThrow(error);
    expect(() =>
      state.select(() => {
        throw cause;
      }),
    ).toThrow(TembraError);
    expect(compute).toHaveBeenCalledTimes(2);
    expect(onError).toHaveBeenCalledTimes(1);
    expect(host.errors()).toEqual([]);

    await reference.increment();
    expect(selected.value).toBe(0);
    expect(compute).toHaveBeenCalledTimes(3);
    expect(withErrors.mock.calls).toEqual([[0], [0]]);
    expect(withoutErrors.mock.calls).toEqual([[0]]);
    expect(skipped).not.toHaveBeenCalled();

    await reference.increment();
    expect(compute).toHaveBeenCalledTimes(4);
    expect(withErrors.mock.calls).toEqual([[0], [0], [3]]);
    expect(withoutErrors.mock.calls).toEqual([[0], [3]]);
    expect(host.errors()).toEqual([]);
  } finally {
    reference.release();
    await host.close();
  }
});

test("listener exceptions only go to the host error history", async () => {
  const host = createHost();
  await host.install(counter());
  const reference = await host.get("counter", "main");
  const state = observedState<{ count: number }>(reference);
  const selected = state.select(({ count }) => {
    if (count === 1) throw new Error("projection");
    return count;
  });
  const valueFailure = new Error("value listener");
  const errorFailure = new Error("error listener");
  const onError = mock((_error: TembraError) => {
    throw errorFailure;
  });
  const listener = mock((_value: number) => {
    throw valueFailure;
  });
  try {
    selected.subscribe(listener, { onError });
    expect(host.errors().map((error) => error.cause)).toEqual([valueFailure]);
    expect(onError).not.toHaveBeenCalled();
    await reference.increment();
    expect(onError).toHaveBeenCalledTimes(1);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(host.errors().map((error) => error.message)).toEqual(["projection", "error listener"]);
    await reference.increment();
    expect(listener.mock.calls).toEqual([[0], [2]]);
    expect(onError).toHaveBeenCalledTimes(1);
    expect(host.errors().map((error) => error.cause)).toEqual([valueFailure]);
  } finally {
    reference.release();
    await host.close();
  }
});

test("foreign state publication adopts the kernel snapshot despite a failing consumer selector", async () => {
  let orbId = 0;
  const values = new Map<number, { count: number }>();
  const host = createHost({
    native: {
      hasOrb: (id) => id === orbId,
      activate: async (object) => {
        const value = host.session.kernel.command(KernelOp.Allocate);
        values.set(value, { count: 0 });
        host.session.kernel.command(KernelOp.StateInit, { object, value, version: 1 });
      },
      invoke: async (invocation) => {
        const previous = host.session.kernel.command(KernelOp.Snapshot, {
          object: invocation.object,
        });
        const value = host.session.kernel.command(KernelOp.Allocate);
        values.set(value, { count: values.get(previous.value)!.count + 1 });
        host.session.kernel.command(KernelOp.StateAdopt, {
          call: invocation.id,
          object: invocation.object,
          revision: previous.revision,
          value,
        });
      },
      value: (id) => values.get(id),
      dispose: async () => {},
      effect: async () => {},
      dropValue: (id) => {
        values.delete(id);
      },
    },
  });
  const prepared = host.session.kernel.command(KernelOp.Prepare, {
    orbs: [
      { name: "native", apiVersion: 1, services: [{ name: "native", methods: ["increment"] }] },
    ],
  });
  orbId = prepared.orbs[0]!.id;
  host.session.kernel.command(KernelOp.Commit, { ticket: prepared.id });
  const reference = await host.get("native", "main");
  const state = observedState<{ count: number }>(reference);
  const selected = state.select((value) => {
    if (value.count === 1) throw new Error("Foreign selector failed");
    return value.count;
  });
  const seen: number[] = [];
  const selectedValues: number[] = [];
  state.subscribe((value) => seen.push(value.count));
  selected.subscribe((value) => selectedValues.push(value));
  try {
    await reference.increment();
    const object = host.session.handles.reference(reference).object;
    const snapshot = host.session.snapshot(object);
    expect(observedState<{ count: number }>(reference).value).toEqual(
      host.session.value(snapshot.value),
    );
    expect(observedState<{ count: number }>(reference).value.count).toBe(1);
    expect(seen).toEqual([0, 1]);
    expect(selectedValues).toEqual([0]);
    expect(host.errors()).toMatchObject([{ message: "Foreign selector failed" }]);
    await reference.increment();
    expect(selectedValues).toEqual([0, 2]);
  } finally {
    reference.release();
    await host.close();
  }
});

test("reference release detaches retained state subscriptions and selections", async () => {
  const host = createHost();
  await host.install(counter());
  const keeper = await host.get("counter", "main");
  const object = host.session.handles.reference(keeper).object;
  const binding = host.session.objects.get(object)!.binding!;
  const original = binding.subscribe.bind(binding);
  let active = 0;
  let computations = 0;
  const selections: unknown[] = [];
  const subscriptions = spyOn(binding, "subscribe").mockImplementation((listener) => {
    active++;
    const detach = original(listener);
    return () => {
      active--;
      detach();
    };
  });
  try {
    for (let index = 0; index < 1000; index++) {
      const reference = await host.get("counter", "main");
      observedState<{ count: number }>(reference).subscribe(() => {});
      const selected = observedState<{ count: number }>(reference).select((value) => {
        computations++;
        return value.count;
      });
      const nested = selected.select((value) => value);
      nested.subscribe(() => {});
      selections.push(nested);
      if (index % 2) {
        const id = host.session.handles.reference(reference).id;
        host.session.kernel.command(KernelOp.Release, { reference: id });
        host.session.kernel.command(KernelOp.Forget, { reference: id });
        host.session.handles.revoke(id);
      } else reference.release();
    }
    expect(active).toBe(0);
    expect(computations).toBe(1000);
    await keeper.increment();
    expect(computations).toBe(1000);
    expect(selections).toHaveLength(1000);
    const reference = await host.get("counter", "main");
    const state = observedState(reference);
    expect(() =>
      state.select(() => {
        reference.release();
        return 0;
      }),
    ).toThrow(expect.objectContaining({ code: "released" }));
  } finally {
    subscriptions.mockRestore();
    keeper.release();
    await host.close();
  }
});
