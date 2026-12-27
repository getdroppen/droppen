// What a sign-in link says after its `#` signs whoever holds it in, once: it
// is off the address before the router, the service worker or anything else
// reads it (`lib/sign-in-link-boot.ts`), kept in the page's memory alone, and
// put back on an address only where the page sends the browser on or reloads.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { beforeEach, test } from "node:test";
import { captureSignInLink, forgetSignInLink, lostSignInLink, markSignInLink, onSignInLink, pendingSignInLink, restoreSignInLink, signInLinkFragment, tokenIn } from "../src/lib/sign-in-link-boot.js";

const TOKEN = "v1.AbC-123.1790000000000.tagTAG_-9";

/** One history entry of a tab: its address and its state, and every address it was ever given by a script. */
class Tab {
  state: unknown = null;
  written: string[] = [];
  constructor(public url: string) {}
  get address() {
    const u = new URL(this.url, "https://my.example.test");
    return { pathname: u.pathname, search: u.search, hash: u.hash };
  }
  replaceState(state: unknown, _title: string, url?: string | URL | null) {
    this.state = state;
    if (url === undefined || url === null || url === "") return;
    this.url = String(url);
    this.written.push(this.url);
  }
  /** The same entry in a page loaded again: its address and state, and no memory. */
  open() {
    captureSignInLink(this.address, this);
  }
}

beforeEach(() => forgetSignInLink(new Tab("/")));

test("a link's token is off the address at once, and in this page's memory alone", () => {
  const tab = new Tab(`/signin#t=${encodeURIComponent(TOKEN)}`);
  tab.state = { idx: 3 };
  tab.open();
  assert.equal(tab.url, "/signin");
  assert.equal(pendingSignInLink(), TOKEN);
  assert.deepEqual(tab.state, { idx: 3 }, "whatever else the entry kept stays, and the token is not in it");
  forgetSignInLink(tab);
  assert.equal(pendingSignInLink(), null);
  assert.equal(signInLinkFragment(), "");
});

test("the query stays, a slash after the path is the same page, and a token among other parts is found", () => {
  const tab = new Tab(`/signin/?lang=ja#x=1&t=${TOKEN}`);
  tab.open();
  assert.equal(tab.url, "/signin/?lang=ja");
  assert.equal(pendingSignInLink(), TOKEN);
});

test("only the sign-in page's own fragment is taken: the verification link's stays where that page reads it", () => {
  for (const url of [`/verify#t=${TOKEN}`, `/sessions#t=${TOKEN}`, "/signin#other=1", "/signin"]) {
    const tab = new Tab(url);
    tab.open();
    assert.equal(tab.url, url);
    assert.equal(pendingSignInLink(), null, url);
  }
});

test("a fragment that is no token is taken all the same: the page says such a link does not work", () => {
  for (const [raw, said] of [["", ""], ["%E0%A4%A", "%E0%A4%A"], ["hello%20there", "hello there"]] as const) {
    const tab = new Tab(`/signin#t=${raw}`);
    tab.open();
    assert.equal(tab.url, "/signin");
    assert.equal(pendingSignInLink(), said);
  }
  assert.equal(tokenIn("#a=1&b=2"), null);
});

test("sent on to the app's host the link goes along whole, and nothing is added where there is none", () => {
  assert.equal(signInLinkFragment(), "");
  new Tab(`/signin#t=${TOKEN}`).open();
  const there = new Tab(`/signin${signInLinkFragment()}`);
  forgetSignInLink(new Tab("/"));
  there.open();
  assert.equal(pendingSignInLink(), TOKEN);
});

test("a reload for the page's own code finds the link again, and takes it off again", () => {
  const tab = new Tab(`/signin#t=${TOKEN}`);
  tab.open();
  restoreSignInLink(tab.address, tab);
  assert.equal(tab.url, `/signin#t=${TOKEN}`);
  forgetSignInLink(new Tab("/"));
  tab.open();
  assert.equal(tab.url, "/signin");
  assert.equal(pendingSignInLink(), TOKEN);
  forgetSignInLink(tab);
  restoreSignInLink(tab.address, tab);
  assert.equal(tab.url, "/signin", "with none held, the address stays as it is");
});

test("a page that held a link and was loaded again says so: the fact is on the entry, never the link", () => {
  const tab = new Tab(`/signin#t=${TOKEN}`);
  tab.state = { key: "k" };
  tab.open();
  markSignInLink(true, tab);
  assert.equal(lostSignInLink(tab), false, "it holds it still");
  assert.doesNotMatch(JSON.stringify([tab.state, tab.url, tab.written]), /AbC-123/);
  // The person loads the page again: the entry as it is, the memory gone.
  const state = tab.state;
  forgetSignInLink(new Tab("/"));
  tab.state = state;
  assert.equal(lostSignInLink(tab), true);
  forgetSignInLink(tab);
  assert.equal(lostSignInLink(tab), false);
  assert.deepEqual(tab.state, { key: "k" });
});

test("another link opened in the same tab replaces the first, and the page is told", () => {
  let told = 0;
  const off = onSignInLink(() => told++);
  new Tab(`/signin#t=${TOKEN}`).open();
  const other = TOKEN.replace("AbC", "XyZ");
  new Tab(`/signin#t=${other}`).open();
  assert.equal(pendingSignInLink(), other);
  assert.equal(told, 2);
  off();
  new Tab(`/signin#t=${TOKEN}`).open();
  assert.equal(told, 2);
});

test("in a page whose address cannot be written, opened with a link or given one later: nothing is kept, and nothing fails", async () => {
  const g = globalThis as unknown as Record<string, unknown>;
  const names = ["window", "location", "history"];
  const before = names.map((name) => Object.getOwnPropertyDescriptor(globalThis, name));
  let changed: (() => void) | undefined;
  let refused = 0;
  const put = (name: string, value: unknown) => Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  try {
    put("window", { addEventListener: (type: string, fn: () => void) => void (type === "hashchange" && (changed = fn)) });
    put("location", { pathname: "/signin", search: "", hash: `#t=${TOKEN}` });
    put("history", {
      state: null,
      replaceState() {
        refused++;
        throw new Error("The operation is insecure.");
      },
    });
    const framed = (await import(`../src/lib/sign-in-link-boot.js?framed`)) as typeof import("../src/lib/sign-in-link-boot.js");
    assert.equal(refused, 1);
    assert.ok(changed, "it listens for another link");
    assert.doesNotThrow(() => changed!());
    assert.equal(refused, 2);
    assert.equal(framed.pendingSignInLink(), null);
  } finally {
    names.forEach((name, i) => (before[i] ? Object.defineProperty(globalThis, name, before[i]!) : delete g[name]));
  }
});

test("the page takes it before anything else runs: among the first imports of main.tsx, and importing nothing itself", () => {
  const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");
  const imports = [...read("../src/main.tsx").matchAll(/^import (?:[^"]*? from )?"([^"]+)";/gm)].map((m) => m[1]);
  const first = ["./lib/local-open-boot", "./lib/join-boot", "./lib/sign-in-link-boot"];
  assert.deepEqual(imports.slice(0, 3), first, "right after the others that take a secret off the address");
  for (const boot of ["join-boot", "sign-in-link-boot"]) assert.doesNotMatch(read(`../src/lib/${boot}.ts`), /^import /m, boot);
});
