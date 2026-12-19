// A key vault's list and records change in one transaction of the key store
// (`KeyStore.update`), the list read again inside it: two pages of a browser
// without Web Locks, each on its own connection, never drop each other's
// epoch, and a write the store does not commit is never taken for one it kept
// — a record put or deleted on its own neither.
// The device-local wrap key they are sealed under is made the same way: two
// pages making the first at once both seal under the one committed.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { indexedDbKeyStore, type KeyStore, type KeyStoreChange, MemoryKeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { MAIL_USER_KEY } from "../src/lib/hub/api.js";
import { forgetLocalWrapKey, HostKeyVault, type KeptRenewal, Keyring, RenewalStash, UserKeyVault } from "../src/lib/hub/keyring.js";
import { browserOf, createV2Genesis, FakeCourier, FakeKeysHub, HUB_ORIGIN, pairBrowser } from "./fake-keys-hub.js";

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
  // A key range as `getAllKeys` takes one (Node has none): what the key store lists its records by.
  (globalThis as { IDBKeyRange?: unknown }).IDBKeyRange ??= { bound: (lower: string, upper: string) => ({ lower, upper }) };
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
        getAllKeys: (range: { lower: string; upper: string }) =>
          request(() => [...new Set([...data.keys(), ...staged.keys()])].filter((k) => (staged.has(k) ? staged.get(k) !== null : true) && k >= range.lower && k <= range.upper).sort()),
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

/** Each epoch's bytes, as a page of the browser reads them back now (on a connection of its own). */
async function readBack(idb: ReturnType<typeof serialIndexedDb>): Promise<Map<number, string>> {
  const vault = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  return vault.withAllRaw(async (keys) => new Map(keys.map((k) => [k.epoch, Buffer.from(k.key).toString("hex")])));
}

test("two pages of a browser without Web Locks storing the first user keys on an empty store at once both seal under the one wrap key kept", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  const one = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  const two = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  const [k0, k1] = [raw(), raw()];
  assert.deepEqual(await Promise.all([one.put(0, k0), two.put(1, k1)]), [true, true]);
  // A page that comes later opens both, one by one.
  const back = await readBack(idb);
  assert.deepEqual([...back.keys()].sort(), [0, 1]);
  assert.equal(back.get(0), Buffer.from(k0).toString("hex"));
  assert.equal(back.get(1), Buffer.from(k1).toString("hex"));
});

test("a first wrap key the key store does not commit is not taken for kept: the put fails, and the next one makes a key that holds", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  const vault = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  idb.state.abortCommits = 1;
  const k0 = raw();
  await assert.rejects(vault.put(0, k0), (e: unknown) => e instanceof DOMException && e.name === "QuotaExceededError", "said only once its commit failed");
  assert.ok(!idb.data.has("local-wrap/v1"), "no wrap key kept");
  assert.deepEqual(await vault.epochs(), []);
  // Tried again: a wrap key made and committed now, and the epoch sealed under it.
  assert.ok(await vault.put(0, k0));
  assert.ok(idb.data.has("local-wrap/v1"));
  assert.equal((await readBack(idb)).get(0), Buffer.from(k0).toString("hex"), "a page that comes later opens it");
});

test("a user key from the mail that needs a new wrap key, which the key store did not commit, is not acknowledged: the mail comes again", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  const store = indexedDbKeyStore(idb.factory, "rh-e2e-test");
  const hub = new FakeKeysHub();
  const a = await hub.device("tok", store);
  await createV2Genesis(a, true);
  const b = await pairBrowser(hub, a, { rawComplete: true });
  const c = await pairBrowser(hub, a, { rawComplete: true });
  await b.sync();
  await b.removeDevice(c.deviceId, new FakeCourier());
  await a.sync();
  const inTheMail = () => hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY);
  assert.ok(inTheMail());
  // The device-local wrap key gone (a browser that dropped it): the new key is sealed under a new one, whose commit fails.
  await forgetLocalWrapKey(store);
  idb.state.abortCommits = 1;
  await assert.rejects(a.receiveMail());
  assert.ok(inTheMail(), "the hub keeps the mail of a key not stored");
  assert.equal(await a.receiveMail(), 1);
  assert.ok(!inTheMail());
  // A page that comes later opens it (epoch 0 went under the wrap key forgotten).
  const later = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), a.account);
  assert.equal(await later.withRaw(1, async (key) => key.length), 32);
});

