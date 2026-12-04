// Bidirectional sliding window cap (600 / 800 hysteresis / 100-item paging):
// tail trim on upward scroll, head trim + automatic tail resync on downward
// scroll, out-of-window search replacement (with older-server fallback),
// detached-window unread tracking, element-based scroll anchoring, scroll
// restoration on session switch, and four-locale boundary copy.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, type TestContext } from "node:test";
import { installJsdom } from "./jsdom.js";
import { transcriptItem } from "./session-fixtures.js";

const { window: domWindow, container } = installJsdom();
(domWindow as unknown as { Range: { prototype: Record<string, unknown> } }).Range.prototype.getBoundingClientRect = () =>
  ({ top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, x: 0, y: 0 }) as DOMRect;
after(() => {
  (domWindow as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

class StubRequest {
  readonly url: string;
  readonly method: string;
  readonly headers: Headers;
  constructor(url: string, init: RequestInit = {}) {
    this.url = url;
    this.method = init.method ?? "GET";
    this.headers = new Headers(init.headers ?? {});
  }
}
let searchAnswer: (url: string) => unknown = () => ({ matches: [], total: 0, truncated: false });
globalThis.Request = StubRequest as unknown as typeof Request;
globalThis.fetch = (async (request: StubRequest) =>
  new Response(JSON.stringify(searchAnswer(request.url)), {
    status: 200,
    headers: { "content-type": "application/json" },
  })) as unknown as typeof fetch;

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const {
  LIVE_WINDOW_CAP,
  LIVE_WINDOW_SLACK,
  WINDOW_PAGE_SIZE,
  JUMP_WINDOW_BEFORE,
  JUMP_WINDOW_AFTER,
  appendHistoryPage,
  replaceWindowFromHistory,
  trimLiveWindow,
  trimWindowTail,
  windowHasMoreAfter,
} = await import("../src/features/sessions/session-feed-state.js");
const { createSessionFeedPool } = await import("../src/features/sessions/session-feed-pool.js");
const {
  NO_UNREAD,
  anchorScrollDelta,
  captureViewportAnchor,
  showJumpToBottom,
  trackUnread,
} = await import("../src/features/sessions/transcript-scroll.js");
const { planPageIn } = await import("../src/features/sessions/session-search.js");
const { useSessionSearch } = await import("../src/features/sessions/session-search-view.js");
const { pairToolResults } = await import("../src/features/sessions/transcript-groups.js");
const { PairingContext } = await import("../src/features/sessions/transcript-context.js");
const { StepGroup } = await import("../src/features/sessions/transcript-rows.js");
const { makeI18n } = await import("./render.js");
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
const { ja } = await import("../src/i18n/ja.js");

type TranscriptItem = import("../src/features/sessions/session-feed-state.js").TranscriptItem;
type TranscriptWindow = import("../src/features/sessions/session-feed-state.js").TranscriptWindow;
type FeedPoolDeps = import("../src/features/sessions/session-feed-pool.js").FeedPoolDeps;
type FeedSocket = import("../src/features/sessions/session-feed-pool.js").FeedSocket;
type SessionSearch = import("../src/features/sessions/session-search-view.js").SessionSearch;

function makeItems(count: number): TranscriptItem[] {
  return Array.from({ length: count }, (_, i) => transcriptItem({ text: `msg-${i}` }));
}

class FakeSocket implements FeedSocket {
  readyState = 0;
  readonly sent: string[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  send(data: string): void {
    this.sent.push(data);
  }
  close(): void {
    if (this.readyState === 3) return;
    this.readyState = 3;
    this.onclose?.({});
  }
  open(): void {
    this.readyState = 1;
    this.onopen?.({});
  }
  frame(data: Record<string, unknown>): void {
    this.onmessage?.({ data: JSON.stringify(data) });
  }
}

function makeServer(total: number, options?: { legacyIgnoreFrom?: boolean }) {
  const all = makeItems(total);
  const asked: Array<{ before: number; from?: number; fp?: string }> = [];
  const fetchHistory: FeedPoolDeps["fetchHistory"] = async (_source, _id, query) => {
    asked.push({ before: query.before, from: query.from, fp: query.fp });
    const end = Math.min(all.length, query.before);
    const start = options?.legacyIgnoreFrom
      ? Math.max(0, end - 200)
      : query.from !== undefined
        ? Math.max(0, Math.min(query.from, end - 200))
        : Math.max(0, end - 200);
    return {
      status: 200,
      page: {
        sig: `sig@${all.length}`,
        items: all.slice(start, end),
        startIndex: start,
        endIndex: end,
        totalItems: all.length,
        hasMoreBefore: start > 0,
        startFp: `start@${start}`,
      },
    };
  };
  const snapshot = (windowSize = 200) => {
    const start = Math.max(0, all.length - windowSize);
    return {
      type: "snapshot",
      summary: {
        source: "claude",
        id: "win-1",
        title: "Window Test",
        cwd: "/tmp/test",
        status: "idle",
        scope: "owned",
        updatedAt: 1_700_000_000_000,
        sizeBytes: 1024,
      },
      sig: `sig@${all.length}`,
      items: all.slice(start),
      startIndex: start,
      endIndex: all.length,
      totalItems: all.length,
      omittedItems: start,
      hasMoreBefore: start > 0,
      prefixFp: `pfx@${all.length}`,
      startFp: `start@${start}`,
    };
  };
  return { all, asked, fetchHistory, snapshot };
}

async function openPool(
  t: TestContext,
  deps: Partial<FeedPoolDeps> = {},
  pinnedRef: { current: boolean } = { current: false },
  anchorRef?: { current: number | null },
) {
  const sockets: FakeSocket[] = [];
  const pool = createSessionFeedPool({
    socketUrl: async (path) => `ws://test${path}`,
    openSocket: () => {
      const ws = new FakeSocket();
      sockets.push(ws);
      return ws;
    },
    noteFailure: () => {},
    fetchHistory: async () => ({ status: 500 }),
    fetchState: async () => null,
    ...deps,
  });
  const feed = pool.feed("claude", "win-1");
  const release = pool.acquire(feed, pinnedRef, anchorRef);
  t.after(() => {
    release();
    pool.dispose();
  });
  await Promise.resolve();
  return { sockets, feed, pool };
}

test("state constants and bidirectional trim hysteresis enforce 600 cap / 800 threshold / 100 page", () => {
  assert.equal(LIVE_WINDOW_CAP, 600);
  assert.equal(LIVE_WINDOW_SLACK, 200);
  assert.equal(WINDOW_PAGE_SIZE, 100);
  assert.equal(JUMP_WINDOW_BEFORE, 200);
  assert.equal(JUMP_WINDOW_AFTER, 400);

  const items800 = makeItems(800);
  const atThreshold: TranscriptWindow = {
    sig: "v1",
    items: items800,
    startIndex: 200,
    endIndex: 1000,
    totalItems: 2000,
    hasMoreBefore: true,
    hasMoreAfter: true,
    prefixFp: "pfx",
    startFp: "s@200",
  };
  assert.strictEqual(trimWindowTail(atThreshold), atThreshold, "800 items stays untouched");
  assert.strictEqual(trimLiveWindow(atThreshold), atThreshold, "800 items stays untouched");

  const items801 = makeItems(801);
  const over: TranscriptWindow = {
    ...atThreshold,
    items: items801,
    endIndex: 1001,
  };
  const tailTrimmed = trimWindowTail(over);
  assert.equal(tailTrimmed.items.length, 600);
  assert.equal(tailTrimmed.startIndex, 200);
  assert.equal(tailTrimmed.endIndex, 800);
  assert.equal(tailTrimmed.startFp, "s@200");
  assert.equal(tailTrimmed.prefixFp, null, "tail trim clears prefixFp");
  assert.equal(windowHasMoreAfter(tailTrimmed), true);

  const appended = appendHistoryPage(tailTrimmed, {
    sig: "v1",
    items: makeItems(200).map((_, i) => transcriptItem({ text: `msg-${750 + i}` })),
    startIndex: 750,
    endIndex: 950,
    totalItems: 2000,
    hasMoreBefore: true,
  });
  assert.equal(appended.startIndex, 200);
  assert.equal(appended.endIndex, 950);
  assert.equal(appended.items.length, 750, "overlapping prefix is sliced off cleanly");

  const replaced = replaceWindowFromHistory(tailTrimmed, {
    sig: "v2",
    items: makeItems(600),
    startIndex: 100,
    endIndex: 700,
    totalItems: 2000,
    hasMoreBefore: true,
  });
  assert.equal(replaced.startIndex, 100);
  assert.equal(replaced.endIndex, 700);
  assert.equal(replaced.hasMoreBefore, true);
  assert.equal(windowHasMoreAfter(replaced), true);
});

test("upward scroll trims tail at >800 back to 600, detached deltas track unread, and downward scroll resyncs at tail", async (t) => {
  const server = makeServer(2000);
  const persisted: Array<{ key: string; startIndex: number; endIndex: number }> = [];
  const { sockets, feed } = await openPool(t, {
    fetchHistory: server.fetchHistory,
    persist: {
      load: async () => null,
      has: () => false,
      save: (key, data) => persisted.push({ key, startIndex: data.startIndex, endIndex: data.endIndex }),
    },
  });
  const ws = sockets[0]!;
  ws.open();
  ws.frame(server.snapshot(200)); // [1800..2000)

  // Load 6 upward pages of 100 -> [1200..2000) = 800 items (not yet trimmed).
  for (let i = 0; i < 6; i++) await feed.loadEarlier();
  let data = feed.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, data.items.length], [1200, 2000, 800]);
  assert.equal(windowHasMoreAfter(data), false);

  // 7th upward page crosses 800 (900 items) -> tail trimmed back to 600: [1100..1700).
  await feed.loadEarlier();
  data = feed.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, data.items.length], [1100, 1700, 600]);
  assert.equal(windowHasMoreAfter(data), true);

  // Live delta arrives at tail while reading older history: advances totalItems without resyncing.
  const sentBeforeDelta = ws.sent.length;
  server.all.push(transcriptItem({ text: "msg-2000" }), transcriptItem({ text: "msg-2001" }));
  ws.frame({
    type: "delta",
    sig: `sig@${server.all.length}`,
    fromIndex: 2000,
    totalItems: 2002,
    items: server.all.slice(2000),
    prefixFp: "pfx@2002",
  });
  data = feed.getView().data!;
  assert.equal(ws.sent.length, sentBeforeDelta, "detached window must not request resync on tail deltas");
  assert.deepEqual([data.startIndex, data.endIndex, data.totalItems], [1100, 1700, 2002]);

  // Unread counter tracks totalItems even when endIndex is trimmed back.
  let cursor = trackUnread(NO_UNREAD, 2000, false);
  cursor = trackUnread(cursor, data.totalItems, false);
  assert.equal(cursor.count, 2);
  assert.equal(showJumpToBottom(false, { scrollTop: 900, scrollHeight: 900, clientHeight: 500 }, null, true), true);

  // Detached slice must NOT overwrite device persistence.
  const savedBeforeDetached = persisted.length;
  feed.getView(); // state is already persisted on patch if allowed
  assert.equal(persisted.length, savedBeforeDetached);

  // Scroll downward with loadLater: 1700->1800->1900 (800 items)->2000 (head trimmed: 1400..2000)->2002 (caught up!).
  await feed.loadLater();
  assert.deepEqual([feed.getView().data!.startIndex, feed.getView().data!.endIndex], [1100, 1800]);
  await feed.loadLater();
  assert.deepEqual([feed.getView().data!.startIndex, feed.getView().data!.endIndex], [1100, 1900]);
  await feed.loadLater();
  data = feed.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, data.items.length], [1400, 2000, 600], "head trimmed back to 600");
  assert.equal(windowHasMoreAfter(data), true);

  await feed.loadLater();
  data = feed.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex], [1400, 2002]);
  assert.equal(windowHasMoreAfter(data), false);
  assert.equal(
    ws.sent.some((raw) => JSON.parse(raw).type === "resync"),
    true,
    "reaching totalItems triggers automatic tail resync",
  );

  // Server answers resync with a 60-item reset tail: pool splices it cleanly without losing [1400..1942).
  ws.frame({
    type: "reset",
    sig: `sig@${server.all.length}`,
    items: server.all.slice(1942),
    startIndex: 1942,
    endIndex: 2002,
    totalItems: 2002,
    hasMoreBefore: true,
    prefixFp: "pfx@2002",
  });
  data = feed.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, data.prefixFp], [1400, 2002, "pfx@2002"]);
});

