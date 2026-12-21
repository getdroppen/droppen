// A key sealed under the browser's device-local wrap key is kept only under
// the wrap key it was sealed with: the record goes in with its list in one
// transaction of the key store, which finds the very key the page sealed under
// still kept (its id beside it) and the page's sign-in still the browser's —
// and only then is the mail it came in acknowledged. The wrap key itself is
// made, given an id, and replaced when it never opens again, each in one
// transaction too: pages of a browser without Web Locks come out the same as
// pages with them, none of them ever takes one, and no read makes a key.
//
// What these pin, each on main's key store and on IndexedDB's rules:
// - a page whose wrap key another page deleted or replaced acknowledges
//   nothing until it has kept the key under the one kept, and then a page
//   after it opens it — a pairing page's delivery too, kept on its next round;
// - two WebKit pages replacing a wrap key that never opens again, or two
//   pages making the first one, at once, both seal under the one kept;
// - a cold page's key from the mail, held where it reads or makes the wrap
//   key while the browser signs out or wipes, keeps nothing and acknowledges
//   nothing; a read makes no wrap key;
// - pages storing epochs at once keep each other's in the list, and a commit
//   that fails keeps neither the record nor its list;
// - a page whose commit failed stores the key on its next try;
// - a browser left by an older build keeps its wrap key: it is given an id by
//   the next key stored, and what it sealed opens as before;
// - a renewal's drop forgets a record that is no sealed record at all, but not
//   an attempt another page kept since.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { hex, type KeyStore, type KeyStoreChange, type KeyStoreRead, type KeyStoreView, sealTo } from "../src/lib/e2e/index.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { MAIL_PAIRING, MAIL_USER_KEY } from "../src/lib/hub/api.js";
import { HostKeyVault, type KeptRenewal, RenewalStash, UserKeyVault } from "../src/lib/hub/keyring.js";
import { candidateFromOffer, completePairing, PairingResponder } from "../src/lib/hub/pairing.js";
import { type KeyStoreBrowser, keyStoreBrowsers } from "./fake-indexeddb.js";
import { browserOf, createV2Genesis, FakeCourier, FakeKeysHub, HUB_ORIGIN, pairBrowser } from "./fake-keys-hub.js";
import { until } from "./stream-fixtures.js";

const WRAP = "local-wrap/v1";
const WRAP_ID = "local-wrap/v1#id";
const QUICK = { timeout: 60_000 };

const rawKey = () => crypto.getRandomValues(new Uint8Array(32));

/** No Web Locks until the test ends: the key store takes none, and a browser without them must come out the same. */
function withoutWebLocks(t: TestContext): void {
  const nav = globalThis.navigator as { locks?: unknown } | undefined;
  if (!nav?.locks) return;
  Object.defineProperty(nav, "locks", { value: undefined, configurable: true });
  t.after(() => void delete nav.locks);
}

type Op = { kind: "get" | "put" | "delete"; name: string } | { kind: "update"; names: readonly string[] };

/** A write that touches record `name`: a put or a delete of it, or an update that reads it. */
const writes = (name: string) => (op: Op) => (op.kind === "update" ? op.names.includes(name) : op.kind !== "get" && op.name === name);
/** A read of record `name` on its own. */
const reads = (name: string) => (op: Op) => op.kind === "get" && op.name === name;

/** `store` as a page that passes everything on as it is. */
function passing(store: KeyStore, over: Partial<KeyStore>): KeyStore {
  return {
    get: (name) => store.get(name),
    put: (name, value) => store.put(name, value),
    delete: (name) => store.delete(name),
    update: (read, change) => store.update(read, change),
    reopen: () => store.reopen?.(),
    createdAfresh: () => store.createdAfresh?.() ?? false,
    list: store.list && ((prefix) => store.list!(prefix)),
    ...over,
  };
}

/**
 * `store` as a page whose first call `when` picks, once `arm()`ed (at once
 * unless `armed` is false), waits for `release()`: a read before it reads, a
 * write before its transaction is asked for.
 */