test("a wrap key kept but handed back as nothing, in a store that keeps new keys, is replaced: what it sealed goes with it, and the new key holds", async () => {
  const store = new MemoryKeyStore();
  // As WebKit hands back a stored key it can no longer unseal.
  await store.put("local-wrap/v1", null);
  await store.put("uk/a-2/0", { v: 1, iv: new Uint8Array(12), ct: new Uint8Array(48) });
  await store.put("uk-epochs/a-2", [0]);
  const vault = new UserKeyVault(store, "a-2");
  const k1 = raw();
  assert.ok(await vault.put(1, k1));
  assert.equal(await store.get("uk/a-2/0"), undefined, "what the old key sealed is forgotten");
  assert.deepEqual(await vault.epochs(), [1]);
  assert.equal(await vault.withRaw(1, async (key) => Buffer.from(key).toString("hex")), Buffer.from(k1).toString("hex"));
});

test("a wrap key lost alone, what it sealed and the list naming it left behind, is replaced with those forgotten: an epoch held before is taken again, and every epoch opens", async () => {
  const store = new MemoryKeyStore();
  const vault = new UserKeyVault(store, "a-3");
  const k0 = raw();
  assert.ok(await vault.put(0, k0));
  // The wrap key gone (a browser that dropped it), its record of epoch 0 and the list still there.
  await forgetLocalWrapKey(store);
  assert.deepEqual(await vault.epochs(), [0]);
  const k1 = raw();
  assert.ok(await vault.put(1, k1));
  assert.deepEqual(await vault.epochs(), [1], "what the lost key sealed is forgotten, its place in the list too");
  assert.equal(await store.get("uk/a-3/0"), undefined);
  // Another device sends epoch 0 again: taken, and both open.
  assert.ok(await vault.put(0, k0), "epoch 0, sent again, is kept");
  const back = await vault.withAllRaw(async (keys) => new Map(keys.map((k) => [k.epoch, Buffer.from(k.key).toString("hex")])));
  assert.deepEqual([...back.keys()], [0, 1]);
  assert.equal(back.get(0), Buffer.from(k0).toString("hex"));
  assert.equal(back.get(1), Buffer.from(k1).toString("hex"));
});

test("the keyring's copy, and the forgetting of it and of the device-local key, are done only once the key store commits: an abort is a failure the caller hears of", async () => {
  const idb = serialIndexedDb();
  const store = indexedDbKeyStore(idb.factory, "rh-e2e-test");
  const entry = { name: "mk/m-1/0/0/d-1", blob: new Uint8Array([1, 2, 3]), updatedMs: 1 };
  const keyring = new Keyring({ list: async () => [entry], put: async () => ({ stored: true }) }, store, "a-1", "d-me");
  // A copy the store did not keep: the refresh fails (it is made again), and nothing is on the device.
  idb.state.abortCommits = 1;
  await assert.rejects(keyring.refresh());
  assert.equal(await store.get("keyring/a-1"), undefined);
  await keyring.refresh();
  assert.ok(await store.get("keyring/a-1"), "kept once the store commits");
  // A wipe whose delete the store did not keep says so (a removed device's wipe lists it among what failed).
  idb.state.abortCommits = 1;
  await assert.rejects(keyring.wipe());
  assert.ok(await store.get("keyring/a-1"), "the copy is still there, and the wipe said it failed");
  // So does forgetting the device-local key.
  await new UserKeyVault(store, "a-1").put(0, raw());
  idb.state.abortCommits = 1;
  await assert.rejects(forgetLocalWrapKey(store));
  assert.ok(await store.get("local-wrap/v1"));
});

