// Every way `web/src/lib/hub` writes to this browser or sends out of it, counted
// in each file's parsed code: a `localStorage`-style write (`setItem`,
// `removeItem`, and the `writeTo`/`forgetIn` helpers), a key or seen store
// made or a database opened (`indexedDbKeyStore`, `new MemoryKeyStore`, the
// seen stores, `openIdb`), and a request, a connection or a word to the other
// tabs (`fetch` and the names it is handed under, `new WebSocket`,
// `sendBeacon`, `new BroadcastChannel`, …). Each is one of the gates an account stopped on
// this page goes through (`lib/hub/account/gate.ts`), the hub request shell, or
// a place listed here with why it needs none. One more anywhere turns this red:
// send or write it through the gate, or list it here with its reason.
// The device cache that holds the offline copies (`lib/local-cache.ts`) is
// counted across `web/src` the same way: every call into it and every use of
// the copies' ungated `deviceTransact` is an account's gated copy
// (`accountTransact`), the local app's own, or a clearing; and so is the key
// store the copies' key is kept in (`deviceMirrorStore`, `defaultMirrorSeal`).
// It is a census, not a proof: a primitive held in another name, or reached
// through a helper outside `lib/hub`, is not counted.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import test from "node:test";
import ts from "typescript";

type Kind = "write" | "store" | "send";

const KINDS = new Map<string, Kind>([
  ["setItem", "write"],
  ["removeItem", "write"],
  ["writeTo", "write"],
  ["forgetIn", "write"],
  ["indexedDbKeyStore", "store"],
  ["new MemoryKeyStore", "store"],
  ["indexedDbSeenStore", "store"],
  ["localStorageSeenStore", "store"],
  ["openIdb", "store"],
  ["fetch", "send"],
  ["fetchImpl", "send"],
  ["fetchFn", "send"],
  ["fetcher", "send"],
  ["sendBeacon", "send"],
  ["new WebSocket", "send"],
  ["new EventSource", "send"],
  ["new XMLHttpRequest", "send"],
  ["new BroadcastChannel", "send"],
]);

type Counts = Partial<Record<Kind, number>>;

