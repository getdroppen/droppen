// A sign-in ended on one page (a sign-out, a wipe, a sign-in again) ends on
// the browser's other pages under it too (`AccountLife.current`,
// `lib/hub/account/life.ts`): each stops and is told (`onLeft`: the page goes
// to the sign-in page) as soon as it hears of it — a `BroadcastChannel`, or
// the `storage` event of the kept session — and else, at the latest, at its
// next renewal, mail round or write; a renewal on its way lands for nothing.
// Stopping, it clears nothing the browser shares: a sign-in made since stays
// whole. A page whose seen record another page's wipe forgot does not put it
// back. A refusal that registering anew cannot get past ends the sign-in it
// began.
//
// Each test runs on a memory browser and an IndexedDB one (two key stores
// over one browser are two of its pages).
import assert from "node:assert/strict";
import test from "node:test";
import type { KeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount, LIFE } from "../src/lib/hub/account.js";
import { MAIL_KEY_REQUEST } from "../src/lib/hub/api.js";
import { MemorySeenStore, parseStored } from "../src/lib/hub/seen-store.js";
import { setHubShell } from "../src/features/machines/shells.js";
import { signOut } from "../src/features/cloud/sign-out.js";
import { createV2Genesis, FakeKeysHub, HUB_ORIGIN, pairBrowser } from "./fake-keys-hub.js";
import { type KeyStoreBrowser, keyStoreBrowsers } from "./fake-indexeddb.js";
import { MemoryStorage } from "./storage.js";

type Globals = { sessionStorage?: unknown; location?: unknown; localStorage?: unknown; BroadcastChannel?: unknown; addEventListener?: unknown; removeEventListener?: unknown };
const g = globalThis as Globals;
g.sessionStorage = new MemoryStorage();
g.location = { replace: () => undefined };

const idOf = (disk: Map<string, unknown>) => (disk.get(LIFE) as { id?: string } | undefined)?.id;
const quiet = { dropPush: async () => undefined, finish: () => undefined };

/** Until `check` holds (or 2 s pass). */
async function until(check: () => boolean): Promise<void> {
  const end = Date.now() + 2_000;
  while (!check() && Date.now() < end) await new Promise((resolve) => setTimeout(resolve, 2));
}

/** Every page opened, stopped once its test is over (a page still hearing other pages keeps the test process up). */
const opened: CloudAccount[] = [];
test.afterEach(() => {
  for (const page of opened.splice(0)) page.stopSession();
});

/** A browser whose first page signed in with the password (`a`, with the account's chain), how more pages open, and what reached the hub. */
async function signedIn(browser: KeyStoreBrowser) {
  const hub = new FakeKeysHub();
  const storage = new MemoryStorage();
  const seen = new MemorySeenStore();
  const sessions: string[] = [];
  const base = { origin: HUB_ORIGIN, storage, seen, keyReadRetryMs: [0], crossTab: null, lifeHints: null, onSession: (s: { token: string }) => void sessions.push(s.token) };
  const track = (page: CloudAccount) => (opened.push(page), page);
  const signIn = async (store: KeyStore = browser.page()) => {
    const api = hub.api();
    return track(await CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, base));
  };
  const a = await signIn();
  await createV2Genesis(a, false);
  /** Another page of the browser opening the account with a kept session (`a`'s by default); `hints`, how it hears other pages (none by default). */
  const open = async (session = { ...a.session }, more: { lifeHints?: null } = {}) => track(await CloudAccount.open(hub.api(), session, browser.page(), { ...base, ...more }));
  const requests: string[] = [];
  hub.gate = async (request) => void requests.push(request);
  return { hub, storage, seen, sessions, requests, a, signIn, open };
}

/** `page` stopping and telling the page so (`onLeft`), counted. */
function told(page: CloudAccount): { count: number } {
  const heard = { count: 0 };
  (page.life as { onLeft?: (fn: () => void) => void }).onLeft?.(() => void heard.count++);
  return heard;
}

