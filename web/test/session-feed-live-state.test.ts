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

/** A pool on fake sockets whose state re-reads the test answers (`answers`), counted (`asked`). */
function setup(t: TestContext, persisted?: FeedState) {
  const sockets: FakeSocket[] = [];
  const answers: ((fresh: Record<string, unknown> | null) => void)[] = [];
  const deps: FeedPoolDeps = {
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const socket = new FakeSocket(url);
      sockets.push(socket);
      return socket;
    },
    noteFailure: () => undefined,
    fetchHistory: async () => ({ status: 500, error: "unused" }),
    fetchState: () => new Promise((resolve) => answers.push(resolve as never)),
    ...(persisted ? { persist: { load: async () => persisted, save: () => undefined } } : {}),
  };
  const pool = createSessionFeedPool(deps, { cached: 8, idleSockets: 0, idleMs: 60_000 });
  t.after(() => {
    for (const feed of pool.held()) feed.stop();
  });
  const feed = pool.feed("claude", "a");
  pool.acquire(feed, pin());
  return { feed, sockets, answers, live: () => feed.getView().stateLive };
}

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

test("a state frame makes it live as well, and a re-read that never answers lets the next delta ask again", async (t) => {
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
  assert.equal(answers.length, 2, "asked again");
  sockets[0]!.frame({ type: "state", canSend: true, questions: [] });
  assert.equal(live(), true, "a state frame tells it too");
});

test("hidden, the state stops being live; shown again, it is read again before it is", async (t) => {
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
  const { sockets, answers, live } = setup(t);
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 10));
  assert.equal(live(), true);
  const turn = (state: "visible" | "hidden") => {
    page.visibilityState = state;
    for (const listener of [...listeners]) listener();
  };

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