/** The primitives `source` uses, by kind (calls and `new`s, comments and strings left out). */
function census(source: string, name = "x.ts"): Counts {
  const file = ts.createSourceFile(name, source, ts.ScriptTarget.Latest, true, name.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
  const counts: Counts = {};
  const visit = (node: ts.Node) => {
    if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
      const callee = node.expression;
      const called = ts.isIdentifier(callee) ? callee.text : ts.isPropertyAccessExpression(callee) ? callee.name.text : null;
      const kind = called === null ? undefined : KINDS.get(`${ts.isNewExpression(node) ? "new " : ""}${called}`);
      if (kind) counts[kind] = (counts[kind] ?? 0) + 1;
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  return counts;
}

/**
 * The inventory: each file of `lib/hub` that uses one, how many of each, and
 * why. "Gated" names the gate it goes through; everything else is the page's
 * or the browser's own, made or sent before there is an account, or a
 * forgetting (a wipe, a sign-out: what ends an account goes around the gates).
 */
const INVENTORY: Record<string, Counts & { why: string }> = {
  "account/gate.ts": { send: 1, write: 2, why: "the gates themselves: gatedFetch, gatedStorage" },
  "api.ts": {
    send: 2,
    write: 5,
    why: "the hub request shell (an account's own HubApi sends through gatedFetch: HubApi.gated); the page's hub session (saveSession, clearSession: an account's renewal reaches it through onSession only after the gate); the known-client token, kept at a sign-in before any account and by an account's me() through the storage HubApi.gated hands it (nothing once it stopped), forgotten for a deleted one through the page's own",
  },
  "logged-fetch.ts": { send: 1, why: "the connection log's wrapper under the hub request shell" },
  "account.ts": { write: 2, why: "CloudAccount.write/forget: the account's own notes, gated (nothing once it stopped)" },
  "account-storage.ts": { write: 3, why: "writeTo/forgetIn themselves, and forgetDeviceIdIn (forgetting); their callers are counted here" },
  "account/session.ts": {
    write: 12,
    why: "opening the account (before the page holds it), a new device in the place of the one it was (a join's), and a device registered afresh in place of one that stopped; what the opened account forgets after goes through gatedStorage",
  },
  "account/life.ts": {
    write: 3,
    send: 2,
    why: "the browser's mark that its sign-ins are kept in IndexedDB: the browser's, not an account's, set while signing in and out; the word to the browser's other pages that a sign-in began or ended (no account's data), and where a page hears it",
  },
  "account/wipe.ts": { write: 3, why: "a wipe's forgetting: it ends the account, around the gates on purpose; and the browser's mark that its sign-ins are kept in IndexedDB, set before the record goes" },
  "deliver.ts": { send: 2, write: 2, why: "requests in a channel to a machine (MachineChannel: none once the account stopped); the re-encryptions noted (savePending, gated)" },
  "host-names.ts": { write: 4, why: "host names written only by rememberHostNames (gated); the others forget (a seal, a sign-out)" },
  "me.ts": { write: 2, why: "the account view's notes, over gatedStorage for an account (meStore)" },
  "mirror.ts": { store: 2, why: "the device mirror store (deviceMirrorStore); an account's pages write it through accountMirrorStore, gated" },
  "seen-store.ts": {
    store: 4,
    write: 4,
    send: 2,
    why: "the page's seen stores (their IndexedDB database), the record's localStorage fallback and the mark that it is kept in IndexedDB, and the word to the other tabs that the record changed; an account writes the record only through ChainTrust, which asks the flag inside the transaction",
  },
  "link.ts": { send: 1, why: "the hub connection: it stops with the account's signal and is not started after" },
  "relays.ts": { send: 2, write: 3, why: "relay pings and the manual choice: none once the account stopped (RelayPool's signal)" },
  "relay-failback.ts": { write: 2, why: "the relays' timing cache, through RelayPool's storage: none once the account stopped" },
  "relay-link.ts": { send: 1, why: "a relay connection, made only by RelayPool.link (refused once the account stopped) and closed with the pool" },
  "join-guard.ts": { send: 1, why: "the word to the browser's other tabs which registration is a phone's that scans a code shown here (device ids, never the code)" },
  "join-before.ts": { write: 2, why: "a phone that did not get in is what it was before the join: its device's notes and its kept session put back, once the accounts the join opened stopped" },
  "passkey-join.ts": { write: 2, why: "the tab's passkey sign-in, kept before the account opens (sessionStorage)" },
  "hosts.ts": { send: 1, why: "the page's own host's hub names, read before any account" },
  "email-sign-in.ts": { send: 1, why: "whether the hub sends sign-in links, asked with no account" },
  "releases.ts": { send: 1, why: "the latest release, read with no account" },
  "waitlist.ts": { send: 1, why: "the waitlist, with no account" },
};

const SRC = resolve(import.meta.dirname, "../src");
const HUB = join(SRC, "lib/hub");

const CACHE_CALLS = new Set(["cacheTransact", "cacheSet", "cacheWipe", "cacheClear", "cacheUnseal"]);
const MIRROR_CALLS = new Set(["deviceMirrorStore", "defaultMirrorSeal"]);

/** How many times `source` calls one of `calls`, or uses `use` (its declaration, imports and exports left out). */
function callCensus(source: string, calls: ReadonlySet<string>, use: string | null, name = "x.ts"): number {
  const file = ts.createSourceFile(name, source, ts.ScriptTarget.Latest, true, name.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
  let n = 0;
  const visit = (node: ts.Node) => {
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && calls.has(node.expression.text)) n++;
    const parent = node.parent;
    if (ts.isIdentifier(node) && node.text === use && !ts.isImportSpecifier(parent) && !ts.isExportSpecifier(parent) && !(ts.isVariableDeclaration(parent) && parent.name === node)) n++;
    ts.forEachChild(node, visit);
  };
  visit(file);
  return n;
}

/** How many times `source` calls into the device cache, or uses `deviceTransact`. */
const cacheCensus = (source: string, name?: string) => callCensus(source, CACHE_CALLS, "deviceTransact", name);

/** Each file of `web/src` that reaches the device cache, how many times, and why. */
const CACHE_INVENTORY: Record<string, { n: number; why: string }> = {
  "lib/local-cache.ts": { n: 3, why: "the device cache itself: cacheGet and cacheSet over cacheTransact, cacheClear over cacheWipe" },
  "lib/hub/mirror.ts": {
    n: 4,
    why: "deviceTransact itself, and accountTransact gating it for an account (a stand-in with no life writes as the device does); MachineMirror's default when handed none (the shell always hands it the account's)",
  },
  "lib/hub/machine-status.ts": { n: 1, why: "a status reader's default when handed none: openStatusReader hands it the account's (accountTransact)" },
  "features/cloud/hub-shell.ts": { n: 1, why: "the sweep's default when the shell is handed none: the page hands it the account's (cloud-app.tsx)" },
  "features/cloud/cloud-app.tsx": { n: 1, why: "a sign-in on the page that signed out of another account first: unsealing the device cache, which that sign-out sealed" },
  "features/cloud/sign-out.ts": { n: 1, why: "a sign-out clearing the copies (cacheWipe, which seals them): forgetting, around the gates on purpose" },
  "features/sessions/feed-persist.ts": { n: 4, why: "the local app's own copy (never in cloud mode: keptHere), and its clearing of another user's" },
  "lib/auth.ts": { n: 5, why: "the local app's sign-in and sign-out: clearing and unsealing the device cache" },
};

/** Each file of `web/src` that reaches the key store the copies' key is kept in, how many times, and why. */
const MIRROR_INVENTORY: Record<string, { n: number; why: string }> = {
  "lib/hub/mirror.ts": {
    n: 5,
    why: "the store itself: accountMirrorStore gating it for an account (a stand-in with no life uses the device's), the default seal over it, forgetMirrorKey's default (forgetting), and MachineMirror's default seal when handed none (the shell hands it the account's store's)",
  },
  "lib/hub/machine-status.ts": { n: 1, why: "a status reader's default seal when handed none: the pages hand it one over accountMirrorStore" },
  "features/cloud/sign-out.ts": { n: 1, why: "a sign-out forgetting the copies' key: around the gates on purpose" },
};

function sources(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return sources(path);
    return /\.tsx?$/.test(entry.name) && !entry.name.endsWith(".d.ts") ? [path] : [];
  });
}

