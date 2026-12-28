// One browser, two accounts used in it one after the other, and the browser
// lets go of one of them for good: the account is deleted (here, or on
// another device), this browser is removed from it (here, or by another
// device), or it is removed from the screen that could not open the account.
// The other account opens afterwards as it did before: the same device, its
// keys, nothing to pair again — whether it is a device of that account
// already, one still waiting to be added, or one of an account with recovery
// words. Nothing of the first account is left. With no other account in the
// browser, everything goes, the browser's own keys too.
//
// Each of these runs on a memory browser and an IndexedDB one. After them: what
// the first account does here later (signed in again, or signed up anew), the
// pages still open beside the wipe, a browser whose notes cannot be read, and
// what the sign-in screen says of a browser its account still lists.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import ts from "typescript";
import { hex, type KeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount, LIFE } from "../src/lib/hub/account.js";
import type { AccountStorage } from "../src/lib/hub/account-storage.js";
import { MemorySeenStore } from "../src/lib/hub/seen-store.js";
import { setHubShell } from "../src/features/machines/shells.js";
import { leaveDeletedAccount, signOut, type SignOutResult, wipeAccountHere } from "../src/features/cloud/sign-out.js";
import { removeBrowserText, StillListedNote } from "../src/features/cloud/sign-out-dialog.js";
import i18next from "./i18n-all.js";
import { addPasskeySlot, browserStorage, createV2Genesis, FakeCourier, FakeKeysHub, HUB_ORIGIN, pairBrowser, passkeyActivateEarly, passkeyJoin, RecordingKeyStore } from "./fake-keys-hub.js";
import { type KeyStoreBrowser, keyStoreBrowsers } from "./fake-indexeddb.js";
import { MemoryStorage } from "./storage.js";

const g = globalThis as { sessionStorage?: unknown; localStorage?: unknown; location?: unknown };
g.sessionStorage = new MemoryStorage();
g.location = { replace: () => undefined };

const quiet = { dropPush: async () => undefined, finish: () => undefined };

/** A hub whose one account is `account`, its devices named after it (ids are never shared between accounts). */
function hubOf(account: string): FakeKeysHub {
  const hub = Object.assign(new FakeKeysHub(), { account });
  hub.nextDeviceId = `d-of-${account}`;
  return hub;
}

/** One browser (`disk`, its notes, its seen records), and a password sign-in to an account in it, each on a page of its own (`store`). */
function browserWith(browser: KeyStoreBrowser, storage: AccountStorage = new MemoryStorage()) {
  const seen = new MemorySeenStore();
  const opts = { origin: HUB_ORIGIN, storage, seen, keyReadRetryMs: [0], crossTab: null, lifeHints: null };
  const signIn = async (hub: FakeKeysHub, store: KeyStore = browser.page()) => {
    const api = hub.api();
    return CloudAccount.open(api, await api.login("someone@example.com", "a password"), store, opts);
  };
  /** Another page of the browser opening `account` with its kept session. */
  const open = (hub: FakeKeysHub, account: CloudAccount) => CloudAccount.open(hub.api(), { ...account.session }, browser.page(), opts);
  return { storage, seen, signIn, open };
}

const plainSignOut = async (account: CloudAccount) => {
  setHubShell(null);
  await signOut(account, undefined, quiet);
};

/** How the browser lets go of the first account for good. */
const WAYS: Record<string, (x: CloudAccount, at: { browser: KeyStoreBrowser; storage: AccountStorage; seen: MemorySeenStore }) => Promise<unknown>> = {
  "the account is deleted here": (x) => leaveDeletedAccount(x, null),
  "the account is deleted, or this browser removed from it, on another device": (x) => wipeAccountHere(x, x.store),
  '"sign out and remove this browser"': (x) => signOut(x, undefined, { ...quiet, removeBrowser: true }),
  '"sign out and remove this browser" where the account could not open': (x, { browser, storage, seen }) => {
    x.stopSession();
    return CloudAccount.wipeLocal(browser.page(), x.account, { storage, seen });
  },
};

/** What the other account is to this browser. */
const OTHERS: Record<string, { setUp(y: CloudAccount): Promise<unknown>; standing: string; epochs: number[] }> = {
  "a device of it": { setUp: (y) => createV2Genesis(y, false), standing: "active", epochs: [0] },
  "a device of it, with recovery words": { setUp: (y) => createV2Genesis(y, true), standing: "active", epochs: [0] },
  "waiting to be added": { setUp: async () => undefined, standing: "absent", epochs: [] },
};

