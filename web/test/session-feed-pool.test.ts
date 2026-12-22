// The page's session feeds: what a switch between sessions costs on the wire.
//
// A view used to own its socket, so every switch was a new connection and a
// whole snapshot, and switching back paid it again. These pin the two tiers that
// replaced that — a few sockets kept open for the sessions just read, and a
// longer tail of windows that a reopened socket resumes from — and the rule that
// a feed nobody is looking at never reconnects on its own.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import {
  createSessionFeedPool,
  type FeedPoolDeps,
} from "../src/features/sessions/session-feed-pool.js";
import { pageInBudget, planPageIn } from "../src/features/sessions/session-search.js";
import { FakeSocket } from "./fake-socket.js";
import { transcriptItem } from "./session-fixtures.js";

function harness() {
  const sockets: FakeSocket[] = [];
  const deps: FeedPoolDeps = {
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const socket = new FakeSocket(url);
      sockets.push(socket);
      return socket;
    },
    noteFailure: () => undefined,
    fetchHistory: async () => ({ status: 500, error: "unused" }),
    fetchState: async () => null,
  };
  return { sockets, deps };
}

/** A pool whose feeds are all stopped when the test ends, so no idle timer outlives it. */
function poolFor(t: TestContext, deps: FeedPoolDeps, limits: Parameters<typeof createSessionFeedPool>[1]) {
  const pool = createSessionFeedPool(deps, limits);
  t.after(() => {
    for (const feed of pool.held()) feed.stop();
  });
  return pool;
}

const flush = () => new Promise<void>((resolve) => setImmediate(resolve));

async function advance(t: TestContext, ms: number) {
  t.mock.timers.tick(ms);
  await flush();
}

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
  };
}

const pin = () => ({ current: true });

test("switching back draws the kept window at once and resumes the socket instead of re-snapshotting", async (t) => {
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 0, idleMs: 60_000 });
  const a = pool.feed("claude", "a");
  const releaseA = pool.acquire(a, pin());
  await flush();
  assert.equal(sockets.length, 1);
  assert.equal(sockets[0]!.url, "/api/sessions/claude/a/ws", "a first visit holds nothing to resume from");
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 40));
  const shown = a.getView().data;
  assert.ok(shown, "the snapshot is the window");

  releaseA();
  // No idle sockets allowed here, so leaving closes it — and keeps the window.
  assert.equal(sockets[0]!.closed, true);
  assert.equal(pool.feed("claude", "a"), a, "the same feed is handed back");
  assert.equal(a.getView().data, shown, "the window outlives the socket");

  pool.acquire(a, pin());
  assert.equal(a.getView().data, shown, "drawn from the kept window before anything is sent");
  await flush();
  assert.equal(sockets.length, 2);
  assert.equal(sockets[1]!.url, "/api/sessions/claude/a/ws?since=40&fp=a-fp", "the reopened socket resumes");
});

test("the last few sessions keep their sockets open, and the oldest idle one is closed first", async (t) => {
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 2, idleMs: 60_000 });
  const opened = new Map<string, FakeSocket>();
  for (const id of ["a", "b", "c", "d"]) {
    const feed = pool.feed("claude", id);
    const release = pool.acquire(feed, pin());
    await flush();
    const socket = sockets.at(-1)!;
    opened.set(id, socket);
    socket.open();
    socket.frame(snapshot(id, 10));
    if (id !== "d") release();
  }
  // d is on screen; c and b are the two idle sockets allowed; a was closed.
  assert.equal(opened.get("a")!.closed, true, "the oldest idle socket goes first");
  assert.equal(opened.get("b")!.closed, false);
  assert.equal(opened.get("c")!.closed, false);
  assert.equal(opened.get("d")!.closed, false);

  // Back to b: no new socket at all.
  const before = sockets.length;
  pool.acquire(pool.feed("claude", "b"), pin());
  await flush();
  assert.equal(sockets.length, before, "switching back to a pooled session opens nothing");
});

test("an idle socket closes after the idle time, keeping its window", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 3, idleMs: 20 });
  const a = pool.feed("claude", "a");
  const release = pool.acquire(a, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 5));
  release();
  assert.equal(sockets[0]!.closed, false, "kept open for a quick switch back");
  await advance(t, 40);
  assert.equal(sockets[0]!.closed, true, "and let go once nobody came back");
  assert.ok(a.getView().data, "the window stays for the next resume");
});

test("a hidden feed whose socket drops is not reconnected until it is shown again", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 3, idleMs: 60_000 });
  const a = pool.feed("claude", "a");
  const release = pool.acquire(a, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 7));
  release();
  sockets[0]!.drop();
  await advance(t, 20);
  assert.equal(sockets.length, 1, "nobody is looking, so nothing reconnects");
  assert.equal(a.running, false);

  pool.acquire(a, pin());
  await flush();
  assert.equal(sockets.length, 2);
  assert.equal(sockets[1]!.url, "/api/sessions/claude/a/ws?since=7&fp=a-fp");
});

test("a pooled socket keeps the hidden window current", async (t) => {
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 3, idleMs: 60_000 });
  const a = pool.feed("claude", "a");
  const release = pool.acquire(a, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 3));
  release();
  sockets[0]!.frame({
    type: "delta",
    sig: "a:sig2",
    fromIndex: 3,
    items: [{ kind: "message", role: "assistant", text: "while away" }],
    endIndex: 4,
    totalItems: 4,
    prefixFp: "a-fp2",
  });
  sockets[0]!.frame({ type: "state", canSend: true });
  const data = a.getView().data!;
  assert.equal(data.endIndex, 4, "the delta landed while hidden");
  assert.equal(data.items.length, 4);
  assert.equal(data.canSend, true, "and so did the state");
});

test("past the cache size the oldest windows are dropped, never one on screen", async (t) => {
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 2, idleSockets: 0, idleMs: 60_000 });
  const first = pool.feed("claude", "first");
  pool.acquire(first, pin()); // stays on screen throughout
  for (const id of ["a", "b", "c"]) {
    const feed = pool.feed("claude", id);
    const release = pool.acquire(feed, pin());
    await flush();
    sockets.at(-1)!.open();
    sockets.at(-1)!.frame(snapshot(id, 4));
    release();
  }
  const held = pool.held().map((feed) => feed.id);
  assert.deepEqual(held.sort(), ["b", "c", "first"].sort(), `held ${held}`);
});

test("refresh throws the window away and re-attaches without a resume marker", async (t) => {
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 3, idleMs: 60_000 });
  const a = pool.feed("claude", "a");
  pool.acquire(a, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 9));
  a.reattach();
  assert.equal(a.getView().data, null);
  assert.equal(sockets[0]!.closed, true);
  await flush();
  assert.equal(sockets[1]!.url, "/api/sessions/claude/a/ws");
});

test("a cold start draws the device copy marked as such, then resumes from it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const saved: { key: string; data: unknown }[] = [];
  const copy = {
    ...snapshot("a", 30),
    type: undefined,
    canSend: true,
    omittedItems: 27,
  } as unknown as import("../src/features/sessions/session-feed-pool.js").FeedState;
  const pool = poolFor(
    t,
    {
      ...deps,
      persist: {
        load: async (key) => (key === "claude/a" ? copy : null),
        save: (key, data) => saved.push({ key, data }),
      },
    },
    { cached: 8, idleSockets: 3, idleMs: 60_000 },
  );
  const a = pool.feed("claude", "a");
  pool.acquire(a, pin());
  await flush();
  assert.equal(a.getView().data, copy, "drawn from the device before any frame");
  assert.equal(a.getView().connection, "cached");
  assert.equal(sockets[0]!.url, "/api/sessions/claude/a/ws?since=30&fp=a-fp", "the attach waited for the copy, and resumes from it");
  sockets[0]!.open();
  sockets[0]!.frame({ type: "delta", sig: "a:2", fromIndex: 27, items: copy.items, endIndex: 30, totalItems: 30, prefixFp: "a-fp" });
  assert.equal(a.getView().connection, "live", "a frame confirms it");
  await advance(t, 2100);
  assert.equal(saved.at(-1)?.key, "claude/a", "and the confirmed window is saved back");
});

