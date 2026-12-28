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

test("one given up that fails in the end, late: nothing to the one asked after it, which is given up like any other", async (t) => {
  const c = clock(t);
  const answers = new Answers();
  let fails = () => {};
  const first = answers.in(new Promise<string>((_, reject) => (fails = () => reject(offline()))));
  const gone = assert.rejects(first, /no answer came in time/);
  await c.pass(5_000);
  answers.cut();
  await gone;
  let failed: unknown = null;
  void answers.in(new Promise<string>(() => {})).catch((e: unknown) => (failed = e));
  fails();
  await c.pass(5_000);
  assert.equal(failed, null);
  answers.cut();
  await flush();
  assert.ok(mayPass(failed), "the page is back: that one is not waited for either");
});

test("nobody waits any more: what is out is given up at once, and whatever is asked after it", async (t) => {
  clock(t);
  const answers = new Answers();
  const out = [answers.in(new Promise<string>(() => {})), answers.in(new Promise<string>(() => {}))].map((p) => assert.rejects(p, /no answer/));
  answers.end();
  await Promise.all(out);
  await assert.rejects(answers.in(new Promise<string>(() => {})), /no answer/);
});

test("the clock put back an hour in the middle of a wait: over at once all the same, for the page is back or nobody waits any more", async (t) => {
  for (const ends of ["wake", "end"] as const) {
    clock(t);
    const pauses = new Pauses();
    let over = false;
    void pauses.pause(60_000).then(() => (over = true));
    await flush();
    t.mock.timers.setTime(Date.now() - 60 * 60_000);
    pauses[ends]();
    await flush();
    assert.ok(over, ends);
    // A request that is out: how long, is not known then. It is asked again.
    const answers = new Answers();
    const given = assert.rejects(answers.in(new Promise<string>(() => {})), /no answer/);
    t.mock.timers.setTime(Date.now() - 60 * 60_000);
    answers.cut();
    await given;
    t.mock.timers.reset();
    t.mock.restoreAll();
  }
});

test("no answer at all, as over a connection that went with the network: asked again after a while, and at once as the page is back", async (t) => {
  const c = clock(t);
  const asked: number[] = [];
  let answers = false;
  const missed: unknown[] = [];
  const got = keepTrying(() => (asked.push(c.at()), answers ? Promise.resolve("yes") : new Promise<string>(() => {})), { everyMs: 1_000, mostMs: 5_000, page: c.page, onMiss: (e) => missed.push(e) });
  await c.pass(16_000);
  assert.deepEqual(asked, [0, 16_000]);
  assert.ok(missed.length === 1 && mayPass(missed[0]));
  await c.pass(5_000);
  answers = true;
  await c.back();
  assert.deepEqual(asked, [0, 16_000, 21_000], "not at the end of its time, nor after a wait");
  assert.equal(await got, "yes");
  assert.equal(c.listening(), 0);
});

test("one better not asked twice: as the page is back, its answer has a moment to be there — however late its own time was up", async (t) => {
  const c = clock(t);
  for (const [slept, first] of [[5_000, "its page"], [600_000, "its page"], [600_000, "its timers"]] as const) {
    for (const there of [true, false]) {
      let asked = 0;
      let answer = (_: string) => {};
      const got = keepTrying(() => (asked++, asked === 1 ? new Promise<string>((r) => (answer = r)) : Promise.resolve("the second")), { everyMs: 1_000, mostMs: 5_000, page: c.page, spareMs: 3_000 });
      await flush();
      const what = `${slept} ms, ${first} first, ${there ? "there" : "lost"}`;
      // Its timers stood still, and are run as it wakes: before its page is told, or after.
      t.mock.timers.setTime(Date.now() + slept);
      if (first === "its timers") await c.pass(1);
      await c.back();
      assert.equal(asked, 1, what);
      if (there) answer("the first");
      await c.pass(2_000);
      await c.back();
      assert.equal(asked, 1, what);
      await c.pass(2_000);
      assert.equal(await got, there ? "the first" : "the second", what);
      assert.equal(asked, there ? 1 : 2, what);
    }
  }
});

test("told over a connection that never answers: told again, and what comes after it is not held up", async (t) => {
  const c = clock(t);
  const errands = new Errands({ everyMs: 1_000, mostMs: 60_000, page: c.page });
  const told: string[] = [];
  let tries = 0;
  let went = 0;
  void errands.run(() => (tries++ === 0 ? new Promise<void>(() => {}) : Promise.resolve(void told.push("pairing")))).then(() => went++);
  void errands.run(async () => void told.push("session")).then(() => went++);
  await c.pass(14_000);
  assert.deepEqual([told, went], [[], 0]);
  await c.pass(1_000);
  assert.equal(went, 2, "nobody waits for it any longer");
  await c.pass(1_000);
  assert.deepEqual(told, ["pairing", "session"]);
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