test("jumpToWindow fetches [target-200, target+400] and falls back cleanly on older servers ignoring from", async (t) => {
  const modern = makeServer(5000);
  const { sockets: s1, feed: f1 } = await openPool(t, { fetchHistory: modern.fetchHistory });
  s1[0]!.open();
  s1[0]!.frame(modern.snapshot(200)); // [4800..5000)

  await f1.jumpToWindow(500);
  let data = f1.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, data.items.length], [300, 900, 600]);
  assert.equal(data.items[500 - data.startIndex]!.text, "msg-500");
  assert.equal(windowHasMoreAfter(data), true);

  // Jumping forward to a later out-of-window target also replaces directly.
  await f1.jumpToWindow(2500);
  data = f1.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, data.items.length], [2300, 2900, 600]);
  assert.equal(data.items[2500 - data.startIndex]!.text, "msg-2500");

  // Jump back to tail via jumpToTail sends resync and lands at live tail.
  await f1.jumpToTail();
  assert.equal(
    s1[0]!.sent.some((raw) => JSON.parse(raw).type === "resync"),
    true,
  );
  s1[0]!.frame({
    type: "reset",
    sig: `sig@${modern.all.length}`,
    items: modern.all.slice(4940),
    startIndex: 4940,
    endIndex: 5000,
    totalItems: 5000,
    hasMoreBefore: true,
    prefixFp: "pfx@5000",
  });
  data = f1.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, windowHasMoreAfter(data)], [4940, 5000, false]);

  // Older server that ignores `from` and always returns 200 items ending at `before`:
  const legacy = makeServer(5000, { legacyIgnoreFrom: true });
  const { sockets: s2, feed: f2 } = await openPool(t, { fetchHistory: legacy.fetchHistory });
  s2[0]!.open();
  s2[0]!.frame(legacy.snapshot(200));
  await f2.jumpToWindow(500);
  const legacyData = f2.getView().data!;
  assert.ok(500 >= legacyData.startIndex && 500 < legacyData.endIndex, "fallback page contains target 500");
  assert.equal(legacyData.items[500 - legacyData.startIndex]!.text, "msg-500");
});