test("the device copy keeps the newest items and the resume marker, and forgets the start fingerprint", async () => {
  const { persistable } = await import("../src/features/sessions/session-feed-pool.js");
  const items = Array.from({ length: 100 }, (_, i) => ({ kind: "message", role: "user", text: String(i) }));
  const data = {
    ...snapshot("a", 300),
    items,
    startIndex: 200,
    endIndex: 300,
    omittedItems: 200,
    startFp: "start",
  } as unknown as import("../src/features/sessions/session-feed-pool.js").FeedState;
  const kept = persistable(data, 60);
  assert.equal(kept.items.length, 60);
  assert.equal(kept.items[0], items[40]);
  assert.equal(kept.startIndex, 240);
  assert.equal(kept.omittedItems, 240);
  assert.equal(kept.endIndex, 300, "the resume marker is untouched");
  assert.equal(kept.prefixFp, "a-fp");
  assert.equal(kept.startFp, null, "the new start is not one the server fingerprinted for us");
  assert.equal(kept.hasMoreBefore, true);
  assert.equal(persistable(kept, 60), kept, "already short enough is kept as is");
});

test("a device copy that never arrives does not keep the transcript from connecting", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { HYDRATE_WAIT_MS } = await import("../src/features/sessions/session-feed-pool.js");
  const { sockets, deps } = harness();
  const pool = poolFor(
    t,
    { ...deps, persist: { load: () => new Promise(() => undefined), save: () => undefined } },
    { cached: 8, idleSockets: 3, idleMs: 60_000 },
  );
  const a = pool.feed("claude", "a");
  pool.acquire(a, pin());
  await flush();
  assert.equal(sockets.length, 0, "a moment's wait for the copy");
  await advance(t, HYDRATE_WAIT_MS + 50);
  assert.equal(sockets.length, 1, "and then on without it");
  assert.equal(sockets[0]!.url, "/api/sessions/claude/a/ws", "nothing to resume from");
});

test("a subscription the server refuses as unreadable is a verdict, not a retry loop", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 3, idleMs: 60_000 });
  const a = pool.feed("claude", "a");
  pool.acquire(a, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame({ type: "closed", reason: "invalid" });
  await advance(t, 1200);
  assert.equal(a.getView().connection, "gone", "said at once, so the view shows it");
  assert.equal(sockets.length, 1, "and not asked again");
  assert.equal(a.running, false);
});

test("a subscription refused for want of room goes on over a socket of the feed's own", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const channels: FakeSocket[] = [];
  const pool = poolFor(
    t,
    {
      ...deps,
      openFeed: () => {
        const channel = new FakeSocket("channel");
        channels.push(channel);
        return channel;
      },
    },
    { cached: 8, idleSockets: 3, idleMs: 60_000 },
  );
  const a = pool.feed("claude", "a");
  pool.acquire(a, pin());
  await flush();
  assert.equal(channels.length, 1);
  assert.equal(sockets.length, 0, "the shared socket first");
  channels[0]!.open();
  channels[0]!.frame({ type: "closed", reason: "limit" });
  await advance(t, 1200);
  assert.equal(channels.length, 1, "not the shared socket again");
  assert.equal(sockets.length, 1, "a socket of its own");
  assert.equal(sockets[0]!.url, "/api/sessions/claude/a/ws");
});

test("only a window somebody is reading is saved, and it is saved as they leave it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const saved: string[] = [];
  const pool = poolFor(
    t,
    { ...deps, persist: { load: async () => null, save: (key) => saved.push(key) } },
    { cached: 8, idleSockets: 3, idleMs: 60_000 },
  );
  const a = pool.feed("claude", "a");
  const release = pool.acquire(a, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 3));
  release();
  assert.deepEqual(saved, ["claude/a"], "saved the moment the reader left, not two seconds later");

  // Hidden now, and still moving on its pooled socket: not saved.
  sockets[0]!.frame({ type: "delta", sig: "s2", fromIndex: 3, items: [{ kind: "message", role: "user", text: "x" }], endIndex: 4, totalItems: 4, prefixFp: "p2" });
  await advance(t, 2100);
  assert.deepEqual(saved, ["claude/a"], "a background window does not push out one that was read");
});

test("hidden keep-alive viewers pause timed writes, preserve an idle visible session copy, and flush once when shown", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { nextFeedIndex, KEPT_FEEDS } = await import("../src/features/sessions/feed-copy.js");
  const { sockets, deps } = harness();
  let kept: string[] = [];
  const saved: Array<{ key: string; endIndex: number }> = [];
  const pool = poolFor(
    t,
    {
      ...deps,
      persist: {
        load: async () => null,
        save: (key, data) => {
          saved.push({ key, endIndex: data.endIndex });
          kept = nextFeedIndex(kept, key, KEPT_FEEDS).kept;
        },
      },
    },
    { cached: 8, idleSockets: 3, idleMs: 60_000 },
  );

  // Visible active session saves once and then sits idle.
  const active = pool.feed("claude", "active");
  pool.acquire(active, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("active", 3));
  await advance(t, 2100);
  assert.deepEqual(kept, ["claude/active"]);

  // Five hidden keep-alive panes stream deltas across multiple 2s intervals.
  const hiddenPins = Array.from({ length: KEPT_FEEDS }, () => pin());
  const hiddenFeeds = Array.from({ length: KEPT_FEEDS }, (_, i) => {
    const feed = pool.feed("claude", `h${i + 1}`);
    pool.acquire(feed, hiddenPins[i]!, undefined, { visible: false });
    return feed;
  });
  await flush();
  for (let i = 0; i < KEPT_FEEDS; i++) {
    const sock = sockets[i + 1]!;
    sock.open();
    sock.frame(snapshot(`h${i + 1}`, 3));
  }
  for (let step = 3; step < 6; step++) {
    for (let i = 0; i < KEPT_FEEDS; i++) {
      sockets[i + 1]!.frame({
        type: "delta",
        sig: `h${i + 1}:sig${step}`,
        fromIndex: step,
        items: [{ kind: "message", role: "assistant", text: `delta-${step}` }],
        endIndex: step + 1,
        totalItems: step + 1,
        prefixFp: `h${i + 1}-fp${step}`,
      });
    }
    await advance(t, 2100);
  }
  assert.equal(saved.length, 1, "0 timed writes from hidden keep-alive viewers");
  assert.ok(kept.includes("claude/active"), "idle visible session copy is not evicted by 5 hidden sessions");

  // Showing h1 flushes exactly one catch-up copy with its latest endIndex (6).
  hiddenFeeds[0]!.setViewerVisible(hiddenPins[0]!, true);
  assert.deepEqual(saved.slice(1), [{ key: "claude/h1", endIndex: 6 }]);
  await advance(t, 4500);
  assert.equal(saved.length, 2, "no follow-up timed write without new deltas");

  // Hiding h1 while a 2s save timer is pending flushes what the reader already saw
  // once immediately, stops further timed writes while hidden, and does not
  // duplicate the write when shown again without new deltas.
  sockets[1]!.frame({
    type: "delta",
    sig: "h1:sig6",
    fromIndex: 6,
    items: [{ kind: "message", role: "assistant", text: "delta-6" }],
    endIndex: 7,
    totalItems: 7,
    prefixFp: "h1-fp6",
  });
  hiddenFeeds[0]!.setViewerVisible(hiddenPins[0]!, false);
  assert.deepEqual(saved.slice(2), [{ key: "claude/h1", endIndex: 7 }], "flushes what the reader saw on hide");
  await advance(t, 2500);
  assert.equal(saved.length, 3, "no extra timed write while hidden");
  hiddenFeeds[0]!.setViewerVisible(hiddenPins[0]!, true);
  assert.equal(saved.length, 3, "no duplicate write when shown again without new deltas");
});