test("a record written or deleted on its own is done only once the key store commits: an abort is a failure the caller hears of", async () => {
  const idb = serialIndexedDb();
  const store = indexedDbKeyStore(idb.factory, "rh-e2e-test");
  idb.state.abortCommits = 1;
  await assert.rejects(store.put("x", 1), { name: "QuotaExceededError" });
  assert.equal(await store.get("x"), undefined, "not kept, and the put said so");
  await store.put("x", 1);
  assert.equal(await store.get("x"), 1);
  idb.state.abortCommits = 1;
  await assert.rejects(store.delete("x"), { name: "QuotaExceededError" });
  assert.equal(await store.get("x"), 1, "still there, and the delete said so");
  await store.delete("x");
  assert.equal(await store.get("x"), undefined);
});

/** A renewal of host m-1 asked for by attempt `nonce` (one hex byte, repeated). */
const renewal = (nonce: string): KeptRenewal => ({ host: "m-1", device: "d-1", nonceHash: nonce.repeat(32), assurance: 0, askedMs: 1 });

/** A memory key store that runs `meanwhile` once, after a renewal's record is first read, before the next transaction that reads it: another page's write in between. */
class RenewalRace extends MemoryKeyStore {
  meanwhile: (() => Promise<void>) | null = null;
  private read = false;
  override async get(name: string): Promise<unknown> {
    if (name === "rn/a-1/m-1") this.read = true;
    return super.get(name);
  }
  override async update<T>(names: readonly string[], change: (values: unknown[]) => KeyStoreChange<T>): Promise<T> {
    if (this.read && names.includes("rn/a-1/m-1")) {
      const run = this.meanwhile;
      this.meanwhile = null;
      await run?.();
    }
    return super.update(names, change);
  }
}

test("a renewal's attempt forgotten by a page whose keys were wiped meanwhile leaves the attempt a page after the wipe kept for the same host", async () => {
  const store = new MemoryKeyStore();
  const before = new RenewalStash(store, "a-1");
  await before.put(renewal("aa"));
  // The page's forgetting of attempt aa waits on the hub while this browser is wiped, and a page after it keeps attempt bb.
  await before.retire();
  await before.wipe();
  const after = new RenewalStash(store, "a-1");
  await after.put(renewal("bb"));
  await before.drop("m-1", "aa".repeat(32));
  assert.equal((await after.get("m-1"))?.nonceHash, "bb".repeat(32), "attempt bb stays");
});

test("a renewal's attempt forgotten while another page keeps a new attempt for the host leaves that one: only the very record read is deleted", async () => {
  const store = new RenewalRace();
  const one = new RenewalStash(store, "a-1");
  await one.put(renewal("aa"));
  const two = new RenewalStash(store, "a-1");
  store.meanwhile = () => two.put(renewal("bb"));
  await one.drop("m-1", "aa".repeat(32));
  assert.equal(store.meanwhile, null, "the other page wrote meanwhile");
  assert.equal((await two.get("m-1"))?.nonceHash, "bb".repeat(32), "attempt bb stays");
});

test("a renewal's attempt forgotten where what is kept for the host does not open here is left as it is", async () => {
  const store = new MemoryKeyStore();
  const stash = new RenewalStash(store, "a-1");
  await stash.put(renewal("aa"));
  // Sealed by another browser, or under a wrap key this page does not hold: it does not open here.
  const sealed = { v: 1, iv: new Uint8Array(12), ct: new Uint8Array(48) };
  await store.put("rn/a-1/m-1", sealed);
  await stash.drop("m-1", "aa".repeat(32));
  assert.equal(await store.get("rn/a-1/m-1"), sealed, "not deleted");
});

/** Until `done` holds, a turn at a time: `what` if it never does. */
async function until(done: () => boolean, what: string): Promise<void> {
  for (let i = 0; !done(); i++) {
    if (i > 10_000) assert.fail(`never: ${what}`);
    await new Promise((resolve) => setImmediate(resolve));
  }
}

