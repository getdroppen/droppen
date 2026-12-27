// The sign-in this browser is in (`life/v1`, `lib/hub/account/life.ts`): made
// anew by every password sign-in, ended by a sign-out or a wipe, each in one
// key store transaction; a page's account keeps the one it opened into, and
// writes through a key store bound to it, which writes nothing once that
// sign-in ended. A browser signed in before the record existed gets it on
// its next open — once, however many pages open at once — and a session
// written back after a sign-out or a wipe never brings it back.
//
// Each test runs on a memory browser and an IndexedDB one (two key stores
// over one browser are two of its pages).
import assert from "node:assert/strict";
import test from "node:test";
import type { KeyStore } from "../src/lib/e2e/index.js";
import { AccountError, CloudAccount } from "../src/lib/hub/account.js";
import { endLife, LIFE, LifeEnded, lifeBoundStore, resumeLife, SignedInElsewhere, SignInPlace, startLife } from "../src/lib/hub/account/life.js";
import { deviceKey, LIFE_IN_IDB } from "../src/lib/hub/account-storage.js";
import { clearSession, saveSession } from "../src/lib/hub/api.js";
import { setHubShell } from "../src/features/machines/shells.js";
import { signOut } from "../src/features/cloud/sign-out.js";
import { browserSeen, browserStorage, createV2Genesis, FakeKeysHub, HUB_ORIGIN } from "./fake-keys-hub.js";
import { type KeyStoreBrowser, keyStoreBrowsers } from "./fake-indexeddb.js";
import { MemoryStorage } from "./storage.js";

const g = globalThis as { sessionStorage?: unknown; location?: unknown };
g.sessionStorage = new MemoryStorage();
g.location = { replace: () => undefined };

const ended = (e: unknown) => e instanceof LifeEnded;
/** What a map holds, to compare before and after: its entries by name, values as they are (a `CryptoKey` is the same object). */
const snapshot = (map: Map<string, unknown>) => new Map([...map.entries()].sort(([x], [y]) => x.localeCompare(y)));
const idOf = (disk: Map<string, unknown>) => (disk.get(LIFE) as { id?: string } | undefined)?.id;

/** A browser signed in with a password on its first page (`a`), and how more of its pages open the account. */
async function signedIn(browser: KeyStoreBrowser) {
  const hub = new FakeKeysHub();
  const first = browser.page();
  const a = await hub.device("tok", first);
  const [storage, seen] = [browserStorage(first), browserSeen(first)];
  const opts = { origin: HUB_ORIGIN, storage, seen, keyReadRetryMs: [0] };
  /** Another page of the browser opening the account with `session` (its kept device session by default). */
  const open = (session = { ...a.session }, store: KeyStore = browser.page()) => CloudAccount.open(hub.api(), session, store, opts);
  /** Another page of the browser signing in with the password. */
  const signIn = async (store: KeyStore = browser.page()) => {
    const api = hub.api();
    return CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, opts);
  };
  return { hub, a, storage, seen, open, signIn };
}

/** `store`, each `update` done by `how`: handed the update, and the records it reads by name. */
function updating(store: KeyStore, how: (update: () => Promise<boolean>, names: readonly string[]) => Promise<boolean>): KeyStore {
  const update: KeyStore["update"] = (read, change) => how(() => store.update(read, change), read.names ?? []);
  return new Proxy(store, {
    get(target, key) {
      if (key === "update") return update;
      const value: unknown = Reflect.get(target, key);
      return typeof value === "function" ? (value.bind(target) as unknown) : value;
    },
  });
}

/** Signs a page of `first`'s browser in to `hub`'s account; `place`: what it may take the place of. */
function opens(hub: FakeKeysHub, first: KeyStore) {
  const opts = { origin: HUB_ORIGIN, storage: browserStorage(first), seen: browserSeen(first), keyReadRetryMs: [0], lifeHints: null };
  return async (store: KeyStore, place?: SignInPlace) => {
    const api = hub.api();
    return CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, { ...opts, place });
  };
}

/** The browser as the build before this record left it: signed in, its record and the note that it keeps one never written. */
function asBefore(browser: KeyStoreBrowser, storage: { removeItem(key: string): void }): void {
  browser.disk.delete(LIFE);
  storage.removeItem(LIFE_IN_IDB);
}