test("hiding a visible pane before the 2s timer fires saves seen deltas so closing while hidden keeps them", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const saved: Array<{ key: string; endIndex: number }> = [];
  const pool = poolFor(
    t,
    { ...deps, persist: { load: async () => null, save: (key, data) => saved.push({ key, endIndex: data.endIndex }) } },
    { cached: 8, idleSockets: 0, idleMs: 60_000 },
  );

  const feed = pool.feed("claude", "hide-close");
  const viewerPin = pin();
  const release = pool.acquire(feed, viewerPin, undefined, { visible: true });
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("hide-close", 3));
  await advance(t, 2100);
  assert.deepEqual(saved, [{ key: "claude/hide-close", endIndex: 3 }]);

  // Reader sees delta 4, then hides the pane within 2 seconds and later closes it without showing it again.
  sockets[0]!.frame({
    type: "delta",
    sig: "hide-close:sig4",
    fromIndex: 3,
    items: [{ kind: "message", role: "assistant", text: "seen-before-hide" }],
    endIndex: 4,
    totalItems: 4,
    prefixFp: "hide-close-fp4",
  });
  feed.setViewerVisible(viewerPin, false);
  assert.deepEqual(
    saved,
    [
      { key: "claude/hide-close", endIndex: 3 },
      { key: "claude/hide-close", endIndex: 4 },
    ],
    "hiding flushes the delta already seen before the 2s timer fired",
  );
  // Deltas arriving after hiding are not written while hidden, nor on closing the hidden pane.
  sockets[0]!.frame({
    type: "delta",
    sig: "hide-close:sig5",
    fromIndex: 4,
    items: [{ kind: "message", role: "assistant", text: "while-hidden" }],
    endIndex: 5,
    totalItems: 5,
    prefixFp: "hide-close-fp5",
  });
  await advance(t, 2500);
  release();
  assert.equal(saved.length, 2, "0 writes while hidden or when closing a hidden pane");
  assert.equal(saved.at(-1)?.endIndex, 4, "offline copy retains everything seen before hiding");
});

test("acquiring a visible viewer on a dirty feed flushes one catch-up copy immediately", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const saved: Array<{ key: string; endIndex: number }> = [];
  const pool = poolFor(
    t,
    { ...deps, persist: { load: async () => null, save: (key, data) => saved.push({ key, endIndex: data.endIndex }) } },
    { cached: 8, idleSockets: 3, idleMs: 60_000 },
  );

  // Feed starts with only a hidden viewer and accumulates deltas while dirty.
  const feed = pool.feed("claude", "dirty-attach");
  const hiddenPin = pin();
  pool.acquire(feed, hiddenPin, undefined, { visible: false });
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("dirty-attach", 3));
  sockets[0]!.frame({
    type: "delta",
    sig: "dirty-attach:sig4",
    fromIndex: 3,
    items: [{ kind: "message", role: "assistant", text: "accumulated-hidden" }],
    endIndex: 4,
    totalItems: 4,
    prefixFp: "dirty-attach-fp4",
  });
  await advance(t, 2500);
  assert.equal(saved.length, 0, "hidden viewer performs 0 timed writes");

  // A new visible viewer mounts on the same dirty feed (e.g. opened in the main pane).
  pool.acquire(feed, pin(), undefined, { visible: true });
  assert.deepEqual(
    saved,
    [{ key: "claude/dirty-attach", endIndex: 4 }],
    "attaching a visible viewer on a dirty feed flushes immediately once",
  );
  await advance(t, 2500);
  assert.equal(saved.length, 1, "no duplicate write after attach catch-up");
});

test("detaching the last visible viewer flushes its pending save while a hidden viewer keeps the feed alive", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const saved: Array<{ key: string; endIndex: number }> = [];
  const pool = poolFor(
    t,
    { ...deps, persist: { load: async () => null, save: (key, data) => saved.push({ key, endIndex: data.endIndex }) } },
    { cached: 8, idleSockets: 0, idleMs: 60_000 },
  );

  const feed = pool.feed("claude", "shared");
  const visiblePin = pin();
  const hiddenPin = pin();
  const releaseVisible = pool.acquire(feed, visiblePin, undefined, { visible: true });
  pool.acquire(feed, hiddenPin, undefined, { visible: false });
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("shared", 3));

  // Visible viewer leaves before 2s timer fires: flushes once, hidden viewer keeps socket alive.
  releaseVisible();
  assert.deepEqual(saved, [{ key: "claude/shared", endIndex: 3 }]);
  assert.equal(sockets[0]!.closed, false, "hidden viewer still keeps the feed alive");

  // Further deltas while only the hidden viewer remains do not schedule timed writes.
  sockets[0]!.frame({
    type: "delta",
    sig: "shared:sig2",
    fromIndex: 3,
    items: [{ kind: "message", role: "assistant", text: "hidden-delta" }],
    endIndex: 4,
    totalItems: 4,
    prefixFp: "shared-fp2",
  });
  await advance(t, 2500);
  assert.equal(saved.length, 1, "no timed writes after only the hidden viewer remains");
});

test("disposing the pool (its machine closed) stops every feed: sockets closed, no reconnect, nothing held", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, deps } = harness();
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 2, idleMs: 60_000 });
  const shown = pool.feed("claude", "a");
  pool.acquire(shown, pin());
  const idle = pool.feed("claude", "b");
  const release = pool.acquire(idle, pin());
  await flush();
  for (const socket of sockets) socket.open();
  release();
  assert.equal(sockets.filter((s) => !s.closed).length, 2, "one on screen, one kept idle");
  pool.dispose();
  assert.ok(sockets.every((s) => s.closed), "every socket closed, the idle one's timer with it");
  assert.equal(pool.held().length, 0);
  await advance(t, 20);
  assert.equal(sockets.length, 2, "nothing reconnects after");
});

// ---------------------------------------------------------------------------
// What an opening feed is waiting for (`FeedView.opening`), which the view says
// under its spinner: the socket connecting, the server's answer, the offline
// copy's download from the hub, or another try after `closed`.

/** A feed on screen, and every view its store has handed out since. */
async function opened(
  t: TestContext,
  extra: Partial<FeedPoolDeps> = {},
  options: Parameters<typeof createSessionFeedPool>[1] = {},
) {
  const { sockets, deps } = harness();
  const pool = poolFor(t, { ...deps, ...extra }, { cached: 8, idleSockets: 3, idleMs: 60_000, ...options });
  const feed = pool.feed("claude", "a");
  const views: ReturnType<typeof feed.getView>[] = [];
  feed.subscribe(() => views.push(feed.getView()));
  pool.acquire(feed, pin());
  await flush();
  return { sockets, feed, views, opening: () => feed.getView().opening };
}

test("an opening feed says it is connecting, then waits for the server's answer, and its window ends the wait", async (t) => {
  const { sockets, opening } = await opened(t);
  assert.deepEqual(opening(), { stage: "connecting" }, "the socket is not open yet");
  sockets[0]!.open();
  assert.deepEqual(opening(), { stage: "loading" }, "asked, and nothing has answered");
  sockets[0]!.frame(snapshot("a", 3));
  assert.equal(opening(), null, "a window is nothing to wait for");
});

test("a feed drawn from the device copy says no opening, and its resuming delta keeps it so", async (t) => {
  const { sockets, deps } = harness();
  const copy = { ...snapshot("a", 3), type: undefined } as unknown as import("../src/features/sessions/session-feed-pool.js").FeedState;
  const pool = poolFor(t, { ...deps, persist: { load: async () => copy, save: () => undefined } }, { cached: 8, idleSockets: 3, idleMs: 60_000 });
  const feed = pool.feed("claude", "a");
  pool.acquire(feed, pin());
  await flush();
  assert.equal(feed.getView().opening, null, "the copy is drawn, so nothing is said over it");
  sockets[0]!.open();
  assert.equal(feed.getView().opening, null);
  sockets[0]!.frame({ type: "delta", sig: "a:2", fromIndex: 3, items: [], endIndex: 3, totalItems: 3, prefixFp: "a-fp" });
  assert.equal(feed.getView().opening, null);
});

test("a shared-socket channel already open when it is handed over waits for the answer at once", async (t) => {
  const channel = new FakeSocket("channel");
  channel.readyState = 1;
  const { opening } = await opened(t, { openFeed: () => channel });
  assert.deepEqual(opening(), { stage: "loading" });
});

test("the offline copy's progress frames say its download, with the pages or without", async (t) => {
  const { sockets, opening } = await opened(t);
  sockets[0]!.open();
  sockets[0]!.frame({ type: "progress", stage: "copy" });
  assert.deepEqual(opening(), { stage: "copy" }, "fetching, with no download running yet");
  sockets[0]!.frame({ type: "progress", stage: "copy", done: 12, total: 256 });
  assert.deepEqual(opening(), { stage: "copy", done: 12, total: 256 });
  sockets[0]!.frame({ type: "progress", stage: "copy", done: 300, total: 256 });
  assert.deepEqual(opening(), { stage: "copy", done: 256, total: 256 }, "never past the total");
  sockets[0]!.frame({ type: "progress", stage: "copy", done: 3 });
  assert.deepEqual(opening(), { stage: "copy" }, "a count with no total is no bar");
  sockets[0]!.frame({ type: "progress", stage: "copy", done: 1.5, total: "9" });
  assert.deepEqual(opening(), { stage: "copy" }, "numbers that are not whole counts are dropped");
  sockets[0]!.frame(snapshot("a", 3));
  assert.equal(opening(), null);
});