test("pinned live streaming trims head at 600/800 hysteresis while keeping tail live", async (t) => {
  const pinnedRef = { current: true };
  const server = makeServer(780);
  const { sockets, feed } = await openPool(t, { fetchHistory: server.fetchHistory }, pinnedRef);
  const ws = sockets[0]!;
  ws.open();
  ws.frame(server.snapshot(780));
  assert.equal(feed.getView().data!.items.length, 780);

  // Push 20 items -> 800 (threshold, no trim yet).
  const batch1 = Array.from({ length: 20 }, (_, i) => transcriptItem({ text: `live-${i}` }));
  ws.frame({ type: "delta", sig: "sig@800", fromIndex: 780, totalItems: 800, items: batch1, prefixFp: "pfx@800" });
  assert.equal(feed.getView().data!.items.length, 800);

  // Push 1 more item -> 801 -> head trimmed back to 600, tail still pinned.
  ws.frame({
    type: "delta",
    sig: "sig@801",
    fromIndex: 800,
    totalItems: 801,
    items: [transcriptItem({ text: "live-newest" })],
    prefixFp: "pfx@801",
  });
  const data = feed.getView().data!;
  assert.equal(data.items.length, 600);
  assert.equal(data.startIndex, 201);
  assert.equal(data.endIndex, 801);
  assert.equal(data.items.at(-1)!.text, "live-newest");
  assert.equal(windowHasMoreAfter(data), false);
});

