/** Real typed-state components exercising the JavaScript host in Chrome. */
import { createHost, type PreparedComponent } from "../src/browser.ts";
import type { Readable } from "../src/state.ts";
import { verifyStateObservationScenario } from "./component-state-observation-scenario.ts";

/** Read another Orb's state through the actual source interpreter and prepared typed component. */
export async function verifyBrowserStateObservation(
  base: object,
  component: PreparedComponent,
  signature: symbol,
): Promise<void> {
  const metadata = await (await fetch("/state-observation.json")).json();
  const host = await createHost({ isolated: { ...base, components: [component] } });
  try {
    await verifyStateObservationScenario(
      host,
      async (name) => {
        const response = await fetch(`/${name}.wasm`);
        if (!response.ok) throw new Error(`Missing ${name} fixture`);
        return new Uint8Array(await response.arrayBuffer());
      },
      signature,
      metadata.providerSignature,
    );
  } finally {
    await host.close();
  }
  equal(host.diagnostics().references, 0, "source observation references after close");
  equal(host.diagnostics().values, 0, "source observation values after close");
}

interface Book {
  amount: bigint;
  debt: bigint;
  label: string;
  samples: readonly bigint[];
  bytes: readonly number[];
  items: readonly { serial: bigint; labels: readonly string[] }[];
  optional: { serial: bigint } | null;
  phase: { tag: string; val?: { serial: bigint } };
  ratio: number;
  mutations: number;
}

/** Compare exact values without converting BigInt to JSON numbers. */
function equal(actual: unknown, expected: unknown, label: string): void {
  if (!Object.is(actual, expected))
    throw new Error(`${label}: expected ${String(expected)}, received ${String(actual)}`);
}

/** Unwrap the component's public WIT result. */
function stored<T>(answer: { tag: string; val: T }): T {
  if (answer.tag !== "ok") throw new Error(`Typed state operation refused: ${String(answer.val)}`);
  return answer.val;
}