for (const { name, make } of keyStoreBrowsers) {
  for (const [way, letGo] of Object.entries(WAYS)) {
    for (const [what, { setUp, standing, epochs }] of Object.entries(OTHERS)) {
      test(`${name}: ${way}: another account the browser is signed out of (${what}) opens as before`, async () => {
        const browser = make();
        const storage = new MemoryStorage();
        const { seen, signIn } = browserWith(browser, storage);
        const [hubX, hubY] = [hubOf("a-first"), hubOf("a-second")];
        const first = await signIn(hubX);
        await createV2Genesis(first, false);
        await plainSignOut(first);
        const before = await signIn(hubY);
        await setUp(before);
        await plainSignOut(before);
        const x = await signIn(hubX);
        assert.equal(x.deviceId, first.deviceId, "signing in to one and the other leaves both as they were");
        setHubShell(null);
        await letGo(x, { browser, storage, seen });

        const left = [...browser.disk.keys(), ...storage.values.keys()].filter((key) => key.includes("a-first") && key !== "rh.hub.genesis.a-first");
        assert.deepEqual(left, [], "nothing of the account it let go of is left");
        assert.ok(!browser.disk.has(LIFE), "the browser is in no sign-in");
        const y = await signIn(hubY);
        assert.equal(y.lostDevice, null, "the other account's keys are not lost");
        assert.equal(y.deviceId, before.deviceId, "it is the same device of it");
        assert.deepEqual(hubY.registrations, [before.deviceId], "and no device was registered beside it");
        assert.equal(y.standing, standing);
        assert.deepEqual(await y.vault.epochs(), epochs);
        for (const epoch of epochs) assert.ok(await y.vault.key(epoch), "its user key opens");
      });
    }

    test(`${name}: ${way}: with no other account in the browser, everything goes, its own keys too`, async () => {
      const browser = make();
      const { storage, seen, signIn } = browserWith(browser);
      const x = await signIn(hubOf("a-first"));
      await createV2Genesis(x, false);
      setHubShell(null);
      await letGo(x, { browser, storage, seen });
      assert.deepEqual([...browser.disk.keys()], []);
    });
  }
  /** A browser signed in to the first account, the second a device it is signed out of (and which has a user key). */
  async function twoAccounts(storage: AccountStorage = new MemoryStorage(), [first, second] = ["a-first", "a-second"]) {
    const browser = make();
    const at = browserWith(browser, storage);
    const [hubX, hubY] = [hubOf(first!), hubOf(second!)];
    const y = await at.signIn(hubY);
    await createV2Genesis(y, false);
    await plainSignOut(y);
    const x = await at.signIn(hubX);
    await createV2Genesis(x, false);
    return { ...at, browser, hubX, hubY, x, y };
  }

  test(`${name}: once the other account is let go of too, everything goes`, async () => {
    const { browser, signIn, hubY, x } = await twoAccounts();
    await x.wipe();
    assert.ok(browser.disk.size > 0);
    await (await signIn(hubY)).wipe();
    assert.deepEqual([...browser.disk.keys()], []);
  });

  test(`${name}: a deleted account's address signed up anew: another account, founded by the same browser's keys`, async () => {
    const { browser, signIn, open, x } = await twoAccounts();
    setHubShell(null);
    await leaveDeletedAccount(x, null);
    const hub = hubOf("a-anew");
    const anew = await signIn(hub);
    assert.equal(hex(anew.keys.signPublic), hex(x.keys.signPublic), "the browser's keys, kept for the other account");
    assert.equal(anew.lostDevice, null);
    await anew.createGenesis(false);
    assert.equal(anew.standing, "active", "its chain takes them");
    assert.equal(hub.state?.device(anew.deviceId)?.status.type, "active");
    const reloaded = await open(hub, anew);
    assert.equal(reloaded.deviceId, anew.deviceId);
    assert.ok(await reloaded.vault.key(0));
    assert.ok(![...browser.disk.keys()].some((key) => key.includes("a-first")));
  });

  test(`${name}: a late page of the account it let go of writes nothing back, and its own wipe leaves the other account as it is`, async () => {
    const { browser, signIn, open, hubX, hubY, x, y } = await twoAccounts();
    const late = await open(hubX, x);
    await x.wipe();
    const kept = [...browser.disk.keys()].sort();
    await assert.rejects(late.vault.put(7, new Uint8Array(32)));
    assert.equal(await late.wipe(), "none");
    assert.deepEqual([...browser.disk.keys()].sort(), kept);
    const again = await signIn(hubY);
    assert.equal(again.deviceId, y.deviceId);
    assert.ok(await again.vault.key(0));
  });

  test(`${name}: a wipe landing while another page signs in to the other account, before that sign-in is written: its keys stay`, async () => {
    const { browser, signIn, open, hubY, x, y } = await twoAccounts();
    // The wipe lands after the other page read the device keys, just before its sign-in is written.
    const raw = browser.page();
    let wiping: Promise<unknown> | null = null;
    const store = new Proxy(raw, {
      get: (target, key) => {
        if (key !== "update") return typeof Reflect.get(target, key) === "function" ? (Reflect.get(target, key) as () => unknown).bind(target) : Reflect.get(target, key);
        return async (...args: Parameters<KeyStore["update"]>) => {
          await (wiping ??= x.wipe());
          return target.update(...args);
        };
      },
    });
    const beside = await signIn(hubY, store);
    assert.equal(await wiping, "ended", "the wipe came first");
    assert.equal(beside.deviceId, y.deviceId);
    const reloaded = await open(hubY, beside);
    assert.equal(reloaded.deviceId, y.deviceId, "a reload opens it with the keys still there");
    assert.equal(reloaded.lostDevice, null);
    assert.ok(await reloaded.vault.key(0));
  });

  for (const [first, second] of [["a-1", "a-10"], ["a-10", "a-1"]] as const) {
    test(`${name}: accounts whose ids start alike are told apart: ${first} goes, ${second} stays`, async () => {
      const storage = new MemoryStorage();
      const { browser, signIn, hubY, x, y } = await twoAccounts(storage, [first, second]);
      const of = (account: string) => [...browser.disk.keys(), ...storage.values.keys()].filter((key) => key !== `rh.hub.genesis.${account}` && key.split(/[/.]/).includes(account)).sort();
      const others = of(second);
      assert.ok(others.length > 2 && of(first).length > 2);
      await x.wipe();
      assert.deepEqual([of(first), of(second)], [[], others]);
      const again = await signIn(hubY);
      assert.equal(again.deviceId, y.deviceId);
      assert.ok(await again.vault.key(0));
    });
  }

  test(`${name}: a name with no account in it is no other account: everything goes`, async () => {
    for (const stray of ["uk/", "uk//0", "keyring/", "rh.hub.device."]) {
      const browser = make();
      const storage = new MemoryStorage();
      const { signIn } = browserWith(browser, storage);
      const x = await signIn(hubOf("a-first"));
      if (stray.startsWith("rh.")) storage.setItem(stray, "d-stray");
      else await browser.page().put(stray, { v: 1 });
      await x.wipe();
      assert.deepEqual([...browser.disk.keys()], [], stray);
    }
  });

  test(`${name}: of the names the browser's keys go by, only those stay for the other account: one that merely starts so goes`, async () => {
    const { browser, x } = await twoAccounts();
    for (const stray of ["local-wrap/v1-other", "local-wrap/v10", "local-wrap/v1#id2", "uk/"]) await browser.page().put(stray, { v: 1 });
    await x.wipe();
    const kinds = new Set([...browser.disk.keys()].filter((key) => !key.includes("a-second") && !key.startsWith("device-keys/")));
    assert.deepEqual([...kinds].sort(), ["local-wrap/v1", "local-wrap/v1#id"]);
  });

  // ------------------------------------------------------------ notes that cannot be read

  const refused = () => {
    throw new DOMException("not allowed here", "SecurityError");
  };
  const UNREADABLE: Record<string, (notes: MemoryStorage) => AccountStorage> = {
    "refuses every call": () => ({ getItem: refused, setItem: refused, removeItem: refused, key: refused, get length(): number { return refused(); } }) as AccountStorage,
    "will not list its keys": (notes) => ({ getItem: (k: string) => notes.getItem(k), setItem: (k: string, v: string) => notes.setItem(k, v), removeItem: (k: string) => notes.removeItem(k), key: refused, length: 9 }) as AccountStorage,
    "has no list of its keys": (notes) => ({ getItem: (k) => notes.getItem(k), setItem: (k, v) => notes.setItem(k, v), removeItem: (k) => notes.removeItem(k) }),
  };
  for (const [what, make] of Object.entries(UNREADABLE)) {
    test(`${name}: a browser whose storage ${what}: the key store alone tells of the other account, whose keys stay`, async () => {
      const notes = new MemoryStorage();
      const storage = make(notes);
      const { browser, x } = await twoAccounts(storage);
      const before = new Map(browser.disk);
      assert.equal(await x.wipe(), "ended");
      const others = [...before].filter(([key]) => key.includes("a-second"));
      assert.ok(others.length >= 2, "its user key and the list");
      for (const [key, value] of [...others, ...[...before].filter(([key]) => key.startsWith("device-keys/") || key.startsWith("local-wrap/"))]) assert.equal(browser.disk.get(key), value, key);
      assert.ok(![...browser.disk.keys()].some((key) => key.includes("a-first")), "nothing of the account it let go of is left");
      // With no other account there, everything goes all the same.
      for (const [key] of others) browser.disk.delete(key);
      notes.clear();
      assert.equal(await CloudAccount.wipeLocal(browser.page(), "a-first", { storage, seen: new MemorySeenStore() }), "ended");
      assert.deepEqual([...browser.disk.keys()], []);
    });
  }
}

