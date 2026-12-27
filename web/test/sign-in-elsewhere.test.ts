// A page that waits while another tab of the browser gets in
// (`lib/hub/sign-in-elsewhere.ts`): when it looks at the account, and when it
// does not. It has nothing to go by but the browser's own word that something
// changed, and the hub is asked for a reason only: at most every five
// seconds, further apart after each failure up to a minute, not from a page
// nobody sees, and not once whoever waited left.
import assert from "node:assert/strict";
import { afterEach, beforeEach, mock, test } from "node:test";
import { clearSession, type HubSession, saveSession } from "../src/lib/hub/api.js";
import { LOOK_GAP_MS, type SignInElsewhere, watchSignInElsewhere } from "../src/lib/hub/sign-in-elsewhere.js";
import { MemoryStorage } from "./storage.js";

Object.defineProperty(globalThis, "localStorage", { configurable: true, value: new MemoryStorage() });

const session = (): HubSession => ({ account: "a-1", token: "ds-1", expiresMs: Date.now() + 3_600_000, device: "d-1" });
const failed = () => Promise.reject(new TypeError("Failed to fetch"));

let stops: (() => void)[] = [];
beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_790_000_000_000 });
  mock.method(console, "warn", () => undefined);
  saveSession(session());
});
afterEach(() => {
  for (const stop of stops) stop();
  stops = [];
  clearSession();
  mock.restoreAll();
  mock.timers.reset();
});

/** What was asked is answered by now. */
const settle = async () => {
  for (let i = 0; i < 10; i++) await Promise.resolve();
};
/** Time passes, a second at a time. */
async function pass(seconds: number) {
  for (let i = 0; i < seconds; i++) {
    mock.timers.tick(1_000);
    await settle();
  }
}

/** A page that waits: the moments it looked (in seconds from its start), and the browser's word to it. */
function page(isIn: () => Promise<boolean>, over: Partial<SignInElsewhere> = {}) {
  const start = Date.now();
  const looks: number[] = [];
  const heard: boolean[] = [];
  const told = new Set<() => void>();
  const it = { looks, heard, ins: 0, seen: true, listeners: () => told.size, tell: async () => (told.forEach((fn) => fn()), settle()), stop: () => undefined as void };
  it.stop = watchSignInElsewhere({
    onHeard: (signedIn) => void heard.push(signedIn),
    isIn: () => (looks.push((Date.now() - start) / 1000), isIn()),
    onIn: () => void it.ins++,
    hints: { subscribe: (fn) => (told.add(fn), () => void told.delete(fn)) },
    visible: () => it.seen,
    ...over,
  });
  stops.push(it.stop);
  return it;
}

test("it looks as it starts and when something changed, never on its own", async () => {
  const p = page(async () => false);
  await settle();
  assert.deepEqual(p.looks, [0]);
  await pass(300);
  assert.deepEqual(p.looks, [0], "nothing changed: nothing asked");
  await p.tell();
  assert.deepEqual(p.looks, [0, 300]);
  assert.deepEqual(p.heard, [true], "told once that somebody signed in here");
  clearSession();
  await p.tell();
  await pass(10);
  assert.deepEqual(p.looks, [0, 300], "nobody is signed in: nothing to ask about");
  assert.deepEqual(p.heard, [true, false]);
});

test("however often something changes, five seconds lie between two looks, and the last change is looked at", async () => {
  const p = page(async () => false);
  await settle();
  for (let i = 0; i < 4; i++) {
    await pass(1);
    await p.tell();
  }
  assert.deepEqual(p.looks, [0]);
  await pass(20);
  assert.deepEqual(p.looks, [0, LOOK_GAP_MS / 1000]);
});

test("a change that comes while it looks is looked at after", async () => {
  let answer!: (is: boolean) => void;
  const p = page(() => new Promise((resolve) => (answer = resolve)));
  await p.tell();
  assert.deepEqual(p.looks, [0], "one at a time");
  answer(false);
  await settle();
  await pass(20);
  assert.deepEqual(p.looks, [0, 5]);
});

test("while it cannot be told it asks again by itself, twice as long after each time, at most a minute apart; an answer starts it over", async () => {
  let says = failed;
  const p = page(() => says());
  await settle();
  await pass(10 + 20 + 40 + 60 + 60 + 60);
  assert.deepEqual(p.looks, [0, 10, 30, 70, 130, 190, 250]);
  // What changes meanwhile does not hurry it.
  await pass(1);
  await p.tell();
  assert.equal(p.looks.length, 7);
  says = () => Promise.resolve(false) as Promise<never>;
  await pass(59);
  assert.equal(p.looks.at(-1), 310);
  await pass(300);
  assert.equal(p.looks.length, 8, "answered: no more on its own");
  says = failed;
  await p.tell();
  await pass(10);
  assert.deepEqual(p.looks.slice(8), [610, 620], "and the waits are short again");
});

test("a page nobody sees asks nothing, not for a change nor to try again, until it is seen and told so", async () => {
  const p = page(failed);
  await settle();
  p.seen = false;
  await p.tell();
  await pass(600);
  assert.deepEqual(p.looks, [0]);
  p.seen = true;
  await p.tell();
  assert.deepEqual(p.looks, [0, 600]);
  const hidden = page(async () => false, { visible: () => false });
  await settle();
  await pass(60);
  assert.deepEqual(hidden.looks, [], "opened out of sight");
});

test("left, it is over: no look waited for comes, no word is heard, and an answer on its way leads nowhere", async () => {
  const p = page(failed);
  await settle();
  p.stop();
  assert.equal(p.listeners(), 0);
  await p.tell();
  await pass(600);
  assert.deepEqual(p.looks, [0]);
  let answer!: (is: boolean) => void;
  const asking = page(() => new Promise((resolve) => (answer = resolve)));
  await settle();
  asking.stop();
  answer(true);
  await settle();
  assert.equal(asking.ins, 0);
});

test("in, it says so once and looks no more", async () => {
  let is = false;
  const p = page(async () => is, { atOnce: false });
  await pass(60);
  assert.deepEqual(p.looks, [], "a page that just looked itself");
  await p.tell();
  is = true;
  await pass(5);
  assert.equal(p.ins, 0, "asked before: nobody said it changed");
  await p.tell();
  assert.equal(p.ins, 1);
  assert.equal(p.listeners(), 0);
  await pass(600);
  assert.equal(p.ins, 1);
  assert.equal(p.looks.length, 2);
});
