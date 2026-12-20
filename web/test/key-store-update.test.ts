// The key store's one step across pages (`KeyStore.update`, `lib/e2e/keystore.ts`):
// a read, a compare and a write in one readwrite transaction, which IndexedDB
// runs one after another across every page of the browser; and writes that
// count only once committed. The memory store (tests, no IndexedDB) and the
// IndexedDB one are held to the same tests: two stores over one browser are
// two of its pages.
import assert from "node:assert/strict";
import test from "node:test";
import { indexedDbKeyStore, type KeyStoreChange } from "../src/lib/e2e/keystore.js";
import { fakeIndexedDb, keyStoreBrowsers } from "./fake-indexeddb.js";

/** Add one to the number kept as `name`: what each page does in the race below. */
const bump = (name: string) => (seen: { get(name: string): unknown }): KeyStoreChange => ({ put: [[name, ((seen.get(name) as number | undefined) ?? 0) + 1]] });

for (const { name, make } of keyStoreBrowsers) {
  test(`${name}: update hands change what it read and writes what change returns, in one step`, async () => {
    const { page, disk } = make();
    const store = page();
    await store.put("a", 1);
    let saw: unknown[] = [];
    const wrote = await store.update({ names: ["a", "b"] }, (seen) => {
      saw = [seen.get("a"), seen.get("b")];
      return { put: [["b", 2]], delete: ["a"] };
    });
    assert.equal(wrote, true);
    assert.deepEqual(saw, [1, undefined], "what is not stored reads as undefined");
    assert.deepEqual([...disk.entries()], [["b", 2]]);
  });

  test(`${name}: a change that gives up writes nothing, and update says so`, async () => {
    const { page, disk } = make();
    const store = page();
    await store.put("a", 1);
    assert.equal(await store.update({ names: ["a"] }, () => undefined), false);
    assert.equal(await store.update({ names: ["a"] }, () => ({})), false, "an empty change writes nothing either");
    assert.deepEqual([...disk.entries()], [["a", 1]]);
  });

  test(`${name}: a change that throws writes nothing, and update rejects with what it threw`, async () => {
    const { page, disk } = make();
    const store = page();
    await store.put("a", 1);
    const refused = new Error("not ours");
    await assert.rejects(
      store.update({ names: ["a"] }, () => {
        throw refused;
      }),
      (e: unknown) => e === refused,
    );
    // A change that decides to write, then throws, has written nothing either.
    await assert.rejects(
      store.update({ names: ["a"] }, () => ({
        get put(): [string, unknown][] {
          throw refused;
        },
        delete: ["a"],
      })),
      (e: unknown) => e === refused,
    );
    assert.deepEqual([...disk.entries()], [["a", 1]]);
  });

  test(`${name}: a change that throws before anything was read writes nothing, and update rejects with what it threw`, async () => {
    const { page, disk } = make();
    const store = page();
    const refused = new Error("not ours");
    await assert.rejects(
      store.update({}, () => {
        throw refused;
      }),
      (e: unknown) => e === refused,
    );
    assert.equal(disk.size, 0);
  });

  test(`${name}: change sees only what the update read`, async () => {
    const { page } = make();
    const store = page();
    await assert.rejects(
      store.update({ names: ["a"] }, (seen) => {
        seen.get("b");
        return undefined;
      }),
      /not read/,
    );
    await assert.rejects(
      store.update({ names: ["a"] }, (seen) => {
        seen.list("x/");
        return undefined;
      }),
      /not read/,
    );
  });

  test(`${name}: the names under a prefix are listed in the same step, and can all go in it`, async () => {
    const { page, disk } = make();
    const store = page();
    for (const n of ["uk/a/1", "uk/a/0", "uk/b/0", "uk-epochs/a", "hk/a/m/0"]) await store.put(n, n);
    let listed: string[] = [];
    await store.update({ prefixes: ["uk/a/", "none/"] }, (seen) => {
      listed = seen.list("uk/a/");
      assert.deepEqual(seen.list("none/"), []);
      return { delete: listed };
    });
    assert.deepEqual(listed, ["uk/a/0", "uk/a/1"], "sorted, and only that prefix");
    assert.deepEqual([...disk.keys()].sort(), ["hk/a/m/0", "uk-epochs/a", "uk/b/0"]);
  });

  test(`${name}: clear empties the whole store in the same step, before the change's own writes`, async () => {
    const { page, disk } = make();
    const store = page();
    for (const n of ["device-keys/v2", "local-wrap/v1", "uk/a/0"]) await store.put(n, n);
    await store.update({ names: ["local-wrap/v1"] }, (seen) => (seen.get("local-wrap/v1") === "local-wrap/v1" ? { clear: true, put: [["after", 1]] } : undefined));
    assert.deepEqual([...disk.entries()], [["after", 1]]);
    await store.update({}, () => ({ clear: true }));
    assert.equal(disk.size, 0);
  });

  test(`${name}: pages updating at once land one after the other: none loses another's write`, async () => {
    const { page } = make();
    const pages = [page(), page(), page()];
    await Promise.all(Array.from({ length: 9 }, (_, i) => pages[i % 3]!.update({ names: ["n"] }, bump("n"))));
    assert.equal(await pages[0]!.get("n"), 9);
    // Two pages each making a record only if there is none: the first one's stays, and both read it back.
    const made = await Promise.all(
      ["from-a", "from-b"].map((id, i) => pages[i]!.update({ names: ["life"] }, (seen) => (seen.get("life") === undefined ? { put: [["life", id]] } : undefined))),
    );
    assert.deepEqual(made, [true, false]);
    assert.equal(await pages[1]!.get("life"), "from-a");
    assert.equal(await pages[2]!.get("life"), "from-a");
  });

  test(`${name}: put and delete are writes like any other`, async () => {
    const { page, disk } = make();
    const [a, b] = [page(), page()];
    await a.put("x", { v: 1 });
    assert.deepEqual(await b.get("x"), { v: 1 });
    await b.delete("x");
    assert.equal(await a.get("x"), undefined);
    assert.equal(disk.size, 0);
  });
}