test("a server's read progress is the loading stage, in bytes; a stage this page does not know is ignored", async (t) => {
  const { sockets, opening, views } = await opened(t);
  sockets[0]!.open();
  sockets[0]!.frame({ type: "progress", stage: "read", done: 40_000_000, total: 127_000_000 });
  assert.deepEqual(opening(), { stage: "loading", done: 40_000_000, total: 127_000_000 });
  const seen = views.length;
  sockets[0]!.frame({ type: "progress", stage: "index", done: 1, total: 2 });
  sockets[0]!.frame({ type: "progress" });
  assert.equal(views.length, seen, "nothing changed, so no view was woken");
  assert.deepEqual(opening(), { stage: "loading", done: 40_000_000, total: 127_000_000 });
});

test("an opening that changes wakes the view, and one said again with the same numbers does not", async (t) => {
  const { sockets, views } = await opened(t);
  sockets[0]!.open();
  const before = views.length;
  for (const done of [1, 1, 2, 2]) sockets[0]!.frame({ type: "progress", stage: "copy", done, total: 10 });
  assert.deepEqual(
    views.slice(before).map((view) => view.opening),
    [
      { stage: "copy", done: 1, total: 10 },
      { stage: "copy", done: 2, total: 10 },
    ],
    "one view per change, none for a frame that repeats itself",
  );
});

test("a pooled feed with a window that reconnects says nothing of it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, feed, views } = await opened(t);
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 3));
  const before = views.length;
  sockets[0]!.drop();
  await advance(t, 600);
  assert.equal(sockets.length, 2, "reconnected");
  sockets[1]!.open();
  sockets[1]!.frame({ type: "progress", stage: "copy", done: 1, total: 2 });
  assert.equal(feed.getView().opening, null);
  assert.ok(views.slice(before).every((view) => view.opening === null), "no view saw an opening");
});

test("closed with nothing on screen is retrying, through every attempt, until a window arrives", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { sockets, opening } = await opened(t);
  sockets[0]!.open();
  sockets[0]!.frame({ type: "closed" });
  assert.deepEqual(opening(), { stage: "retrying" });
  await advance(t, 1100);
  assert.equal(sockets.length, 2, "asked again after the backoff");
  assert.deepEqual(opening(), { stage: "retrying" }, "the same wait while it connects");
  sockets[1]!.open();
  assert.deepEqual(opening(), { stage: "retrying" }, "and while it waits for the answer");
  sockets[1]!.frame({ type: "progress", stage: "copy" });
  assert.deepEqual(opening(), { stage: "copy" }, "a download says more than the retry");
  sockets[1]!.frame(snapshot("a", 3));
  assert.equal(opening(), null);
});

test("a refusal for want of room is no retry: the feed connects on a socket of its own", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const channel = new FakeSocket("channel");
  const { sockets, opening } = await opened(t, { openFeed: () => channel });
  channel.open();
  channel.frame({ type: "closed", reason: "limit" });
  assert.deepEqual(opening(), { stage: "connecting" });
  await advance(t, 1100);
  assert.equal(sockets.length, 1);
  assert.deepEqual(opening(), { stage: "connecting" });
  sockets[0]!.open();
  assert.deepEqual(opening(), { stage: "loading" });
});

test("a session refused for good waits for nothing: the view says it is not found", async (t) => {
  const { sockets, feed, opening } = await opened(t);
  sockets[0]!.open();
  sockets[0]!.frame({ type: "closed", reason: "invalid" });
  assert.equal(feed.getView().connection, "gone");
  assert.equal(opening(), null);
});

test("closed over a window on screen keeps the window and says no opening", async (t) => {
  const { sockets, opening } = await opened(t);
  sockets[0]!.open();
  sockets[0]!.frame(snapshot("a", 3));
  sockets[0]!.frame({ type: "closed" });
  assert.equal(opening(), null);
});

// ---------------------------------------------------------------------------
// History: scroll-back's page, a jump's one request

/**
 * A session `total` items long whose window holds its last page, and its
 * server's `GET …/history`: the page before `before`, or — with `from` — the
 * range back to it, capped as the server caps it; `409` to a stale anchor.
 */
function longSession(total: number) {
  const all = Array.from({ length: total }, (_, i) => transcriptItem({ role: "user", text: `item ${i}` }));
  const frame = {
    type: "snapshot",
    sig: "v1",
    summary: { id: "a", source: "claude", title: "a", status: "idle" },
    items: all.slice(total - 200),
    startIndex: total - 200,
    endIndex: total,
    totalItems: total,
    hasMoreBefore: true,
    prefixFp: `pfx@${total - 3}`,
    startFp: `start@${total - 200}`,
  };
  const asked: Parameters<FeedPoolDeps["fetchHistory"]>[2][] = [];
  const fetchHistory: FeedPoolDeps["fetchHistory"] = async (_source, _id, query) => {
    asked.push(query);
    if (query.fp !== `start@${query.before}`) return { status: 409, error: "transcript_changed" };
    const page = Math.max(0, query.before - 200);
    const startIndex = query.from === undefined ? page : Math.min(page, Math.max(query.from, query.before - 2000));
    return {
      status: 200,
      page: {
        sig: "v1",
        items: all.slice(startIndex, query.before),
        startIndex,
        endIndex: query.before,
        totalItems: total,
        hasMoreBefore: startIndex > 0,
        startFp: `start@${startIndex}`,
      },
    };
  };
  return { frame, asked, fetchHistory };
}

test("scroll-back asks for the one page before the window and commits 100 items per step", async (t) => {
  const session = longSession(10_000);
  const { sockets, feed } = await opened(t, { fetchHistory: session.fetchHistory });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);
  await feed.loadEarlier();
  assert.deepEqual(session.asked, [{ before: 9800, fp: "start@9800" }], "no `from`: a page");
  const firstStep = feed.getView().data!;
  assert.deepEqual([firstStep.startIndex, firstStep.endIndex, firstStep.items.length], [9700, 10_000, 300]);
  // Second step serves the remaining 100 buffered items with no extra network request and restores `startFp`.
  await feed.loadEarlier();
  assert.equal(session.asked.length, 1, "second 100-item step comes from the prefetched 200-item buffer");
  const secondStep = feed.getView().data!;
  assert.deepEqual(
    [secondStep.startIndex, secondStep.endIndex, secondStep.items.length, secondStep.startFp],
    [9600, 10_000, 400, "start@9600"],
  );
});

test("a jump to a message nine pages back costs one history request, and the window then holds it", async (t) => {
  const session = longSession(10_000);
  const { sockets, feed } = await opened(t, { fetchHistory: session.fetchHistory });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);
  // What the view's jump does (`session-search-view.tsx`): plan, ask, plan again.
  const target = 8000;
  const budget = pageInBudget(target, feed.getView().data!.startIndex);
  let requests = 0;
  for (;;) {
    const view = feed.getView();
    const step = planPageIn({ target, window: view.data!, loading: view.isLoadingEarlier, pagesLoaded: requests, budget });
    if (step.kind !== "load") {
      assert.equal(step.kind, "ready");
      break;
    }
    requests += 1;
    await feed.loadEarlier(step.from);
  }
  assert.equal(requests, 1);
  assert.deepEqual(session.asked, [{ before: 9800, fp: "start@9800", from: 7800 }]);
  const data = feed.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, data.items.length, data.hasMoreBefore], [7800, 10_000, 2200, true]);
  assert.equal(data.items[target - data.startIndex]!.text, "item 8000", "the item the jump lands on");
  assert.equal(feed.getView().historyError, null);

  // Further back than the cap: a request per cap, each reaching for the item.
  session.asked.length = 0;
  for (let i = 0; i < 3; i++) await feed.loadEarlier(0);
  assert.deepEqual(session.asked, [
    { before: 7800, fp: "start@7800", from: 0 },
    { before: 5800, fp: "start@5800", from: 0 },
    { before: 3800, fp: "start@3800", from: 0 },
  ]);
  assert.deepEqual([feed.getView().data!.startIndex, feed.getView().data!.hasMoreBefore], [1800, true]);
});