test("the census counts calls and constructions, not words in comments or strings", () => {
  const counts = census(
    [
      "// localStorage.setItem(k, v) in a comment",
      'const s = "fetch(url)";',
      "localStorage.setItem(k, v);",
      "storage?.removeItem(k);",
      "writeTo(storage, k, v);",
      "await fetch(url);",
      "await this.opts.fetchImpl(url);",
      "new WebSocket(url);",
      "navigator.sendBeacon(url);",
      "new MemoryKeyStore();",
      "indexedDbKeyStore();",
      "openIdb({ name: db });",
      "new BroadcastChannel(name);",
      "x.toString();",
      "",
    ].join("\n"),
  );
  assert.deepEqual(counts, { write: 3, send: 5, store: 3 });
});

test("lib/hub writes and sends only through the gates, the request shell, or a place the inventory lists with its reason", () => {
  const found: Record<string, Counts> = {};
  for (const path of sources(HUB)) {
    const counts = census(readFileSync(path, "utf8"), path);
    if (Object.keys(counts).length) found[relative(HUB, path).split("\\").join("/")] = counts;
  }
  const listed = Object.fromEntries(Object.entries(INVENTORY).map(([file, { why: _why, ...counts }]) => [file, counts]));
  const problems: string[] = [];
  for (const file of new Set([...Object.keys(found), ...Object.keys(listed)])) {
    for (const kind of ["write", "store", "send"] as const) {
      const n = found[file]?.[kind] ?? 0;
      const want = listed[file]?.[kind] ?? 0;
      if (n !== want) problems.push(`${file}: ${n} ${kind}${n === 1 ? "" : "s"}, the inventory lists ${want}`);
    }
  }
  assert.deepEqual(problems, [], "send or write through the account's gate (lib/hub/account/gate.ts), or list it in INVENTORY with its reason");
  for (const [file, { why }] of Object.entries(INVENTORY)) assert.ok(why.trim().length > 0, `${file}: why`);
});

