// What a join code's link carries after its `#` lets whoever holds it ask to
// join the account (`lib/join-boot.ts`): it is off the address as soon as the
// page runs, and in no place but this page's memory — so nothing that reads
// the address later, and no reload, Back or share, has it. (The browser's own
// list of pages visited is out of a page's reach, and may have it.)
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { createJsdom } from "./jsdom.js";

const CODE = `J1-${"A".repeat(26)}-${"Q".repeat(26)}`;
const NEXT = `J1-${"A".repeat(26)}-${"R".repeat(25)}Q`;

const { window } = createJsdom("", { url: `https://my.example.test/join?lang=en#${CODE}` });
Object.assign(globalThis, { window, location: window.location, history: window.history, localStorage: window.localStorage, sessionStorage: window.sessionStorage });
const before = window.history.length;
const { captureJoin, forgetJoin, isJoinPath, onJoin, pendingJoin } = await import("../src/lib/join-boot.js");

/** All a page keeps that something else could read. */
const kept = () => JSON.stringify([window.location.href, window.history.state, { ...window.localStorage }, { ...window.sessionStorage }, window.document.cookie]);

test("as the page runs, the code is off the address and out of this tab's history, and of all a page can keep only its memory has it", () => {
  assert.equal(window.location.href, "https://my.example.test/join?lang=en");
  assert.equal(window.history.length, before, "the entry it came in is the one rewritten: Back has nothing of it");
  assert.equal(pendingJoin(), CODE);
  assert.ok(!kept().includes("Q".repeat(20)));
  // The same look finds a code that was left in one of those places.
  window.sessionStorage.setItem("x", CODE);
  assert.ok(kept().includes("Q".repeat(20)));
  window.sessionStorage.clear();
});

test("another code opened in the same tab is taken the same way, and said", async () => {
  const told: (string | null)[] = [];
  const stop = onJoin(() => told.push(pendingJoin()));
  window.location.hash = NEXT;
  await new Promise((resolve) => window.addEventListener("hashchange", resolve, { once: true }));
  assert.deepEqual(told, [NEXT]);
  assert.equal(window.location.hash, "");
  stop();
});

test("another code where the history may not be written (a sandboxed frame): none is kept, and nothing is thrown", async () => {
  const { replaceState } = window.history;
  const thrown: unknown[] = [];
  window.addEventListener("error", (e) => thrown.push((e as ErrorEvent).error));
  forgetJoin();
  window.history.replaceState = () => {
    throw new window.DOMException("not here", "SecurityError");
  };
  window.location.hash = `${CODE}x`;
  await new Promise((resolve) => window.addEventListener("hashchange", resolve, { once: true }));
  window.history.replaceState = replaceState;
  assert.deepEqual(thrown, []);
  assert.equal(pendingJoin(), null);
  window.history.replaceState(null, "", "/join");
});

test("over, the page forgets it; a page opened with none has none", () => {
  forgetJoin();
  assert.equal(pendingJoin(), null);
  captureJoin({ pathname: "/join", search: "", hash: "" }, { state: null, replaceState: () => assert.fail("nothing to take") });
  assert.equal(pendingJoin(), null);
});

test("only at /join: another page's own `#` is left alone", () => {
  assert.ok(isJoinPath("/join") && isJoinPath("/join/"));
  assert.ok(!isJoinPath("/joining") && !isJoinPath("/") && !isJoinPath("/m/x/join"));
  captureJoin({ pathname: "/files", search: "", hash: "#L10" }, { state: null, replaceState: () => assert.fail("not a join link") });
  assert.equal(pendingJoin(), null);
});

test("it runs before anything else of the page: `main.tsx` imports it first, and it imports nothing", () => {
  const read = (path: string) => readFileSync(fileURLToPath(new URL(path, import.meta.url)), "utf8");
  const imports = (source: string) => [...source.matchAll(/^import\s(?:[^"']*?from\s*)?["']([^"']+)["']/gm)].map((m) => m[1]);
  assert.deepEqual(imports(read("../src/lib/join-boot.ts")), []);
  assert.deepEqual(imports(read("../src/main.tsx")).slice(0, 2), ["./lib/local-open-boot", "./lib/join-boot"]);
});