/** Qualify exact reads, sparse/structural patches, observers, reload and refused updates. */
export async function verifyBrowserTypedState(
  base: object,
  component: PreparedComponent,
): Promise<void> {
  const response = await fetch("/typed-state.wasm");
  if (!response.ok) throw new Error("Missing typed-state fixture");
  const bytes = new Uint8Array(await response.arrayBuffer());
  const host = await createHost({ isolated: { ...base, components: [component] } });
  const references: { release(): void }[] = [];
  try {
    await host.install({ artifact: bytes });
    const reference = await host.get(
      `${component.orb.name}::example:typed-state/ledger@1.0.0`,
      "main",
    );
    const other = await host.get(
      `${component.orb.name}::example:typed-state/ledger@1.0.0`,
      "other",
    );
    references.push(reference, other);
    const read = () => reference.read() as Promise<Book>;
    const initial = await read();
    equal(initial.amount, 9007199254740993n, "initial u64 above Number precision");
    equal(initial.debt, -9007199254740993n, "initial signed integer");
    equal(initial.samples[1], 9007199254740993n, "initial numeric list");
    equal(initial.bytes[2], 255, "initial byte list");
    equal(initial.label, "18446744073709551615", "numeric text remains text");
    equal(initial.optional?.serial, 18446744073709551615n, "nested optional integer");
    const view = reference.state as Readable<Book>;
    const selected = view.select((book) => book.amount);
    const seen: bigint[] = [];
    const detach = selected.subscribe((amount) => seen.push(amount));
    equal(selected.value, initial.amount, "initial selection");
    equal(Object.isFrozen(view.value.items), true, "retained list is immutable");
    equal(Array.isArray(view.value.items), true, "retained list is an ordinary array");
    equal(Array.isArray(view.value.samples), true, "wide numeric list is an ordinary array");
    equal(Array.isArray(view.value.bytes), true, "byte list is an ordinary array");
    equal(Object.isFrozen(view.value.samples), true, "numeric list is immutable");
    equal(Object.isFrozen(view.value.bytes), true, "byte list is immutable");
    const bounds = stored<Book>(await reference["set-bounds"]());
    equal(bounds.amount, 18446744073709551615n, "maximum u64");
    equal(bounds.debt, -9223372036854775808n, "minimum i64");
    equal(bounds.phase.val?.serial, bounds.amount, "variant payload");
    equal(selected.value, bounds.amount, "selection follows commit");
    equal(seen.length, 2, "observer receives one committed change");
    let book = stored<Book>(await reference.sparse(1, 9007199254740993n));
    equal(book.items[0]?.serial, 1n, "sparse patch keeps first element");
    equal(book.items[1]?.serial, 9007199254740993n, "sparse patch changes selected element");
    book = stored<Book>(await reference["sparse-samples"](0, 9007199254740993n));
    equal(book.samples[0], 9007199254740993n, "sparse numeric-list update");
    book = stored<Book>(await reference.append(18446744073709551615n));
    equal(book.items.length, 4, "append uses a structural patch");
    equal(book.items[3]?.serial, bounds.amount, "appended integer");
    book = stored<Book>(await reference["remove-first"]());
    equal(book.items.length, 3, "remove uses a structural patch");
    book = stored<Book>(await reference["clear-optional"]());
    equal(book.optional, null, "absent options retain null");
    equal(view.value.optional, null, "observer domain option");
    const refused = await reference.refuse();
    equal(refused.tag, "err", "author validation refuses candidate");
    equal((await read()).amount, bounds.amount, "refused candidate keeps exact state");
    book = stored<Book>(await reference["negative-zero"]());
    equal(Object.is(book.ratio, 0), true, "negative zero normalizes on commit");
    book = stored<Book>(await reference["large-finite"]());
    equal(book.ratio, 1e20, "finite f64 retains the existing numeric policy");
    equal((await reference.nonfinite()).tag, "err", "nonfinite candidate refused");
    equal(
      (await reference["negative-finite"]()).tag,
      "err",
      "author validator sees normalized finite values",
    );
    const [calls, retained] = stored<[number, Book]>(await reference.nested());
    equal(calls, 1, "stale outer closure is never replayed");
    equal(retained.amount, bounds.amount, "inner commit remains authoritative");
    const beforeNestedRefusal = await read();
    equal(
      (await reference["nested-refused"]()).tag,
      "err",
      "author refusal is reported after an inner commit",
    );
    const afterNestedRefusal = await read();
    equal(
      afterNestedRefusal.mutations,
      beforeNestedRefusal.mutations + 1,
      "inner commit survives outer refusal",
    );
    equal(afterNestedRefusal.label, beforeNestedRefusal.label, "refused outer field is not stored");
    for (const method of ["cancel", "cancel-refused"]) {
      const observed = seen.length;
      let cancelled: { code?: string } | undefined;
      try {
        await reference[method]();
      } catch (error) {
        cancelled = error as typeof cancelled;
      }
      equal(cancelled?.code, "cancelled", "public SDK reports the cancelled root");
      equal(
        (await read()).amount,
        retained.amount,
        "cancelled write retains state without quarantine",
      );
      equal(
        await reference["cancel-calls"](),
        method === "cancel" ? 0 : 1,
        "only a mutation already in progress runs its closure",
      );
      equal(seen.length, observed, "cancelled candidate publishes no observer change");
    }
    equal((await other.read()).amount, initial.amount, "objects keep independent state");
    await host.reload([{ artifact: bytes }]);
    book = await read();
    equal(book.amount, bounds.amount, "reload retains exact state");
    equal(book.optional, null, "reload retains absent option");
    equal(book.items[0]?.serial, 9007199254740993n, "reload retains sparse element");
    equal(book.ratio, 1e20, "reload retains finite f64");
    detach();
    reference.release();
    let expired = false;
    try {
      void selected.value;
    } catch {
      expired = true;
    }
    equal(expired, true, "released selection checks reference lifetime");
    equal(host.errors().length, 0, "no hidden host errors");
  } finally {
    for (const reference of references) reference.release();
    await host.close();
  }
  equal(host.diagnostics().references, 0, "references released after close");
}