for (const { name, make } of keyStoreBrowsers) {
  test(`${name}: the store bound to a sign-in writes while the browser is in it, and nothing once another page ends it or another sign-in replaces it`, async () => {
    const browser = make();
    const [a, b] = [browser.page(), browser.page()];
    const storage = new MemoryStorage();
    const id = await startLife(a, "a-1", storage);
    const bound = lifeBoundStore(a, id);
    await bound.put("x", 1);
    assert.equal(await bound.update({ names: ["x"] }, (seen) => ({ put: [["x", (seen.get("x") as number) + 1]] })), true);
    assert.equal(await bound.get("x"), 2);

    // Another page signs the browser out: every write of the old sign-in is refused, whole.
    assert.equal(await endLife(b, { id, account: "a-1" }, storage), "ended");
    await assert.rejects(bound.put("y", 1), ended);
    await assert.rejects(bound.delete("x"), ended);
    await assert.rejects(
      bound.update({ names: ["x"] }, () => ({ put: [["y", 1]], delete: ["x"] })),
      ended,
    );
    assert.equal(browser.disk.get("x"), 2);
    assert.equal(browser.disk.has("y"), false);

    // A new sign-in: still not the old one's.
    const next = await startLife(b, "a-1", storage);
    assert.notEqual(next, id);
    await assert.rejects(bound.put("y", 1), ended);
    await lifeBoundStore(b, next).put("y", 2);
    assert.equal(browser.disk.get("y"), 2);
  });

  test(`${name}: a write of a sign-in and its end land one after the other, never one inside the other`, async () => {
    const browser = make();
    const [a, b] = [browser.page(), browser.page()];
    const storage = new MemoryStorage();
    const first = await startLife(a, "a-1", storage);
    // The write asked first lands first: written, then the sign-in ends.
    const [wrote, endedFirst] = await Promise.all([lifeBoundStore(a, first).update({}, () => ({ put: [["x", 1]] })), endLife(b, { id: first, account: "a-1" }, storage)]);
    assert.deepEqual([wrote, endedFirst], [true, "ended"]);
    assert.equal(browser.disk.get("x"), 1);
    assert.equal(browser.disk.has(LIFE), false);
    // The end asked first lands first: the write after it is refused.
    const second = await startLife(a, "a-1", storage);
    const [endedSecond, refused] = await Promise.allSettled([endLife(b, { id: second, account: "a-1" }, storage), lifeBoundStore(a, second).update({}, () => ({ put: [["x", 2]] }))]);
    assert.deepEqual(endedSecond, { status: "fulfilled", value: "ended" });
    assert.ok(refused.status === "rejected" && ended(refused.reason));
    assert.equal(browser.disk.get("x"), 1);
  });

  test(`${name}: every password sign-in makes a new record, in place of whatever was there — its own account's too`, async () => {
    const browser = make();
    const [a, b] = [browser.page(), browser.page()];
    const storage = new MemoryStorage();
    const id = await startLife(a, "a-1", storage);
    assert.deepEqual(browser.disk.get(LIFE), { v: 1, id, account: "a-1" });
    assert.equal(storage.getItem(LIFE_IN_IDB), "1");
    const again = await startLife(b, "a-1", storage);
    assert.notEqual(again, id, "a second sign-in to the account is a new one");
    assert.deepEqual(browser.disk.get(LIFE), { v: 1, id: again, account: "a-1" });
    const other = await startLife(b, "a-2", storage);
    assert.ok(other !== id && other !== again);
    assert.deepEqual(browser.disk.get(LIFE), { v: 1, id: other, account: "a-2" });
  });

  test(`${name}: a sign-in for a place takes that one alone: nothing there, one that is over, or its own earlier try — never what another page made since`, async () => {
    const browser = make();
    const [a, b] = [browser.page(), browser.page()];
    const storage = new MemoryStorage();
    const elsewhere = (e: unknown) => e instanceof SignedInElsewhere;
    // Nothing there, and tried twice: the second in place of its own first.
    const none = await SignInPlace.read(a);
    const first = await startLife(a, "a-1", storage, none);
    assert.equal(await none.taken(a), false);
    const second = await startLife(a, "a-1", storage, none);
    assert.notEqual(second, first);
    // Another page signed in since, to the same account too: left as it is.
    for (const account of ["a-2", "a-1"]) {
      const theirs = await startLife(b, account, storage);
      assert.equal(await none.taken(a), true);
      await assert.rejects(startLife(a, "a-1", storage, none), elsewhere);
      assert.deepEqual(browser.disk.get(LIFE), { v: 1, id: theirs, account });
    }
    // The one the person saw there may be taken the place of; and gone, nobody is there.
    const seen = await SignInPlace.read(a);
    assert.equal(await seen.taken(a), false);
    await endLife(b, "any", storage);
    assert.equal(await seen.taken(a), false);
    const mine = await startLife(a, "a-1", storage, seen);
    assert.deepEqual(browser.disk.get(LIFE), { v: 1, id: mine, account: "a-1" });
    // A record it cannot read, of a later build, is somebody's.
    await b.put(LIFE, { v: 2 });
    await assert.rejects(startLife(a, "a-1", storage, seen), elsewhere);
    assert.deepEqual(browser.disk.get(LIFE), { v: 2 });
  });

  test(`${name}: two pages signing in at once: the one with a place gives way in the very transaction it would have written in`, async () => {
    for (const theirsFirst of [true, false]) {
      const browser = make();
      const [a, b] = [browser.page(), browser.page()];
      const storage = new MemoryStorage();
      const place = await SignInPlace.read(a);
      // Both have their store open: what is asked first lands first.
      await b.get(LIFE);
      const start = { mine: () => startLife(a, "a-1", storage, place), theirs: () => startLife(b, "a-2", storage) };
      const asked = theirsFirst ? [start.theirs(), start.mine()] : [start.mine(), start.theirs()];
      const [one, two] = await Promise.allSettled(asked);
      const theirs = theirsFirst ? one! : two!;
      assert.equal((theirsFirst ? two! : one!).status, theirsFirst ? "rejected" : "fulfilled");
      // Theirs, typed there and then, is what the browser is in, whichever came first.
      assert.ok(theirs.status === "fulfilled");
      assert.deepEqual(browser.disk.get(LIFE), { v: 1, id: theirs.value, account: "a-2" });
    }
  });

  test(`${name}: a kept session somebody else's sign-in brought is theirs too, though its record was there already`, async () => {
    const browser = make();
    const [a, b] = [browser.page(), browser.page()];
    const storage = new MemoryStorage();
    const before = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
    Object.defineProperty(globalThis, "localStorage", { configurable: true, value: new MemoryStorage() });
    try {
      const session = (token: string) => ({ account: "a-2", token, expiresMs: Date.now() + 60_000, device: "d-2" });
      saveSession(session("over"));
      // Their record is made; the hub has not answered them yet.
      await startLife(b, "a-2", storage);
      const place = await SignInPlace.read(a);
      assert.equal(await place.taken(a), false);
      saveSession(session("theirs"));
      assert.equal(await place.taken(a), true);
      await assert.rejects(startLife(a, "a-1", storage, place), (e) => e instanceof SignedInElsewhere);
      clearSession();
      const own = await startLife(a, "a-1", storage, place);
      // From here on the session kept is the one its own sign-in got.
      saveSession(session("mine"));
      assert.equal(await place.taken(a), false);
      assert.equal((browser.disk.get(LIFE) as { id: string }).id, own);
    } finally {
      if (before) Object.defineProperty(globalThis, "localStorage", before);
      else delete (globalThis as { localStorage?: unknown }).localStorage;
    }
  });

  test(`${name}: a sign-in for a place is made before its device is noted: a page signing in to that account meanwhile never goes on as that device`, async () => {
    const browser = make();
    const [a, b] = [browser.page(), browser.page()];
    const hub = new FakeKeysHub();
    const open = opens(hub, a);
    const place = await SignInPlace.read(a);
    let theirs: CloudAccount | null = null;
    const late = updating(a, async (update, names) => {
      // Registered, and about to write: the other page signs in, from first to last.
      if (names.includes(LIFE) && hub.registrations.length === 1) theirs = await open(b);
      return update();
    });
    await assert.rejects(open(late, place), (e) => e instanceof SignedInElsewhere);
    assert.ok(theirs !== null);
    const { deviceId } = theirs as CloudAccount;
    assert.notEqual(deviceId, hub.registrations[0]);
    assert.equal(browserStorage(a).getItem(deviceKey(hub.account)), deviceId, "what is noted is theirs");

    // The same with a device noted already, which is nobody's to register: theirs stays.
    const next = await SignInPlace.read(a);
    let last: string | undefined;
    const again = updating(a, async (update, names) => {
      if (names.includes(LIFE) && last === undefined) {
        (await open(b)).stopSession();
        last = idOf(browser.disk);
      }
      return update();
    });
    await assert.rejects(open(again, next), (e) => e instanceof SignedInElsewhere);
    assert.ok(last !== undefined && idOf(browser.disk) === last);
    (theirs as CloudAccount).stopSession();
  });

  test(`${name}: a page gone just after it made its sign-in, its device not noted yet: the next sign-in registers one, and opens`, async () => {
    const browser = make();
    const [a, b] = [browser.page(), browser.page()];
    const hub = new FakeKeysHub();
    const open = opens(hub, a);
    const place = await SignInPlace.read(a);
    let made = () => undefined as void;
    const gone = new Promise<void>((resolve) => (made = resolve));
    const dies = updating(a, async (update, names) => {
      const done = await update();
      if (!names.includes(LIFE)) return done;
      made();
      return new Promise<never>(() => undefined);
    });
    void open(dies, place);
    await gone;
    assert.equal((browser.disk.get(LIFE) as { account: string }).account, hub.account);
    assert.equal(browserStorage(a).getItem(deviceKey(hub.account)), null);
    // By a link too, whose place is the sign-in that page left.
    for (const how of [await SignInPlace.read(b), undefined]) {
      const next = await open(b, how);
      assert.ok(next.deviceId !== hub.registrations[0] && next.session.token !== "");
      assert.equal(browserStorage(a).getItem(deviceKey(hub.account)), next.deviceId);
      next.stopSession();
    }
    assert.equal(hub.registrations.length, 2, "one of its own, kept from then on");
  });

  test(`${name}: a device registered afresh for a place is not noted over a sign-in made as the old one's session ended`, async () => {
    const browser = make();
    const [a, b] = [browser.page(), browser.page()];
    const hub = new FakeKeysHub();
    const open = opens(hub, a);
    await createV2Genesis(await open(browser.page()), false);
    // This browser's own device, never added, its time to pair by code over.
    browserStorage(a).removeItem(deviceKey(hub.account));
    const waiting = await open(a);
    waiting.stopSession();
    hub.registeredMs.set(waiting.deviceId, Date.now() - 24 * 60 * 60_000);
    const place = await SignInPlace.read(a);
    let theirs: CloudAccount | null = null;
    hub.gate = async (request) => {
      if (request !== "POST /v1/logout") return;
      hub.gate = null;
      theirs = await open(b);
    };
    await assert.rejects(open(a, place), (e) => e instanceof SignedInElsewhere);
    assert.ok(theirs !== null);
    assert.equal(browserStorage(a).getItem(deviceKey(hub.account)), (theirs as CloudAccount).deviceId);
  });

  test(`${name}: a kept session takes its account's record; with none, one is made only where the browser never had one, and only when it may`, async () => {
    const browser = make();
    const page = browser.page();
    const storage = new MemoryStorage();
    // A browser from before the record: made, once.
    assert.equal(await resumeLife(page, "a-1", storage, false), null, "not for a session that may not");
    assert.equal(browser.disk.has(LIFE), false);
    assert.equal(storage.getItem(LIFE_IN_IDB), null, "nor noted");
    const made = await resumeLife(page, "a-1", storage, true);
    assert.equal(typeof made, "string");
    assert.equal(storage.getItem(LIFE_IN_IDB), "1");
    assert.equal(await resumeLife(browser.page(), "a-1", storage, true), made, "taken, not made again");
    assert.equal(await resumeLife(browser.page(), "a-2", storage, true), null, "another account's session is not signed in");
    assert.equal(idOf(browser.disk), made);
    // Signed out since: nothing is made again, whatever the session.
    await endLife(page, { id: made!, account: "a-1" }, storage);
    assert.equal(await resumeLife(page, "a-1", storage, true), null);
    assert.equal(browser.disk.has(LIFE), false);
  });

  test(`${name}: pages opening at once in a browser from before the record make one, and every page takes it`, async () => {
    const browser = make();
    const storage = new MemoryStorage();
    const ids = await Promise.all([0, 1, 2].map(() => resumeLife(browser.page(), "a-1", storage, true)));
    assert.equal(new Set(ids).size, 1);
    assert.equal(typeof ids[0], "string");
    assert.equal(idOf(browser.disk), ids[0]);
  });

  test(`${name}: ending deletes only the sign-in named, says what it found, and notes that the browser keeps one either way`, async () => {
    const browser = make();
    const page = browser.page();
    const storage = new MemoryStorage();
    assert.equal(await endLife(page, "any", storage), "none", "nothing to end");
    assert.equal(storage.getItem(LIFE_IN_IDB), "1");
    const id = await startLife(page, "a-1", storage);
    assert.equal(await endLife(page, { id: "earlier", account: "a-1" }, storage), "again", "a later sign-in of the account");
    assert.equal(await endLife(page, { id: "earlier", account: "a-2" }, storage), "other");
    assert.equal(await endLife(page, { account: "a-2" }, storage), "other");
    assert.equal(idOf(browser.disk), id);
    assert.equal(await endLife(page, { account: "a-1" }, storage), "ended");
    assert.equal(await endLife(page, { id, account: "a-1" }, storage), "none");
    await startLife(page, "a-2", storage);
    assert.equal(await endLife(page, "any", storage), "ended");
    assert.equal(browser.disk.has(LIFE), false);
  });

  test(`${name}: a password sign-in opens into a sign-in, a reload takes the same, and the account writes through its bound store`, async () => {
    const browser = make();
    const { a, open } = await signedIn(browser);
    assert.equal(idOf(browser.disk), a.life.id);
    const again = await open();
    assert.equal(again.life.id, a.life.id);
    await again.life.store.put("x", 1);
    assert.equal(await a.life.store.get("x"), 1);
  });

  test(`${name}: a sign-out ends the sign-in: its other pages write nothing more, and a session written back after it does not sign the browser in again`, async () => {
    const browser = make();
    const { a, storage, open, signIn } = await signedIn(browser);
    const b = await open();
    setHubShell(null);
    await signOut(a, undefined, { dropPush: async () => undefined, finish: () => undefined });
    assert.equal(browser.disk.has(LIFE), false);
    await assert.rejects(b.life.store.put("x", 1), ended);
    // Page b's session, kept after the sign-out (as a page still open writes it back): the browser stays signed
    // out, and nothing is read, made or noted for that session.
    const [disk, notes] = [snapshot(browser.disk), snapshot(storage.values)];
    await assert.rejects(open({ ...b.session }), (e: unknown) => e instanceof AccountError && e.kind === "refused" && /signed out/.test(e.message));
    assert.deepEqual([snapshot(browser.disk), snapshot(storage.values)], [disk, notes]);
    // Signing in again is a new sign-in, which the old pages are not in.
    const c = await signIn();
    assert.equal(c.deviceId, a.deviceId, "the same device: a sign-out keeps its keys");
    assert.notEqual(c.life.id, a.life.id);
    await assert.rejects(b.life.store.put("x", 1), ended);
  });

  test(`${name}: a screen that opened no account ends its account's sign-in on sign-out`, async () => {
    const browser = make();
    const { hub, a } = await signedIn(browser);
    setHubShell(null);
    const held = { api: hub.api(), token: a.session.token, account: a.account, store: browser.page() };
    await signOut(undefined, held, { dropPush: async () => undefined, finish: () => undefined });
    assert.equal(browser.disk.has(LIFE), false);
    await assert.rejects(a.life.store.put("x", 1), ended);
  });

  test(`${name}: a wipe ends the sign-in first, and a session left behind makes no key, record or note again`, async () => {
    const browser = make();
    const { a, storage, open } = await signedIn(browser);
    const kept = { ...a.session };
    await a.wipe();
    assert.equal(browser.disk.size, 0, "the key store is empty");
    assert.equal(storage.getItem(LIFE_IN_IDB), "1");
    await assert.rejects(a.life.store.put("x", 1), ended);
    const notes = snapshot(storage.values);
    await assert.rejects(open(kept), (e: unknown) => e instanceof AccountError && e.kind === "refused" && /signed out/.test(e.message));
    assert.equal(browser.disk.size, 0, "no device key or seal key made again");
    assert.deepEqual(snapshot(storage.values), notes, "no device id noted, nothing said lost");
    assert.equal(storage.getItem(`rh.hub.lost.${a.account}`), null);
  });

  test(`${name}: a session kept while the browser is signed in to another account is refused before anything is read, made or noted`, async () => {
    const browser = make();
    const { a, storage, open } = await signedIn(browser);
    await startLife(browser.page(), "a-other", storage);
    const [disk, notes] = [snapshot(browser.disk), snapshot(storage.values)];
    await assert.rejects(open(), (e: unknown) => e instanceof AccountError && e.kind === "refused" && /signed out/.test(e.message));
    assert.deepEqual([snapshot(browser.disk), snapshot(storage.values)], [disk, notes]);
    assert.notEqual(idOf(browser.disk), a.life.id);
  });

  test(`${name}: a late wipe from a page under an earlier sign-in deletes none of what a new sign-in holds`, async () => {
    const browser = make();
    const { a, storage, open, signIn } = await signedIn(browser);
    // Page b opened under the first sign-in, and is late (frozen in the background, or waiting on the hub to remove this browser).
    const b = await open();
    // Meanwhile the browser is signed in again with the password: a new sign-in, the same device.
    const c = await signIn();
    assert.notEqual(c.life.id, a.life.id);
    const [disk, notes] = [snapshot(browser.disk), snapshot(storage.values)];
    // Page b's wipe lands now.
    await b.wipe();
    assert.equal(idOf(browser.disk), c.life.id, "the new sign-in stands");
    assert.deepEqual([snapshot(browser.disk), snapshot(storage.values)], [disk, notes], "its keys and notes are all there");
    const reloaded = await open({ ...c.session });
    assert.equal(reloaded.deviceId, c.deviceId);
    assert.equal(reloaded.life.id, c.life.id);
    await reloaded.life.store.put("x", 1);
  });

  test(`${name}: a late wipe from a page under an earlier sign-in, the browser in another account's now, forgets what is its account's alone and leaves the browser's keys`, async () => {
    const browser = make();
    const { a, storage, open } = await signedIn(browser);
    const b = await open();
    // Meanwhile the browser is signed in to another account, on the same device keys.
    const other = await startLife(browser.page(), "a-other", storage);
    await browser.page().put(`keyring/${a.account}`, { cached: 1 });
    await browser.page().put("keyring/a-other", { cached: 2 });
    const before = snapshot(browser.disk);
    await b.wipe();
    assert.equal(idOf(browser.disk), other, "the other account's sign-in stands");
    const kept = new Map([...before].filter(([key]) => key !== `keyring/${a.account}`));
    assert.deepEqual(snapshot(browser.disk), kept, "the device keys, the record and the other account's copy stay; this account's copy goes");
    assert.ok(browser.disk.has("device-keys/v2"));
    assert.equal(storage.getItem(`rh.hub.device.${a.account}`), null, "this account's notes go");
    assert.equal(storage.getItem(`rh.hub.devicekey.${a.account}`), null);
  });

  test(`${name}: a wipe from a page that could not open the account ends whatever sign-in the browser is in`, async () => {
    const browser = make();
    const { a, storage, seen } = await signedIn(browser);
    await CloudAccount.wipeLocal(browser.page(), a.account, { storage, seen });
    assert.equal(browser.disk.has(LIFE), false);
    await assert.rejects(a.life.store.put("x", 1), ended);
  });

  test(`${name}: a browser the build before left signed in opens as before — the same device, its keys open, no new pairing — and its pages opening at once take one record`, async () => {
    const browser = make();
    const { hub, a, storage, open } = await signedIn(browser);
    await createV2Genesis(a, false);
    const key = await a.vault.withRaw(0, async (raw) => [...raw].join());
    const registered = hub.registrations.length;
    asBefore(browser, storage);
    const pages = await Promise.all([open(), open(), open()]);
    for (const page of pages) {
      assert.equal(page.deviceId, a.deviceId);
      assert.equal(page.standing, "active");
      assert.equal(await page.lacksKeys(), false);
      assert.equal(await page.vault.withRaw(0, async (raw) => [...raw].join()), key, "the user key it held opens");
    }
    assert.equal(hub.registrations.length, registered, "no new device");
    assert.equal(new Set(pages.map((p) => p.life.id)).size, 1, "one sign-in");
    assert.equal(idOf(browser.disk), pages[0]!.life.id);
    assert.equal(storage.getItem(LIFE_IN_IDB), "1");
  });

  test(`${name}: a browser from before the record makes none for a session that is not its device's, or whose keys are gone`, async () => {
    const browser = make();
    const { a, storage, open } = await signedIn(browser);
    asBefore(browser, storage);
    // A session of another device than the one this browser holds the keys of.
    await assert.rejects(open({ ...a.session, device: "d-other" }), (e: unknown) => e instanceof AccountError && e.kind === "refused");
    assert.equal(browser.disk.has(LIFE), false);
    assert.equal(storage.getItem(LIFE_IN_IDB), null);
    // The device keys gone (the browser emptied them): refused as before, and nothing made.
    for (const name of [...browser.disk.keys()].filter((n) => n.startsWith("device-keys/"))) browser.disk.delete(name);
    await assert.rejects(open(), (e: unknown) => e instanceof AccountError && e.kind === "refused");
    assert.equal(browser.disk.has(LIFE), false);
  });
}