for (const { name, make } of keyStoreBrowsers) {
  test(`${name}: a page signs out; another page of its sign-in hears it on the channel, stops at once and is told, and writes nothing shared`, async () => {
    const browser = make();
    const { storage, requests, a, open } = await signedIn(browser);
    // Page b hears the browser's other pages as the page does: its `localStorage` is the account's.
    g.localStorage = storage;
    const b = await open({ ...a.session }, { lifeHints: undefined });
    delete g.localStorage;
    const heard = told(b);
    setHubShell(null);
    await signOut(a, undefined, quiet);
    await until(() => b.life.stopped);
    assert.equal(b.life.stopped, true, "b stopped");
    assert.equal(heard.count, 1, "and was told, once");
    const [notes, sent] = [storage.snapshot(), requests.length];
    await assert.rejects(b.renewSession());
    await assert.rejects(b.vault.put(5, new Uint8Array(32)));
    assert.equal(requests.length, sent, "nothing more reaches the hub");
    assert.deepEqual(storage.snapshot(), notes, "nothing written to the browser's storage");
    assert.equal(browser.disk.has(LIFE), false);
  });

  test(`${name}: a page with no BroadcastChannel hears a sign-out by the storage event of the kept session`, async () => {
    const browser = make();
    const { storage, a, open } = await signedIn(browser);
    const target = new EventTarget();
    const channel = g.BroadcastChannel;
    Object.assign(g, { localStorage: storage, BroadcastChannel: undefined, addEventListener: target.addEventListener.bind(target), removeEventListener: target.removeEventListener.bind(target) });
    let b: CloudAccount;
    try {
      b = await open({ ...a.session }, { lifeHints: undefined });
    } finally {
      g.BroadcastChannel = channel;
      delete g.localStorage;
    }
    const heard = told(b);
    setHubShell(null);
    await signOut(a, undefined, quiet);
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(b.life.stopped, false, "not heard on a channel it does not have");
    // The browser tells every other tab that the kept session went.
    target.dispatchEvent(Object.assign(new Event("storage"), { key: "rh.hub.session" }));
    await until(() => b.life.stopped);
    delete g.addEventListener;
    delete g.removeEventListener;
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
  });

  test(`${name}: a page that heard nothing stops at its next renewal, before anything is sent or kept`, async () => {
    const browser = make();
    const { sessions, requests, a, open } = await signedIn(browser);
    const b = await open();
    const heard = told(b);
    setHubShell(null);
    await signOut(a, undefined, quiet);
    const [sent, kept] = [requests.length, sessions.length];
    await assert.rejects(b.renewSession());
    assert.equal(requests.length, sent, "no challenge asked for, no session minted");
    assert.equal(sessions.length, kept, "no session kept");
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
  });

  test(`${name}: a page that heard nothing stops at its next mail round: nothing read, answered or acknowledged`, async () => {
    const browser = make();
    const { hub, requests, a, open } = await signedIn(browser);
    // Another device of the account asks this one for the user keys.
    const d = await pairBrowser(hub, a, { admin: true });
    opened.push(d);
    await a.sync();
    const b = await open();
    const heard = told(b);
    await d.requestUserKeys(0, true);
    assert.ok(hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_KEY_REQUEST), "the request waits in the mailbox");
    setHubShell(null);
    await signOut(a, undefined, quiet);
    const sent = requests.length;
    assert.equal(await b.receiveMail(), 0);
    assert.deepEqual(requests.slice(sent), [], "the mailbox not read, the request neither answered nor acknowledged");
    assert.ok(hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_KEY_REQUEST), "it is still there");
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
  });

  test(`${name}: a page that heard nothing stops at its next write, which writes nothing`, async () => {
    const browser = make();
    const { a, open } = await signedIn(browser);
    const b = await open();
    const heard = told(b);
    setHubShell(null);
    await signOut(a, undefined, quiet);
    await assert.rejects(b.vault.put(5, new Uint8Array(32)));
    assert.equal(browser.disk.has(`uk/${a.account}/5`), false);
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
  });

  test(`${name}: signed out and in again on one page, the browser's other pages under the old sign-in stop — and the new sign-in stays whole`, async () => {
    const browser = make();
    const { storage, a, signIn, open } = await signedIn(browser);
    g.localStorage = storage;
    const b = await open({ ...a.session }, { lifeHints: undefined });
    delete g.localStorage;
    const heard = told(b);
    setHubShell(null);
    await signOut(a, undefined, quiet);
    const c = await signIn();
    await until(() => b.life.stopped);
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
    const [notes, disk] = [storage.snapshot(), new Map(browser.disk)];
    // b, stopped, takes none of it with it: the new sign-in's record, keys and notes stand, and it writes and reloads.
    await assert.rejects(b.vault.put(5, new Uint8Array(32)));
    assert.deepEqual([storage.snapshot(), new Map(browser.disk)], [notes, disk]);
    assert.equal(idOf(browser.disk), c.life.id);
    await c.life.store.put("x", 1);
    const reloaded = await open({ ...c.session });
    assert.equal(reloaded.life.id, c.life.id);
    assert.equal(reloaded.deviceId, c.deviceId);
  });

  test(`${name}: a page wipes the browser; another page of its sign-in hears it on the channel and stops`, async () => {
    const browser = make();
    const { storage, a, open } = await signedIn(browser);
    g.localStorage = storage;
    const b = await open({ ...a.session }, { lifeHints: undefined });
    delete g.localStorage;
    const heard = told(b);
    await a.wipe();
    await until(() => b.life.stopped);
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
  });

  test(`${name}: another page signs in with no sign-out first; the pages of the sign-in it replaced hear it on the channel and stop`, async () => {
    const browser = make();
    const { storage, a, signIn, open } = await signedIn(browser);
    g.localStorage = storage;
    const b = await open({ ...a.session }, { lifeHints: undefined });
    delete g.localStorage;
    const heard = told(b);
    const c = await signIn();
    await until(() => b.life.stopped);
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
    assert.equal(idOf(browser.disk), c.life.id, "the new sign-in stands");
  });

  test(`${name}: a renewal that lands after another page signed out is not kept`, async () => {
    const browser = make();
    const { hub, sessions, a, open } = await signedIn(browser);
    const b = await open();
    const heard = told(b);
    let release!: () => void;
    const held = new Promise<void>((resolve) => (release = resolve));
    let asked = false;
    hub.gate = async (request) => {
      if (request !== "POST /v1/session" || asked) return;
      asked = true;
      await held;
    };
    const renewing = b.renewSession();
    await until(() => asked);
    assert.ok(asked, "b's renewal is on its way");
    setHubShell(null);
    await signOut(a, undefined, quiet);
    const kept = sessions.length;
    release();
    await assert.rejects(renewing);
    assert.equal(sessions.length, kept, "the session it was given is not kept");
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
  });

  test(`${name}: a seen record another page's wipe forgot is not put back by a page of that sign-in`, async () => {
    const browser = make();
    const { seen, a, open } = await signedIn(browser);
    const b = await open();
    const heard = told(b);
    b.watchSeenRecord({});
    await until(() => parseStored(seen.values.get(a.account)).seen !== null);
    assert.notEqual(parseStored(seen.values.get(a.account)).seen, null, "the record is there");
    await a.wipe();
    await until(() => b.life.stopped);
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(parseStored(seen.values.get(a.account)).seen, null, "not put back");
    assert.equal(b.life.stopped, true);
    assert.equal(heard.count, 1);
  });

  test(`${name}: a sign-in that a refusal and a registration the hub will not take end ends there: no record is left behind it`, async () => {
    const { hub } = await signedIn(make());
    // Another browser signs in and registers, but never joins: then the hub forgets it, and takes no new device.
    const other = make();
    const store = other.page();
    const opts = { origin: HUB_ORIGIN, storage: new MemoryStorage(), seen: new MemorySeenStore(), keyReadRetryMs: [0], crossTab: null, lifeHints: null };
    const api = hub.api();
    const c = await CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, opts);
    opened.push(c);
    assert.equal(c.standing, "absent");
    hub.devices.delete(c.deviceId);
    hub.refuseRegistrations = "device_rate";
    await assert.rejects(CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, opts));
    assert.equal(other.disk.has(LIFE), false, "the sign-in it began is gone with it");
  });
}