test("the device cache is reached only by an account's gated copies, the local app, or a clearing", () => {
  const found: Record<string, number> = {};
  for (const path of sources(SRC)) {
    const n = cacheCensus(readFileSync(path, "utf8"), path);
    if (n) found[relative(SRC, path).split("\\").join("/")] = n;
  }
  const problems: string[] = [];
  for (const file of new Set([...Object.keys(found), ...Object.keys(CACHE_INVENTORY)])) {
    const n = found[file] ?? 0;
    const want = CACHE_INVENTORY[file]?.n ?? 0;
    if (n !== want) problems.push(`${file}: reaches the device cache ${n} times, the inventory lists ${want}`);
  }
  assert.deepEqual(problems, [], "write an account's copies through accountTransact (lib/hub/account/gate.ts), or list it in CACHE_INVENTORY with its reason");
  assert.equal(cacheCensus("deviceTransact; cacheWipe(); x.cacheSet(); // cacheClear()\nexport const deviceTransact = 1;"), 2, "a use and a call; not a method, a comment or the declaration");
});

test("the key store the copies' key is kept in is reached only through an account's gate, a default the page does not take, or a forgetting", () => {
  const found: Record<string, number> = {};
  for (const path of sources(SRC)) {
    const n = callCensus(readFileSync(path, "utf8"), MIRROR_CALLS, null, path);
    if (n) found[relative(SRC, path).split("\\").join("/")] = n;
  }
  const problems: string[] = [];
  for (const file of new Set([...Object.keys(found), ...Object.keys(MIRROR_INVENTORY)])) {
    const n = found[file] ?? 0;
    const want = MIRROR_INVENTORY[file]?.n ?? 0;
    if (n !== want) problems.push(`${file}: reaches the copies' key store ${n} times, the inventory lists ${want}`);
  }
  assert.deepEqual(problems, [], "reach it through accountMirrorStore (lib/hub/mirror.ts), or list it in MIRROR_INVENTORY with its reason");
});

test("the page builds what works for its account over the account's gates", () => {
  // Read with no white space, so the layout of the code is no matter.
  const app = readFileSync(join(SRC, "features/cloud/cloud-app.tsx"), "utf8").replace(/\s+/g, "");
  const made = (what: string) => app.slice(app.indexOf(what), app.indexOf("})", app.indexOf(what)));
  for (const wired of ["api:account.api", "store:gatedStore(store,account.life)", "transact:accountTransact(account)"]) assert.ok(made("newHubShell({").includes(wired), `the shell: ${wired}`);
  for (const wired of ["api:account.api", "signal:account.life.signal"]) assert.ok(made("newRelayPool({").includes(wired), `the relays: ${wired}`);
  assert.ok(app.includes("followPushRenewals(account)"), "the push renewals, with the account's life");
  const link = app.slice(app.indexOf("functionstartLink("), app.indexOf("link.start();"));
  assert.ok(link.includes("signal:account.life.signal"), "the hub connection");
  for (const page of ["features/cloud/devices.tsx", "features/cloud/plan.tsx"]) {
    assert.ok(readFileSync(join(SRC, page), "utf8").includes("useMachineStatuses(account, link, accountMirrorStore(account),"), `${page}: the mirror key's store, gated`);
  }
});
