import assert from "node:assert/strict";

/** Qualify exact typed state through either the native executor or JavaScript component host. */
export async function verifyTypedState(host, bytes, name) {
  const references = [];
  try {
    await host.install({ artifact: bytes });
    const service = `${name}::example:typed-state/ledger@1.0.0`;
    const reference = await host.get(service, "main");
    const other = await host.get(service, "other");
    references.push(reference, other);
    const ok = (result) => {
      assert.equal(result.tag, "ok", String(result.val));
      return result.val;
    };
    const initial = await reference.read();
    assert.equal(initial.amount, 9007199254740993n);
    assert.equal(initial.debt, -9007199254740993n);
    assert.deepEqual(initial.samples, [0n, 9007199254740993n, 18446744073709551615n]);
    assert.deepEqual(initial.bytes, [0, 127, 255]);
    assert.equal(initial.label, "18446744073709551615");
    assert.equal(initial.optional.serial, 18446744073709551615n);
    const view = reference.state;
    assert.deepEqual(view.value, initial);
    assert.ok(Array.isArray(view.value.items));
    assert.ok(Object.isFrozen(view.value.items));
    assert.ok(Array.isArray(view.value.samples));
    assert.ok(Array.isArray(view.value.bytes));
    assert.ok(Object.isFrozen(view.value.samples));
    assert.ok(Object.isFrozen(view.value.bytes));
    const selection = view.select((book) => book.amount);
    const seen = [];
    const detach = selection.subscribe((amount) => seen.push(amount));
    const bounds = ok(await reference["set-bounds"]());
    assert.equal(bounds.amount, 18446744073709551615n);
    assert.equal(bounds.debt, -9223372036854775808n);
    assert.equal(bounds.phase.val.serial, bounds.amount);
    assert.equal(selection.value, bounds.amount);
    assert.deepEqual(seen, [initial.amount, bounds.amount]);
    let book = ok(await reference.sparse(1, 9007199254740993n));
    assert.deepEqual(
      book.items.map((entry) => entry.serial),
      [1n, 9007199254740993n, 3n],
    );
    book = ok(await reference["sparse-samples"](0, 9007199254740993n));
    assert.equal(book.samples[0], 9007199254740993n);
    book = ok(await reference.append(18446744073709551615n));
    assert.equal(book.items.length, 4);
    assert.equal(book.items[3].serial, bounds.amount);
    book = ok(await reference["remove-first"]());
    assert.equal(book.items.length, 3);
    book = ok(await reference["clear-optional"]());
    assert.equal(book.optional, null);
    assert.equal(view.value.optional, null);
    assert.equal((await reference.refuse()).tag, "err");
    assert.equal((await reference.read()).amount, bounds.amount);
    book = ok(await reference["negative-zero"]());
    assert.ok(Object.is(book.ratio, 0));
    book = ok(await reference["large-finite"]());
    assert.equal(book.ratio, 1e20);
    assert.equal((await reference.nonfinite()).tag, "err");
    assert.equal((await reference["negative-finite"]()).tag, "err");
    const [calls, retained] = ok(await reference.nested());
    assert.equal(calls, 1);
    assert.equal(retained.amount, bounds.amount);
    const beforeNestedRefusal = await reference.read();
    assert.equal((await reference["nested-refused"]()).tag, "err");
    const afterNestedRefusal = await reference.read();
    assert.equal(afterNestedRefusal.mutations, beforeNestedRefusal.mutations + 1);
    assert.equal(afterNestedRefusal.label, beforeNestedRefusal.label);
    for (const method of ["cancel", "cancel-refused"]) {
      const beforeCancel = await reference.read();
      const observed = seen.length;
      // The guest keeps its retained snapshot; the public SDK still reports the cancelled root.
      await assert.rejects(reference[method](), (error) => error.code === "cancelled");
      assert.deepEqual(await reference.read(), beforeCancel);
      assert.equal(await reference["cancel-calls"](), 1);
      assert.equal(seen.length, observed, "cancelled candidate publishes no observer change");
    }
    assert.equal((await other.read()).amount, initial.amount);
    await host.reload([{ artifact: bytes }]);
    book = await reference.read();
    assert.equal(book.amount, bounds.amount);
    assert.equal(book.items[0].serial, 9007199254740993n);
    assert.equal(book.optional, null);
    assert.equal(book.ratio, 1e20);
    assert.equal(selection.value, bounds.amount);
    detach();
    reference.release();
    assert.throws(() => selection.value);
    assert.equal(host.errors().length, 0);
  } finally {
    for (const reference of references) reference.release();
    await host.close();
  }
  assert.equal(host.diagnostics().references, 0);
}
