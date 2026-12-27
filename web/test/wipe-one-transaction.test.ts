// A wipe (`CloudAccount.wipe`, `lib/hub/account/wipe.ts`) forgets the key
// store in one transaction, deciding there by the sign-in it reads
// (`life/v1`): its own sign-in — the whole store goes, unless the browser keeps
// another account's records or device, which the browser's keys then stay for
// (`wipe-keeps-other-accounts.test.ts` opens it again); another account's — only
// what is this account's alone, the browser's keys staying for that sign-in;
// none (signed out since, or a refusal ended it) — the same: no sign-in uses
// this account's records, and no user key of it is left to open; a later
// sign-in of the account — nothing at all, here or in its notes. Then the
// account's notes go, the throttle records of what it sealed each device
// among them. A late wipe never reaches a sign-in made while it
// ran, and the screen that could not open the account ("sign out and remove
// this browser" there) removes the browser whatever sign-in of the account it
// finds — but not another account's. The page's offline copies, with the key
// that sealed them, go unless the wipe found a later sign-in of the account
// (they are its copies now). A plain sign-out wipes nothing: the next sign-in
// opens the same device and its user key.
//
// Each test runs on a memory browser and an IndexedDB one (two key stores
// over one browser are two of its pages).
import assert from "node:assert/strict";
import test from "node:test";
import { type KeyStore, MemoryKeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount, LIFE, WipeError } from "../src/lib/hub/account.js";
import { startLife } from "../src/lib/hub/account/life.js";
import { MemorySeenStore } from "../src/lib/hub/seen-store.js";
import { setHubShell } from "../src/features/machines/shells.js";
import { signOut, wipeAccountHere } from "../src/features/cloud/sign-out.js";
import { createV2Genesis, FakeKeysHub, HUB_ORIGIN } from "./fake-keys-hub.js";
import { type KeyStoreBrowser, keyStoreBrowsers } from "./fake-indexeddb.js";
import { MemoryStorage } from "./storage.js";

const g = globalThis as { sessionStorage?: unknown; location?: unknown };
g.sessionStorage = new MemoryStorage();
g.location = { replace: () => undefined };

const OTHER = "a-other";
/** What another account keeps in the browser's key store: its sealed keys with their lists, a renewal, its keyring copy. */
const othersRecords = (): [string, unknown][] => [
  [`uk/${OTHER}/0`, { v: 1, sealed: "uk" }],
  [`uk-epochs/${OTHER}`, [0]],
  [`hk/${OTHER}/m-9/0`, { v: 1, sealed: "hk" }],
  [`hk-index/${OTHER}`, { "m-9": [0] }],
  [`rn/${OTHER}/m-9`, { v: 1, sealed: "rn" }],
  [`keyring/${OTHER}`, { v: 1, entries: [] }],
];
const sorted = (map: Map<string, unknown>) => new Map([...map.entries()].sort(([x], [y]) => x.localeCompare(y)));
const idOf = (disk: Map<string, unknown>) => (disk.get(LIFE) as { id?: string } | undefined)?.id;
/** Whether `key` is one of `account`'s own records: its sealed keys under its prefixes, their lists, its keyring copy. */
const ownOf = (account: string) => (key: string) =>
  [`uk/${account}/`, `hk/${account}/`, `rn/${account}/`].some((p) => key.startsWith(p)) || [`uk-epochs/${account}`, `hk-index/${account}`, `keyring/${account}`].includes(key);

/** A browser whose first page signed in with the password (`a`, with the account's chain and user key epoch 0), and how more pages open. */
async function signedIn(browser: KeyStoreBrowser) {
  const hub = new FakeKeysHub();
  const storage = new MemoryStorage();
  const seen = new MemorySeenStore();
  const opts = { origin: HUB_ORIGIN, storage, seen, keyReadRetryMs: [0], crossTab: null, lifeHints: null };
  const signIn = async (store: KeyStore = browser.page()) => {
    const api = hub.api();
    return CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, opts);
  };
  const a = await signIn();
  await createV2Genesis(a, false);
  /** Another page of the browser opening the account with a kept session (`a`'s by default). */
  const open = (session = { ...a.session }, store: KeyStore = browser.page()) => CloudAccount.open(hub.api(), session, store, opts);
  return { hub, storage, seen, a, signIn, open };
}