test("a jump's request refused as stale asks the socket for a fresh window, as a page's does", async (t) => {
  const session = longSession(10_000);
  const { sockets, feed } = await opened(t, { fetchHistory: async () => ({ status: 409, error: "transcript_changed" }) });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);
  const held = feed.getView().data;
  await feed.loadEarlier(8000);
  assert.equal(feed.getView().data, held, "the window is kept until the socket replaces it");
  assert.equal(feed.getView().historyError, null);
  assert.equal(feed.getView().isResyncing, true, "resync is in flight while waiting on reset");
  assert.deepEqual(sockets[0]!.sent.map((frame) => JSON.parse(frame)), [{ type: "resync" }]);
});

test("a hung history fetch times out, aborts its signal, clears loading, and records an error", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const session = longSession(10_000);
  let seenSignal: AbortSignal | undefined;
  const { sockets, feed } = await opened(
    t,
    {
      fetchHistory: (_source, _id, _query, signal) => {
        seenSignal = signal;
        return new Promise(() => undefined);
      },
    },
    { historyTimeoutMs: 50 },
  );
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);

  const pending = feed.loadEarlier(8000);
  assert.equal(feed.getView().isLoadingEarlier, true);
  assert.ok(seenSignal, "AbortSignal passed to fetchHistory");
  assert.equal(seenSignal!.aborted, false);

  await advance(t, 60);
  await pending;

  assert.equal(seenSignal!.aborted, true, "timed-out fetchHistory is aborted");
  assert.equal(feed.getView().isLoadingEarlier, false);
  assert.equal(feed.getView().historyError, "loading history timed out");
});

test("cancelLoadEarlier aborts the in-flight history request without setting an error or letting stale results land", async (t) => {
  const session = longSession(10_000);
  let seenSignal: AbortSignal | undefined;
  let resolveFetch: ((value: { status: number; page?: import("../src/features/sessions/session-feed-state.js").TranscriptHistoryPage }) => void) | undefined;
  const { sockets, feed } = await opened(t, {
    fetchHistory: (_source, _id, _query, signal) => {
      seenSignal = signal;
      return new Promise((resolve) => {
        resolveFetch = resolve;
      });
    },
  });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);
  const before = feed.getView().data!;

  const pending = feed.loadEarlier(8000);
  assert.equal(feed.getView().isLoadingEarlier, true);
  feed.cancelLoadEarlier();

  assert.equal(seenSignal?.aborted, true);
  assert.equal(feed.getView().isLoadingEarlier, false);
  assert.equal(feed.getView().historyError, null, "user cancel sets no spurious error");
  await pending;

  // Even if the cancelled request resolves late, it cannot mutate the window.
  resolveFetch?.({
    status: 200,
    page: {
      sig: "v1",
      items: Array.from({ length: 200 }, (_, i) => transcriptItem({ text: `late ${i}` })),
      startIndex: 9600,
      endIndex: 9800,
      totalItems: 10_000,
      hasMoreBefore: true,
      startFp: "start@9600",
    },
  });
  await flush();
  assert.equal(feed.getView().data, before);
  assert.equal(feed.getView().historyError, null);
});

test("stop aborts an in-flight history request without setting a spurious error", async (t) => {
  const session = longSession(10_000);
  let seenSignal: AbortSignal | undefined;
  const { sockets, feed } = await opened(t, {
    fetchHistory: (_source, _id, _query, signal) => {
      seenSignal = signal;
      return new Promise(() => undefined);
    },
  });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);

  const pending = feed.loadEarlier(8000);
  assert.equal(feed.getView().isLoadingEarlier, true);
  feed.stop();
  await pending;

  assert.equal(seenSignal?.aborted, true);
  assert.equal(feed.getView().isLoadingEarlier, false);
  assert.equal(feed.getView().historyError, null);
});

test("409 transcript_changed with no open socket sets historyError instead of silently no-oping", async (t) => {
  const session = longSession(10_000);
  const { sockets, feed } = await opened(t, {
    fetchHistory: async () => ({ status: 409, error: "transcript_changed" }),
  });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);
  // Socket drops before history request resolves.
  sockets[0]!.drop();

  await feed.loadEarlier(8000);
  assert.equal(feed.getView().isResyncing, false);
  assert.equal(feed.getView().historyError, "transcript_changed");
});

test("a resync that receives reset clears isResyncing, and one that never answers times out with historyError", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const session = longSession(10_000);
  const { sockets, feed } = await opened(
    t,
    { fetchHistory: async () => ({ status: 409, error: "transcript_changed" }) },
    { resyncTimeoutMs: 50 },
  );
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);

  // First 409: reset arrives in time.
  await feed.loadEarlier(8000);
  assert.equal(feed.getView().isResyncing, true);
  assert.equal(feed.getView().historyError, null);
  sockets[0]!.frame({ ...session.frame, type: "reset", sig: "v2" });
  assert.equal(feed.getView().isResyncing, false);
  assert.equal(feed.getView().data?.sig, "v2");
  assert.equal(feed.getView().historyError, null);

  // Second 409: server never answers reset -> resync times out cleanly.
  await feed.loadEarlier(8000);
  assert.equal(feed.getView().isResyncing, true);
  await advance(t, 60);
  assert.equal(feed.getView().isResyncing, false);
  assert.equal(feed.getView().historyError, "session resync timed out");

  // A delayed reset arriving after the timeout replaces the window and clears historyError.
  sockets[0]!.frame({ ...session.frame, type: "reset", sig: "v3" });
  assert.equal(feed.getView().data?.sig, "v3");
  assert.equal(feed.getView().historyError, null);
});

test("after 409, a queued live tail delta does not clear isResyncing until reset arrives", async (t) => {
  const session = longSession(10_000);
  const { sockets, feed } = await opened(t, {
    fetchHistory: async () => ({ status: 409, error: "transcript_changed" }),
  });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);

  await feed.loadEarlier(8000);
  assert.equal(feed.getView().isResyncing, true);
  assert.deepEqual(sockets[0]!.sent.map((frame) => JSON.parse(frame)), [{ type: "resync" }]);

  // A queued live tail delta arrives before the server's reset.
  sockets[0]!.frame({
    type: "delta",
    sig: "v1b",
    fromIndex: 10_000,
    items: [transcriptItem({ text: "tail delta" })],
    endIndex: 10_001,
    totalItems: 10_001,
    prefixFp: "pfx@9998",
  });
  assert.equal(feed.getView().data?.endIndex, 10_001, "delta still applies");
  assert.equal(feed.getView().isResyncing, true, "resync stays active until reset arrives");

  // Reset arrives and clears isResyncing.
  sockets[0]!.frame({ ...session.frame, type: "reset", sig: "v2", startFp: "start@9800v2" });
  assert.equal(feed.getView().isResyncing, false);
  assert.equal(feed.getView().data?.startFp, "start@9800v2");
});

test("409 during a pending delta-gap resync upgrades to a full reset request", async (t) => {
  const session = longSession(10_000);
  const { sockets, feed } = await opened(t, {
    fetchHistory: async () => ({ status: 409, error: "transcript_changed" }),
  });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);

  // Trigger a delta-gap resync (carries since/fp).
  sockets[0]!.frame({
    type: "delta",
    sig: "v2",
    fromIndex: 10_010,
    items: [transcriptItem({ text: "gap" })],
    endIndex: 10_011,
    totalItems: 10_011,
    prefixFp: "pfx@10008",
  });
  await flush();
  assert.equal(feed.getView().isResyncing, true);
  assert.deepEqual(sockets[0]!.sent.map((frame) => JSON.parse(frame)), [
    { type: "resync", since: 10_000, fp: "pfx@9997" },
  ]);

  // Clear isResyncing? No — simulate a 409 that raced before the delta gap:
  // loadEarlier is already guarded by isResyncing, so test the race where
  // fetchHistory started BEFORE the delta gap and resolves 409 AFTER it.
  sockets[0]!.frame({ ...session.frame, type: "reset", sig: "v2" });
  assert.equal(feed.getView().isResyncing, false);
  sockets[0]!.sent.length = 0;

  let resolveHistory: ((v: { status: number; error?: string }) => void) | undefined;
  const { sockets: sockets2, feed: feed2 } = await opened(t, {
    fetchHistory: () =>
      new Promise((resolve) => {
        resolveHistory = resolve;
      }),
  });
  sockets2[0]!.open();
  sockets2[0]!.frame(session.frame);

  const loadPromise = feed2.loadEarlier(8000);
  // Delta gap arrives while fetchHistory is in flight -> sends delta resync with since/fp.
  sockets2[0]!.frame({
    type: "delta",
    sig: "v2",
    fromIndex: 10_010,
    items: [transcriptItem({ text: "gap" })],
    endIndex: 10_011,
    totalItems: 10_011,
    prefixFp: "pfx@10008",
  });
  await flush();
  assert.deepEqual(sockets2[0]!.sent.map((frame) => JSON.parse(frame)), [
    { type: "resync", since: 10_000, fp: "pfx@9997" },
  ]);

  // Now the in-flight fetchHistory returns 409 -> upgrades to full reset resync without since/fp.
  resolveHistory?.({ status: 409, error: "transcript_changed" });
  await loadPromise;
  assert.equal(feed2.getView().isResyncing, true);
  assert.deepEqual(sockets2[0]!.sent.map((frame) => JSON.parse(frame)), [
    { type: "resync", since: 10_000, fp: "pfx@9997" },
    { type: "resync" },
  ]);
});