for (const activeUntil of ["task", "microtask"] as const) {
  test(`IndexedDB (requests taken until the ${activeUntil === "task" ? "task ends" : "first microtask"}): a put or a delete whose transaction does not commit fails: it is not taken for stored`, async () => {
    const { factory, data, state } = fakeIndexedDb([], { activeUntil });
    const store = indexedDbKeyStore(factory, "rh-e2e-test");
    await store.put("uk/a-1/0", { v: 1 });
    // The request succeeds; the commit fails (a full disk), and the transaction aborts.
    state.failCommits.push("QuotaExceededError");
    await assert.rejects(store.put("uk/a-1/1", { v: 2 }), (e: unknown) => e instanceof DOMException && e.name === "QuotaExceededError");
    assert.equal(data.has("uk/a-1/1"), false);
    state.failCommits.push("QuotaExceededError");
    await assert.rejects(store.delete("uk/a-1/0"), (e: unknown) => e instanceof DOMException && e.name === "QuotaExceededError");
    assert.deepEqual(data.get("uk/a-1/0"), { v: 1 }, "still stored");
    // The next ones commit, and say so.
    await store.put("uk/a-1/1", { v: 2 });
    await store.delete("uk/a-1/0");
    assert.deepEqual([...data.entries()], [["uk/a-1/1", { v: 2 }]]);
  });
}

for (const abort of ["at once", "refused"] as const) {
  test(`IndexedDB (an abort ${abort === "at once" ? "said inside the call" : "refused"}): a change that throws is still reported, and nothing is written`, { timeout: 5_000 }, async () => {
    const { factory, data } = fakeIndexedDb([], { abort });
    const store = indexedDbKeyStore(factory, "rh-e2e-test");
    const refused = new Error("not ours");
    const throws = () => {
      throw refused;
    };
    await assert.rejects(store.update({}, throws), (e: unknown) => e === refused, "with nothing read");
    await assert.rejects(store.update({ names: ["a"] }, throws), (e: unknown) => e === refused, "after a read");
    assert.equal(data.size, 0);
  });
}

test("IndexedDB: an update whose transaction does not commit rejects, and nothing it wrote is kept", async () => {
  const { factory, data, state } = fakeIndexedDb();
  const store = indexedDbKeyStore(factory, "rh-e2e-test");
  await store.put("a", 1);
  state.failCommits.push("QuotaExceededError");
  await assert.rejects(
    store.update({ names: ["a"] }, () => ({ put: [["b", 2]], delete: ["a"] })),
    (e: unknown) => e instanceof DOMException && e.name === "QuotaExceededError",
  );
  assert.deepEqual([...data.entries()], [["a", 1]]);
  // A value the browser cannot store (a `DataCloneError` as it is put): the whole step goes, the write before it too.
  await assert.rejects(
    store.update({}, () => ({ put: [["b", 2], ["c", () => undefined]] })),
    (e: unknown) => e instanceof DOMException && e.name === "DataCloneError",
  );
  assert.deepEqual([...data.entries()], [["a", 1]]);
});

test("IndexedDB: an update's read, change and write are one transaction, and a connection the browser is closing is let go of", async () => {
  const { factory, state } = fakeIndexedDb();
  const store = indexedDbKeyStore(factory, "rh-e2e-test");
  await store.put("n", 1);
  const before = state.transactions;
  await store.update({ names: ["n"], prefixes: ["m/"] }, bump("n"));
  assert.equal(state.transactions - before, 1, "one transaction");
  const opened = state.opened;
  state.last!.closed = true;
  await store.update({ names: ["n"] }, bump("n"));
  assert.equal(state.opened, opened + 1, "opened afresh");
  assert.equal(await store.get("n"), 3);
});