function holding(store: KeyStore, when: (op: Op) => boolean, armed = true) {
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  const state = { armed, held: false };
  const wait = async (op: Op) => {
    if (!state.armed || state.held || !when(op)) return;
    state.held = true;
    await released;
  };
  const page = passing(store, {
    get: async (name) => (await wait({ kind: "get", name }), store.get(name)),
    put: async (name, value) => (await wait({ kind: "put", name }), store.put(name, value)),
    delete: async (name) => (await wait({ kind: "delete", name }), store.delete(name)),
    update: async (read, change) => (await wait({ kind: "update", names: read.names ?? [] }), store.update(read, change)),
  });
  return {
    page,
    release,
    arm: () => void (state.armed = true),
    get held() {
      return state.held;
    },
  };
}

/** A wrap key the test makes as one that never opens again in this browser: it alone may also wrap keys. */
const deadWrapKey = () => crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt", "unwrapKey", "wrapKey"]) as Promise<CryptoKey>;
const isDeadWrapKey = (value: unknown) => value instanceof CryptoKey && value.usages.includes("wrapKey");

/** `store` as a WebKit page hands it back: a stored key `dead` picks (by its value and name) reads as nothing (`null`), in a transaction too. */
function blind(store: KeyStore, dead: (value: unknown, name: string) => boolean = isDeadWrapKey): KeyStore {
  const handBack = (name: string, value: unknown) => (dead(value, name) ? null : value);
  return passing(store, {
    get: async (name) => handBack(name, await store.get(name)),
    update: (read, change) => store.update(read, (view) => change({ get: (name) => handBack(name, view.get(name)), list: (prefix) => view.list(prefix) })),
  });
}

/** `store` as a page whose transactions writing record `name` do not commit (a full disk): nothing of such a transaction is kept. */
function refusing(store: KeyStore, name: string): KeyStore {
  const full = () => new DOMException("the disk is full", "QuotaExceededError");
  return passing(store, {
    put: async (n, value) => {
      if (n === name) throw full();
      return store.put(n, value);
    },
    delete: async (n) => {
      if (n === name) throw full();
      return store.delete(n);
    },
    update: (read: KeyStoreRead, change: (view: KeyStoreView) => KeyStoreChange | undefined) =>
      store.update(read, (view) => {
        const plan = change(view);
        if (plan?.put?.some(([n]) => n === name) || plan?.delete?.includes(name)) throw full();
        return plan;
      }),
  });
}

/**
 * Another page of the browser forgets the wrap key — and for `replaced` makes
 * another, storing a key of its own under it. One of an older build
 * (`deleted alone`) forgets the key and leaves the id beside it.
 */
async function wrapKeyTaken(browser: KeyStoreBrowser, change: "deleted" | "deleted alone" | "replaced"): Promise<void> {
  const other = browser.page();
  await other.update({}, () => ({ delete: change === "deleted alone" ? [WRAP] : [WRAP, WRAP_ID] }));
  if (change === "replaced") assert.ok(await new UserKeyVault(other, "a-other").put(0, rawKey()));
}

/** User key epoch `epoch` as a page of `browser` after the others opens it (hex), or `null` when it does not. */
function opensLater(browser: KeyStoreBrowser, account: string, epoch: number): Promise<string | null> {
  return new UserKeyVault(browser.page(), account)
    .withRaw(epoch, async (key) => hex(key))
    .catch(() => null);
}

/**
 * Account `a` in `browser`, which made the chain (it stored user key epoch 0,
 * and holds the wrap key since), and admin `b`: once `rotate()` ran, `b` made
 * epoch 1 and mailed it to `a`; once `sendAgain()` ran, `b` mailed epoch 0 to
 * `a` again. `mailed()`: the epochs of the user keys waiting in `a`'s mailbox.
 */
