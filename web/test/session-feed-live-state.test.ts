// Whether a session feed's state is the session's as it is now
// (`FeedView.stateLive`), which the composer and the decision cards wait for
// before acting for the reader: draining a queued message, a permission's or a
// question's answer.
//
// Not the same thing as the window being live. A copy read back from the
// device is drawn at once, and the resumed attach that confirms it is a
// transcript delta, which says nothing of the state: the questions, the
// permissions and the queue on screen are still the copy's. Nor is a page
// that was hidden: put away, it may have been suspended, and it comes back
// with the state it had then.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import * as feedPool from "../src/features/sessions/session-feed-pool.js";
import { createSessionFeedPool, type FeedPoolDeps, type FeedState } from "../src/features/sessions/session-feed-pool.js";
import { FakeSocket } from "./fake-socket.js";

const flush = () => new Promise<void>((resolve) => setImmediate(resolve));
const pin = () => ({ current: true });

function snapshot(id: string, endIndex: number) {
  const items = Array.from({ length: 3 }, (_, i) => ({ kind: "message", role: "user", text: `${id} ${i}` }));
  return {
    type: "snapshot",
    sig: `${id}:sig`,
    summary: { id, source: "claude", title: id, status: "idle" },
    items,
    startIndex: endIndex - items.length,
    endIndex,
    totalItems: endIndex,
    hasMoreBefore: endIndex > items.length,
    prefixFp: `${id}-fp`,
    startFp: null,
    canSend: true,
    questions: [],
    permissions: [],
  };
}

/**
 * A pool on fake sockets whose state re-reads the test answers (`answers`, or
 * `refusals`), counted, with the signal each was sent with (`signals`) and when
 * (`sentAt`). `idleSockets` keeps that many sockets open once nobody looks.
 */
function setup(t: TestContext, persisted?: FeedState, idleSockets = 0) {
  const sockets: FakeSocket[] = [];
  const answers: ((fresh: Record<string, unknown> | null) => void)[] = [];
  const refusals: ((error: Error) => void)[] = [];
  const signals: (AbortSignal | undefined)[] = [];
  const sentAt: number[] = [];
  const deps: FeedPoolDeps = {
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const socket = new FakeSocket(url);
      sockets.push(socket);
      return socket;
    },
    noteFailure: () => undefined,
    fetchHistory: async () => ({ status: 500, error: "unused" }),
    fetchState: (_source, _id, _held, signal) =>
      new Promise((resolve, reject) => {
        answers.push(resolve as never);
        refusals.push(reject);
        signals.push(signal);
        sentAt.push(Date.now());
      }),
    ...(persisted ? { persist: { load: async () => persisted, save: () => undefined } } : {}),
  };
  const pool = createSessionFeedPool(deps, { cached: 8, idleSockets, idleMs: 60_000 });
  t.after(() => {
    for (const feed of pool.held()) feed.stop();
  });
  const feed = pool.feed("claude", "a");
  let release = pool.acquire(feed, pin());
  return {
    feed,
    sockets,
    answers,
    refusals,
    signals,
    sentAt,
    live: () => feed.getView().stateLive,
    /** The last view of it goes; and one comes back. */
    leave: () => release(),
    come: () => void (release = pool.acquire(feed, pin())),
  };
}

/** Re-reads given up on after `timeoutMs` and tried again after `retryMs` here. */
function quickReads(t: TestContext) {
  const timing = feedPool.stateReadTiming;
  const was = { ...timing };
  Object.assign(timing, { timeoutMs: 60, retryMs: 20, maxRetryMs: 80 });
  t.after(() => void Object.assign(timing, was));
}
const until = async (check: () => boolean, ms = 2000) => {
  const end = Date.now() + ms;
  while (!check()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
};

test("a snapshot off the socket is the state as it is now; a drop ends that until the state is told again", async (t) => {
  const { sockets, live } = setup(t);
  await flush();
  assert.equal(live(), false, "nothing told yet");
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 10));
  assert.equal(live(), true);
  sockets[0]!.close();
  assert.equal(live(), false, "dropped: whatever the state was, nothing tells this page of it now");
});