// ------------------------------------------------------------ the browser its account still lists, or took off

/** The other account, in the browser of `store` (its notes: `browserStorage(store)`), signed out of again. */
async function otherAccountIn(store: KeyStore): Promise<{ hub: FakeKeysHub; device: string }> {
  const hub = hubOf("a-second");
  const y = await hub.device("tok", store);
  await createV2Genesis(y, false);
  await plainSignOut(y);
  return { hub, device: y.deviceId };
}

async function opensAsBefore(store: KeyStore, other: { hub: FakeKeysHub; device: string }): Promise<void> {
  const y = await other.hub.device("tok", store);
  assert.deepEqual([y.deviceId, y.standing, y.lostDevice, other.hub.registrations.length], [other.device, "active", null, 1], "the other account opens as before");
  assert.ok(await y.vault.key(0));
}

test("a browser removed from the account, another account in it, joins the account again as a new device with the same keys", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok", new RecordingKeyStore());
  await a.createGenesis(false);
  const store = new RecordingKeyStore();
  const other = await otherAccountIn(store);
  const b = await pairBrowser(hub, a, { store });
  await a.sync();
  await a.removeDevice(b.deviceId, new FakeCourier());
  await wipeAccountHere(b, store);
  await opensAsBefore(store, other);
  const again = await pairBrowser(hub, a, { store });
  assert.notEqual(again.deviceId, b.deviceId);
  assert.equal(hex(again.keys.signPublic), hex(b.keys.signPublic), "the browser's keys, kept for the other account");
  assert.equal(again.standing, "active");
  assert.equal(again.lostDevice, null);
  assert.equal(a.chain!.deviceRecord(b.deviceId)?.status.type, "removed", "the device it was stays removed");
  assert.ok(await again.vault.key((await again.vault.newest())!), "it is handed the account's keys again");
  await opensAsBefore(store, other);
});