test("empty history page retries once automatically and sets historyError if still empty", async (t) => {
  const session = longSession(500);
  let calls = 0;
  const { sockets, feed } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      calls += 1;
      return {
        status: 200,
        page: {
          sig: "v1",
          items: [],
          startIndex: query.before,
          endIndex: query.before,
          totalItems: 500,
          hasMoreBefore: true,
          startFp: `start@${query.before}`,
        },
      };
    },
  });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);

  await feed.loadEarlier();
  assert.equal(calls, 2, "auto-retries at most once on empty page");
  assert.equal(feed.getView().isLoadingEarlier, false);
  assert.equal(feed.getView().historyError, "empty history response");
  assert.equal(feed.getView().data?.startIndex, 300);
});

test("mismatched non-adjacent history page retries once automatically and sets historyError if still mismatched", async (t) => {
  const session = longSession(500);
  let calls = 0;
  const { sockets, feed } = await opened(t, {
    fetchHistory: async () => {
      calls += 1;
      return {
        status: 200,
        page: {
          sig: "v1",
          items: [transcriptItem({ text: "wrong-range" })],
          startIndex: 10,
          endIndex: 11,
          totalItems: 500,
          hasMoreBefore: true,
          startFp: "start@10",
        },
      };
    },
  });
  sockets[0]!.open();
  sockets[0]!.frame(session.frame);

  await feed.loadEarlier();
  assert.equal(calls, 2, "auto-retries at most once on non-adjacent page");
  assert.equal(feed.getView().isLoadingEarlier, false);
  assert.equal(feed.getView().historyError, "history page did not match the current window");
  assert.equal(feed.getView().data?.startIndex, 300);
});

test("cursor drift during in-flight history load retries once: recovers when next attempt aligns, errors if still drifting", async (t) => {
  // Case 1: drift once -> automatic retry succeeds against the new window cursor.
  const session1 = longSession(600);
  let calls1 = 0;
  const { sockets: s1, feed: f1 } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      calls1 += 1;
      if (calls1 === 1) {
        // Window resets to startIndex=350 while the first fetch (before=400) is in flight.
        s1[0]!.frame({
          ...session1.frame,
          type: "reset",
          sig: "v2",
          items: Array.from({ length: 250 }, (_, i) => transcriptItem({ text: `reset-${350 + i}` })),
          startIndex: 350,
          endIndex: 600,
          totalItems: 600,
          hasMoreBefore: true,
          startFp: "start@350",
        });
      }
      const startIndex = Math.max(0, query.before - 100);
      return {
        status: 200,
        page: {
          sig: calls1 === 1 ? "v1" : "v2",
          items: Array.from({ length: query.before - startIndex }, (_, i) =>
            transcriptItem({ text: `page-${startIndex + i}` }),
          ),
          startIndex,
          endIndex: query.before,
          totalItems: 600,
          hasMoreBefore: startIndex > 0,
          startFp: `start@${startIndex}`,
        },
      };
    },
  });
  s1[0]!.open();
  s1[0]!.frame(session1.frame);

  await f1.loadEarlier();
  assert.equal(calls1, 2, "retried once with the updated cursor");
  assert.equal(f1.getView().historyError, null);
  assert.equal(f1.getView().data?.startIndex, 250);

  // Case 2: persistent cursor drift across both attempts -> stops and surfaces historyError.
  const session2 = longSession(600);
  let calls2 = 0;
  const { sockets: s2, feed: f2 } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      calls2 += 1;
      const nextStart = query.before - 10;
      s2[0]!.frame({
        ...session2.frame,
        type: "reset",
        sig: `v${calls2 + 1}`,
        items: Array.from({ length: 600 - nextStart }, (_, i) => transcriptItem({ text: `drift-${nextStart + i}` })),
        startIndex: nextStart,
        endIndex: 600,
        totalItems: 600,
        hasMoreBefore: true,
        startFp: `start@${nextStart}`,
      });
      const startIndex = Math.max(0, query.before - 100);
      return {
        status: 200,
        page: {
          sig: `v${calls2}`,
          items: Array.from({ length: query.before - startIndex }, (_, i) =>
            transcriptItem({ text: `stale-${startIndex + i}` }),
          ),
          startIndex,
          endIndex: query.before,
          totalItems: 600,
          hasMoreBefore: startIndex > 0,
          startFp: `start@${startIndex}`,
        },
      };
    },
  });
  s2[0]!.open();
  s2[0]!.frame(session2.frame);

  await f2.loadEarlier();
  assert.equal(calls2, 2, "stops after at most 1 automatic retry");
  assert.equal(f2.getView().isLoadingEarlier, false);
  assert.equal(f2.getView().historyError, "session changed while loading history");
});

test("offline copy history with null startFp tolerates concurrent offline:<seq> sig advance without false mismatch", async (t) => {
  let calls = 0;
  const { sockets, feed } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      calls += 1;
      assert.ok(query.fp, "offline history request carries prefixFp proof");
      if (calls === 1) {
        // Server seq advanced from offline:7 to offline:8 while prefix stayed intact.
        return {
          status: 200,
          page: {
            sig: "offline:8",
            items: Array.from({ length: 50 }, (_, i) => transcriptItem({ text: `off-${100 + i}` })),
            startIndex: 100,
            endIndex: 150,
            totalItems: 250,
            hasMoreBefore: true,
            startFp: null,
          },
        };
      }
      // On the second load, a live offline delta bumps prev.sig while fetchHistory returns the older seq.
      sockets[0]!.frame({
        type: "delta",
        sig: "offline:9",
        fromIndex: 250,
        items: [transcriptItem({ text: "off-tail-250" })],
        endIndex: 251,
        totalItems: 251,
        prefixFp: "pre248",
      });
      return {
        status: 200,
        page: {
          sig: "offline:8",
          items: Array.from({ length: 100 }, (_, i) => transcriptItem({ text: `off-${i}` })),
          startIndex: 0,
          endIndex: 100,
          totalItems: 250,
          hasMoreBefore: false,
          startFp: null,
        },
      };
    },
  });
  sockets[0]!.open();
  sockets[0]!.frame({
    type: "snapshot",
    sig: "offline:7",
    summary: { id: "off-1", source: "claude", title: "Offline session", status: "idle" },
    items: Array.from({ length: 100 }, (_, i) => transcriptItem({ text: `off-${150 + i}` })),
    startIndex: 150,
    endIndex: 250,
    totalItems: 250,
    hasMoreBefore: true,
    prefixFp: "pre247",
    startFp: null,
  });

  await feed.loadEarlier();
  assert.equal(calls, 1);
  assert.equal(feed.getView().historyError, null);
  assert.equal(feed.getView().data?.startIndex, 100);
  assert.equal(feed.getView().data?.startFp, null);

  await feed.loadEarlier();
  assert.equal(calls, 2);
  assert.equal(feed.getView().historyError, null);
  assert.equal(feed.getView().data?.startIndex, 0);
  assert.equal(feed.getView().data?.endIndex, 251);
});