test("a copy read back from the device, resumed with a delta, is not live until its state is read again", async (t) => {
  const copy = { ...snapshot("a", 3), type: undefined, questions: [{ requestId: "q-old", state: "pending" }] } as unknown as FeedState;
  const { feed, sockets, answers, live } = setup(t, copy);
  await flush();
  assert.equal(feed.getView().connection, "cached");
  assert.equal(live(), false, "the copy's state is the copy's");
  sockets[0]!.open();
  sockets[0]!.frame({ type: "delta", sig: "a:2", fromIndex: 3, items: [], endIndex: 3, totalItems: 3, prefixFp: "a-fp" });
  assert.equal(feed.getView().connection, "live", "the window is confirmed");
  assert.equal(feed.getView().awaitingLive, false);
  assert.equal(live(), false, "but a transcript delta says nothing of the state");
  assert.equal(answers.length, 1, "so the state is asked for");
  sockets[0]!.frame({ type: "delta", sig: "a:3", fromIndex: 3, items: [], endIndex: 3, totalItems: 3, prefixFp: "a-fp" });
  assert.equal(answers.length, 1, "once, not again with every delta while the answer is on its way");
  answers[0]!({ canSend: true, questions: [] });
  await flush();
  assert.equal(live(), true, "the device's own answer, while the socket is up");
  assert.deepEqual(feed.getView().data?.questions, [], "and the copy's question is gone with it");
});

test("a state frame makes it live as well, and a re-read that never answers is asked again after its wait, not by the next delta", async (t) => {
  quickReads(t);
  const copy = { ...snapshot("a", 3), type: undefined } as unknown as FeedState;
  const { sockets, answers, live } = setup(t, copy);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame({ type: "delta", sig: "a:2", fromIndex: 3, items: [], endIndex: 3, totalItems: 3, prefixFp: "a-fp" });
  assert.equal(answers.length, 1);
  answers[0]!(null);
  await flush();
  assert.equal(live(), false, "no answer, no state");
  sockets[0]!.frame({ type: "delta", sig: "a:3", fromIndex: 3, items: [], endIndex: 3, totalItems: 3, prefixFp: "a-fp" });
  assert.equal(answers.length, 1, "not at once, by the delta");
  await until(() => answers.length === 2);
  sockets[0]!.frame({ type: "state", canSend: true, questions: [] });
  assert.equal(live(), true, "a state frame tells it too");
});

/** A page whose visibility the test turns (`turn`). */
function fakePage(t: TestContext) {
  const listeners: (() => void)[] = [];
  const page = {
    visibilityState: "visible" as "visible" | "hidden",
    addEventListener: (type: string, listener: () => void) => {
      if (type === "visibilitychange") listeners.push(listener);
    },
    removeEventListener: (type: string, listener: () => void) => {
      const at = listeners.indexOf(listener);
      if (type === "visibilitychange" && at >= 0) listeners.splice(at, 1);
    },
  };
  Object.defineProperty(globalThis, "document", { value: page, configurable: true, writable: true });
  t.after(() => void delete (globalThis as { document?: unknown }).document);
  return (state: "visible" | "hidden") => {
    page.visibilityState = state;
    for (const listener of [...listeners]) listener();
  };
}

test("hidden, the state stops being live; shown again, it is read again before it is", async (t) => {
  const turn = fakePage(t);
  const { sockets, answers, live } = setup(t);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 10));
  assert.equal(live(), true);

  turn("hidden");
  assert.equal(live(), false, "a hidden page may be suspended: its state is not known to be current");
  sockets[0]!.frame({ type: "state", canSend: true });
  assert.equal(live(), false, "and nothing it hears while hidden makes it so");
  turn("visible");
  assert.equal(live(), false, "shown again, still not, until the state is read");
  assert.equal(answers.length, 1, "which it is, at once");
  answers[0]!({ canSend: true });
  await flush();
  assert.equal(live(), true);
});

