// Keys that come in the mail (`lib/hub/account/enrollment.ts`), as far as
// what a page does after storing one:
//
// - a key the key store does not commit is not acknowledged: the mail comes
//   again;
// - the keyring is read again for every key stored, and the page told, even
//   when that read fails at first: it is made again on its own a while later
//   (doubling), and at the next look at the mail, an empty mailbox too;
// - another page of the browser that stored the key tells this one, which
//   reads its keyring again (its own copy of the mail is a key held already),
//   and tells it again once the machines' keys that came with it are in the
//   keyring; where pages cannot tell each other, a look at the mail reads for
//   a machine's key the keyring lacks, and again after a doubling wait while
//   it is still missing;
// - a key request answered while the hub did not take its acknowledgement is
//   only acknowledged when it comes again — answered in part, sent only what
//   did not go — and two looks at the mail at once answer it once: every key
//   goes out once;
// - a page reads its keyring once at a time, however many keys it hears of
//   meanwhile, and nothing more (nor tells of it) once its account stopped.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { type KeyStoreChange, MemoryKeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount, type CrossTab } from "../src/lib/hub/account.js";
import { KEYRING_RETRY_MS } from "../src/lib/hub/account/limits.js";
import { MAIL_KEY_REQUEST, MAIL_USER_KEY } from "../src/lib/hub/api.js";
import { forgetLocalWrapKey, HostKeyVault, keysStoredMessage, RenewalStash, UserKeyVault } from "../src/lib/hub/keyring.js";
import { browserOf, createV2Genesis, FakeCourier, FakeKeysHub, HUB_ORIGIN, pairBrowser } from "./fake-keys-hub.js";

/** A memory key store whose transactions (`update`) fail while `refuse` is set: as a disk that is full at the commit. */
class RefusingCommits extends MemoryKeyStore {
  refuse = false;
  override async update<T>(names: readonly string[], change: (values: unknown[]) => KeyStoreChange<T>): Promise<T> {
    if (this.refuse) throw new DOMException("the disk is full", "QuotaExceededError");
    const values: unknown[] = [];
    for (const name of names) values.push(await this.get(name));
    const { put = [], delete: drop = [], result } = change(values);
    for (const [name, value] of put) await this.put(name, value);
    for (const name of drop) await this.delete(name);
    return result;
  }
}

/** Accounts `a` and `b` (admins) with a new user key epoch in `a`'s mail: `b` removed a third device. */
async function keyInTheMail(store = new MemoryKeyStore()) {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok", store);
  await createV2Genesis(a, true);
  const b = await pairBrowser(hub, a, { rawComplete: true });
  const c = await pairBrowser(hub, a, { rawComplete: true });
  await b.sync();
  await b.removeDevice(c.deviceId, new FakeCourier());
  await a.sync();
  assert.ok(hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY));
  return { hub, a, b };
}

/** The keyring reads `account` makes: `failing` of them fail first. */
function countReads(account: CloudAccount, failing = 0) {
  const reads = { tried: 0, ok: 0 };
  const refresh = account.keyring.refresh.bind(account.keyring);
  account.keyring.refresh = async () => {
    reads.tried++;
    if (failing > 0) {
      failing--;
      throw new TypeError("Failed to fetch");
    }
    await refresh();
    reads.ok++;
  };
  return reads;
}

const turns = async (n = 20) => {
  for (let i = 0; i < n; i++) await new Promise((resolve) => setImmediate(resolve));
};