function detachedSnapshot(startIndex: number, endIndex: number, totalItems: number, sig = "v1") {
  return {
    type: "snapshot" as const,
    sig,
    summary: { id: "later-1", source: "claude", title: "Detached session", status: "idle" },
    items: Array.from({ length: endIndex - startIndex }, (_, i) => transcriptItem({ text: `item-${startIndex + i}` })),
    startIndex,
    endIndex,
    totalItems,
    hasMoreBefore: startIndex > 0,
    prefixFp: null,
    startFp: startIndex > 0 ? `start@${startIndex}` : null,
  };
}

test("loadLater empty pages (with or without remaining items) retry once and set laterHistoryError, then clear on recovery", async (t) => {
  // Case 1: empty page while server still reports items after `after` (totalItems > after).
  let calls1 = 0;
  let succeedNext = false;
  const { sockets: s1, feed: f1 } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      calls1 += 1;
      const from = query.from ?? 400;
      if (!succeedNext) {
        return {
          status: 200,
          page: {
            sig: "v1",
            items: [],
            startIndex: from,
            endIndex: from,
            totalItems: 1000,
            hasMoreBefore: true,
          },
        };
      }
      return {
        status: 200,
        page: {
          sig: "v1",
          items: Array.from({ length: 100 }, (_, i) => transcriptItem({ text: `item-${from + i}` })),
          startIndex: from,
          endIndex: from + 100,
          totalItems: 1000,
          hasMoreBefore: true,
        },
      };
    },
  });
  s1[0]!.open();
  s1[0]!.frame(detachedSnapshot(200, 400, 1000));

  await f1.loadLater();
  assert.equal(calls1, 2, "auto-retries at most once on empty page with remaining items");
  assert.equal(f1.getView().isLoadingLater, false);
  assert.equal(f1.getView().laterHistoryError, "empty history response");
  assert.equal(f1.getView().data?.endIndex, 400);

  // Subsequent successful loadLater clears laterHistoryError and advances the window.
  succeedNext = true;
  await f1.loadLater();
  assert.equal(calls1, 3);
  assert.equal(f1.getView().laterHistoryError, null);
  assert.equal(f1.getView().data?.endIndex, 500);

  // Case 2: empty page where response reports no items after `after` (totalItems <= after).
  let calls2 = 0;
  const { sockets: s2, feed: f2 } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      calls2 += 1;
      const from = query.from ?? 400;
      return {
        status: 200,
        page: {
          sig: "v2",
          items: [],
          startIndex: from,
          endIndex: from,
          totalItems: from,
          hasMoreBefore: true,
        },
      };
    },
  });
  s2[0]!.open();
  s2[0]!.frame(detachedSnapshot(200, 400, 1000));

  await f2.loadLater();
  assert.equal(calls2, 2, "auto-retries at most once on empty page with no remaining items");
  assert.equal(f2.getView().isLoadingLater, false);
  assert.equal(f2.getView().laterHistoryError, "empty history response");
  assert.equal(f2.getView().data?.endIndex, 400);
});

test("loadLater non-adjacent pages (gap ahead or behind window) retry once and set laterHistoryError", async (t) => {
  // Case 1: gap ahead (page.startIndex > after).
  let gapCalls = 0;
  const { sockets: s1, feed: f1 } = await opened(t, {
    fetchHistory: async () => {
      gapCalls += 1;
      return {
        status: 200,
        page: {
          sig: "v1",
          items: Array.from({ length: 100 }, (_, i) => transcriptItem({ text: `gap-${500 + i}` })),
          startIndex: 500,
          endIndex: 600,
          totalItems: 1000,
          hasMoreBefore: true,
        },
      };
    },
  });
  s1[0]!.open();
  s1[0]!.frame(detachedSnapshot(200, 400, 1000));

  await f1.loadLater();
  assert.equal(gapCalls, 2, "auto-retries at most once on gapped page");
  assert.equal(f1.getView().isLoadingLater, false);
  assert.equal(f1.getView().laterHistoryError, "history page did not match the current window");
  assert.equal(f1.getView().data?.endIndex, 400);

  // Case 2: stale page ending at or before `after` (page.endIndex <= after).
  let behindCalls = 0;
  const { sockets: s2, feed: f2 } = await opened(t, {
    fetchHistory: async () => {
      behindCalls += 1;
      return {
        status: 200,
        page: {
          sig: "v1",
          items: Array.from({ length: 100 }, (_, i) => transcriptItem({ text: `old-${250 + i}` })),
          startIndex: 250,
          endIndex: 350,
          totalItems: 1000,
          hasMoreBefore: true,
        },
      };
    },
  });
  s2[0]!.open();
  s2[0]!.frame(detachedSnapshot(200, 400, 1000));

  await f2.loadLater();
  assert.equal(behindCalls, 2, "auto-retries at most once on behind-window page");
  assert.equal(f2.getView().isLoadingLater, false);
  assert.equal(f2.getView().laterHistoryError, "history page did not match the current window");
  assert.equal(f2.getView().data?.endIndex, 400);
});

test("loadLater cursor drift retries once: recovers when next attempt aligns, sets laterHistoryError if still drifting", async (t) => {
  // Case 1: drift once -> automatic retry reads updated endIndex and succeeds.
  let calls1 = 0;
  const { sockets: s1, feed: f1 } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      calls1 += 1;
      const from = query.from ?? 400;
      if (calls1 === 1) {
        s1[0]!.frame({
          ...detachedSnapshot(250, 450, 1000, "v2"),
          type: "reset",
        });
      }
      return {
        status: 200,
        page: {
          sig: calls1 === 1 ? "v1" : "v2",
          items: Array.from({ length: 100 }, (_, i) => transcriptItem({ text: `later-${from + i}` })),
          startIndex: from,
          endIndex: from + 100,
          totalItems: 1000,
          hasMoreBefore: true,
        },
      };
    },
  });
  s1[0]!.open();
  s1[0]!.frame(detachedSnapshot(200, 400, 1000));

  await f1.loadLater();
  assert.equal(calls1, 2, "retried once with the updated endIndex cursor");
  assert.equal(f1.getView().laterHistoryError, null);
  assert.equal(f1.getView().data?.startIndex, 250);
  assert.equal(f1.getView().data?.endIndex, 550);

  // Case 2: persistent cursor drift across both attempts -> stops and sets laterHistoryError.
  let calls2 = 0;
  const { sockets: s2, feed: f2 } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      calls2 += 1;
      const from = query.from ?? 400;
      const nextEnd = from + 10;
      s2[0]!.frame({
        ...detachedSnapshot(nextEnd - 200, nextEnd, 1000, `v${calls2 + 1}`),
        type: "reset",
      });
      return {
        status: 200,
        page: {
          sig: `v${calls2}`,
          items: Array.from({ length: 100 }, (_, i) => transcriptItem({ text: `stale-${from + i}` })),
          startIndex: from,
          endIndex: from + 100,
          totalItems: 1000,
          hasMoreBefore: true,
        },
      };
    },
  });
  s2[0]!.open();
  s2[0]!.frame(detachedSnapshot(200, 400, 1000));

  await f2.loadLater();
  assert.equal(calls2, 2, "stops after at most 1 automatic retry");
  assert.equal(f2.getView().isLoadingLater, false);
  assert.equal(f2.getView().laterHistoryError, "session changed while loading history");
});

test("loadLater 409 conflict triggers socket resync when live, and sets laterHistoryError when offline", async (t) => {
  // Case 1: live socket -> requests full reset resync without setting laterHistoryError.
  const { sockets: s1, feed: f1 } = await opened(t, {
    fetchHistory: async () => ({ status: 409, error: "transcript_changed" }),
  });
  s1[0]!.open();
  s1[0]!.frame(detachedSnapshot(200, 400, 1000));

  await f1.loadLater();
  assert.equal(f1.getView().isResyncing, true, "409 starts socket resync");
  assert.equal(f1.getView().laterHistoryError, null);
  assert.deepEqual(s1[0]!.sent.map((frame) => JSON.parse(frame)), [{ type: "resync" }]);

  s1[0]!.frame({ ...detachedSnapshot(800, 1000, 1000, "v2"), type: "reset" });
  assert.equal(f1.getView().isResyncing, false);
  assert.equal(f1.getView().laterHistoryError, null);

  // Case 2: socket closed -> surfaces laterHistoryError instead of silently hanging.
  const { sockets: s2, feed: f2 } = await opened(t, {
    fetchHistory: async () => ({ status: 409, error: "transcript_changed" }),
  });
  s2[0]!.open();
  s2[0]!.frame(detachedSnapshot(200, 400, 1000));
  s2[0]!.drop();

  await f2.loadLater();
  assert.equal(f2.getView().isResyncing, false);
  assert.equal(f2.getView().laterHistoryError, "transcript_changed");
});