test("a closed frame and a stopped feed are not live either", async (t) => {
  const closing = setup(t);
  await flush();
  closing.sockets[0]!.open();
  closing.sockets[0]!.frame(snapshot("a", 10));
  closing.sockets[0]!.frame({ type: "closed" });
  assert.equal(closing.live(), false, "closed: the server is going away");

  const stopping = setup(t);
  await flush();
  stopping.sockets[0]!.open();
  stopping.sockets[0]!.frame(snapshot("a", 10));
  assert.equal(stopping.live(), true);
  stopping.feed.stop();
  assert.equal(stopping.live(), false, "stopped: nothing is told any more");
});

/* ── a re-read answers for the moment it was sent ─────────────────────── */

const DELTA = (sig: string) => ({ type: "delta", sig, fromIndex: 3, items: [], endIndex: 3, totalItems: 3, prefixFp: "a-fp" });

test("a re-read sent before a drop, landing once the new socket is open but before its first frame, does not make the state live", async (t) => {
  const copy = { ...snapshot("a", 3), type: undefined } as unknown as FeedState;
  const { feed, sockets, answers, live } = setup(t, copy);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(DELTA("a:2"));
  assert.equal(answers.length, 1, "asked on the first socket");
  sockets[0]!.close();
  feed.retryNow();
  await flush();
  assert.equal(sockets.length, 2, "reconnected");
  sockets[1]!.open();
  answers[0]!({ canSend: true, questions: [] });
  await flush();
  assert.equal(live(), false, "the first socket's answer says nothing of the second's");
  sockets[1]!.frame(DELTA("a:3"));
  assert.equal(answers.length, 2, "the new socket's own state is asked for");
  answers[1]!({ canSend: true, questions: [] });
  await flush();
  assert.equal(live(), true);
});

test("hidden and shown twice: the first showing's re-read, landing after the second hiding, does not make it live", async (t) => {
  const turn = fakePage(t);
  const { sockets, answers, live } = setup(t);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 10));
  turn("hidden");
  turn("visible");
  assert.equal(answers.length, 1, "read again on the first showing");
  turn("hidden");
  turn("visible");
  assert.equal(answers.length, 2, "and again on the second: the first one's answer belongs to a page that was put away since");
  answers[0]!({ canSend: true });
  await flush();
  assert.equal(live(), false, "the first showing's answer is not the state now");
  answers[1]!({ canSend: true });
  await flush();
  assert.equal(live(), true, "the second's is");
});

/* ── a re-read that fails is tried again, with nothing else to ask it ──── */


for (const failure of ["no answer (null)", "refused", "never answers"] as const) {
  test(`shown again over a healthy socket, a re-read that fails (${failure}) is tried again, with no next frame to ask it`, async (t) => {
    quickReads(t);
    const turn = fakePage(t);
    const { sockets, answers, refusals, live } = setup(t);
    await flush();
    sockets[0]!.open();
    sockets[0]!.frame(snapshot("a", 10));
    turn("hidden");
    turn("visible");
    assert.equal(answers.length, 1);
    if (failure === "no answer (null)") answers[0]!(null);
    if (failure === "refused") refusals[0]!(new Error("unreachable"));
    // An idle session: no delta comes to ask again.
    await until(() => answers.length === 2);
    assert.equal(live(), false);
    answers[1]!({ canSend: true });
    await until(() => live());
  });
}

test("a re-read waiting to be tried again stops when nobody is looking", async (t) => {
  quickReads(t);
  const turn = fakePage(t);
  const { feed, sockets, answers } = setup(t);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 10));
  turn("hidden");
  turn("visible");
  answers[0]!(null);
  turn("hidden");
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(answers.length, 1, "hidden: not tried again");
  feed.stop();
  turn("visible");
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(answers.length, 1, "stopped: not tried again");
});