/** Until `done` holds, by the clock (a loaded CI runner takes longer over its crypto than a count of turns allows): `what` if it never does. */
async function eventually(done: () => boolean, what: string, ms = 10_000): Promise<void> {
  const end = performance.now() + ms;
  while (!done()) {
    if (performance.now() > end) assert.fail(`timed out: ${what}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

test("a user key the key store did not commit is not acknowledged: the mail comes again, and is taken then", async () => {
  const store = new RefusingCommits();
  const { hub, a } = await keyInTheMail(store);
  store.refuse = true;
  await assert.rejects(a.receiveMail(), (e: unknown) => e instanceof DOMException && e.name === "QuotaExceededError");
  assert.deepEqual(await a.vault.epochs(), [0]);
  assert.ok(
    hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY),
    "the hub keeps the mail of a key not stored",
  );
  store.refuse = false;
  assert.equal(await a.receiveMail(), 1);
  assert.deepEqual(await a.vault.epochs(), [0, 1]);
  assert.ok(!hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY));
});

test("a keyring read that failed after a user key was stored, its acknowledgement refused too, is made again when the mail comes again", async () => {
  const { hub, a } = await keyInTheMail();
  const reads = countReads(a, 1);
  let changes = 0;
  const off = a.onChange(() => changes++);
  hub.failAcks = 1;
  await assert.rejects(a.receiveMail());
  assert.deepEqual(reads, { tried: 1, ok: 0 });
  const before = changes;
  // Acknowledged now, the key held already: nothing new in the mail, but the read still owed is made — and the page told.
  assert.equal(await a.receiveMail(), 0);
  assert.deepEqual(reads, { tried: 2, ok: 1 });
  assert.ok(changes > before, "the page is told once the keyring is read");
  // Read and told: nothing owed any more.
  assert.equal(await a.receiveMail(), 0);
  assert.deepEqual(reads, { tried: 2, ok: 1 });
  off();
});

test("a keyring read that failed after a user key was stored is made again with the next look at an empty mailbox, and on its own a while later, doubling", async (t) => {
  const { a } = await keyInTheMail();
  const reads = countReads(a, 3);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  assert.equal(await a.receiveMail(), 1);
  assert.deepEqual(reads, { tried: 1, ok: 0 });
  // The mailbox is empty now: the read owed is made all the same.
  assert.equal(await a.receiveMail(), 0);
  assert.deepEqual(reads, { tried: 2, ok: 0 });
  // And on its own, each wait twice the one before: two reads failed, so the next is two waits away, then four.
  t.mock.timers.tick(2 * KEYRING_RETRY_MS - 1);
  await turns();
  assert.equal(reads.tried, 2);
  t.mock.timers.tick(1);
  await turns();
  assert.deepEqual(reads, { tried: 3, ok: 0 });
  t.mock.timers.tick(4 * KEYRING_RETRY_MS - 1);
  await turns();
  assert.equal(reads.tried, 3);
  t.mock.timers.tick(1);
  await turns();
  assert.deepEqual(reads, { tried: 4, ok: 1 });
  // Read: nothing more is tried.
  t.mock.timers.tick(10 * KEYRING_RETRY_MS);
  await turns();
  assert.equal(reads.tried, 4);
  a.stopSession();
});

test("an account that stops tries no keyring read on a timer", async (t) => {
  const { a } = await keyInTheMail();
  const reads = countReads(a, 1);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  assert.equal(await a.receiveMail(), 1);
  a.stopSession();
  t.mock.timers.tick(KEYRING_RETRY_MS);
  await turns();
  assert.equal(reads.tried, 1);
});

/** One browser's tabs: what one posts every other hears (never itself), as a `BroadcastChannel` does. */
function browserTabs(): () => CrossTab {
  const heard = new Set<{ tab: number; fn: (message: unknown) => void }>();
  let tabs = 0;
  return () => {
    const tab = ++tabs;
    return {
      post: (message) => {
        for (const h of heard) if (h.tab !== tab) h.fn(structuredClone(message));
      },
      subscribe: (fn) => {
        const h = { tab, fn };
        heard.add(h);
        return () => void heard.delete(h);
      },
    };
  };
}

test("two pages of a browser with the same key in their mail: the one that stores it tells the other, which reads its keyring again", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  const b = await pairBrowser(hub, a, { rawComplete: true });
  const c = await pairBrowser(hub, a, { rawComplete: true });
  const tab = browserTabs();
  const open = () => CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: tab() });
  const one = await open();
  const two = await open();
  await two.sync();
  const reads = countReads(two);
  let changes = 0;
  const off = two.onChange(() => changes++);
  // A new user key epoch, in the mail of this browser's device.
  await b.sync();
  await b.removeDevice(c.deviceId, new FakeCourier());
  await one.sync();
  await one.receiveMail();
  assert.deepEqual(await one.vault.epochs(), [0, 1]);
  await turns();
  assert.ok(reads.ok >= 1, "the other page reads its keyring again");
  assert.ok(changes > 0, "and tells of it");
  // Its own look at the mail finds nothing new (taken and acknowledged by the first page).
  assert.equal(await two.receiveMail(), 0);
  assert.deepEqual(await two.vault.epochs(), [0, 1]);
  off();
  one.stopSession();
  two.stopSession();
});

test("a page that renews the account's keys tells this browser's other pages again once the machines' keys are in the keyring: they read them with nothing else coming", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  await hub.enroll(a, "m-1");
  const c = await pairBrowser(hub, a, { rawComplete: true });
  const tab = browserTabs();
  const open = () => CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: tab() });
  const one = await open();
  const two = await open();
  await one.sync();
  await two.sync();
  // The machine's new key reaches the keyring only after the other page read it for the new user key.
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  const putKey = one.api.putKey.bind(one.api);
  one.api.putKey = async (token, name, blob) => {
    if (name.startsWith("mk/")) await held;
    return putKey(token, name, blob);
  };
  const reads = countReads(two);
  const removing = one.removeDevice(c.deviceId, new FakeCourier());
  await eventually(() => reads.ok >= 1, "the other page read its keyring for the new user key");
  assert.equal(reads.ok, 1);
  release();
  await removing;
  const epoch = one.chain!.latestMachineEpoch("m-1")!;
  await eventually(() => two.keyring.machineBlobs("m-1").some((b) => b.mkEpoch === epoch), "and again once the machine's key is in: it holds that one too");
  one.stopSession();
  two.stopSession();
});

test("pages that cannot tell each other: one finds the machines' keys another put into the keyring after it read it at its next look at the mail, once", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  await hub.enroll(a, "m-1");
  const c = await pairBrowser(hub, a, { rawComplete: true });
  const open = () => CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: null });
  const one = await open();
  const two = await open();
  await one.sync();
  await two.sync();
  await one.removeDevice(c.deviceId, new FakeCourier());
  await two.sync();
  const epoch = two.chain!.latestMachineEpoch("m-1")!;
  assert.ok(!two.keyring.machineBlobs("m-1").some((b) => b.mkEpoch === epoch), "nothing told it of the new key");
  const reads = countReads(two);
  assert.equal(await two.receiveMail(), 0);
  assert.ok(two.keyring.machineBlobs("m-1").some((b) => b.mkEpoch === epoch), "found at its look at the mail");
  assert.equal(reads.tried, 1);
  // Read for once: the next look reads nothing more for it.
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 1);
  one.stopSession();
  two.stopSession();
});

test("pages that cannot tell each other: a look at the mail that reads before the other page put the machine's key in reads for it again after a wait, doubling, until it is there", async (t) => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  await hub.enroll(a, "m-1");
  const c = await pairBrowser(hub, a, { rawComplete: true });
  const open = () => CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: null });
  const one = await open();
  const two = await open();
  await one.sync();
  await two.sync();
  // The machine's new key reaches the keyring only after the other page looked at its mail.
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  let holding = false;
  const putKey = one.api.putKey.bind(one.api);
  one.api.putKey = async (token, name, blob) => {
    if (name.startsWith("mk/")) {
      holding = true;
      await held;
    }
    return putKey(token, name, blob);
  };
  const removing = one.removeDevice(c.deviceId, new FakeCourier());
  await eventually(() => holding, "the machine's new key is on its way to the keyring");
  await two.sync();
  const epoch = two.chain!.latestMachineEpoch("m-1")!;
  const found = () => two.keyring.machineBlobs("m-1").some((b) => b.mkEpoch === epoch);
  assert.ok(!found(), "nothing told it of the new key");
  let ahead = 0;
  const now = Date.now.bind(Date);
  t.mock.method(Date, "now", () => now() + ahead);
  const reads = countReads(two);
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 1, "read for at its look at the mail");
  assert.ok(!found(), "and not there yet");
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 1, "not again at once");
  ahead = KEYRING_RETRY_MS + 1;
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 2, "again after the wait");
  assert.ok(!found());
  ahead += KEYRING_RETRY_MS;
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 2, "the wait doubled");
  release();
  await removing;
  ahead += KEYRING_RETRY_MS + 1;
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 3);
  assert.ok(found(), "found once it is there");
  ahead += 10 * KEYRING_RETRY_MS;
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 3, "and nothing more to read for");
  one.stopSession();
  two.stopSession();
});

/**
 * Two pages of one browser that cannot tell each other, page `one` removing
 * a device, its machine's new key held on its way to the keyring until
 * `release`: page `two` has the new epoch on its chain and not in its keyring
 * copy (`found`).
 */
async function machineKeyOnItsWay() {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  await hub.enroll(a, "m-1");
  const c = await pairBrowser(hub, a, { rawComplete: true });
  const open = () => CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: null });
  const one = await open();
  const two = await open();
  await one.sync();
  await two.sync();
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  let holding = false;
  const putKey = one.api.putKey.bind(one.api);
  one.api.putKey = async (token, name, blob) => {
    if (name.startsWith("mk/")) {
      holding = true;
      await held;
    }
    return putKey(token, name, blob);
  };
  const removing = one.removeDevice(c.deviceId, new FakeCourier());
  await eventually(() => holding, "the machine's new key is on its way to the keyring");
  await two.sync();
  const epoch = two.chain!.latestMachineEpoch("m-1")!;
  const found = () => two.keyring.machineBlobs("m-1").some((b) => b.mkEpoch === epoch);
  assert.ok(!found(), "nothing told it of the new key");
  return { one, two, found, release, removing };
}

/** The timers set from now on of a second or more (the page's wake-ups), not yet run or cleared: how many. */
function pendingWakes(t: TestContext): () => number {
  const real = { set: globalThis.setTimeout, clear: globalThis.clearTimeout };
  const pending = new Set<unknown>();
  globalThis.setTimeout = ((run: (...args: unknown[]) => void, ms?: number, ...args: unknown[]) => {
    const id = real.set(() => {
      pending.delete(id);
      run(...args);
    }, ms);
    if ((ms ?? 0) >= 1000) pending.add(id);
    return id;
  }) as typeof setTimeout;
  globalThis.clearTimeout = ((id: Parameters<typeof clearTimeout>[0]) => {
    pending.delete(id);
    real.clear(id);
  }) as typeof clearTimeout;
  t.after(() => {
    globalThis.setTimeout = real.set;
    globalThis.clearTimeout = real.clear;
  });
  return () => pending.size;
}

test("pages that cannot tell each other: a page that looked at its mail once, before the other page put the machine's key in, reads for it again on its own after the wait, and finds it", async (t) => {
  const { one, two, found, release, removing } = await machineKeyOnItsWay();
  let ahead = 0;
  const now = Date.now.bind(Date);
  t.mock.method(Date, "now", () => now() + ahead);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const reads = countReads(two);
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 1, "read for at its look at the mail");
  assert.ok(!found(), "and not there yet");
  release();
  await removing;
  // From here only the clock moves: the mail is not looked at again.
  ahead += KEYRING_RETRY_MS;
  t.mock.timers.tick(KEYRING_RETRY_MS);
  await turns();
  assert.equal(reads.tried, 2, "read for again on its own, after the wait");
  assert.ok(found(), "and found");
  ahead += 10 * KEYRING_RETRY_MS;
  t.mock.timers.tick(10 * KEYRING_RETRY_MS);
  await turns();
  assert.equal(reads.tried, 2, "and nothing more to read for");
  one.stopSession();
  two.stopSession();
});

test("a page with a machine key to read for and keyring reads that failed waits on one timer for both, and on none once it stops", async (t) => {
  const { one, two, release, removing } = await machineKeyOnItsWay();
  const wakes = pendingWakes(t);
  const reads = countReads(two, 2);
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 1, "the read for the key failed");
  assert.equal(wakes(), 1, "one timer: for the read that failed and the key read for");
  assert.equal(await two.receiveMail(), 0);
  assert.equal(reads.tried, 2, "the read owed failed again");
  assert.equal(wakes(), 1, "still one");
  two.stopSession();
  assert.equal(wakes(), 0, "none once it stopped");
  release();
  await removing;
  one.stopSession();
});

test("a key request answered while the hub refused its acknowledgement is only acknowledged when it comes again: each key goes out once", async () => {
  const { hub, a, b } = await keyInTheMail();
  // a takes its new key first; then b asks a for epoch 0.
  assert.equal(await a.receiveMail(), 1);
  await b.api.mail(b.session.token, { recipient: a.deviceId, sender: b.deviceId, purpose: MAIL_KEY_REQUEST, epoch: 0, sealed: new Uint8Array(0) });
  const sent = () => hub.mailLog.filter((m) => m.sender === a.deviceId && m.recipient === b.deviceId && m.purpose === MAIL_USER_KEY).map((m) => m.epoch);
  const before = sent();
  hub.failAcks = 1;
  await assert.rejects(a.receiveMail());
  const answered = sent().slice(before.length);
  assert.deepEqual([...answered].sort(), [0, 1], "every epoch held goes once");
  hub.failAcks = 1;
  await assert.rejects(a.receiveMail());
  assert.deepEqual(sent().slice(before.length), answered, "the request comes again: nothing is sent again");
  assert.equal(await a.receiveMail(), 0);
  assert.deepEqual(sent().slice(before.length), answered);
  assert.ok(!hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_KEY_REQUEST), "acknowledged at last");
});

test("two looks at the mail at once (a push and a key refresh) answer a key request once: each key goes out once", async () => {
  const { hub, a, b } = await keyInTheMail();
  assert.equal(await a.receiveMail(), 1);
  await b.api.mail(b.session.token, { recipient: a.deviceId, sender: b.deviceId, purpose: MAIL_KEY_REQUEST, epoch: 0, sealed: new Uint8Array(0) });
  const sent = () => hub.mailLog.filter((m) => m.sender === a.deviceId && m.recipient === b.deviceId && m.purpose === MAIL_USER_KEY).map((m) => m.epoch);
  const before = sent().length;
  await Promise.all([a.receiveMail(), a.receiveMail()]);
  assert.deepEqual([...sent().slice(before)].sort(), [0, 1]);
  assert.ok(!hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_KEY_REQUEST));
});

test("a key request whose answer failed part way, its acknowledgement refused too, is sent only what did not go when it comes again", async () => {
  const { hub, a, b } = await keyInTheMail();
  assert.equal(await a.receiveMail(), 1);
  await b.api.mail(b.session.token, { recipient: a.deviceId, sender: b.deviceId, purpose: MAIL_KEY_REQUEST, epoch: 0, sealed: new Uint8Array(0) });
  const sent = () => hub.mailLog.filter((m) => m.sender === a.deviceId && m.recipient === b.deviceId && m.purpose === MAIL_USER_KEY).map((m) => m.epoch);
  const before = sent().length;
  // The first key goes, the second is refused; and the hub does not take the acknowledgement.
  hub.failAcks = 1;
  hub.passMail = 1;
  hub.failMail = 1;
  await assert.rejects(a.receiveMail());
  assert.deepEqual(sent().slice(before), [0], "the epoch asked for went first");
  assert.equal(await a.receiveMail(), 0);
  assert.deepEqual(sent().slice(before), [0, 1], "then only the one that did not go");
  assert.ok(!hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_KEY_REQUEST), "acknowledged at last");
});

/** `account`'s keyring reads held until `release`d, counted: how many are under way at once at most. */
function heldReads(account: CloudAccount) {
  const reads = { started: 0, running: 0, most: 0, waiting: [] as (() => void)[] };
  const refresh = account.keyring.refresh.bind(account.keyring);
  account.keyring.refresh = async () => {
    reads.started++;
    reads.most = Math.max(reads.most, ++reads.running);
    await new Promise<void>((resolve) => reads.waiting.push(resolve));
    try {
      await refresh();
    } finally {
      reads.running--;
    }
  };
  const release = () => {
    for (const fn of reads.waiting.splice(0)) fn();
  };
  return { reads, release };
}

test("a page that hears of many keys stored by another page in a row reads its keyring once while that read runs, and once more after it", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  const tab = browserTabs();
  const page = await CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: tab() });
  await page.sync();
  const other = tab();
  const { reads, release } = heldReads(page);
  for (let i = 0; i < 20; i++) other.post(keysStoredMessage(page.account));
  await turns();
  assert.equal(reads.started, 1, "one read while it runs");
  release();
  await turns();
  release();
  await turns();
  assert.equal(reads.started, 2, "and one more for what was heard meanwhile");
  assert.equal(reads.most, 1);
  // Nothing owed any more.
  release();
  await turns();
  assert.equal(reads.started, 2);
  page.stopSession();
});

test("a keyring read under way when the account stops tells nothing once it lands", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  const tab = browserTabs();
  const page = await CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: tab() });
  await page.sync();
  const { reads, release } = heldReads(page);
  tab().post(keysStoredMessage(page.account));
  await turns();
  assert.equal(reads.started, 1);
  let changes = 0;
  page.onChange(() => changes++);
  page.stopSession();
  const before = changes;
  release();
  await turns();
  assert.equal(changes, before, "nothing told after the stop");
});

/** What `store` keeps of the keys sealed under the device-local wrap key: that key, and every account's user keys with their lists. */
async function sealedHere(store: MemoryKeyStore) {
  return { wrap: await store.get("local-wrap/v1"), userKeys: [...(await store.list("uk/")), ...(await store.list("uk-epochs/"))] };
}

test("a look at the mail under way when this device is wiped keeps nothing it brings: no local wrap key, no user key, nothing acknowledged", async () => {
  const store = new MemoryKeyStore();
  const { hub, a } = await keyInTheMail(store);
  // The hub's answer held up while the device is wiped (removed, or signed out for good).
  let answer!: () => void;
  const held = new Promise<void>((resolve) => (answer = resolve));
  let asked = false;
  const mailbox = a.api.mailbox.bind(a.api);
  a.api.mailbox = async (token) => {
    const mail = await mailbox(token);
    asked = true;
    await held;
    return mail;
  };
  const looking = a.receiveMail();
  while (!asked) await turns(1);
  await a.wipe();
  answer();
  assert.equal(await looking, 0);
  assert.deepEqual(await sealedHere(store), { wrap: undefined, userKeys: [] });
  assert.ok(hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY), "the mail is not acknowledged");
});

/** A memory key store whose reads of the device-local wrap key wait while `hold` is set. */
class HeldWrapReads extends MemoryKeyStore {
  hold: Promise<void> | null = null;
  reading = false;
  override async get(name: string): Promise<unknown> {
    if (name === "local-wrap/v1" && this.hold) {
      this.reading = true;
      await this.hold;
    }
    return super.get(name);
  }
}

test("a user key from the mail being stored when this device is wiped is not kept, and makes no local wrap key again", async () => {
  const store = new HeldWrapReads();
  const { hub, a } = await keyInTheMail(store);
  // The local wrap key gone (a browser that dropped it): the key from the mail makes a new one — its read held up as the wipe starts.
  await forgetLocalWrapKey(store);
  let release!: () => void;
  store.hold = new Promise<void>((resolve) => (release = resolve));
  const looking = a.receiveMail().catch(() => 0);
  while (!store.reading) await turns(1);
  const wiping = a.wipe();
  await turns();
  store.hold = null;
  release();
  await wiping;
  await looking;
  assert.deepEqual(await sealedHere(store), { wrap: undefined, userKeys: [] });
  assert.ok(hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY), "the mail is not acknowledged");
});

test("a read of a key kept here, its read of the device-local wrap key under way when this browser is wiped, makes no wrap key again", async () => {
  // Every kind of key kept under the wrap key, on a store whose pages have not read that key yet (a cold cache).
  const kept = new MemoryKeyStore();
  await new UserKeyVault(kept, "a-1").put(0, crypto.getRandomValues(new Uint8Array(32)));
  await new HostKeyVault(kept, "a-1").put("m-1", 0, crypto.getRandomValues(new Uint8Array(32)));
  await new RenewalStash(kept, "a-1").put({ host: "m-1", device: "d-1", nonceHash: "ab".repeat(32), assurance: 0, askedMs: 1 });
  const reads: [string, (store: HeldWrapReads) => Promise<unknown>][] = [
    ["every user key's bytes", (store) => new UserKeyVault(store, "a-1").withAllRaw(async () => undefined)],
    ["one user key's bytes", (store) => new UserKeyVault(store, "a-1").withRaw(0, async () => undefined)],
    ["a user key", (store) => new UserKeyVault(store, "a-1").key(0)],
    ["a host's key", (store) => new HostKeyVault(store, "a-1").key("m-1", 0)],
    ["a renewal under way", (store) => new RenewalStash(store, "a-1").get("m-1")],
  ];
  const remade: string[] = [];
  for (const [what, read] of reads) {
    const store = new HeldWrapReads();
    for (const name of await kept.list("")) await store.put(name, await kept.get(name));
    let release!: () => void;
    store.hold = new Promise<void>((resolve) => (release = resolve));
    const reading = read(store).catch(() => undefined);
    while (!store.reading) await turns(1);
    await CloudAccount.wipeLocal(store, "a-1", browserOf(store));
    store.hold = null;
    release();
    await reading;
    if ((await store.get("local-wrap/v1")) !== undefined) remade.push(what);
  }
  assert.deepEqual(remade, [], "no read made the wrap key again");
});

test("a keyring read under way when the account stops keeps nothing of what it brings, in memory or on the device", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  const tab = browserTabs();
  const page = await CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: tab() });
  await page.sync();
  await page.keyring.refresh();
  const before = page.keyring.list().map((e) => e.name);
  const cachedBefore = await a.store.get(`keyring/${page.account}`);
  // The hub's keyring, read for a key another page stored, answers once the account has stopped — with a blob more.
  let answer!: () => void;
  const held = new Promise<void>((resolve) => (answer = resolve));
  let asked = false;
  const keys = page.api.keys.bind(page.api);
  page.api.keys = async (token) => {
    const list = await keys(token);
    asked = true;
    await held;
    return [...list, { name: "mk/m-9/0/0/d-9", blob: new Uint8Array([1, 2, 3]), updatedMs: 1 }];
  };
  tab().post(keysStoredMessage(page.account));
  while (!asked) await turns(1);
  page.stopSession();
  answer();
  await turns();
  assert.deepEqual(page.keyring.list().map((e) => e.name), before, "nothing new in memory");
  assert.deepEqual(await a.store.get(`keyring/${page.account}`), cachedBefore, "nor in the copy on the device");
});