test("another account in which the browser is a limited device, holding the content keys of a device that runs AI and no user key, opens as before", async () => {
  const store = new RecordingKeyStore();
  const hubY = hubOf("a-second");
  const founder = await hubY.device("tok", new RecordingKeyStore());
  await createV2Genesis(founder, false);
  await hubY.enroll(founder, "m-1");
  await founder.upgradeToV3({ writable: true });
  const y = await pairBrowser(hubY, founder, { admin: false, store });
  const key = crypto.getRandomValues(new Uint8Array(32));
  await y.hostKeys.put("m-1", 0, key);
  assert.deepEqual([await y.vault.epochs(), await y.hostKeys.holds("m-1", 0, key)], [[], true]);
  await plainSignOut(y);
  const x = await hubOf("a-first").device("tok", store);
  await createV2Genesis(x, false);
  await wipeAccountHere(x, store);
  const again = await hubY.device("tok", store);
  assert.deepEqual([again.deviceId, again.standing, again.lostDevice, hubY.registrations.length], [y.deviceId, "active", null, 2]);
  assert.ok(await again.hostKeys.holds("m-1", 0, key), "its content keys open");
});

/** An account, founded in the browser of `store`, with a device that runs AI (`words`: with recovery words the founder set). */
async function founded(store: KeyStore, words = true): Promise<{ hub: FakeKeysHub; a: CloudAccount }> {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok", store);
  await createV2Genesis(a, words);
  await hub.enroll(a, "m-1");
  await a.upgradeToV3({ writable: true });
  return { hub, a };
}