/** Account `a` on connection `store`, its wrap key cached (it stored epoch 0), with user key epoch 1 in its mail. */
async function userKeyInTheMail(store: KeyStore) {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok", store);
  await createV2Genesis(a, true);
  const b = await pairBrowser(hub, a, { rawComplete: true });
  const c = await pairBrowser(hub, a, { rawComplete: true });
  await b.sync();
  await b.removeDevice(c.deviceId, new FakeCourier());
  await a.sync();
  const inTheMail = () => hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY);
  assert.ok(inTheMail());
  return { hub, a, inTheMail };
}

/** Another page of the browser, on its own connection, takes the wrap key away: forgets it, and for `replaced` makes another by storing a key of its own. */
async function wrapKeyTaken(idb: ReturnType<typeof serialIndexedDb>, change: "deleted" | "replaced"): Promise<void> {
  const other = indexedDbKeyStore(idb.factory, "rh-e2e-test");
  await forgetLocalWrapKey(other);
  if (change === "replaced") assert.ok(await new UserKeyVault(other, "a-other").put(0, raw()));
}

test("a key a page stores under the wrap key it holds, after another page deleted or replaced that key, is kept only under the one kept: none when it is gone, sealed again under the new one", async (t) => {
  withoutWebLocks(t);
  const wrong: string[] = [];
  for (const writer of ["a user key", "a host key", "a renewal"] as const) {
    for (const change of ["deleted", "replaced"] as const) {
      const idb = serialIndexedDb();
      const page = indexedDbKeyStore(idb.factory, "rh-e2e-test");
      // The page holds the wrap key: it stored a key under it before.
      assert.ok(await new UserKeyVault(page, "a-1").put(0, raw()));
      await wrapKeyTaken(idb, change);
      const k = raw();
      const stored =
        writer === "a user key"
          ? new UserKeyVault(page, "a-1").put(1, k.slice())
          : writer === "a host key"
            ? new HostKeyVault(page, "a-1").put("m-1", 0, k.slice())
            : new RenewalStash(page, "a-1").put(renewal("aa")).then(() => true);
      const kept = await stored.catch(() => false);
      // What a page after it opens.
      const later = indexedDbKeyStore(idb.factory, "rh-e2e-test");
      const opens =
        writer === "a user key"
          ? await new UserKeyVault(later, "a-1").withRaw(1, async (key) => Buffer.from(key).equals(k)).catch(() => false)
          : writer === "a host key"
            ? await new HostKeyVault(later, "a-1").holds("m-1", 0, k)
            : (await new RenewalStash(later, "a-1").get("m-1"))?.nonceHash === "aa".repeat(32);
      const wanted = change === "deleted" ? { kept: false, opens: false, wrap: false } : { kept: true, opens: true, wrap: true };
      const got = { kept, opens, wrap: idb.data.has("local-wrap/v1") };
      if (JSON.stringify(got) !== JSON.stringify(wanted)) wrong.push(`${writer}, the wrap key ${change}: ${JSON.stringify(got)}`);
    }
  }
  assert.deepEqual(wrong, []);
});

test("a user key from the mail stored by a page whose wrap key another page deleted or replaced is acknowledged only once a page after it opens it", async (t) => {
  withoutWebLocks(t);
  for (const change of ["deleted", "replaced"] as const) {
    const idb = serialIndexedDb();
    const { a, inTheMail } = await userKeyInTheMail(indexedDbKeyStore(idb.factory, "rh-e2e-test"));
    await wrapKeyTaken(idb, change);
    if (change === "deleted") {
      await assert.rejects(a.receiveMail(), `the wrap key ${change}: not kept`);
      assert.ok(inTheMail(), `the wrap key ${change}: the hub keeps the mail of a key not stored`);
    }
    assert.equal(await a.receiveMail(), 1, `the wrap key ${change}: kept and acknowledged`);
    assert.ok(!inTheMail());
    const later = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), a.account);
    assert.equal(await later.withRaw(1, async (key) => key.length), 32, `the wrap key ${change}: a page after it opens what was acknowledged`);
  }
});