test("saved scroll position persists on the feed and resets on window replacement", async (t) => {
  const server = makeServer(1000);
  const { sockets, feed } = await openPool(t, { fetchHistory: server.fetchHistory });
  sockets[0]!.open();
  sockets[0]!.frame(server.snapshot(200));

  feed.saveScroll({ scrollTop: 420, stickToBottom: false, startIndex: 800, endIndex: 1000 });
  assert.deepEqual(feed.getSavedScroll(), {
    scrollTop: 420,
    stickToBottom: false,
    startIndex: 800,
    endIndex: 1000,
  });

  await feed.jumpToWindow(200);
  assert.equal(feed.getSavedScroll(), null, "jump clears stale scroll position");
});

test("element-based anchor compensation handles simultaneous prepend+tail-trim and append+head-trim", () => {
  const scroller = domWindow.document.createElement("div");
  const rows = domWindow.document.createElement("div");
  scroller.appendChild(rows);
  Object.defineProperty(scroller, "clientHeight", { value: 400, configurable: true });
  scroller.getBoundingClientRect = () =>
    ({ top: 100, bottom: 500, left: 0, right: 600, width: 600, height: 400, x: 0, y: 100 }) as DOMRect;

  // Build rows 200..204, with row 201 visible at offsetTop = 60.
  const makeRow = (index: number, top: number) => {
    const el = domWindow.document.createElement("div");
    el.setAttribute("data-ti", String(index));
    el.getBoundingClientRect = () =>
      ({ top, bottom: top + 50, left: 0, right: 600, width: 600, height: 50, x: 0, y: top }) as DOMRect;
    return el;
  };
  for (let i = 0; i < 5; i++) rows.appendChild(makeRow(200 + i, 110 + i * 50));

  const topAnchor = captureViewportAnchor(scroller, rows, "top", { startIndex: 200, endIndex: 205 });
  assert.equal(topAnchor.index, 201, "prefers first non-boundary visible row");
  assert.equal(topAnchor.offsetTop, 60);

  // Simulate prepend pushing row 201 down by 5000px while tail rows are removed:
  rows.innerHTML = "";
  rows.appendChild(makeRow(201, 5160));
  assert.equal(anchorScrollDelta(scroller, rows, topAnchor), 5000);

  // Simulate downward append + head trim: row 203 anchored near bottom moves up by 3000px.
  rows.innerHTML = "";
  for (let i = 0; i < 5; i++) rows.appendChild(makeRow(200 + i, 260 + i * 50));
  const bottomAnchor = captureViewportAnchor(scroller, rows, "bottom", { startIndex: 200, endIndex: 205 });
  assert.equal(bottomAnchor.index, 203, "prefers last non-boundary visible row");
  rows.innerHTML = "";
  rows.appendChild(makeRow(203, 260 + 3 * 50 - 3000));
  assert.equal(anchorScrollDelta(scroller, rows, bottomAnchor), -3000);
});