/* ── a re-read answers for the subscription and the showing it was sent on ── */

const COPY = () => ({ ...snapshot("a", 3), type: undefined }) as unknown as FeedState;

test("a re-read asked while the new socket is still connecting, landing once it is open but before its first frame, does not make the state live", async (t) => {
  const { feed, sockets, answers, live } = setup(t, COPY());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(DELTA("a:2"));
  answers[0]!({ canSend: true, questions: [] });
  await flush();
  assert.equal(live(), true);
  sockets[0]!.close();
  feed.retryNow();
  await flush();
  assert.equal(sockets.length, 2, "reconnecting");
  const asked = answers.length;
  // The server queue settles meanwhile, and the state is asked for.
  feed.refreshState();
  sockets[1]!.open();
  for (const answer of answers.slice(asked)) answer({ canSend: true, questions: [] });
  await flush();
  assert.equal(live(), false, "read before the new subscription answered, it is not the state it keeps current");
  sockets[1]!.frame(DELTA("a:3"));
  assert.ok(answers.length > asked, "the new subscription's own state is asked for");
  answers.at(-1)!({ canSend: true, questions: [] });
  await flush();
  assert.equal(live(), true);
});

test("a re-read asked while the page is hidden, landing once it is shown, does not make the state live", async (t) => {
  const turn = fakePage(t);
  const { feed, sockets, answers, live } = setup(t);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 10));
  turn("hidden");
  const asked = answers.length;
  // The server queue settles while the page is put away.
  feed.refreshState();
  const whileHidden = answers.length - asked;
  turn("visible");
  for (const answer of answers.slice(asked, asked + whileHidden)) answer({ canSend: true });
  await flush();
  assert.equal(live(), false, "what was read while hidden is not the state now");
  assert.ok(answers.length > asked + whileHidden, "shown, it is read again");
  answers.at(-1)!({ canSend: true });
  await flush();
  assert.equal(live(), true);
});

test("a socket kept open while nobody looked, its re-read failing meanwhile: looked at again, the state is read again", async (t) => {
  const { sockets, answers, refusals, live, leave, come } = setup(t, COPY(), 1);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(DELTA("a:2"));
  assert.equal(answers.length, 1);
  leave();
  refusals[0]!(new Error("unreachable"));
  await flush();
  assert.equal(sockets.length, 1, "the socket is kept");
  come();
  await flush();
  assert.equal(answers.length, 2, "read again for the view that came back: no next frame need come to ask");
  answers[1]!({ canSend: true, questions: [] });
  await flush();
  assert.equal(live(), true);
});

test("a socket kept open once nobody looks asks nothing of the state with each delta, its reads failing or not", async (t) => {
  quickReads(t);
  const { sockets, answers, refusals, leave, come } = setup(t, COPY(), 1);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(DELTA("a:2"));
  assert.equal(answers.length, 1, "asked while looked at");
  leave();
  for (let n = 3; n < 13; n++) {
    sockets[0]!.frame(DELTA(`a:${n}`));
    await flush();
    refusals.at(-1)!(new Error("unreachable"));
    await flush();
  }
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(sockets.length, 1, "the socket is kept");
  assert.equal(answers.length, 1, "but nobody looks: no delta asks for the state, and no failed read is tried again");
  come();
  await flush();
  assert.equal(answers.length, 2, "the view that comes back asks");
});

test("a re-read still out when the last view goes, answering all the same (its call-off not heeded), is not folded in", async (t) => {
  const { feed, sockets, answers, signals, live, leave, come } = setup(t, COPY(), 1);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(DELTA("a:2"));
  leave();
  assert.equal(signals[0]?.aborted, true, "called off");
  answers[0]!({ canSend: false, questions: [{ requestId: "q-late", state: "pending" }] });
  await flush();
  assert.equal(live(), false, "what it says answers for nobody: it is not the state now");
  assert.deepEqual(feed.getView().data?.questions, [], "and none of it is folded in");
  come();
  await flush();
  assert.equal(answers.length, 2, "looked at again, the state is read again");
  answers[1]!({ canSend: true, questions: [] });
  await flush();
  assert.equal(live(), true);
});