test("loadLater falls back to network fetch when laterBuffer drifts during the buffered microtask", async (t) => {
  const asked: Array<{ before: number; from?: number }> = [];
  const { sockets, feed } = await opened(t, {
    fetchHistory: async (_source, _id, query) => {
      asked.push({ before: query.before, from: query.from });
      const from = query.from ?? Math.max(0, query.before - 200);
      const count = query.before - from;
      return {
        status: 200,
        page: {
          sig: "v1",
          items: Array.from({ length: count }, (_, i) => transcriptItem({ text: `item-${from + i}` })),
          startIndex: from,
          endIndex: query.before,
          totalItems: 1000,
          hasMoreBefore: true,
        },
      };
    },
  });
  sockets[0]!.open();
  sockets[0]!.frame(detachedSnapshot(200, 400, 1000));

  // First loadLater fetches [400..600), commits [400..500), buffers [500..600) in laterBuffer.
  await feed.loadLater();
  assert.equal(asked.length, 1);
  assert.equal(feed.getView().data?.endIndex, 500);

  // Second loadLater enters the laterBuffer branch and yields a microtask; before it commits,
  // a reset moves the detached window to [300..520) (still hasMoreAfter).
  const pending = feed.loadLater();
  sockets[0]!.frame({ ...detachedSnapshot(300, 520, 1000, "v2"), type: "reset" });
  await pending;

  assert.equal(asked.length, 2, "stale laterBuffer fell back to a fresh network fetch");
  assert.deepEqual(asked[1], { before: 720, from: 520 });
  assert.equal(feed.getView().laterHistoryError, null);
  assert.deepEqual([feed.getView().data?.startIndex, feed.getView().data?.endIndex], [300, 620]);
});

test("snapshot and non-catchup reset synchronously refresh unpinned viewer anchor before patching", async (t) => {
  const { sockets, feed } = await opened(t);
  let anchorCalls = 0;
  const pinned = { current: false };
  feed.attach(pinned, () => {
    anchorCalls++;
    return 150;
  });
  const ws = sockets[0]!;
  ws.open();

  // First snapshot (no prior data yet): no refresh needed.
  ws.frame(detachedSnapshot(100, 200, 200, "v1"));
  assert.equal(anchorCalls, 0);

  // Subsequent snapshot while unpinned reader already has data: refreshes anchor synchronously.
  ws.frame(detachedSnapshot(120, 220, 220, "v2"));
  assert.equal(anchorCalls, 1, "snapshot refreshes unpinned viewer anchor synchronously");

  // Non-catchup reset while unpinned: refreshes anchor synchronously before patching.
  ws.frame({ ...detachedSnapshot(130, 230, 230, "v3"), type: "reset" });
  assert.equal(anchorCalls, 2, "non-catchup reset refreshes unpinned viewer anchor synchronously");
});

// A queue change asks for the state again over REST, and that answer can be
// slow. The socket is the state's live writer: whatever it said after the
// request went out is at least as new as the answer, and two re-reads in
// flight land in the order they were asked, never older over newer.
function stateReads(deps: FeedPoolDeps) {
  const answers: ((fresh: { canSend: boolean; sendBlockReason: string | null }) => void)[] = [];
  deps.fetchState = () => new Promise((resolve) => answers.push(resolve));
  return answers;
}

for (const newer of ["state", "snapshot"] as const) {
  test(`a state re-read that answers after a ${newer} off the socket is dropped, not folded over it`, async (t) => {
    const { sockets, deps } = harness();
    const answers = stateReads(deps);
    const pool = poolFor(t, deps, { cached: 8, idleSockets: 0, idleMs: 60_000 });
    const a = pool.feed("claude", "a");
    pool.acquire(a, pin());
    await flush();
    sockets[0]!.open();
    sockets[0]!.frame({ ...snapshot("a", 40), canSend: false, sendBlockReason: "a question is waiting" });
    // The queue changed: the state is asked for again, and the answer is slow.
    a.refreshState();
    // Meanwhile the socket says the question was answered.
    if (newer === "state") sockets[0]!.frame({ type: "state", canSend: true, sendBlockReason: null });
    else sockets[0]!.frame({ ...snapshot("a", 41), canSend: true, sendBlockReason: null });
    answers[0]!({ canSend: false, sendBlockReason: "a question is waiting" });
    await flush();
    const data = a.getView().data!;
    assert.equal(data.canSend, true, "the send button keeps the newer state");
    assert.equal(data.sendBlockReason, null, "the block it lifted does not come back");
  });
}

test("of two state re-reads in flight, the older answer never lands over the newer", async (t) => {
  const { sockets, deps } = harness();
  const answers = stateReads(deps);
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 0, idleMs: 60_000 });
  const a = pool.feed("claude", "a");
  pool.acquire(a, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame({ ...snapshot("a", 40), canSend: false, sendBlockReason: "busy" });

  // In order: each answer lands.
  a.refreshState();
  a.refreshState();
  answers[0]!({ canSend: false, sendBlockReason: "still busy" });
  await flush();
  assert.equal(a.getView().data!.sendBlockReason, "still busy", "an answer with nothing newer meanwhile is folded in");
  answers[1]!({ canSend: true, sendBlockReason: null });
  await flush();
  assert.equal(a.getView().data!.canSend, true);

  // Out of order: the newer answers first, and the older one is spent.
  a.refreshState();
  a.refreshState();
  answers[3]!({ canSend: true, sendBlockReason: null });
  await flush();
  answers[2]!({ canSend: false, sendBlockReason: "busy" });
  await flush();
  const data = a.getView().data!;
  assert.equal(data.canSend, true, "the late, older answer does not take the send button back");
  assert.equal(data.sendBlockReason, null);
});

// A `reset` or a `delta` is the transcript alone: the catch-up of a client
// that fell behind is one of those, without the state frames it missed, so
// neither spends a re-read that is out — its answer is what brings the state.
for (const between of ["reset", "delta"] as const) {
  test(`a state re-read still lands after a ${between} off the socket, which carries no state`, async (t) => {
    const { sockets, deps } = harness();
    const answers = stateReads(deps);
    const pool = poolFor(t, deps, { cached: 8, idleSockets: 0, idleMs: 60_000 });
    const a = pool.feed("claude", "a");
    pool.acquire(a, pin());
    await flush();
    sockets[0]!.open();
    sockets[0]!.frame({ ...snapshot("a", 40), canSend: false, sendBlockReason: "a question is waiting" });
    a.refreshState();
    if (between === "reset") {
      const { summary: _summary, ...window } = snapshot("a", 41);
      sockets[0]!.frame({ ...window, type: "reset", sig: "a:sig2", prefixFp: "a-fp2" });
    } else {
      sockets[0]!.frame({ type: "delta", sig: "a:sig2", fromIndex: 40, items: [{ kind: "message", role: "assistant", text: "more" }], endIndex: 41, totalItems: 41, prefixFp: "a-fp2" });
    }
    assert.equal(a.getView().data!.endIndex, 41, `the ${between} landed`);
    answers[0]!({ canSend: true, sendBlockReason: null });
    await flush();
    const data = a.getView().data!;
    assert.equal(data.canSend, true, "the answer is folded in");
    assert.equal(data.sendBlockReason, null);
  });
}

test("a state re-read whose feed was stopped meanwhile is dropped: the window it was asked for is not the one held", async (t) => {
  const { sockets, deps } = harness();
  const answers = stateReads(deps);
  const pool = poolFor(t, deps, { cached: 8, idleSockets: 0, idleMs: 60_000 });
  const a = pool.feed("claude", "a");
  pool.acquire(a, pin());
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame({ ...snapshot("a", 40), canSend: true, sendBlockReason: null });
  a.refreshState();
  a.stop();
  answers[0]!({ canSend: false, sendBlockReason: "busy" });
  await flush();
  const data = a.getView().data!;
  assert.equal(data.canSend, true, "an answer from before the stop changes nothing");
  assert.equal(data.sendBlockReason, null);
});