test("useSessionSearch jumps out of window in both directions via jumpToWindow and expands lazy StepGroup", async (t) => {
  const all = makeItems(2000);
  // Place a collapsed tool-call match at index 50 and a later match at index 1950.
  all[50] = transcriptItem({ kind: "tool_use", toolName: "Bash", toolUseId: "c-50", text: "echo needle-early" });
  all[51] = transcriptItem({ kind: "tool_result", resultOf: "c-50", text: "needle-early output" });
  all[1950] = transcriptItem({ text: "needle-late message" });

  searchAnswer = (url) => {
    if (url.includes("needle-early")) {
      return { matches: [{ index: 51, field: "text", snippet: "needle-early", ranges: [[0, 12]] }], total: 1, truncated: false };
    }
    return { matches: [{ index: 1950, field: "text", snippet: "needle-late", ranges: [[0, 11]] }], total: 1, truncated: false };
  };

  // Start at tail [1800..2000).
  const jumpCalls: number[] = [];
  let win: TranscriptWindow = {
    sig: "v1",
    items: all.slice(1800, 2000),
    startIndex: 1800,
    endIndex: 2000,
    totalItems: 2000,
    hasMoreBefore: true,
    hasMoreAfter: false,
    prefixFp: "pfx",
    startFp: "s@1800",
  };
  let rerender: () => void = () => {};
  let latestSearch!: SessionSearch;
  const scrollRef = React.createRef<HTMLDivElement>();
  const rowsRef = React.createRef<HTMLDivElement>();

  function Harness() {
    const [, setTick] = React.useState(0);
    rerender = () => setTick((n) => n + 1);
    const pairing = React.useMemo(() => pairToolResults(win.items), [win.items]);
    const search = useSessionSearch({
      source: "claude",
      id: "s-jump",
      window: win,
      isLoadingEarlier: false,
      isResyncing: false,
      historyError: null,
      loadEarlier: () => null,
      jumpToWindow: (target) => {
        jumpCalls.push(target);
        const start = Math.max(0, target - JUMP_WINDOW_BEFORE);
        const end = Math.min(all.length, target + JUMP_WINDOW_AFTER);
        win = {
          sig: "v1",
          items: all.slice(start, end),
          startIndex: start,
          endIndex: end,
          totalItems: all.length,
          hasMoreBefore: start > 0,
          hasMoreAfter: end < all.length,
          prefixFp: null,
          startFp: null,
        };
        return Promise.resolve().then(() => rerender());
      },
      scrollRef,
      rowsRef,
      unpin: () => {},
    });
    latestSearch = search;
    return (
      <div ref={scrollRef}>
        <PairingContext.Provider value={pairing}>
          <div ref={rowsRef}>
            {win.items.map((item, i) => {
              const abs = win.startIndex + i;
              if (abs === 50) {
                return <StepGroup key="g-50" items={[win.items[i]!, win.items[i + 1]!]} base={50} live={false} />;
              }
              if (abs === 51) return null;
              return (
                <div key={abs} data-ti={abs}>
                  {item.text}
                </div>
              );
            })}
          </div>
        </PairingContext.Provider>
      </div>
    );
  }

  const root = createRoot(container);
  t.after(() => act(() => root.unmount()));
  await act(async () => {
    root.render(
      <I18nextProvider i18n={makeI18n()}>
        <Harness />
      </I18nextProvider>,
    );
  });

  // Jump backward to collapsed tool result at index 51.
  let earlyOutcome = "";
  await act(async () => {
    latestSearch.jumpToItem(51, (o) => {
      earlyOutcome = o;
    });
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.deepEqual(jumpCalls, [51]);
  assert.equal(win.startIndex, 0);
  assert.equal(win.endIndex, 451);
  assert.equal(earlyOutcome, "landed");
  const details = rowsRef.current!.querySelector("details");
  assert.equal(details?.open, true, "lazy StepGroup opened to reveal matched tool output");

  // Plan forward jump while detached (`hasMoreAfter === true`): planPageIn asks to load rather than "ahead".
  const plan = planPageIn({ target: 1950, window: win, loading: false, pagesLoaded: 0, budget: 10 });
  assert.equal(plan.kind, "load");

  // Jump forward to index 1950 from detached window [0..451).
  let lateOutcome = "";
  await act(async () => {
    latestSearch.jumpToItem(1950, (o) => {
      lateOutcome = o;
    });
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.deepEqual(jumpCalls, [51, 1950]);
  assert.equal(win.startIndex, 1750);
  assert.equal(win.endIndex, 2000);
  assert.equal(lateOutcome, "landed");
});

test("boundary notice and newer-history translations exist in zh-CN, zh-TW, and ja", () => {
  const keys = [
    "load newer history",
    "loading newer history…",
    "retry loading newer history",
    "Showing {{shown}} of {{total}} items — press {{shortcut}} to search the full session",
    "Showing {{shown}} of {{total}} items — use search for the full session",
  ] as const;
  for (const [locale, table] of [
    ["zh-CN", zhCN],
    ["zh-TW", zhTW],
    ["ja", ja],
  ] as const) {
    for (const key of keys) {
      const value = (table as Record<string, string>)[key];
      assert.ok(typeof value === "string" && value.length > 0, `${locale} missing translation for "${key}"`);
    }
    const desktopNotice = (table as Record<string, string>)[keys[3]]!;
    assert.ok(
      desktopNotice.includes("{{shown}}") && desktopNotice.includes("{{total}}") && desktopNotice.includes("{{shortcut}}"),
      `${locale} desktop notice must keep all interpolation placeholders`,
    );
    const touchNotice = (table as Record<string, string>)[keys[4]]!;
    assert.ok(
      touchNotice.includes("{{shown}}") && touchNotice.includes("{{total}}") && !touchNotice.includes("{{shortcut}}"),
      `${locale} touch notice must interpolate shown/total without keyboard shortcut`,
    );
  }
});

test("out-of-order history responses are ignored when superseded by jumpToWindow", async (t) => {
  const all = makeItems(2000);
  let resolveSlowEarlier!: (res: { status: number; page?: unknown }) => void;
  let call = 0;
  const { sockets, feed } = await openPool(t, {
    fetchHistory: async (_source, _id, query) => {
      call++;
      if (call === 1) {
        return await new Promise((resolve) => {
          resolveSlowEarlier = resolve as typeof resolveSlowEarlier;
        });
      }
      const end = Math.min(all.length, query.before);
      const start = query.from !== undefined ? Math.max(0, Math.min(query.from, end - 200)) : Math.max(0, end - 200);
      return {
        status: 200,
        page: {
          sig: `sig@${all.length}`,
          items: all.slice(start, end),
          startIndex: start,
          endIndex: end,
          totalItems: all.length,
          hasMoreBefore: start > 0,
          startFp: `start@${start}`,
        },
      };
    },
  });
  sockets[0]!.open();
  sockets[0]!.frame({
    type: "snapshot",
    summary: { source: "claude", id: "win-1", title: "OOO", cwd: "/tmp", status: "idle", scope: "owned", updatedAt: 1, sizeBytes: 1 },
    sig: `sig@${all.length}`,
    items: all.slice(1800),
    startIndex: 1800,
    endIndex: 2000,
    totalItems: 2000,
    omittedItems: 1800,
    hasMoreBefore: true,
    prefixFp: "pfx@2000",
    startFp: "start@1800",
  });

  // Start slow loadEarlier, then supersede it with jumpToWindow(300).
  const slowLoad = feed.loadEarlier();
  await Promise.resolve();
  await feed.jumpToWindow(300);
  assert.deepEqual([feed.getView().data!.startIndex, feed.getView().data!.endIndex], [100, 700]);

  // Late response from the superseded loadEarlier resolves afterwards and must be dropped.
  resolveSlowEarlier({
    status: 200,
    page: {
      sig: `sig@${all.length}`,
      items: all.slice(1600, 1800),
      startIndex: 1600,
      endIndex: 1800,
      totalItems: 2000,
      hasMoreBefore: true,
      startFp: "start@1600",
    },
  });
  await slowLoad;
  assert.deepEqual([feed.getView().data!.startIndex, feed.getView().data!.endIndex], [100, 700]);
});

test("legacy server returning overlapping pages on loadLater slices overlap cleanly with no duplicates", async (t) => {
  const all = makeItems(2000);
  const { sockets, feed } = await openPool(t, {
    fetchHistory: async (_source, _id, query) => {
      // Legacy server ignores `from` and returns 200 items ending at `before`
      // (100 overlap with current window + 100 new items when `before = endIndex + 100`,
      // or 200 new items when `before = endIndex + 200`; simulate partial 150-item overlap!).
      const end = Math.min(all.length, query.before);
      const start = Math.max(0, end - 300);
      return {
        status: 200,
        page: {
          sig: `sig@${all.length}`,
          items: all.slice(start, end),
          startIndex: start,
          endIndex: end,
          totalItems: all.length,
          hasMoreBefore: start > 0,
        },
      };
    },
  });
  sockets[0]!.open();
  sockets[0]!.frame({
    type: "snapshot",
    summary: { source: "claude", id: "win-1", title: "LegacyLater", cwd: "/tmp", status: "idle", scope: "owned", updatedAt: 1, sizeBytes: 1 },
    sig: `sig@${all.length}`,
    items: all.slice(1800),
    startIndex: 1800,
    endIndex: 2000,
    totalItems: 2000,
    omittedItems: 1800,
    hasMoreBefore: true,
    prefixFp: "pfx@2000",
    startFp: "start@1800",
  });
  await feed.jumpToWindow(500);
  const before = feed.getView().data!;
  assert.deepEqual([before.startIndex, before.endIndex], [300, 600]);

  // loadLater asks before=800; legacy server returns [500..800) (100 overlap with [300..600) + 200 new).
  await feed.loadLater();
  const after1 = feed.getView().data!;
  assert.deepEqual([after1.startIndex, after1.endIndex, after1.items.length], [300, 700, 400]);
  assert.equal(after1.items[after1.items.length - 1]!.text, "msg-699");
  assert.equal(after1.items[600 - after1.startIndex]!.text, "msg-600");
});

test("detached transcript rewrite (sig change) invalidates laterBuffer and forces fresh fetch", async (t) => {
  const server = makeServer(2000);
  const { sockets, feed } = await openPool(t, { fetchHistory: server.fetchHistory });
  const ws = sockets[0]!;
  ws.open();
  ws.frame(server.snapshot(200));

  await feed.jumpToWindow(500); // [300..900)
  // First loadLater fetches 200 items [900..1100), commits [900..1000), buffers [1000..1100).
  const reqsBefore = server.asked.length;
  await feed.loadLater();
  assert.equal(server.asked.length, reqsBefore + 1);
  assert.equal(feed.getView().data!.endIndex, 1000);

  // Rewrite happens on server while detached: sig changes and item 1005 text changes.
  server.all[1005] = transcriptItem({ text: "rewritten-1005" });
  ws.frame({
    type: "delta",
    sig: "sig@rewritten",
    fromIndex: 1995,
    totalItems: 2005,
    items: makeItems(10),
    prefixFp: "pfx@rewritten",
  });

  // Next loadLater must NOT serve the stale buffered items; it must fetch fresh from server!
  await feed.loadLater();
  assert.equal(server.asked.length, reqsBefore + 2, "rewrite invalidated laterBuffer and forced re-fetch");
  const data = feed.getView().data!;
  assert.equal(data.items[1005 - data.startIndex]!.text, "rewritten-1005");
});

test("unpinned reader attached to tail enforces 600/800 cap on live deltas (tail trim when parked up, head trim when near tail)", async (t) => {
  // Case A: unpinned reader parked earlier in window (anchor 150 < end-600 = 201) -> trims tail, detaches cleanly.
  const pinnedA = { current: false };
  const anchorA = { current: 150 as number | null };
  const serverA = makeServer(800);
  const { sockets: sA, feed: fA } = await openPool(t, { fetchHistory: serverA.fetchHistory }, pinnedA, anchorA);
  sA[0]!.open();
  sA[0]!.frame(serverA.snapshot(800)); // [0..800)
  sA[0]!.frame({
    type: "delta",
    sig: "sig@801",
    fromIndex: 800,
    totalItems: 801,
    items: [transcriptItem({ text: "live-800" })],
    prefixFp: "pfx@801",
  });
  const dataA = fA.getView().data!;
  assert.deepEqual([dataA.startIndex, dataA.endIndex, dataA.items.length, dataA.totalItems], [0, 600, 600, 801]);
  assert.equal(windowHasMoreAfter(dataA), true, "parked earlier reader detaches from tail instead of exceeding 800");

  // Case B: unpinned reader parked near tail (anchor >= startIndex + 600) -> trims head, stays on tail.
  const pinnedB = { current: false };
  const anchorB = { current: 750 as number | null };
  const serverB = makeServer(800);
  const { sockets: sB, feed: fB } = await openPool(t, { fetchHistory: serverB.fetchHistory }, pinnedB, anchorB);
  sB[0]!.open();
  sB[0]!.frame(serverB.snapshot(800)); // [0..800)
  sB[0]!.frame({
    type: "delta",
    sig: "sig@801",
    fromIndex: 800,
    totalItems: 801,
    items: [transcriptItem({ text: "live-800" })],
    prefixFp: "pfx@801",
  });
  const dataB = fB.getView().data!;
  assert.deepEqual([dataB.startIndex, dataB.endIndex, dataB.items.length, dataB.totalItems], [201, 801, 600, 801]);
  assert.equal(windowHasMoreAfter(dataB), false, "reader near tail trims head to stay attached to live tail");
});

test("anchor compensation handles collapsed data-ti-group boundary merges and mobile 390x844 geometry", () => {
  const scroller = domWindow.document.createElement("div");
  const rows = domWindow.document.createElement("div");
  scroller.appendChild(rows);
  Object.defineProperty(scroller, "clientHeight", { value: 700, configurable: true });
  scroller.getBoundingClientRect = () =>
    ({ top: 60, bottom: 760, left: 0, right: 390, width: 390, height: 700, x: 0, y: 60 }) as DOMRect;

  // Collapsed StepGroup at boundary index 500 (inner data-ti="500" has 0 height while <details> has 32px height).
  const group = domWindow.document.createElement("details");
  group.setAttribute("data-ti-group", "500");
  group.getBoundingClientRect = () =>
    ({ top: 90, bottom: 122, left: 0, right: 390, width: 390, height: 32, x: 0, y: 90 }) as DOMRect;
  const inner = domWindow.document.createElement("div");
  inner.setAttribute("data-ti", "500");
  inner.getBoundingClientRect = () =>
    ({ top: 0, bottom: 0, left: 0, right: 0, width: 0, height: 0, x: 0, y: 0 }) as DOMRect;
  group.appendChild(inner);
  rows.appendChild(group);

  const anchor = captureViewportAnchor(scroller, rows, "top", { startIndex: 500, endIndex: 510 });
  assert.equal(anchor.kind, "group");
  assert.equal(anchor.index, 500);
  assert.equal(anchor.offsetTop, 30);

  // After prepend, item 499 merges into the same StepGroup so data-ti-group becomes 499, while data-ti="500" stays inside.
  group.setAttribute("data-ti-group", "499");
  group.getBoundingClientRect = () =>
    ({ top: 3090, bottom: 3122, left: 0, right: 390, width: 390, height: 32, x: 0, y: 3090 }) as DOMRect;
  assert.equal(anchorScrollDelta(scroller, rows, anchor), 3000, "falls back through data-ti inside merged StepGroup");
});

test("tail-catchup reset splice exceeding 800 items trims head back to 600 and preserves fresh prefixFp", async (t) => {
  const server = makeServer(1990);
  const { sockets, feed } = await openPool(t, { fetchHistory: server.fetchHistory });
  const ws = sockets[0]!;
  ws.open();
  ws.frame(server.snapshot(200)); // [1790..1990)

  // Jump to [1200..1800) = 600 items, then loadLater twice -> [1200..1990) = 790 items (caught up -> sends resync).
  await feed.jumpToWindow(1400); // [1200..1800)
  await feed.loadLater(); // [1200..1900) = 700
  await feed.loadLater(); // [1200..1990) = 790 -> triggers tailCatchupResync!
  assert.equal(feed.getView().data!.items.length, 790);
  assert.equal(
    ws.sent.some((raw) => JSON.parse(raw).type === "resync"),
    true,
  );

  // While resync was in flight, 20 new items arrived (total 2010), so splice [1200..2010) = 810 > 800!
  for (let i = 1990; i < 2010; i++) server.all.push(transcriptItem({ text: `msg-${i}` }));
  ws.frame({
    type: "reset",
    sig: "sig@2010",
    items: server.all.slice(1950),
    startIndex: 1950,
    endIndex: 2010,
    totalItems: 2010,
    hasMoreBefore: true,
    prefixFp: "pfx@2010",
  });
  const data = feed.getView().data!;
  assert.deepEqual([data.startIndex, data.endIndex, data.items.length, data.prefixFp], [1410, 2010, 600, "pfx@2010"]);
  assert.equal(windowHasMoreAfter(data), false);
});

test("large batch delta uses endIndex - LIVE_WINDOW_CAP so an unpinned reader is never cut out of the surviving window", async (t) => {
  // 700-item window [0..700) grows in one batch to [0..1250).
  // `trimLiveWindow` would keep [650..1250). A reader parked at 620 is >= start+600 (600)
  // but < end-600 (650), so head-trimming would delete row 620; it MUST trim tail instead!
  const pinnedA = { current: false };
  const serverA = makeServer(700);
  const { sockets: sA, feed: fA } = await openPool(t, { fetchHistory: serverA.fetchHistory }, pinnedA, () => 620);
  sA[0]!.open();
  sA[0]!.frame(serverA.snapshot(700));
  sA[0]!.frame({
    type: "delta",
    sig: "sig@1250",
    fromIndex: 700,
    totalItems: 1250,
    items: makeItems(550),
    prefixFp: "pfx@1250",
  });
  const dataA = fA.getView().data!;
  assert.deepEqual([dataA.startIndex, dataA.endIndex, dataA.items.length], [0, 600, 600]);
  assert.equal(windowHasMoreAfter(dataA), true, "reader at 620 (< end-600=650) detaches instead of losing visible rows");

  // Reader at 680 (>= end-600=650) stays inside [650..1250), so head-trim preserves row 680.
  const pinnedB = { current: false };
  const serverB = makeServer(700);
  const { sockets: sB, feed: fB } = await openPool(t, { fetchHistory: serverB.fetchHistory }, pinnedB, () => 680);
  sB[0]!.open();
  sB[0]!.frame(serverB.snapshot(700));
  sB[0]!.frame({
    type: "delta",
    sig: "sig@1250",
    fromIndex: 700,
    totalItems: 1250,
    items: makeItems(550),
    prefixFp: "pfx@1250",
  });
  const dataB = fB.getView().data!;
  assert.deepEqual([dataB.startIndex, dataB.endIndex, dataB.items.length], [650, 1250, 600]);
  assert.equal(windowHasMoreAfter(dataB), false, "reader at 680 (>= end-600=650) head-trims cleanly");
});

test("captureViewportAnchor binary-searches an 800-row stack in O(log N) layout reads", () => {
  const scroller = domWindow.document.createElement("div");
  const rows = domWindow.document.createElement("div");
  scroller.appendChild(rows);
  Object.defineProperty(scroller, "clientHeight", { value: 800, configurable: true });
  scroller.getBoundingClientRect = () =>
    ({ top: 100, bottom: 900, left: 0, right: 600, width: 600, height: 800, x: 0, y: 100 }) as DOMRect;

  // 800 rows of height 50px; viewport shows rows 760..776 (scrollTop = 760 * 50 = 38000).
  const scrollTop = 760 * 50;
  let rectReads = 0;
  for (let i = 0; i < 800; i++) {
    const el = domWindow.document.createElement("div");
    el.setAttribute("data-ti", String(i));
    const top = 100 + i * 50 - scrollTop;
    el.getBoundingClientRect = () => {
      rectReads++;
      return { top, bottom: top + 50, left: 0, right: 600, width: 600, height: 50, x: 0, y: top } as DOMRect;
    };
    rows.appendChild(el);
  }

  const topAnchor = captureViewportAnchor(scroller, rows, "top", { startIndex: 0, endIndex: 800 });
  assert.equal(topAnchor.index, 760);
  assert.ok(rectReads <= 25, `top binary search should read O(log N) rects (read ${rectReads})`);

  rectReads = 0;
  const bottomAnchor = captureViewportAnchor(scroller, rows, "bottom", { startIndex: 0, endIndex: 800 });
  assert.equal(bottomAnchor.index, 775);
  assert.ok(rectReads <= 25, `bottom binary search should read O(log N) rects (read ${rectReads})`);
});