for (const { name, make } of keyStoreBrowsers) {
  test(`${name}: a wipe in the browser's own sign-in, no other account in it, empties the whole key store — the sealed keys and lists, the device keys, the wrap key, the mirror key, the record, anything else`, async () => {
    const browser = make();
    const { a } = await signedIn(browser);
    await browser.page().put("mirror-wrap/v1", { mirror: true });
    await browser.page().put("unknown/v1", { v: 1 });
    assert.ok(browser.disk.has("local-wrap/v1") && browser.disk.has(`uk/${a.account}/0`) && browser.disk.has("device-keys/v2"));
    const end = await a.wipe();
    assert.deepEqual([...browser.disk.keys()], [], "nothing is left");
    assert.equal(end, "ended");
  });

  test(`${name}: a wipe in the browser's own sign-in, another account's records in it, leaves those and the browser's keys, and nothing else`, async () => {
    const browser = make();
    const { a } = await signedIn(browser);
    for (const [key, value] of othersRecords()) await browser.page().put(key, value);
    await browser.page().put("mirror-wrap/v1", { mirror: true });
    await browser.page().put("unknown/v1", { v: 1 });
    const before = sorted(browser.disk);
    const end = await a.wipe();
    const kept = (key: string) => ownOf(OTHER)(key) || key.startsWith("device-keys/") || key.startsWith("local-wrap/v1");
    assert.deepEqual(sorted(browser.disk), new Map([...before].filter(([key]) => kept(key))), "no record of this account's, no sign-in, no key of the offline copies, nothing it does not know");
    assert.ok(browser.disk.has("device-keys/v2") && browser.disk.has("local-wrap/v1") && browser.disk.has("local-wrap/v1#id"));
    assert.equal(end, "ended");
  });

  // Each kind of record on its own says there is another account, and so does the note of its device.
  for (const [key, value] of othersRecords()) {
    test(`${name}: the browser's keys stay for another account that keeps only ${key.split("/")[0]}/…`, async () => {
      const browser = make();
      const { a } = await signedIn(browser);
      await browser.page().put(key, value);
      await a.wipe();
      assert.ok(browser.disk.has(key) && browser.disk.has("device-keys/v2") && browser.disk.has("local-wrap/v1"));
      assert.ok(![...browser.disk.keys()].some(ownOf(a.account)));
    });
  }

  test(`${name}: a late wipe, the browser in another account's sign-in since, forgets this account's own records in one transaction and leaves the rest`, async () => {
    const browser = make();
    const { a, storage, open } = await signedIn(browser);
    const b = await open();
    await startLife(browser.page(), OTHER, storage);
    for (const [key, value] of othersRecords()) await browser.page().put(key, value);
    // A record of this account no list names (left by a store that failed half way, say).
    await browser.page().put(`uk/${a.account}/9`, { v: 1, sealed: "stray" });
    const before = sorted(browser.disk);
    const end = await b.wipe();
    const own = ownOf(a.account);
    assert.deepEqual(sorted(browser.disk), new Map([...before].filter(([key]) => !own(key))), "the other account's sign-in, its records, the device keys and the wrap key stay");
    assert.ok(![...browser.disk.keys()].some(own), "and nothing of this account's is left");
    assert.equal(end, "other");
  });

  test(`${name}: a late wipe, the browser signed out since, forgets this account's own records and notes — no user key of it is left to open — and leaves the browser's keys`, async () => {
    const browser = make();
    const { a, storage, open } = await signedIn(browser);
    const b = await open();
    setHubShell(null);
    await signOut(a, undefined, { dropPush: async () => undefined, finish: () => undefined });
    for (const [key, value] of othersRecords()) await browser.page().put(key, value);
    const before = sorted(browser.disk);
    assert.ok(before.has("device-keys/v2") && before.has(`uk/${a.account}/0`), "a sign-out keeps the device's keys");
    const end = await b.wipe();
    assert.deepEqual(sorted(browser.disk), new Map([...before].filter(([key]) => !ownOf(a.account)(key))), "the device keys, the wrap key and another account's records stay");
    assert.ok(![...browser.disk.keys()].some(ownOf(a.account)), "and nothing of this account's is left");
    assert.equal(storage.getItem(`rh.hub.device.${a.account}`), null, "its notes go");
    assert.equal(end, "none");
  });

  test(`${name}: a removal wipe after a refusal ended the sign-in forgets this account's own records`, async () => {
    const browser = make();
    const { a, open } = await signedIn(browser);
    const b = await open();
    // The hub refused this device on one page: it ended the sign-in with the session it cleared (`cloud-app.tsx`).
    assert.equal(await a.life.end(), "ended");
    // Another page of it finds the device removed, and wipes.
    assert.equal(await b.wipe(), "none");
    assert.ok(![...browser.disk.keys()].some(ownOf(a.account)), "no record of this account's is left");
    assert.ok(browser.disk.has("device-keys/v2") && browser.disk.has("local-wrap/v1"), "the browser's keys stay");
  });

  test(`${name}: a late wipe, the browser signed in to the account again since, forgets nothing`, async () => {
    const browser = make();
    const { a, storage, open, signIn } = await signedIn(browser);
    const b = await open();
    setHubShell(null);
    await signOut(a, undefined, { dropPush: async () => undefined, finish: () => undefined });
    const c = await signIn();
    const [disk, notes] = [sorted(browser.disk), storage.snapshot()];
    assert.equal(await b.wipe(), "again");
    assert.deepEqual([sorted(browser.disk), storage.snapshot()], [disk, notes], "nothing deleted, in the key store or in the notes");
    assert.deepEqual(await c.vault.epochs(), [0]);
  });

  test(`${name}: a late wipe whose transaction fails, the browser signed in to the account again since, forgets nothing of the new sign-in and says what it found`, async () => {
    const browser = make();
    const { a, storage, open, signIn } = await signedIn(browser);
    // b's page: its key store refuses the wipe's transaction when told to (the store read alone still answers).
    let refuse = false;
    const inner = browser.page();
    const store = new Proxy(inner, {
      get: (target, key) => {
        if (key === "update" && refuse) return () => Promise.reject(new Error("the store refused"));
        const value = Reflect.get(target, key);
        return typeof value === "function" ? value.bind(target) : value;
      },
    });
    const b = await open({ ...a.session }, store);
    setHubShell(null);
    await signOut(a, undefined, { dropPush: async () => undefined, finish: () => undefined });
    const c = await signIn();
    const [disk, notes] = [sorted(browser.disk), storage.snapshot()];
    refuse = true;
    const failed = await b.wipe().then(
      () => null,
      (error: unknown) => error,
    );
    assert.deepEqual([sorted(browser.disk), storage.snapshot()], [disk, notes], "nothing deleted, in the key store or in the notes");
    assert.ok(failed instanceof WipeError && failed.end === "again", "it fails, saying it found a later sign-in");
    assert.equal(b.wipedIn, "again", "and the page keeps what it found, so it leaves the new sign-in's session (`ownsKeptSession`)");
    assert.deepEqual(await c.vault.epochs(), [0]);
  });

  test(`${name}: a plain sign-out keeps what the next sign-in opens: the same device, its user key`, async () => {
    const browser = make();
    const { a, signIn } = await signedIn(browser);
    setHubShell(null);
    await signOut(a, undefined, { dropPush: async () => undefined, finish: () => undefined });
    assert.ok(browser.disk.has("device-keys/v2") && browser.disk.has(`uk/${a.account}/0`));
    const c = await signIn();
    assert.equal(c.deviceId, a.deviceId);
    assert.deepEqual(await c.vault.epochs(), [0]);
    assert.equal(c.standing, "active");
  });

  test(`${name}: a wipe whose sign-in ends while the browser signs in again deletes nothing of the new sign-in`, async () => {
    const browser = make();
    const { hub, storage, seen } = await signedIn(browser);
    // Page b, whose every key store call waits once the sign-in it wipes is gone, until released: a late page, slow to finish its wipe.
    let [armed, gone] = [false, false];
    let release!: () => void;
    const released = new Promise<void>((resolve) => (release = resolve));
    let paused!: () => void;
    const reached = new Promise<void>((resolve) => (paused = resolve));
    const raw = browser.page();
    const wait = async () => {
      if (gone) {
        paused();
        await released;
      }
    };
    const after = async <T>(work: Promise<T>): Promise<T> => {
      const out = await work;
      if (!gone && armed && !browser.disk.has(LIFE)) gone = true;
      return out;
    };
    const slow: KeyStore = {
      get: async (name) => (await wait(), raw.get(name)),
      put: async (name, value) => (await wait(), after(raw.put(name, value))),
      delete: async (name) => (await wait(), after(raw.delete(name))),
      update: async (read, change) => (await wait(), after(raw.update(read, change))),
      list: async (prefix) => (await wait(), raw.list!(prefix)),
    };
    const opts = { origin: HUB_ORIGIN, storage, seen, keyReadRetryMs: [0], crossTab: null, lifeHints: null };
    const api = hub.api();
    const b = await CloudAccount.open(api, { ...(await CloudAccount.open(api, await api.login("someone@example.test", "a password"), browser.page(), opts)).session }, slow, opts);
    armed = true;
    const wiping = b.wipe().catch(() => undefined);
    // Once its sign-in is gone (or the wipe is over), the browser signs in again on another page.
    await Promise.race([reached, wiping]);
    const signedInAgain = await CloudAccount.open(api, await api.login("someone@example.test", "a password"), browser.page(), opts);
    const kept = sorted(browser.disk);
    release();
    await wiping;
    assert.equal(idOf(browser.disk), signedInAgain.life.id, "the new sign-in stands");
    assert.deepEqual(sorted(browser.disk), kept, "its device keys, wrap key and records are all there");
    const reloaded = await CloudAccount.open(api, { ...signedInAgain.session }, browser.page(), opts);
    assert.equal(reloaded.deviceId, signedInAgain.deviceId, "and it opens again as the same device");
    assert.equal(reloaded.life.id, signedInAgain.life.id);
  });

  test(`${name}: a wipe forgets what this device sealed each device lately (its throttle notes), and no other account's`, async () => {
    const browser = make();
    const { a, storage } = await signedIn(browser);
    const sent = [`rh.hub.hostkeysent.${a.account}.${a.deviceId}.d-2`, `rh.hub.hostkeysent.${a.account}.${a.deviceId}.d-3`];
    for (const key of sent) storage.setItem(key, JSON.stringify({ atMs: 1, through: {} }));
    const others = `rh.hub.hostkeysent.${OTHER}.d-9.d-2`;
    storage.setItem(others, JSON.stringify({ atMs: 1, through: {} }));
    await a.wipe();
    for (const key of sent) assert.equal(storage.getItem(key), null, key);
    assert.notEqual(storage.getItem(others), null, "another account's stays");
  });

  test(`${name}: "sign out and remove this browser" where the account could not open removes the browser in any sign-in of the account, or none — and leaves another account's sign-in whole`, async () => {
    const browser = make();
    const { a, storage, seen } = await signedIn(browser);
    // Another account is signed in now: its sign-in and the browser's keys stay; this account's records go.
    await startLife(browser.page(), OTHER, storage);
    for (const [key, value] of othersRecords()) await browser.page().put(key, value);
    const end = await CloudAccount.wipeLocal(browser.page(), a.account, { storage, seen });
    assert.equal((browser.disk.get(LIFE) as { account?: string } | undefined)?.account, OTHER, "the other account's sign-in stands");
    assert.ok(browser.disk.has("device-keys/v2") && browser.disk.has("local-wrap/v1"), "with the browser's keys");
    assert.ok(![...browser.disk.keys()].some((key) => key.includes(`/${a.account}`)), "nothing of this account's is left");
    assert.ok(browser.disk.has(`uk/${OTHER}/0`));
    assert.equal(end, "other");
    // Signed out of every account: what the other keeps stays, with the browser's keys.
    await browser.page().delete(LIFE);
    assert.equal(await CloudAccount.wipeLocal(browser.page(), a.account, { storage, seen }), "ended");
    assert.ok(browser.disk.has("device-keys/v2") && browser.disk.has(`uk/${OTHER}/0`));
    // Then of the last account there: the browser goes, all of it.
    const gone = await CloudAccount.wipeLocal(browser.page(), OTHER, { storage, seen });
    assert.deepEqual([...browser.disk.keys()], []);
    assert.equal(gone, "ended");
  });

  test(`${name}: "sign out and remove this browser" where the account could not open ends a sign-in of the account another page opened, and empties the store`, async () => {
    const browser = make();
    const { a, storage, seen } = await signedIn(browser);
    const end = await CloudAccount.wipeLocal(browser.page(), a.account, { storage, seen });
    assert.deepEqual([...browser.disk.keys()], []);
    assert.equal(storage.getItem(`rh.hub.device.${a.account}`), null, "its notes go");
    assert.equal(end, "ended");
  });
}

test("the page's wipe clears the offline copies' key unless it found a later sign-in of the account", async () => {
  const kept: Record<string, boolean> = {};
  const cases: [string, () => Promise<unknown>][] = [
    ["ended", async () => "ended"],
    ["other", async () => "other"],
    ["again", async () => "again"],
    ["none", async () => "none"],
    ["again, a step failing", async () => Promise.reject(new WipeError(["notes: refused"], "again"))],
  ];
  for (const [what, wipe] of cases) {
    const store = new MemoryKeyStore();
    await store.put("mirror-wrap/v1", { mirror: true });
    await wipeAccountHere({ wipe } as never, store);
    kept[what] = (await store.get("mirror-wrap/v1")) !== undefined;
  }
  assert.deepEqual(kept, { ended: false, other: false, again: true, none: false, "again, a step failing": true });
});