/** Why an account still lists a browser it was removed from here, each made as it comes about, in the browser of `store`; `held`: the page could not open the account. */
const STILL_LISTED: Record<string, (store: KeyStore) => Promise<{ hub: FakeKeysHub; x: CloudAccount; held?: boolean }>> = {
  lastAdmin: async (store) => {
    const { hub, a } = await founded(store, false);
    return { hub, x: a };
  },
  notAdmin: async (store) => {
    const { hub, a } = await founded(new RecordingKeyStore());
    return { hub, x: await pairBrowser(hub, a, { admin: false, store }) };
  },
  keepsSignIn: async (store) => {
    const { hub, a } = await founded(store);
    await pairBrowser(hub, a, { admin: true });
    await a.sync();
    return { hub, x: a };
  },
  heldBack: async (store) => {
    const { hub, a } = await founded(new RecordingKeyStore());
    const x = await pairBrowser(hub, a, { admin: true, store });
    await x.receiveMail();
    const slot = await addPasskeySlot(a);
    await x.sync();
    const p = await hub.device("tok", new RecordingKeyStore());
    await passkeyJoin(p, slot);
    await passkeyActivateEarly(hub, p, slot);
    await x.sync();
    return { hub, x };
  },
  // Joined through a passkey, and waiting to be active: the account's devices name it already.
  notActive: async (store) => {
    const { hub, a } = await founded(new RecordingKeyStore());
    const slot = await addPasskeySlot(a);
    const x = await hub.device("tok", store);
    await passkeyJoin(x, slot);
    await x.sync();
    assert.equal(x.standing, "pending");
    return { hub, x };
  },
  "failed: the hub did not answer": async (store) => {
    const { hub, a } = await founded(new RecordingKeyStore());
    const x = await pairBrowser(hub, a, { admin: true, store });
    (x.api as unknown as { appendChain: unknown }).appendChain = () => new Promise<never>(() => undefined);
    return { hub, x };
  },
  unopened: async (store) => {
    const { hub, a } = await founded(new RecordingKeyStore());
    return { hub, x: await pairBrowser(hub, a, { admin: true, store }), held: true };
  },
};

for (const [why, make] of Object.entries(STILL_LISTED)) {
  test(`"sign out and remove this browser", another account in it, the account still listing it (${why}): it says so, and to remove it on another device`, async () => {
    const store = new RecordingKeyStore();
    const other = await otherAccountIn(store);
    const { hub, x, held } = await make(store);
    const results: SignOutResult[] = [];
    const opts = { ...quiet, removeBrowser: true, hubWithinMs: 100, finish: (result: SignOutResult) => void results.push(result) };
    setHubShell(null);
    // The page's own `localStorage`, for a screen with no account open: this browser's.
    g.localStorage = browserStorage(store);
    try {
      if (held) {
        x.stopSession();
        await signOut(undefined, { api: x.api, token: x.session.token, account: x.account, store }, opts);
      } else await signOut(x, undefined, opts);
    } finally {
      delete g.localStorage;
    }
    const [result] = results;
    assert.deepEqual(result?.failures, []);
    assert.ok(result?.stillListed?.startsWith(why), String(result?.stillListed));
    assert.equal(hub.state?.deviceRecord(x.deviceId)?.status.type, why === "notActive" ? "pending" : "active", "the account's devices still name it");
    void i18next.changeLanguage("en");
    const said = renderToStaticMarkup(createElement(I18nextProvider, { i18n: i18next }, createElement(StillListedNote, { why: result!.stillListed })));
    assert.match(said.replaceAll("&#x27;", "'"), /the browser is still one of your account's devices\. Until you remove it in my devices on another device, it could be let back in\./);
    assert.deepEqual([...browserStorage(store).values.keys()].filter((key) => key.includes(`.${x.account}`) && !key.startsWith("rh.hub.genesis.")), [], "which device it was is noted nowhere in it");
    await opensAsBefore(store, other);
  });
}

test(`"sign out and remove this browser" on one only signed in, not yet added: the account's devices do not name it, and nothing says they do`, async () => {
  const store = new RecordingKeyStore();
  const other = await otherAccountIn(store);
  const { hub } = await founded(new RecordingKeyStore());
  const x = await hub.device("tok", store);
  assert.deepEqual([x.standing, x.selfRemoval()], ["absent", "notActive"]);
  const results: SignOutResult[] = [];
  setHubShell(null);
  await signOut(x, undefined, { ...quiet, removeBrowser: true, finish: (result) => void results.push(result) });
  assert.deepEqual(results, [{ failures: [], stillListed: null }]);
  assert.equal(hub.state?.deviceRecord(x.deviceId), undefined);
  await opensAsBefore(store, other);
});

test("what removing this browser does is said of the account's keys, and that it stays on the account's devices wherever it does", () => {
  const t = (key: string) => key;
  const cases = ["removable", "notAdmin", "lastAdmin", "keepsSignIn", "heldBack", "notActive", "unopened"] as const;
  for (const why of cases) for (const words of [true, false]) assert.match(removeBrowserText(why, t, words), /the account's keys are deleted here/, why);
  const stays = /this browser stays on your account's devices|cannot take itself off your account's devices/i;
  for (const why of cases) assert.equal(stays.test(removeBrowserText(why, t, true, true)), why !== "removable", why);
  assert.equal(stays.test(removeBrowserText("notActive", t)), false, "one only signed in is on no list");
});

// ------------------------------------------------------------ the kinds of record

const SRC = resolve(import.meta.dirname, "../src");

/** The kinds of record named after an account, and why one is not the key store's. */
const KINDS: Record<string, { elsewhere?: string }> = {
  "uk/": {},
  "uk-epochs/": {},
  "hk/": {},
  "hk-index/": {},
  "rn/": {},
  "keyring/": {},
  "stream/": { elsewhere: "an offline copy: a database of its own, emptied whole (`cacheWipe`)" },
  "streammeta/": { elsewhere: "what goes with the offline copies, in the same database" },
};

function sources(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return sources(path);
    return /\.tsx?$/.test(entry.name) && !entry.name.endsWith(".d.ts") ? [path] : [];
  });
}