test("a user key from the mail, sealed by one page as another page of the browser wipes it, is not kept: no wrap key, no user key, nothing acknowledged", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  const hub = new FakeKeysHub();
  const a = await hub.device("tok", indexedDbKeyStore(idb.factory, "rh-e2e-test"));
  await createV2Genesis(a, true);
  const b = await pairBrowser(hub, a, { rawComplete: true });
  const c = await pairBrowser(hub, a, { rawComplete: true });
  // A second page of a's browser, on its own connection: its commit of a user key list waits until released.
  const second = indexedDbKeyStore(idb.factory, "rh-e2e-test");
  const commit = second.update!.bind(second);
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  let holding = false;
  second.update = async <T>(names: readonly string[], change: (values: unknown[]) => KeyStoreChange<T>): Promise<T> => {
    if (names.includes(`uk-epochs/${a.account}`) && !holding) {
      holding = true;
      await released;
    }
    return commit(names, change);
  };
  const page = await CloudAccount.open(hub.api(), { ...a.session }, second, { origin: HUB_ORIGIN, ...browserOf(a.store) });
  await page.sync();
  // b removes c: a new user key epoch in the mail.
  await b.sync();
  await b.removeDevice(c.deviceId, new FakeCourier());
  const inTheMail = () => hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY);
  assert.ok(inTheMail());
  const looking = page.receiveMail().catch(() => 0);
  await until(() => holding, "the second page seals the key and commits it");
  await a.wipe();
  release();
  await looking;
  assert.equal(idb.data.has("local-wrap/v1"), false, "no wrap key");
  assert.deepEqual(
    [...idb.data.keys()].filter((name) => name.startsWith("uk")),
    [],
    "no user key",
  );
  assert.ok(inTheMail(), "not acknowledged");
});

test("a wrap key kept from before ids is given its id by the next key stored, and by no read", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  const k0 = raw();
  assert.ok(await new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1").put(0, k0.slice()));
  // An install from before ids: its wrap key has none.
  idb.data.delete("local-wrap/v1#id");
  const page = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1");
  assert.ok(await page.withRaw(0, async (key) => Buffer.from(key).equals(k0)));
  assert.equal(idb.data.has("local-wrap/v1#id"), false, "a read writes no id");
  const k1 = raw();
  assert.ok(await page.put(1, k1.slice()));
  assert.equal(typeof idb.data.get("local-wrap/v1#id"), "string", "the next key stored gives the wrap key its id");
  assert.equal((await readBack(idb)).get(1), Buffer.from(k1).toString("hex"));
});

test("a read forgetting a wrap key that never opens again leaves the key another page made in its place meanwhile, and what that one sealed", async (t) => {
  withoutWebLocks(t);
  const idb = serialIndexedDb();
  assert.ok(await new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-1").put(0, raw()));
  // A page whose browser hands back every wrap key as nothing (one that never opens again here), on a store that keeps new keys.
  const blind = indexedDbKeyStore(idb.factory, "rh-e2e-test");
  const asNothing = (name: string, value: unknown) => (name === "local-wrap/v1" && value !== undefined ? null : value);
  const get = blind.get.bind(blind);
  blind.get = async (name) => asNothing(name, await get(name));
  const commit = blind.update!.bind(blind);
  blind.update = <T>(names: readonly string[], change: (values: unknown[]) => KeyStoreChange<T>): Promise<T> =>
    commit(names, (values) => change(values.map((value, i) => asNothing(names[i], value))));
  // Another page replaces the wrap key, and stores a key under the new one, as the read lists what the old one sealed.
  const kb = raw();
  const list = blind.list!.bind(blind);
  let replaced = false;
  blind.list = async (prefix) => {
    if (!replaced) {
      replaced = true;
      await wrapKeyTaken(idb, "deleted");
      assert.ok(await new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-2").put(0, kb.slice()));
    }
    return list(prefix);
  };
  await assert.rejects(new UserKeyVault(blind, "a-1").key(0));
  assert.ok(replaced, "the read went on to forget the wrap key");
  assert.ok(idb.data.get("local-wrap/v1") instanceof CryptoKey, "the other page's wrap key stays");
  const later = new UserKeyVault(indexedDbKeyStore(idb.factory, "rh-e2e-test"), "a-2");
  assert.ok(await later.withRaw(0, async (key) => Buffer.from(key).equals(kb)), "and what it sealed");
});
