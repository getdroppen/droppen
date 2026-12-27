// Waiting for the hub through a break (`lib/hub/patience.ts`), by a clock the
// test winds: how soon it is asked again, what a page that is back changes of
// that, and that what is left to tell the hub is told, in order, however long
// it takes.
import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";
import { HubApiError } from "../src/lib/hub/api.js";
import { Answers, Errands, keepTrying, mayPass, Pauses, spaced } from "../src/lib/hub/patience.js";

const flush = async () => {
  for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r));
};
const offline = () => new TypeError("Load failed");
const held = (ms: number) => new HubApiError(429, "rate", "slow down", { retryAfterMs: ms });

function clock(t: TestContext) {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_800_000_000_000 });
  t.mock.method(console, "warn", () => {});
  const start = Date.now();
  const backs = new Set<() => void>();
  return {
    at: () => Date.now() - start,
    pass: async (ms: number) => {
      await flush();
      for (let left = ms; left > 0; left -= 500) {
        t.mock.timers.tick(Math.min(500, left));
        await flush();
      }
    },
    page: { onBack: (fn: () => void) => (backs.add(fn), () => void backs.delete(fn)) },
    back: async () => {
      for (const fn of [...backs]) fn();
      await flush();
    },
    listening: () => backs.size,
  };
}

test("what may pass: the network, a hub that is unwell, one that holds this device back — and no refusal", () => {
  assert.ok(mayPass(offline()) && mayPass(new HubApiError(502, "error", "")) && mayPass(held(1)));
  for (const [status, code] of [[401, "unauthorized"], [404, "not_found"], [403, "join_codes_off"], [429, "pairing_full"], [409, "in_chain"]] as const) assert.ok(!mayPass(new HubApiError(status, code, "")), code);
  assert.ok(!mayPass(new TypeError("x is not a function")));
});

test("each miss in a row doubles the wait, up to the most", () => {
  assert.deepEqual([0, 1, 2, 3, 4, 5, 99].map((misses) => spaced(1_000, misses, 5_000)), [1_000, 1_000, 2_000, 4_000, 5_000, 5_000, 5_000]);
  assert.equal(spaced(8_000, 3, 5_000), 8_000, "never more often than the usual pace");
});

test("asked until it is answered; back, at once; and not sooner than the hub said, back or not", async (t) => {
  const c = clock(t);
  const asked: number[] = [];
  let answer: () => Promise<string> = () => Promise.reject(offline());
  const got = keepTrying(() => (asked.push(c.at()), answer()), { everyMs: 1_000, mostMs: 60_000, page: c.page });
  await c.pass(10_000);
  assert.deepEqual(asked, [0, 1_000, 3_000, 7_000]);
  await c.back();
  assert.deepEqual(asked.slice(4), [10_000], "the wait is over as the page is back");
  answer = () => Promise.reject(held(30_000));
  await c.back();
  assert.deepEqual(asked.slice(5), [10_000]);
  await c.pass(20_000);
  await c.back();
  assert.equal(asked.length, 6, "the hub said thirty seconds");
  answer = async () => "yes";
  await c.pass(10_000);
  assert.deepEqual(asked.slice(6), [40_000], "and no longer than that, for the page was back");
  assert.equal(await got, "yes");
  assert.equal(c.listening(), 0, "nothing is left behind");
});

test("a refusal ends it, and so does its time, or whoever asked — at once, in the middle of a wait", async (t) => {
  const c = clock(t);
  const opts = { everyMs: 1_000, mostMs: 60_000, page: c.page };
  await assert.rejects(keepTrying(() => Promise.reject(new HubApiError(401, "unauthorized", "sign in first")), opts), /sign in first/);
  const timed = assert.rejects(keepTrying(() => Promise.reject(offline()), { ...opts, forMs: 20_000 }), /Load failed/);
  await c.pass(40_000);
  await timed;
  const control = new AbortController();
  let ended = false;
  const stopped = keepTrying(() => Promise.reject(held(3_600_000)), { ...opts, signal: control.signal }).catch(() => (ended = true));
  await flush();
  control.abort();
  await flush();
  assert.ok(ended);
  await stopped;
  assert.equal(c.listening(), 0);
});

test("a page that is back while a question is out: no wait follows it", async (t) => {
  clock(t);
  const pauses = new Pauses();
  pauses.wake();
  await pauses.pause(60_000);
  let over = false;
  void pauses.pause(60_000).then(() => (over = true));
  await flush();
  assert.equal(over, false, "that one wait only");
});

test("a request nobody answers is given up after a while; as the page is back, only one from before", async (t) => {
  const c = clock(t);
  const answers = new Answers();
  const never = () => new Promise<string>(() => {});
  let failed: unknown = null;
  void answers.in(never()).catch((e: unknown) => (failed = e));
  await c.pass(1_000);
  answers.cut();
  await flush();
  assert.equal(failed, null, "just asked: it may well be answered");
  await c.pass(13_500);
  assert.equal(failed, null);
  await c.pass(1_000);
  assert.ok(mayPass(failed), "as if the network had said so");
  failed = null;
  void answers.in(never()).catch((e: unknown) => (failed = e));
  await c.pass(5_000);
  answers.cut();
  await flush();
  assert.ok(mayPass(failed));
  assert.equal(await answers.in(Promise.resolve("yes")), "yes");
});

test("what is left to tell the hub: in order, once each; nobody waits for a hub that is not there; a refusal is an answer", async (t) => {
  const c = clock(t);
  const errands = new Errands({ everyMs: 1_000, mostMs: 60_000, page: c.page });
  const told: string[] = [];
  let away = true;
  const tell = (what: string, refused = false) =>
    errands.run(async () => {
      if (away) throw offline();
      told.push(what);
      if (refused) throw new HubApiError(404, "not_found", "");
    });
  let went = 0;
  for (const what of ["pairing", "session", "older session"]) void tell(what, what === "pairing").then(() => went++);
  await flush();
  assert.equal(went, 3, "said to be on its way as soon as the first is not heard");
  await tell("one more");
  await c.pass(45 * 60_000);
  assert.deepEqual(told, []);
  away = false;
  await c.back();
  assert.deepEqual(told, ["pairing", "session", "older session", "one more"]);
  // The hub is there: whoever tells it waits until it heard.
  let heard = false;
  let go = () => {};
  void errands.run(() => new Promise<void>((r) => (go = r))).then(() => (heard = true));
  void errands.run(async () => void told.push("after it"));
  await flush();
  assert.equal(heard, false);
  assert.equal(told.at(-1), "one more", "one at a time: what ends a sign-in is not sent beside what needs it");
  go();
  await flush();
  assert.ok(heard);
  assert.equal(told.at(-1), "after it");
});