test("deltas coming all along do not ask past a failed re-read's wait: it doubles, up to its ceiling", async (t) => {
  quickReads(t);
  // On the test's clock: each wait is measured to the millisecond.
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const { sockets, answers, sentAt } = setup(t, COPY());
  await flush();
  sockets[0]!.open();
  let n = 2;
  const delta = () => sockets[0]!.frame(DELTA(`a:${n++}`));
  delta();
  assert.equal(answers.length, 1);
  // 20, 40, 80, then 80: the ceiling (`quickReads`).
  for (const [i, wait] of [20, 40, 80, 80].entries()) {
    answers[i]!(null);
    await flush();
    for (let ms = 1; ms < wait; ms++) {
      t.mock.timers.tick(1);
      delta();
    }
    assert.equal(answers.length, i + 1, `wait ${i + 1}: not asked again within ${wait} ms, by a delta every millisecond`);
    t.mock.timers.tick(1);
    assert.equal(answers.length, i + 2, `wait ${i + 1}: asked again ${wait} ms on`);
  }
  assert.deepEqual(sentAt.slice(1).map((at, i) => at - sentAt[i]!), [20, 40, 80, 80]);
});

test("a re-read given up on for want of an answer is called off, and so is one still out when nobody looks any more", async (t) => {
  quickReads(t);
  const timedOut = setup(t, COPY());
  await flush();
  timedOut.sockets[0]!.open();
  timedOut.sockets[0]!.frame(DELTA("a:2"));
  assert.equal(timedOut.signals.length, 1);
  await until(() => timedOut.signals[0]?.aborted === true, 500);

  const left = setup(t, COPY(), 1);
  await flush();
  left.sockets[0]!.open();
  left.sockets[0]!.frame(DELTA("a:2"));
  left.leave();
  assert.equal(left.signals[0]?.aborted, true, "nobody looks: the read is called off");
  left.answers[0]!(null);
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(left.answers.length, 1, "and nothing waits to ask again");
});

test("a state read asked for outright (a doubt, a queue that settled) is the one out: a frame meanwhile asks for no other", async (t) => {
  for (const asked of ["in doubt", "asked for"] as const) {
    const { feed, sockets, answers, live } = setup(t, asked === "asked for" ? COPY() : undefined);
    await flush();
    sockets[0]!.open();
    if (asked === "in doubt") {
      sockets[0]!.frame(snapshot("a", 3));
      feed.doubtState();
    } else {
      sockets[0]!.frame(DELTA("a:2"));
      answers[0]!(null);
      await flush();
      feed.refreshState();
    }
    const out = answers.length;
    sockets[0]!.frame(DELTA("a:3"));
    sockets[0]!.frame(DELTA("a:4"));
    assert.equal(answers.length, out, `${asked}: no delta asks again while that read is out`);
    answers.at(-1)!({ canSend: true, questions: [] });
    await flush();
    assert.equal(live(), true, asked);
    feed.stop();
  }
});

test("a state in doubt (a refusal it did not foresee) is not live until it is read again; a read that fails keeps it so", async (t) => {
  quickReads(t);
  const { feed, sockets, answers, refusals, live } = setup(t);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 10));
  assert.equal(live(), true);
  const asked = answers.length;
  feed.doubtState();
  assert.equal(live(), false, "in doubt");
  assert.equal(answers.length, asked + 1, "read again at once");
  refusals[asked]!(new Error("unreachable"));
  await flush();
  assert.equal(live(), false, "a read that fails tells nothing");
  await until(() => answers.length === asked + 2);
  answers[asked + 1]!({ canSend: true });
  await until(() => live());
});