async function accountOf(browser: KeyStoreBrowser) {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok", browser.page());
  await createV2Genesis(a, true);
  const b = await pairBrowser(hub, a, { rawComplete: true });
  const c = await pairBrowser(hub, a, { rawComplete: true });
  const keys = new Map<number, string>();
  const rotate = async () => {
    await b.sync();
    await b.removeDevice(c.deviceId, new FakeCourier());
    for (const epoch of [0, 1]) keys.set(epoch, await b.vault.withRaw(epoch, async (key) => hex(key)));
  };
  const sendAgain = async () => {
    const raw = await b.vault.withRaw(0, async (key) => key.slice());
    const sealed = await sealTo(b.noiseKeys, a.keys.dhPublic, { purpose: "userKey", account: a.account, sender: b.deviceId, recipient: a.deviceId, epoch: 0 }, raw);
    raw.fill(0);
    await b.api.mail(b.session.token, { recipient: a.deviceId, sender: b.deviceId, purpose: MAIL_USER_KEY, epoch: 0, sealed });
  };
  const mailed = () =>
    hub.mail
      .filter((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY)
      .map((m) => m.epoch)
      .sort();
  return { hub, a, b, keys, rotate, sendAgain, mailed };
}

test("a page whose wrap key another page deleted or replaced acknowledges no key from the mail until it kept it under the key kept: then a page after it opens every one", QUICK, async (t) => {
  withoutWebLocks(t);
  const wrong: string[] = [];
  for (const { name, make } of keyStoreBrowsers) {
    for (const change of ["deleted", "deleted alone", "replaced"] as const) {
      const browser = make();
      const { a, keys, rotate, sendAgain, mailed } = await accountOf(browser);
      await rotate();
      await sendAgain();
      assert.deepEqual(mailed(), [0, 1], "epoch 1, and epoch 0 again, in the mail");
      await wrapKeyTaken(browser, change);
      await a.receiveMail().catch(() => 0);
      const acknowledged = 2 - mailed().length;
      // The next rounds of the mail, as the page goes on.
      for (let round = 0; round < 3 && mailed().length; round++) await a.receiveMail().catch(() => 0);
      const got = { acknowledged, left: mailed(), opens: [await opensLater(browser, a.account, 0), await opensLater(browser, a.account, 1)] };
      const want = { acknowledged: 0, left: [], opens: [keys.get(0), keys.get(1)] };
      if (JSON.stringify(got) !== JSON.stringify(want)) wrong.push(`${name}, the wrap key ${change}: acknowledged ${got.acknowledged} at first, left ${JSON.stringify(got.left)}, opens ${got.opens.map((o, e) => (o === keys.get(e) ? "yes" : "no")).join("/")}`);
    }
  }
  assert.deepEqual(wrong, []);
});

test("a pairing page whose wrap key another page deleted or replaced as it kept the delivered keys acknowledges nothing, and pairs on its next round: a page after it opens them", QUICK, async (t) => {
  withoutWebLocks(t);
  const sealing = holdingWrapKey(t, "sealing");
  const wrong: string[] = [];
  for (const { name, make } of keyStoreBrowsers) {
    for (const change of ["deleted", "replaced"] as const) {
      const browser = make();
      const hub = new FakeKeysHub();
      const a = await hub.device("tok");
      await createV2Genesis(a, true);
      const key = await a.vault.withRaw(0, async (k) => hex(k));
      const b = await hub.device("tok", browser.page());
      const r = new PairingResponder({
        api: b.api,
        token: b.session.token,
        account: b.account,
        device: b.deviceId,
        signPublic: b.keys.signPublic,
        noise: b.noiseKeys,
        chain: async () => (await b.sync(), b.chain),
        storeUserKeys: (keys) => b.storeUserKeys(keys),
        pollMs: 1,
      });
      // No timer loop: the test runs the rounds.
      (r as unknown as { running: boolean }).running = true;
      try {
        const c = await candidateFromOffer(await r.startOffer(), a.chain!);
        await completePairing(
          { api: a.api, token: a.session.token, device: a.deviceId, signPublic: a.keys.signPublic, noise: a.noiseKeys, chain: () => a.chain!, append: (action) => a.append(action), withUserKeys: (use) => a.withUserKeys(use) },
          c,
        );
        const delivered = () => hub.mail.filter((m) => m.recipient === b.deviceId && m.purpose === MAIL_PAIRING).length;
        assert.equal(delivered(), 1, "the keys, delivered");
        const held = sealing.arm();
        // A round that throws ends the pairing (the responder's loop fails it).
        const round = r.tick().then(
          () => "ends",
          (error: Error) => `throws ${error.name}`,
        );
        await until(() => held.held, "the page seals the delivered key");
        await wrapKeyTaken(browser, change);
        held.release();
        const first = { round: await round, state: r.state.kind, acknowledged: delivered() === 0 };
        for (let i = 0; i < 3 && r.state.kind === "verifying"; i++) await r.tick();
        const got = { first, state: r.state.kind, left: delivered(), opens: (await opensLater(browser, b.account, 0)) === key };
        const want = { first: { round: "ends", state: "verifying", acknowledged: false }, state: "paired", left: 0, opens: true };
        if (JSON.stringify(got) !== JSON.stringify(want)) wrong.push(`${name}, the wrap key ${change}: ${JSON.stringify(got)}`);
      } finally {
        r.stop();
      }
    }
  }
  assert.deepEqual(wrong, []);
});

/** Two pages of `browser` storing a user key each, at once, the second held where it writes the wrap key until the first stored its own: the keys they store, and what a page after them opens. */
async function storingAtOnce(browser: KeyStoreBrowser, page: (store: KeyStore) => KeyStore) {
  const second = holding(page(browser.page()), writes(WRAP));
  const k1 = rawKey();
  const k2 = rawKey();
  const late = new UserKeyVault(second.page, "a-1").put(2, k2.slice());
  await until(() => second.held, "the second page makes a wrap key");
  assert.ok(await new UserKeyVault(page(browser.page()), "a-1").put(1, k1.slice()), "the first page stores its key");
  second.release();
  assert.ok(await late, "the second page stores its key");
  return [(await opensLater(browser, "a-1", 1)) === hex(k1), (await opensLater(browser, "a-1", 2)) === hex(k2)];
}

test("two WebKit pages replacing a wrap key that never opens again, at once and without Web Locks, both seal under the one kept: neither's key is lost", QUICK, async (t) => {
  withoutWebLocks(t);
  const wrong: string[] = [];
  for (const { name, make } of keyStoreBrowsers) {
    const browser = make();
    // The wrap key, made by the test, opens no more in this browser (WebKit hands it back as nothing); it sealed epoch 0.
    const first = browser.page();
    await first.put(WRAP, await deadWrapKey());
    assert.ok(await new UserKeyVault(first, "a-1").put(0, rawKey()));
    const opens = await storingAtOnce(browser, (store) => blind(store));
    if (!opens.every(Boolean)) wrong.push(`${name}: the keys stored open ${JSON.stringify(opens)}`);
  }
  assert.deepEqual(wrong, []);
});

test("two pages making the first wrap key of an empty store, at once and without Web Locks, both seal under the one kept", QUICK, async (t) => {
  withoutWebLocks(t);
  const wrong: string[] = [];
  for (const { name, make } of keyStoreBrowsers) {
    const opens = await storingAtOnce(make(), (store) => store);
    if (!opens.every(Boolean)) wrong.push(`${name}: the keys stored open ${JSON.stringify(opens)}`);
  }
  assert.deepEqual(wrong, []);
});

/**
 * The next wrap key in this test — an AES key that may unwrap keys — `made`,
 * or `sealing` a record, once `arm()`ed, waits for `release()` before it is:
 * what makes it has read the key store and found none to use; what seals
 * under it holds it, with its id, as it read them.
 */
function holdingWrapKey(t: TestContext, at: "made" | "sealing") {
  const subtle = crypto.subtle;
  let hold: ReturnType<typeof holdOnce> | null = null;
  const holdOnce = () => {
    let release!: () => void;
    const released = new Promise<void>((resolve) => (release = resolve));
    return { released, release, held: false };
  };
  const wait = async (algorithm: { name?: string }, usages: readonly KeyUsage[]) => {
    if (!hold || hold.held || algorithm.name !== "AES-GCM" || !usages.includes("unwrapKey")) return;
    hold.held = true;
    await hold.released;
  };
  if (at === "made") {
    const generate = subtle.generateKey.bind(subtle) as (algorithm: AlgorithmIdentifier, extractable: boolean, usages: KeyUsage[]) => Promise<CryptoKey | CryptoKeyPair>;
    t.mock.method(subtle, "generateKey", async (algorithm: AlgorithmIdentifier, extractable: boolean, usages: KeyUsage[]) => {
      await wait(algorithm as { name?: string }, usages);
      return generate(algorithm, extractable, usages);
    });
  } else {
    const encrypt = subtle.encrypt.bind(subtle);
    t.mock.method(subtle, "encrypt", async (algorithm: AlgorithmIdentifier, key: CryptoKey, data: BufferSource) => {
      await wait(key.algorithm, key.usages);
      return encrypt(algorithm, key, data);
    });
  }
  return {
    arm: () => {
      const next = holdOnce();
      hold = next;
      return {
        release: next.release,
        get held() {
          return next.held;
        },
      };
    },
  };
}

test("a cold page's key from the mail, held where it reads or makes the wrap key while it stops, the browser signs out or another page wipes it, keeps nothing and acknowledges nothing", QUICK, async (t) => {
  withoutWebLocks(t);
  const making = holdingWrapKey(t, "made");
  const wrong: string[] = [];
  for (const { name, make } of keyStoreBrowsers) {
    for (const at of ["reads", "makes"] as const) {
      for (const end of ["stops", "signs out", "wipes"] as const) {
        const browser = make();
        const { hub, a, rotate, mailed } = await accountOf(browser);
        // A page of the browser that has not read the wrap key yet; for `makes`, there is none to read.
        const reading = holding(browser.page(), reads(WRAP), false);
        const cold = await CloudAccount.open(hub.api(), { ...a.session }, reading.page, { origin: HUB_ORIGIN, ...browserOf(a.store) });
        if (at === "makes") await browser.page().update({}, () => ({ delete: [WRAP, WRAP_ID] }));
        await rotate();
        assert.deepEqual(mailed(), [1]);
        let held: { release(): void; readonly held: boolean } = reading;
        if (at === "reads") reading.arm();
        else held = making.arm();
        const looking = cold.receiveMail().catch(() => 0);
        await until(() => held.held, `the page ${at} the wrap key`);
        if (end === "stops") cold.stopSession();
        else if (end === "signs out") await a.life.end();
        else await a.wipe();
        held.release();
        await looking;
        const disk = [...browser.disk.keys()];
        const got = {
          acknowledged: mailed().length === 0,
          epoch1: disk.includes(`uk/${a.account}/1`),
          wrap: at === "makes" || end === "wipes" ? disk.includes(WRAP) : false,
          userKeys: end === "wipes" ? disk.filter((n) => n.startsWith("uk")).length : 0,
        };
        if (got.acknowledged || got.epoch1 || got.wrap || got.userKeys) wrong.push(`${name}, held where it ${at} the wrap key, the page ${end}: ${JSON.stringify(got)}`);
      }
    }
  }
  assert.deepEqual(wrong, []);
});

test("no read makes a wrap key: a store without one gives no key to read, and is left without one", QUICK, async () => {
  const wrong: string[] = [];
  for (const { name, make } of keyStoreBrowsers) {
    const browser = make();
    const store = browser.page();
    // What a page of a browser holding sealed records but no wrap key reads.
    await store.put("uk-epochs/a-1", [0]);
    await store.put("uk/a-1/0", { v: 1, iv: new Uint8Array(12), ct: new Uint8Array(48) });
    await store.put("hk-index/a-1", { "m-1": [0] });
    await store.put("hk/a-1/m-1/0", { v: 1, iv: new Uint8Array(12), ct: new Uint8Array(48) });
    await store.put("rn/a-1/m-1", { v: 1, iv: new Uint8Array(12), ct: new Uint8Array(48) });
    // Each read on a page of its own: none holds a key from another's.
    const reads: [string, (page: KeyStore) => Promise<unknown>][] = [
      ["UserKeyVault.key", (page) => new UserKeyVault(page, "a-1").key(0)],
      ["UserKeyVault.withRaw", (page) => new UserKeyVault(page, "a-1").withRaw(0, async () => true)],
      ["UserKeyVault.withAllRaw", (page) => new UserKeyVault(page, "a-1").withAllRaw(async () => true)],
      ["HostKeyVault.key", (page) => new HostKeyVault(page, "a-1").key("m-1", 0)],
      ["HostKeyVault.holds", (page) => new HostKeyVault(page, "a-1").holds("m-1", 0, rawKey())],
      ["RenewalStash.get", (page) => new RenewalStash(page, "a-1").get("m-1")],
    ];
    for (const [what, read] of reads) {
      await read(browser.page()).catch(() => undefined);
      if (browser.disk.has(WRAP)) {
        wrong.push(`${name}: ${what} made a wrap key`);
        await store.update({}, () => ({ delete: [WRAP, WRAP_ID] }));
      }
    }
  }
  assert.deepEqual(wrong, []);
});

/** Two pages of `browser` storing one key each, at once: the first held where it writes the list until the second stored its own. Which keys a page after them lists. */
async function listingAtOnce(browser: KeyStoreBrowser, vault: "user" | "host"): Promise<number[]> {
  const put = (store: KeyStore, epoch: number) => (vault === "user" ? new UserKeyVault(store, "a-1").put(epoch, rawKey()) : new HostKeyVault(store, "a-1").put("m-1", epoch, rawKey()));
  // The wrap key, and epoch 0, there already: each page holds the key.
  assert.ok(await put(browser.page(), 0));
  const first = holding(browser.page(), writes(vault === "user" ? "uk-epochs/a-1" : "hk-index/a-1"));
  const early = put(first.page, 1);
  await until(() => first.held, "the first page writes its list");
  assert.ok(await put(browser.page(), 2));
  first.release();
  await early;
  return vault === "user" ? new UserKeyVault(browser.page(), "a-1").epochs() : new HostKeyVault(browser.page(), "a-1").epochs("m-1");
}

test("two pages storing keys at once, without Web Locks, each keep theirs listed: neither list write drops the other's epoch", QUICK, async (t) => {
  withoutWebLocks(t);
  const wrong: string[] = [];
  for (const { name, make } of keyStoreBrowsers) {
    for (const vault of ["user", "host"] as const) {
      const listed = await listingAtOnce(make(), vault);
      if (JSON.stringify(listed) !== "[0,1,2]") wrong.push(`${name}, ${vault} keys: listed ${JSON.stringify(listed)}`);
    }
  }
  assert.deepEqual(wrong, []);
});

test("a key whose commit fails is kept nowhere: neither its record nor its list is written", QUICK, async () => {
  const wrong: string[] = [];
  for (const { name, make } of keyStoreBrowsers) {
    for (const vault of ["user", "host"] as const) {
      const browser = make();
      const index = vault === "user" ? "uk-epochs/a-1" : "hk-index/a-1";
      const record = vault === "user" ? "uk/a-1/1" : "hk/a-1/m-1/1";
      const put = (store: KeyStore, epoch: number) => (vault === "user" ? new UserKeyVault(store, "a-1").put(epoch, rawKey()) : new HostKeyVault(store, "a-1").put("m-1", epoch, rawKey()));
      assert.ok(await put(browser.page(), 0));
      const before = JSON.stringify(browser.disk.get(index));
      const failed = await put(refusing(browser.page(), index), 1).then(
        () => false,
        () => true,
      );
      const got = { failed, record: browser.disk.has(record), list: JSON.stringify(browser.disk.get(index)) === before };
      if (!got.failed || got.record || !got.list) wrong.push(`${name}, ${vault} keys: ${JSON.stringify(got)}`);
    }
  }
  assert.deepEqual(wrong, []);
});

test("a page whose commit failed because another page replaced the wrap key stores the key on its next try, under the key kept, and goes on storing", QUICK, async () => {
  for (const { name, make } of keyStoreBrowsers) {
    const browser = make();
    const page = new UserKeyVault(browser.page(), "a-1");
    assert.ok(await page.put(0, rawKey()), name);
    await wrapKeyTaken(browser, "replaced");
    const k1 = rawKey();
    const k2 = rawKey();
    await assert.rejects(page.put(1, k1.slice()), { name: "WrapChanged" }, `${name}: not kept under the key it held`);
    assert.equal(await page.put(1, k1.slice()), true, `${name}: kept on the next try`);
    assert.equal(await page.put(2, k2.slice()), true, `${name}: and the next key too`);
    assert.equal(await opensLater(browser, "a-1", 1), hex(k1), name);
    assert.equal(await opensLater(browser, "a-1", 2), hex(k2), name);
    assert.equal(hex(await page.withRaw(1, async (key) => key.slice())), hex(k1), `${name}: and the page itself opens it`);
  }
});

test("a browser left by a build from before wrap key ids keeps its wrap key: no read gives it an id, the next key stored does, and the same device opens every key without pairing again", QUICK, async () => {
  for (const { name, make } of keyStoreBrowsers) {
    const browser = make();
    const { hub, a, keys, rotate } = await accountOf(browser);
    // What that build left: the wrap key, the keys sealed under it and their list — no id beside the key.
    await browser.page().update({}, () => ({ delete: [WRAP_ID] }));
    const key = browser.disk.get(WRAP);
    const page = await CloudAccount.open(hub.api(), { ...a.session }, browser.page(), { origin: HUB_ORIGIN, ...browserOf(a.store), keyReadRetryMs: [] });
    assert.equal(page.deviceId, a.deviceId, `${name}: the same device`);
    assert.equal(page.standing, "active", name);
    await rotate();
    assert.equal(hex(await page.vault.withRaw(0, async (k) => k.slice())), keys.get(0), `${name}: epoch 0 opens as it was`);
    assert.equal(browser.disk.has(WRAP_ID), false, `${name}: a read gives the wrap key no id`);
    // Epoch 1 from the mail: stored under the same wrap key, which is given its id.
    assert.equal(await page.receiveMail(), 1, name);
    assert.equal(typeof browser.disk.get(WRAP_ID), "string", `${name}: the next key stored gives it an id`);
    if (name === "memory") assert.equal(browser.disk.get(WRAP), key, "the wrap key is the one kept before");
    assert.deepEqual(await new UserKeyVault(browser.page(), a.account).epochs(), [0, 1], name);
    assert.equal(await opensLater(browser, a.account, 0), keys.get(0), `${name}: epoch 0 still opens`);
    assert.equal(await opensLater(browser, a.account, 1), keys.get(1), name);
  }
});

test("a page clearing or replacing a wrap key that never opens again leaves the key another page put in its place meanwhile, and what it sealed", QUICK, async (t) => {
  withoutWebLocks(t);
  for (const { name, make } of keyStoreBrowsers) {
    for (const by of ["a read", "a key stored"] as const) {
      const browser = make();
      const first = browser.page();
      await first.put(WRAP, await deadWrapKey());
      assert.ok(await new UserKeyVault(first, "a-1").put(0, rawKey()));
      // A page that reads no wrap key at all (every one is handed back as nothing, while new keys elsewhere read), held where it clears the dead one.
      const reader = holding(blind(browser.page(), (v, n) => n === WRAP && v instanceof CryptoKey), writes(WRAP));
      const vault = new UserKeyVault(reader.page, "a-1");
      const reading = (by === "a read" ? vault.key(0) : vault.put(1, rawKey())).catch(() => null);
      await until(() => reader.held, "the page clears the wrap key");
      // Meanwhile another page replaces it, and stores a key under the new one.
      const k = rawKey();
      await browser.page().update({}, () => ({ delete: [WRAP, WRAP_ID] }));
      assert.ok(await new UserKeyVault(browser.page(), "a-2").put(0, k.slice()));
      reader.release();
      await reading;
      assert.ok(browser.disk.get(WRAP) instanceof CryptoKey, `${name}, by ${by}: the other page's wrap key stays`);
      assert.equal(await opensLater(browser, "a-2", 0), hex(k), `${name}, by ${by}: and what it sealed`);
    }
  }
});

test("a wrap key handed back as nothing until the transaction that would clear it reads it is kept, and so is what it sealed", QUICK, async () => {
  for (const { name, make } of keyStoreBrowsers) {
    const browser = make();
    const k = rawKey();
    assert.ok(await new UserKeyVault(browser.page(), "a-1").put(0, k.slice()));
    // Every read on its own hands the key back as nothing; a transaction reads it fine.
    const page = browser.page();
    const flaky = passing(page, { get: async (n) => (n === WRAP ? null : page.get(n)) });
    await new UserKeyVault(flaky, "a-1").key(0).catch(() => null);
    assert.ok(browser.disk.get(WRAP) instanceof CryptoKey, `${name}: the wrap key stays`);
    assert.equal(await opensLater(browser, "a-1", 0), hex(k), `${name}: and what it sealed`);
  }
});

test("a renewal forgotten by its attempt leaves the attempt another page kept for the host since it was read", QUICK, async () => {
  const renewal = (nonceHash: string): KeptRenewal => ({ host: "m-1", device: "d-1", nonceHash: nonceHash.repeat(32), assurance: 0, askedMs: 1 });
  for (const { name, make } of keyStoreBrowsers) {
    const browser = make();
    await new RenewalStash(browser.page(), "a-1").put(renewal("aa"));
    const dropper = holding(browser.page(), writes("rn/a-1/m-1"));
    const dropping = new RenewalStash(dropper.page, "a-1").drop("m-1", "aa".repeat(32));
    await until(() => dropper.held, "the page forgets the attempt it read");
    await new RenewalStash(browser.page(), "a-1").put(renewal("bb"));
    dropper.release();
    await dropping;
    assert.equal((await new RenewalStash(browser.page(), "a-1").get("m-1"))?.nonceHash, "bb".repeat(32), `${name}: the later attempt stays`);
  }
});

test("a renewal kept as no sealed record at all is forgotten by a drop, but not an attempt another page kept for the host since it was read", QUICK, async () => {
  const renewal: KeptRenewal = { host: "m-1", device: "d-1", nonceHash: "bb".repeat(32), assurance: 0, askedMs: 1 };
  const record = "rn/a-1/m-1";
  for (const { name, make } of keyStoreBrowsers) {
    for (const nonceHash of ["aa".repeat(32), undefined]) {
      const by = `${name}, ${nonceHash ? "by its attempt" : "any"}`;
      const browser = make();
      await browser.page().put(record, { v: 1, spoiled: true });
      await new RenewalStash(browser.page(), "a-1").drop("m-1", nonceHash);
      assert.equal(browser.disk.has(record), false, `${by}: the spoiled record goes`);
      await browser.page().put(record, "spoiled");
      const dropper = holding(browser.page(), writes(record));
      const dropping = new RenewalStash(dropper.page, "a-1").drop("m-1", nonceHash);
      await until(() => dropper.held, "the page forgets the spoiled record it read");
      await new RenewalStash(browser.page(), "a-1").put(renewal);
      dropper.release();
      await dropping;
      assert.equal((await new RenewalStash(browser.page(), "a-1").get("m-1"))?.nonceHash, renewal.nonceHash, `${by}: the attempt kept since stays`);
    }
  }
});