/** The kinds `source` names records by: what each template says before the account it starts with (`<kind>/${account}…`), in its parsed code. */
function recordKinds(source: string, name = "x.ts"): string[] {
  const file = ts.createSourceFile(name, source, ts.ScriptTarget.Latest, true, name.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
  const kinds: string[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isTemplateExpression(node) && /^[A-Za-z][\w.-]*\/$/.test(node.head.text) && /acc(oun)?t/i.test(node.templateSpans[0]!.expression.getText(file))) kinds.push(node.head.text);
    ts.forEachChild(node, visit);
  };
  visit(file);
  return kinds;
}

test("the list of kinds finds a record named after an account however it is spelled, and not one in a comment, a string, a path or of no account", () => {
  const kinds = recordKinds(
    [
      "// `in-comment/${account}/0`",
      "/** `in-doc/${account}` */",
      'const s = "in-string/${account}";',
      "const a = (account: string, e: number) => `uk2/${account}/${e}`;",
      "const b = (acct: string) => `snake_kind/${acct}`;",
      "class C { d() { return `this-kind/${this.basics.account}/`; } }",
      "const e = `coded/${encodeURIComponent(account)}`;",
      "const f = `/v1/accounts/${account}`;",
      "const g = `host/${host}/${account}`;",
      "const h = <T,>(x: T) => `nested/${session.account}-${`inner/${accountId}`}`;",
    ].join("\n"),
  );
  assert.deepEqual(kinds, ["uk2/", "snake_kind/", "this-kind/", "coded/", "nested/", "inner/"]);
  assert.deepEqual(recordKinds("const v = <p title={`in-tsx/${account}`} />;", "x.tsx"), ["in-tsx/"]);
});

test("every kind of record web/src names after an account is listed, and a wipe of one account leaves another's of each kind the key store keeps", async () => {
  const found = new Map<string, string>();
  for (const path of sources(SRC)) for (const kind of recordKinds(readFileSync(path, "utf8"), path)) found.set(kind, relative(SRC, path));
  assert.deepEqual([...found].filter(([kind]) => !(kind in KINDS)), [], "list it in KINDS, and in ACCOUNT_KINDS (`account/wipe.ts`) if the key store keeps it: else a wipe of one account deletes the others'");
  assert.deepEqual(Object.keys(KINDS).filter((kind) => !found.has(kind)), [], "a kind listed that no code names any more");
  const names = (account: string) => Object.entries(KINDS).filter(([, { elsewhere }]) => elsewhere === undefined).map(([kind]) => `${kind}${account}`);
  const store = new RecordingKeyStore();
  const x = await hubOf("a-first").device("tok", store);
  for (const name of [...names("a-first"), ...names("a-second")]) for (const record of [name, `${name}/0`]) await store.put(record, { v: 1 });
  await x.wipe();
  const left = (await store.list("")).filter((name) => !name.startsWith("device-keys/"));
  assert.deepEqual(left.sort(), names("a-second").flatMap((name) => [name, `${name}/0`]).sort());
});
