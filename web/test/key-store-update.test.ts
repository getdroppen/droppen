// A key vault's list and records change in one transaction of the key store
// (`KeyStore.update`), the list read again inside it: two pages of a browser
// without Web Locks, each on its own connection, never drop each other's
// epoch, and a write the store does not commit is never taken for one it kept.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { indexedDbKeyStore } from "../src/lib/e2e/index.js";
import { HostKeyVault, UserKeyVault } from "../src/lib/hub/keyring.js";

/** No Web Locks until the test ends (a browser without them; Node 22 has none, newer Node does). */
function withoutWebLocks(t: TestContext): void {
  const nav = globalThis.navigator as { locks?: unknown } | undefined;
  if (!nav?.locks) return;
  Object.defineProperty(nav, "locks", { value: undefined, configurable: true });
  t.after(() => void delete nav.locks);
}

interface FakeRequest {
  result: unknown;
  onsuccess: (() => void) | null;
  onerror: (() => void) | null;
}

/**
 * An `IDBFactory` with one object store in memory and IndexedDB's
 * transaction rules as far as a key store meets them: one transaction runs at
 * a time, in the order they were made; its writes land only when it commits,
 * once its last request settled and no new one came; `abortCommits` commits
 * of writes abort instead, their writes dropped (as a full disk does).
 */
function serialIndexedDb() {
  const data = new Map<string, unknown>();
  const state = { abortCommits: 0, commits: 0, aborts: 0 };
  const waiting: (() => void)[] = [];
  let busy = false;
  const next = () => {
    busy = false;
    waiting.shift()?.();
  };
  const transaction = (_store: string, mode: IDBTransactionMode = "readonly") => {
    const staged = new Map<string, { value: unknown } | null>();
    const ops: (() => void)[] = [];
    let active = false;
    let done = false;
    let pending = 0;
    const tx = {
      error: null as DOMException | null,
      oncomplete: null as (() => void) | null,
      onabort: null as (() => void) | null,
      abort() {
        if (done) return;
        done = true;
        state.aborts++;
        tx.error = new DOMException("the transaction was aborted", "AbortError");
        queueMicrotask(() => {
          tx.onabort?.();
          next();
        });
      },
      objectStore: () => ({
        get: (k: string) => request(() => (staged.has(k) ? staged.get(k)?.value : data.get(k))),
        put: (v: unknown, k: string) => request(() => void staged.set(k, { value: v })),
        delete: (k: string) => request(() => void staged.set(k, null)),
      }),
    };
    const settle = () => {
      if (done || pending > 0 || ops.length) return;
      done = true;
      if (mode === "readwrite" && staged.size > 0 && state.abortCommits > 0) {
        state.abortCommits--;
        state.aborts++;
        tx.error = new DOMException("the disk is full", "QuotaExceededError");
        tx.onabort?.();
      } else {
        for (const [k, v] of staged) v ? data.set(k, v.value) : data.delete(k);
        state.commits++;
        tx.oncomplete?.();
      }
      next();
    };
    const run = (op: () => void) => {
      pending++;
      queueMicrotask(() => {
        pending--;
        if (!done) op();
        queueMicrotask(settle);
      });
    };
    const request = (read: () => unknown): FakeRequest => {
      const req: FakeRequest = { result: undefined, onsuccess: null, onerror: null };
      const op = () => {
        req.result = read();
        req.onsuccess?.();
      };
      if (active) run(op);
      else ops.push(op);
      return req;
    };
    const start = () => {
      busy = true;
      active = true;
      for (const op of ops.splice(0)) run(op);
      queueMicrotask(settle);
    };
    if (busy) waiting.push(start);
    else queueMicrotask(start);
    busy = true;
    return tx;
  };
  const factory = {
    open() {
      const req = { result: null as unknown, onupgradeneeded: null as null | ((e: { oldVersion: number }) => void), onsuccess: null as null | (() => void), onerror: null };
      queueMicrotask(() => {
        req.result = { onclose: null, onversionchange: null, createObjectStore() {}, close() {}, transaction };
        req.onsuccess?.();
      });
      return req;
    },
  };
  return { factory: factory as unknown as IDBFactory, data, state };
}

const raw = () => crypto.getRandomValues(new Uint8Array(32));

test("two pages of a browser without Web Locks, each on its own connection, storing user key epochs at once both keep theirs listed", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  const one = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  assert.ok(await one.put(0, raw()));
  // The other page's own connection to the same database.
  const two = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  const [mailed, rotated] = await Promise.all([one.put(1, raw()), two.put(2, raw())]);
  assert.deepEqual([mailed, rotated], [true, true]);
  assert.deepEqual(await two.epochs(), [0, 1, 2], "neither page's epoch is dropped from the list");
  await one.key(2);
  await two.key(1);
  // The same for the hosts' keys.
  const hostsOne = new HostKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  const hostsTwo = new HostKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  assert.deepEqual(await Promise.all([hostsOne.put("m-1", 0, raw()), hostsTwo.put("m-2", 0, raw()), hostsOne.put("m-1", 1, raw())]), [true, true, true]);
  assert.deepEqual([await hostsTwo.epochs("m-1"), await hostsOne.epochs("m-2")], [[0, 1], [0]]);
});

test("a user key the key store does not commit is not taken for kept: the put fails, and nothing of it is listed", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  const vault = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  assert.ok(await vault.put(0, raw()));
  idb.state.abortCommits = 1;
  await assert.rejects(vault.put(1, raw()), (e: unknown) => e instanceof DOMException && e.name === "QuotaExceededError", "said only once the commit failed");
  assert.deepEqual(await vault.epochs(), [0]);
  assert.ok(!idb.data.has("uk/a-1/1"), "and no record of it is left behind");
  // Kept on the next try.
  assert.ok(await vault.put(1, raw()));
  assert.deepEqual(await vault.epochs(), [0, 1]);
});

test("a wipe takes the list and every record it names in one commit, an epoch another page listed just before too", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  const one = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  const two = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  assert.ok(await one.put(0, raw()));
  await Promise.all([two.put(1, raw()), one.wipe()]);
  const left = [...idb.data.keys()].filter((k) => k.startsWith("uk/") || k.startsWith("uk-epochs/"));
  // Whichever went first, no record is left that no list names.
  const listed = (idb.data.get("uk-epochs/a-1") as number[] | undefined) ?? [];
  assert.deepEqual(left.filter((k) => k.startsWith("uk/")).sort(), listed.map((e) => `uk/a-1/${e}`).sort());
});
