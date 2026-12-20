// Every way `web/src/lib/hub` writes to this browser or sends out of it, counted
// in each file's parsed code: a `localStorage`-style write (`setItem`,
// `removeItem`, and the `writeTo`/`forgetIn` helpers), a key or seen store
// made (`indexedDbKeyStore`, `new MemoryKeyStore`, the seen stores), and a
// request or connection (`fetch` and the names it is handed under, `new
// WebSocket`, `sendBeacon`, …). Each is one of the gates an account stopped on
// this page goes through (`lib/hub/account/gate.ts`), the hub request shell, or
// a place listed here with why it needs none. One more anywhere turns this red:
// send or write it through the gate, or list it here with its reason.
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
  ["fetch", "send"],
  ["fetchImpl", "send"],
  ["fetchFn", "send"],
  ["fetcher", "send"],
  ["sendBeacon", "send"],
  ["new WebSocket", "send"],
  ["new EventSource", "send"],
  ["new XMLHttpRequest", "send"],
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
    write: 4,
    why: "the hub request shell (an account's own HubApi sends through gatedFetch: HubApi.gated); the page's hub session (saveSession, clearSession: an account's renewal reaches it through onSession only after the gate) and the known-client token, kept at a sign-in before any account and forgotten for a deleted one",
  },
  "logged-fetch.ts": { send: 1, why: "the connection log's wrapper under the hub request shell" },
  "account.ts": { write: 2, why: "CloudAccount.write/forget: the account's own notes, gated (nothing once it stopped)" },
  "account-storage.ts": { write: 3, why: "writeTo/forgetIn themselves, and forgetDeviceIdIn (forgetting); their callers are counted here" },
  "account/session.ts": {
    write: 10,
    why: "opening the account (before the page holds it), and a device registered afresh in place of one that stopped; what the opened account forgets after goes through gatedStorage",
  },
  "account/life.ts": { write: 3, why: "the browser's mark that its sign-ins are kept in IndexedDB: the browser's, not an account's, set while signing in and out" },
  "account/wipe.ts": { write: 2, why: "a wipe's forgetting: it ends the account, around the gates on purpose" },
  "deliver.ts": { send: 2, write: 2, why: "requests in a channel to a machine (MachineChannel: none once the account stopped); the re-encryptions noted (savePending, gated)" },
  "host-names.ts": { write: 4, why: "host names written only by rememberHostNames (gated); the others forget (a seal, a sign-out)" },
  "me.ts": { write: 2, why: "the account view's notes, over gatedStorage for an account (meStore)" },
  "mirror.ts": { store: 2, why: "the device mirror store (deviceMirrorStore); an account's pages write it through accountMirrorStore, gated" },
  "seen-store.ts": {
    store: 3,
    write: 4,
    why: "the page's seen stores, the record's localStorage fallback and the mark that it is kept in IndexedDB; an account writes the record only through ChainTrust, which asks the flag inside the transaction",
  },
  "link.ts": { send: 1, why: "the hub connection: it stops with the account's signal and is not started after" },
  "relays.ts": { send: 2, write: 3, why: "relay pings and the manual choice: none once the account stopped (RelayPool's signal)" },
  "relay-failback.ts": { write: 2, why: "the relays' timing cache, through RelayPool's storage: none once the account stopped" },
  "relay-link.ts": { send: 1, why: "a relay connection, made only by RelayPool.link (refused once the account stopped) and closed with the pool" },
  "passkey-join.ts": { write: 2, why: "the tab's passkey sign-in, kept before the account opens (sessionStorage)" },
  "hosts.ts": { send: 1, why: "the page's own host's hub names, read before any account" },
  "releases.ts": { send: 1, why: "the latest release, read with no account" },
  "waitlist.ts": { send: 1, why: "the waitlist, with no account" },
};

const HUB = resolve(import.meta.dirname, "../src/lib/hub");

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
      "x.toString();",
      "",
    ].join("\n"),
  );
  assert.deepEqual(counts, { write: 3, send: 4, store: 2 });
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
