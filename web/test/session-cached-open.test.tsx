// Cached-copy -> live-sync scroll discipline and SavedScroll invalidation:
// 1. While rendering a cached device copy (`connection === "cached"`),
//    `SessionDetail` withholds `POST /seen` and automatic `shouldTopUpHistory`
//    `/history` fetches; once live `delta` arrives, it re-pins to the live
//    bottom (even after a minor touch jitter), then reports seen as an arrival
//    so `GET /first-unread` still runs.
// 2. When a live `snapshot` replaces a cached copy whose visible anchor was
//    dropped (e.g. `prefixFp === null`), `SessionDetail` falls back to the
//    live bottom instead of stranding the viewport at the top of the snapshot.
// 3. When the reader deliberately browses far up into history during the
//    cached wait and live `delta` arrives, their scroll position stays put and
//    `POST /seen` is not sent.
// 4. `SavedScroll` is preserved across unchanged revisits, kept in `SessionFeed`
//    with its recorded `totalItems` so `SessionDetail` can detect background
//    growth (including detached-from-tail slices that need `jumpToTail()`), and
//    discarded on view restore when new items arrived while away.
//
// `import * as React` because `web/test` sits outside `tsconfig.json` `include`,
// so `tsx` compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { JsonFakeSocket as FakeSocket } from "./fake-socket.js";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";
import { createMemoryIndexedDB } from "./playwright/memory-idb.js";

const { container, createRoot, QueryClient, QueryClientProvider, router, MachineProvider, registry } = await bootLiveTest({
  act: true,
  visible: true,
  resizeObserver: true,
});
Object.defineProperty(globalThis, "indexedDB", {
  configurable: true,
  enumerable: true,
  writable: true,
  value: createMemoryIndexedDB({ kv: {} }),
});
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { forgetAuthStatus } = await import("../src/lib/auth.js");
const { cacheSet } = await import("../src/lib/local-cache.js");
const { COPY_SCHEMA, feedCopyKey } = await import("../src/features/sessions/feed-copy.js");
const { resetKnownFeedIndexes } = await import("../src/features/sessions/feed-persist.js");
const { SessionDetail } = await import("../src/features/sessions/session-detail.js");
const { createSessionFeedPool } = await import("../src/features/sessions/session-feed-pool.js");
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
type Transport = import("../src/lib/transport/types.js").Transport;
type AppShell = import("../src/lib/machines/runtime.js").AppShell;
type MachineInfo = import("../src/lib/machines/runtime.js").MachineInfo;

function makeItem(index: number, timestamp = "2026-11-08T08:00:00Z") {
  return {
    role: "assistant" as const,
    kind: "text" as const,
    text: `Synthetic message #${index}`,
    detail: null,
    isError: false,
    meta: null,
    question: null,
    timestamp,
    toolName: null,
    truncated: false,
  };
}

function makeRow(id: string, updatedAt = "2026-11-08T10:00:00Z", unreadCount = 4) {
  return {
    source: "acp" as const,
    id,
    acpAgent: "demo-agent",
    title: "Cached open regression session",
    cwd: "/home/demo/work",
    filePath: `/home/demo/${id}.jsonl`,
    gitBranch: "main",
    repoKey: null,
    createdAt: "2026-11-08T00:00:00Z",
    updatedAt,
    sizeBytes: 4096,
    scope: "owned" as const,
    status: "idle" as const,
    activity: "idle" as const,
    attentionAt: null,
    unread: unreadCount > 0,
    unreadCount,
    resident: null,
  };
}

function setupScrollMetrics(scroller: HTMLElement, initial: { scrollHeight: number; clientHeight: number; scrollTop?: number }) {
  const state = {
    scrollHeight: initial.scrollHeight,
    clientHeight: initial.clientHeight,
    scrollTop: initial.scrollTop ?? 0,
  };
  Object.defineProperty(scroller, "scrollHeight", {
    configurable: true,
    get: () => state.scrollHeight,
  });
  Object.defineProperty(scroller, "clientHeight", {
    configurable: true,
    get: () => state.clientHeight,
  });
  Object.defineProperty(scroller, "scrollTop", {
    configurable: true,
    get: () => state.scrollTop,
    set: (v: number) => {
      const maxTop = Math.max(0, state.scrollHeight - state.clientHeight);
      state.scrollTop = Math.max(0, Math.min(Number(v), maxTop));
    },
  });
  return state;
}

interface MountedHarness {
  machine: string;
  sessionId: string;
  sockets: FakeSocket[];
  seenCalls: number[];
  firstUnreadCalls: string[];
  historyCalls: string[];
  setMounted: (mounted: boolean) => void;
  unmount: () => Promise<void>;
}

async function mountCachedSession(options: {
  machine: string;
  sessionId: string;
  copyStart: number;
  copyEnd: number;
  copyPrefixFp: string | null;
  liveTotal: number;
  searchMatches?: Array<{ index: number; role: "assistant" | "user"; kind: "text"; field: "text"; snippet: string; ranges: number[][] }>;
  onHistory?: (url: URL) => Promise<Response> | Response;
}): Promise<MountedHarness> {
  const { machine, sessionId, copyStart, copyEnd, copyPrefixFp, liveTotal, searchMatches, onHistory } = options;
  const sockets: FakeSocket[] = [];
  const seenCalls: number[] = [];
  const firstUnreadCalls: string[] = [];
  const historyCalls: string[] = [];

  const row = makeRow(sessionId);
  const copyItems = Array.from({ length: copyEnd - copyStart }, (_, i) => makeItem(copyStart + i));
  const copy = {
    started: true,
    startIndex: copyStart,
    endIndex: copyEnd,
    items: copyItems,
    fp: `fp-${copyEnd}`,
    prefixFp: copyPrefixFp,
  };

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "bubble", fontSize: "default", language: "en" });
      }
      if (url.pathname === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "cache" });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [], presets: [] });
      if (url.pathname === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === `/api/sessions/acp/${sessionId}/seen`) {
        seenCalls.push(Date.now());
        return Response.json({ accepted: true, previousReadAt: "2026-11-08T09:00:00Z" });
      }
      if (url.pathname === `/api/sessions/acp/${sessionId}/first-unread`) {
        firstUnreadCalls.push(url.search);
        return Response.json({ index: liveTotal - 4, count: 4 });
      }
      if (url.pathname === `/api/sessions/acp/${sessionId}/search`) {
        const matches = searchMatches ?? [];
        return Response.json({ matches, total: matches.length, truncated: false });
      }
      if (url.pathname === `/api/sessions/acp/${sessionId}/history`) {
        historyCalls.push(url.search);
        if (onHistory) return await onHistory(url);
        return Response.json({
          sig: `live:${liveTotal}`,
          items: Array.from({ length: 100 }, (_, i) => makeItem(Math.max(0, copyStart - 100) + i)),
          startIndex: Math.max(0, copyStart - 100),
          endIndex: copyStart,
          totalItems: liveTotal,
          hasMoreBefore: copyStart - 100 > 0,
        });
      }
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const s = new FakeSocket(url);
      sockets.push(s);
      return s;
    },
  };

  const info: MachineInfo = { key: machine, name: machine, state: "online", since: 0, canManage: true, live: "live" };
  const mirror = {
    row: (s: string, id: string) => (s === "acp" && id === sessionId ? row : undefined),
    sessionNow: (s: string, id: string) => (s === "acp" && id === sessionId ? { source: s, id, state: copy, seq: 1, freshestMs: 1 } : null),
    whenLoaded: async () => undefined,
    sessionHeld: async (s: string, id: string) => mirror.sessionNow(s, id),
  };
  const shell = {
    kind: "hub" as const,
    home: machine,
    machines: () => constantStore<readonly MachineInfo[]>([info]),
    machine: (key: string | null | undefined) => (key === machine ? { mirror, transport: { current: "live" } } : null),
    setMain: () => undefined,
  };

  registry.openMachine(machine, transport, {
    info: constantStore(info),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  registry.setShell("hub", machine);
  registry.setCurrentShell(shell as unknown as AppShell);
  localStorage.clear();

  let setMounted!: (mounted: boolean) => void;
  function DetailShell() {
    const [mounted, setMountedState] = React.useState(true);
    setMounted = setMountedState;
    return mounted ? <SessionDetail /> : <div data-list-view="">list</div>;
  }

  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: DetailShell });
  const listRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => <div data-list-view="">list</div> });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([detailRoute, listRoute]),
    history: router.createMemoryHistory({ initialEntries: [`/sessions/acp/${sessionId}`] }),
  });
  await routes.load();

  const page = createRoot(container as never);
  await React.act(async () => {
    page.render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <MachineProvider machine={machine}>
          <GlobalFeedProvider>
            <router.RouterProvider router={routes} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((r) => setTimeout(r, 30));
  });

  return {
    machine,
    sessionId,
    sockets,
    seenCalls,
    firstUnreadCalls,
    historyCalls,
    setMounted,
    unmount: async () => {
      await React.act(async () => page.unmount());
      registry.closeMachine(machine, { evenTheHome: true });
    },
  };
}

test("cached copy defers /seen and auto-top-up; cached->live delta re-pins after minor jitter and triggers arrival /seen", async (t) => {
  const h = await mountCachedSession({
    machine: "m-cached-delta",
    sessionId: "sess-cached-delta",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("cached transcript mounted", () => container.querySelector(".transcript-scroll") !== null);
  const scroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  const box = setupScrollMetrics(scroller, { scrollHeight: 1200, clientHeight: 600, scrollTop: 600 });

  // Wait past useReportSeen's 300ms debounce while still in connection === "cached".
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 400))));
  assert.equal(h.seenCalls.length, 0, "must not POST /seen while showing stale cached copy");
  assert.equal(h.historyCalls.length, 0, "must not auto-fetch /history while connection === 'cached'");

  // Establish baseline pinned bottom scrollTop before a small 12px touch jitter.
  await React.act(async () => {
    box.scrollTop = 600;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    box.scrollTop = 588;
    scroller.dispatchEvent(new window.Event("scroll"));
  });

  // Connect live mux socket and deliver live delta (1284..1350) + state.
  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("session sub sent", () => hub.sent.some((m) => m.type === "sub"));
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  box.scrollHeight = 7200;
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({
      sub,
      type: "delta",
      sig: "live:1350",
      fromIndex: 1284,
      items: Array.from({ length: 66 }, (_, i) => makeItem(1284 + i, "2026-11-08T09:30:00Z")),
      endIndex: 1350,
      totalItems: 1350,
      prefixFp: "fp-1347",
    });
    hub.frame({
      sub,
      type: "state",
      summary: makeRow(h.sessionId, "2026-11-08T10:00:00Z", 4),
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: 200_000,
      claudeRoot: null,
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });

  assert.equal(box.scrollTop, 6600, "cached->live delta must re-pin to live bottom after minor jitter");
  await until("POST /seen fired after live sync", () => h.seenCalls.length >= 1, 2000);
  await until("GET /first-unread triggered by arrival", () => h.firstUnreadCalls.length >= 1, 2000);
});

test("cached->live snapshot drops missing anchor and falls back cleanly to live bottom", async (t) => {
  const h = await mountCachedSession({
    machine: "m-cached-snap",
    sessionId: "sess-cached-snap",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: null,
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("cached transcript mounted", () => container.querySelector(".transcript-scroll") !== null);
  const scroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  const box = setupScrollMetrics(scroller, { scrollHeight: 1600, clientHeight: 600, scrollTop: 1000 });

  // Establish baseline pinned bottom, then deliberately scroll far up during cached wait.
  await React.act(async () => {
    box.scrollTop = 1000;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    box.scrollTop = 10;
    scroller.dispatchEvent(new window.Event("scroll"));
    await new Promise((r) => setTimeout(r, 200));
  });

  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("session sub sent", () => hub.sent.some((m) => m.type === "sub"));
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  // Live snapshot replaces [1187..1287) with [1250..1350), dropping the old anchor.
  box.scrollHeight = 6800;
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({
      sub,
      type: "snapshot",
      sig: "live:1350",
      summary: makeRow(h.sessionId, "2026-11-08T10:00:00Z", 4),
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: 200_000,
      claudeRoot: null,
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
      items: Array.from({ length: 100 }, (_, i) => makeItem(1250 + i, "2026-11-08T09:30:00Z")),
      startIndex: 1250,
      endIndex: 1350,
      totalItems: 1350,
      hasMoreBefore: true,
      omittedItems: 1250,
      prefixFp: "fp-1347",
      startFp: "sfp-1250",
    });
  });

  assert.equal(box.scrollTop, 6200, "snapshot losing old anchor must fall back to live bottom instead of scrollTop=10");
});

test("deliberate upward browse during cached wait stays put on live delta and does not POST /seen", async (t) => {
  const h = await mountCachedSession({
    machine: "m-cached-browse",
    sessionId: "sess-cached-browse",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("cached transcript mounted", () => container.querySelector(".transcript-scroll") !== null);
  const scroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  const box = setupScrollMetrics(scroller, { scrollHeight: 2000, clientHeight: 600, scrollTop: 1400 });

  // Establish baseline pinned bottom, then deliberately browse far up (bottomGap = 1100 > 300).
  await React.act(async () => {
    box.scrollTop = 1400;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    box.scrollTop = 300;
    scroller.dispatchEvent(new window.Event("scroll"));
  });

  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("session sub sent", () => hub.sent.some((m) => m.type === "sub"));
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  box.scrollHeight = 7200;
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({
      sub,
      type: "delta",
      sig: "live:1350",
      fromIndex: 1284,
      items: Array.from({ length: 66 }, (_, i) => makeItem(1284 + i, "2026-11-08T09:30:00Z")),
      endIndex: 1350,
      totalItems: 1350,
      prefixFp: "fp-1347",
    });
    await new Promise((r) => setTimeout(r, 400));
  });

  assert.equal(box.scrollTop, 300, "deliberate history reader must not be yanked down when live delta appends");
  assert.equal(h.seenCalls.length, 0, "scrolled-up history reader must not mark unread tail as seen");
});

test("SavedScroll restores on unchanged revisit and is discarded when new items arrive", async (t) => {
  // 1) Pool-level check: background delta advancing totalItems preserves
  // savedScroll (with its original totalItems) so SessionDetail can detect
  // `savedHasNewItems` on re-entry — including calling `jumpToTail()` when the
  // cached window is detached from the tail (`hasMoreAfter === true`).
  const poolSockets: FakeSocket[] = [];
  const pool = createSessionFeedPool({
    socketUrl: async (path) => `ws://test${path}`,
    openSocket: (url) => {
      const ws = new FakeSocket(url);
      poolSockets.push(ws);
      return ws;
    },
    noteFailure: () => {},
    fetchHistory: async () => ({ status: 500 }),
    fetchState: async () => null,
  });
  t.after(() => pool.dispose());

  const feed = pool.feed("acp", "bg-growth");
  const release = pool.acquire(feed, { current: false });
  await Promise.resolve();
  const ws = poolSockets[0]!;
  ws.open();
  ws.frame({
    type: "snapshot",
    sig: "s1",
    summary: makeRow("bg-growth"),
    items: Array.from({ length: 100 }, (_, i) => makeItem(1250 + i)),
    startIndex: 1250,
    endIndex: 1350,
    totalItems: 1350,
    hasMoreBefore: true,
    omittedItems: 1250,
    prefixFp: "fp-1347",
  });
  feed.saveScroll({ scrollTop: 320, stickToBottom: false, startIndex: 1250, endIndex: 1350, totalItems: 1350 });
  release();
  assert.ok(feed.getSavedScroll() !== null, "savedScroll stays while totalItems is unchanged");

  // Background delta appends 5 new items while nobody is viewing.
  ws.frame({
    type: "delta",
    sig: "s2",
    fromIndex: 1350,
    items: Array.from({ length: 5 }, (_, i) => makeItem(1350 + i)),
    endIndex: 1355,
    totalItems: 1355,
    prefixFp: "fp-1352",
  });
  assert.equal(
    feed.getSavedScroll()?.totalItems,
    1350,
    "feed retains SavedScroll with its recorded totalItems so the view can compare against grown totalItems",
  );
  assert.equal(feed.getView().data?.totalItems, 1355, "feed totalItems advances on background delta");

  // 2) View-level check: unpinned scrollTop is restored when returning to an
  // unchanged session, and discarded once new items arrive while away.
  const h = await mountCachedSession({
    machine: "m-saved-scroll",
    sessionId: "sess-saved-scroll",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("transcript mounted", () => container.querySelector(".transcript-scroll") !== null);
  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("sub sent", () => hub.sent.some((m) => m.type === "sub"));
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  let trackedScrollTop = 0;
  let trackedScrollHeight = 5000;
  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  Object.defineProperty(window.Element.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? 600 : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollHeight : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollTop : 0;
    },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        const maxTop = Math.max(0, trackedScrollHeight - 600);
        trackedScrollTop = Math.max(0, Math.min(Number(v), maxTop));
      }
    },
  });
  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
  });

  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({
      sub,
      type: "snapshot",
      sig: "live:1350",
      summary: makeRow(h.sessionId),
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: 200_000,
      claudeRoot: null,
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
      items: Array.from({ length: 100 }, (_, i) => makeItem(1250 + i)),
      startIndex: 1250,
      endIndex: 1350,
      totalItems: 1350,
      hasMoreBefore: true,
      omittedItems: 1250,
      prefixFp: "fp-1347",
    });
  });
  assert.equal(trackedScrollTop, 4400, "initial live snapshot pins to bottom");

  // Scroll up to 420 and unmount (saves SavedScroll at totalItems=1350).
  const firstScroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  await React.act(async () => {
    trackedScrollTop = 4400;
    firstScroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    trackedScrollTop = 420;
    firstScroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => h.setMounted(false));
  await until("list view mounted", () => container.querySelector("[data-list-view]") !== null);

  // Case A: unchanged totalItems=1350 -> restores saved scrollTop=420.
  trackedScrollTop = 0;
  await React.act(async () => h.setMounted(true));
  await until("reopened transcript", () => container.querySelector(".transcript-scroll") !== null);
  assert.equal(trackedScrollTop, 420, "unchanged session restores SavedScroll");

  // Case B: leave, deliver 12 new live items (totalItems 1350 -> 1362), and re-enter ->
  // stale SavedScroll must be discarded and view must pin to the newest bottom.
  await React.act(async () => h.setMounted(false));
  await until("list view again", () => container.querySelector("[data-list-view]") !== null);
  trackedScrollHeight = 6200;
  await React.act(async () => {
    hub.frame({
      sub,
      type: "delta",
      sig: "live:1362",
      fromIndex: 1350,
      items: Array.from({ length: 12 }, (_, i) => makeItem(1350 + i)),
      endIndex: 1362,
      totalItems: 1362,
      prefixFp: "fp-1359",
    });
  });
  trackedScrollTop = 0;
  await React.act(async () => h.setMounted(true));
  await until("reopened transcript after growth", () => container.querySelector(".transcript-scroll") !== null);
  assert.equal(trackedScrollTop, 5600, "re-entering grown session discards stale SavedScroll and opens at bottom");
});

test("detached-from-tail window restores SavedScroll when unchanged and jumps to live tail when new items arrive while away", async (t) => {
  let trackedScrollTop = 0;
  let trackedScrollHeight = 5000;
  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  Object.defineProperty(window.Element.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? 600 : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollHeight : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollTop : 0;
    },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        const maxTop = Math.max(0, trackedScrollHeight - 600);
        trackedScrollTop = Math.max(0, Math.min(Number(v), maxTop));
      }
    },
  });
  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
  });

  const h = await mountCachedSession({
    machine: "m-detached-reopen",
    sessionId: "sess-detached-reopen",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("transcript mounted", () => container.querySelector(".transcript-scroll") !== null);
  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("sub sent", () => hub.sent.some((m) => m.type === "sub"));
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  // Deliver a live window detached from the tail ([400..500) of 1350 -> hasMoreAfter === true),
  // matching the state after jumping to first-unread or an out-of-window search hit.
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({
      sub,
      type: "snapshot",
      sig: "live:1350",
      summary: makeRow(h.sessionId),
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: 200_000,
      claudeRoot: null,
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
      items: Array.from({ length: 100 }, (_, i) => makeItem(400 + i)),
      startIndex: 400,
      endIndex: 500,
      totalItems: 1350,
      hasMoreBefore: true,
      omittedItems: 400,
      prefixFp: null,
    });
  });

  // Scroll to 2420 inside the detached slice and leave the session.
  const firstScroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  await React.act(async () => {
    trackedScrollTop = 2420;
    firstScroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => h.setMounted(false));
  await until("list view mounted", () => container.querySelector("[data-list-view]") !== null);

  // Case A: Re-enter with NO new items -> restore saved offset 2420 without resyncing.
  const resyncBeforeA = hub.sent.filter((m) => m.type === "resync").length;
  trackedScrollTop = 0;
  await React.act(async () => h.setMounted(true));
  await until("reopened detached transcript", () => container.querySelector(".transcript-scroll") !== null);
  assert.equal(trackedScrollTop, 2420, "unchanged detached window should restore SavedScroll");
  assert.equal(
    hub.sent.filter((m) => m.type === "resync").length,
    resyncBeforeA,
    "unchanged detached window should not trigger jumpToTail resync",
  );

  // Case B: Leave again, deliver 5 new items while away (totalItems 1350 -> 1355),
  // then re-enter -> view must call jumpToTail() (resync) instead of stranding at scrollTop=0.
  await React.act(async () => h.setMounted(false));
  await until("list view mounted again", () => container.querySelector("[data-list-view]") !== null);

  await React.act(async () => {
    hub.frame({
      sub,
      type: "delta",
      sig: "live:1355",
      fromIndex: 1350,
      items: Array.from({ length: 5 }, (_, i) => makeItem(1350 + i)),
      endIndex: 1355,
      totalItems: 1355,
      prefixFp: "fp-1352",
    });
  });

  const resyncBeforeB = hub.sent.filter((m) => m.type === "resync").length;
  trackedScrollTop = 0;
  await React.act(async () => h.setMounted(true));
  await until("reopened transcript after detached growth", () => container.querySelector(".transcript-scroll") !== null);

  assert.equal(
    hub.sent.filter((m) => m.type === "resync").length,
    resyncBeforeB + 1,
    "re-entering detached window after new items arrived must invoke jumpToTail resync",
  );

  // Server answers resync with the live tail window [1255..1355) -> view pins to live bottom.
  trackedScrollHeight = 6200;
  await React.act(async () => {
    hub.frame({
      sub,
      type: "reset",
      sig: "live:1355",
      items: Array.from({ length: 100 }, (_, i) => makeItem(1255 + i)),
      startIndex: 1255,
      endIndex: 1355,
      totalItems: 1355,
      hasMoreBefore: true,
      omittedItems: 1255,
      prefixFp: "fp-1352",
    });
  });

  assert.equal(trackedScrollTop, 5600, "detached window jumpToTail reset must land at live bottom");
});

test("cached copy suppresses short-window auto-top-up and near-top scroll loadEarlier, while allowing deliberate history browse", async (t) => {
  let trackedScrollTop = 0;
  let trackedScrollHeight = 650;
  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  Object.defineProperty(window.Element.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? 600 : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollHeight : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollTop : 0;
    },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        const maxTop = Math.max(0, trackedScrollHeight - 600);
        trackedScrollTop = Math.max(0, Math.min(Number(v), maxTop));
      }
    },
  });
  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
  });

  // Short cached window (scrollHeight=650 <= clientHeight+80=680): shouldTopUpHistory
  // would trigger if not guarded by `connection !== "cached"`.
  const h = await mountCachedSession({
    machine: "m-cached-scroll-guard",
    sessionId: "sess-cached-scroll-guard",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("cached transcript mounted", () => container.querySelector(".transcript-scroll") !== null);
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 60))));
  assert.equal(h.historyCalls.length, 0, "short cached window must not auto-fetch /history via shouldTopUpHistory");

  // Grow above top-up slack (710 > 680) so only the scroll handler's `< 120` path
  // can trigger loadEarlier. Pin at bottom (scrollTop=110), then apply a 20px upward
  // touch jitter (scrollTop=90 < 120, bottomGap=20 <= 300 -> still openedForLatestRef=true).
  const scroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  trackedScrollHeight = 710;
  await React.act(async () => {
    trackedScrollTop = 110;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    trackedScrollTop = 90;
    scroller.dispatchEvent(new window.Event("scroll"));
    await new Promise((r) => setTimeout(r, 60));
  });
  assert.equal(
    h.historyCalls.length,
    0,
    "near-top jitter while connection === 'cached' and openedForLatestRef is true must not call loadEarlier",
  );

  // Deliberate far upward browse during cached wait (bottomGap=1360 > 300, scrollTop=40 < 120)
  // flips openedForLatestRef=false and DOES allow loadEarlier.
  trackedScrollHeight = 2000;
  await React.act(async () => {
    trackedScrollTop = 1400;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    trackedScrollTop = 40;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await until("deliberate cached browse loads earlier history", () => h.historyCalls.length === 1, 2000);
});

test("cached -> reconnecting -> live keeps /seen and top-up suppressed until live, then re-pins and reports /seen once", async (t) => {
  let trackedScrollTop = 0;
  let trackedScrollHeight = 650;
  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  Object.defineProperty(window.Element.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? 600 : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollHeight : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollTop : 0;
    },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        const maxTop = Math.max(0, trackedScrollHeight - 600);
        trackedScrollTop = Math.max(0, Math.min(Number(v), maxTop));
      }
    },
  });
  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
  });

  // Short cached window (650 <= 680) so any dropped top-up guard fires /history immediately.
  const h = await mountCachedSession({
    machine: "m-cached-reconnect",
    sessionId: "sess-cached-reconnect",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("cached transcript mounted", () => container.querySelector(".transcript-scroll") !== null);
  const scroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("initial sub sent", () => hub.sent.some((m) => m.type === "sub"));
  const sub1 = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  // Server sends `closed` while the device copy is still on screen: connection transitions
  // from "cached" to "reconnecting", while the displayed transcript is still the stale copy.
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({ sub: sub1, type: "closed" });
  });

  // Wait past useReportSeen's 300ms debounce while stuck in cached -> reconnecting.
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 400))));
  assert.equal(h.seenCalls.length, 0, "must not POST /seen during cached -> reconnecting");
  assert.equal(h.firstUnreadCalls.length, 0, "must not query /first-unread during cached -> reconnecting");
  assert.equal(h.historyCalls.length, 0, "must not auto-top-up /history during cached -> reconnecting");

  // Apply a minor 12px touch jitter during reconnecting (still openedForLatestRef=true).
  trackedScrollHeight = 1200;
  await React.act(async () => {
    trackedScrollTop = 600;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    trackedScrollTop = 588;
    scroller.dispatchEvent(new window.Event("scroll"));
  });

  // Feed retries after backoff and receives live delta + state -> must re-pin to live bottom
  // and send exactly 1 arrival POST /seen + 1 GET /first-unread.
  await until("retry sub sent", () => hub.sent.filter((m) => m.type === "sub").length >= 2, 3000);
  const subFrames = hub.sent.filter((m) => m.type === "sub");
  const sub2 = (subFrames[subFrames.length - 1]!.feeds as { sub: number }[])[0]!.sub;

  trackedScrollHeight = 7200;
  await React.act(async () => {
    hub.frame({
      sub: sub2,
      type: "delta",
      sig: "live:1350",
      fromIndex: 1284,
      items: Array.from({ length: 66 }, (_, i) => makeItem(1284 + i, "2026-11-08T09:30:00Z")),
      endIndex: 1350,
      totalItems: 1350,
      prefixFp: "fp-1347",
    });
    hub.frame({
      sub: sub2,
      type: "state",
      summary: makeRow(h.sessionId, "2026-11-08T10:00:00Z", 4),
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: 200_000,
      claudeRoot: null,
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });

  assert.equal(trackedScrollTop, 6600, "cached -> reconnecting -> live must re-pin to live bottom");
  await until("POST /seen fired after live sync", () => h.seenCalls.length >= 1, 2000);
  await until("GET /first-unread triggered on live arrival", () => h.firstUnreadCalls.length >= 1, 2000);
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 350))));
  assert.equal(h.seenCalls.length, 1, "POST /seen must fire exactly once after cached -> reconnecting -> live");
});

test("snapshot arriving during an active search jump does not fall back to bottom and lands on search target", async (t) => {
  let trackedScrollTop = 0;
  const trackedScrollHeight = 5000;
  const scrollWrites: number[] = [];
  let windowStartForLayout = 400;

  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  const origGetBCR = window.Element.prototype.getBoundingClientRect;
  const origRangeGetBCR = window.Range.prototype.getBoundingClientRect;

  Object.defineProperty(window.Element.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? 600 : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollHeight : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollTop : 0;
    },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        const maxTop = Math.max(0, trackedScrollHeight - 600);
        const clamped = Math.max(0, Math.min(Number(v), maxTop));
        trackedScrollTop = clamped;
        scrollWrites.push(clamped);
      }
    },
  });
  window.Element.prototype.getBoundingClientRect = function () {
    if (this.classList?.contains("transcript-scroll")) {
      return { top: 0, left: 0, right: 400, bottom: 600, width: 400, height: 600, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
    }
    const ti = this.getAttribute?.("data-ti");
    if (ti !== null && ti !== undefined) {
      const idx = Number(ti);
      const top = (idx - windowStartForLayout) * 50 - trackedScrollTop;
      return { top, left: 0, right: 400, bottom: top + 40, width: 400, height: 40, x: 0, y: top, toJSON: () => ({}) } as DOMRect;
    }
    return origGetBCR.call(this);
  };
  window.Range.prototype.getBoundingClientRect = () =>
    ({ top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;

  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
    window.Element.prototype.getBoundingClientRect = origGetBCR;
    window.Range.prototype.getBoundingClientRect = origRangeGetBCR;
  });

  let releaseHistory!: () => void;
  const historyGate = new Promise<void>((resolve) => {
    releaseHistory = resolve;
  });

  const h = await mountCachedSession({
    machine: "m-search-snap",
    sessionId: "sess-search-snap",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
    searchMatches: [
      {
        index: 1270,
        role: "assistant",
        kind: "text",
        field: "text",
        snippet: "Synthetic message #1270",
        ranges: [[0, 9]],
      },
    ],
    onHistory: async () => {
      await historyGate;
      return Response.json({
        sig: "live:1350",
        items: Array.from({ length: 100 }, (_, i) => makeItem(1250 + i)),
        startIndex: 1250,
        endIndex: 1350,
        totalItems: 1350,
        hasMoreBefore: true,
      });
    },
  });
  t.after(() => {
    releaseHistory();
    return h.unmount();
  });

  await until("transcript mounted", () => container.querySelector(".transcript-scroll") !== null);
  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("sub sent", () => hub.sent.some((m) => m.type === "sub"));
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  // Start on a detached older window [400..500) of 1350 (hasMoreAfter === true), scrolled to 1000.
  windowStartForLayout = 400;
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({
      sub,
      type: "snapshot",
      sig: "live:1350",
      summary: makeRow(h.sessionId),
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: 200_000,
      claudeRoot: null,
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
      items: Array.from({ length: 100 }, (_, i) => makeItem(400 + i)),
      startIndex: 400,
      endIndex: 500,
      totalItems: 1350,
      hasMoreBefore: true,
      omittedItems: 400,
      prefixFp: null,
    });
  });

  const scroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  await React.act(async () => {
    trackedScrollTop = 1000;
    scroller.dispatchEvent(new window.Event("scroll"));
  });

  // Open search bar and jump to match at index 1270 (outside [400..500), triggers jumpToWindow).
  const searchBtn = container.querySelector<HTMLButtonElement>('button[aria-label="search in this session"]')!;
  await React.act(async () => {
    searchBtn.click();
  });
  const input = container.querySelector<HTMLInputElement>("[data-session-search-input]")!;
  const valueSetter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  await React.act(async () => {
    valueSetter.call(input, "Synthetic");
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await React.act(async () => {
    input.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  });
  await until("jumpToWindow history request started", () => h.historyCalls.length >= 1, 2000);

  // While search.jumping === true, a live snapshot replaces [400..500) with [1250..1350)
  // (windowStart moved forward and old anchor is gone). The fallback must NOT yank to bottom (4400).
  scrollWrites.length = 0;
  windowStartForLayout = 1250;
  await React.act(async () => {
    hub.frame({
      sub,
      type: "snapshot",
      sig: "live:1350",
      summary: makeRow(h.sessionId),
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: 200_000,
      claudeRoot: null,
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
      items: Array.from({ length: 100 }, (_, i) => makeItem(1250 + i)),
      startIndex: 1250,
      endIndex: 1350,
      totalItems: 1350,
      hasMoreBefore: true,
      omittedItems: 1250,
      prefixFp: "fp-1347",
    });
  });

  assert.equal(
    scrollWrites.includes(4400),
    false,
    `snapshot during active search jump must not pull scrollTop to bottom (writes=${JSON.stringify(scrollWrites)})`,
  );
  assert.notEqual(trackedScrollTop, 4400, "scrollTop must not sit at bottom during active search jump");

  // Once the jump request finishes, jumpToWindow sends a tail-catchup `resync`
  // because the replacement slice reaches totalItems; answer it with `reset`
  // so `isResyncing` clears and search lands centered on target row #1270:
  // row offset = (1270 - 1250) * 50 = 1000, centered = 1000 - (600 - 40)/2 = 720.
  const resyncBefore = hub.sent.filter((m) => m.type === "resync").length;
  await React.act(async () => {
    releaseHistory();
    await new Promise((r) => setTimeout(r, 80));
  });
  if (hub.sent.filter((m) => m.type === "resync").length > resyncBefore) {
    await React.act(async () => {
      hub.frame({
        sub,
        type: "reset",
        sig: "live:1350",
        items: Array.from({ length: 100 }, (_, i) => makeItem(1250 + i)),
        startIndex: 1250,
        endIndex: 1350,
        totalItems: 1350,
        hasMoreBefore: true,
        omittedItems: 1250,
        prefixFp: "fp-1347",
      });
    });
  }
  await until("search jump landed on target #1270", () => trackedScrollTop === 720, 2000);

  // Subsequent live delta must keep the view parked on search target #1270, not pull to bottom.
  await React.act(async () => {
    hub.frame({
      sub,
      type: "delta",
      sig: "live:1352",
      fromIndex: 1350,
      items: [makeItem(1350), makeItem(1351)],
      endIndex: 1352,
      totalItems: 1352,
      prefixFp: "fp-1349",
    });
  });
  assert.equal(trackedScrollTop, 720, "view must remain parked on search target #1270 after live delta");
});

/**
 * Mount a session hydrated from a real local IndexedDB device copy (no `fromCopy: true`),
 * matching how `feed-persist.ts` persists and reloads live windows on a device.
 */
async function mountLocalDeviceCopySession(options: {
  sessionId: string;
  copyStart: number;
  copyEnd: number;
  copyPrefixFp: string | null;
  liveTotal: number;
  onHistory?: (url: URL) => Promise<Response> | Response;
}): Promise<MountedHarness> {
  const { sessionId, copyStart, copyEnd, copyPrefixFp, liveTotal, onHistory } = options;
  const sockets: FakeSocket[] = [];
  const seenCalls: number[] = [];
  const firstUnreadCalls: string[] = [];
  const historyCalls: string[] = [];
  const key = `acp/${sessionId}`;

  const row = makeRow(sessionId);
  const cachedFeedState: FeedState = {
    sig: `cached:${copyEnd}`,
    summary: { ...row, unread: false, unreadCount: 0 },
    injection: null,
    canSend: false,
    sendBlockReason: null,
    cliChoice: null,
    contextTokens: null,
    contextWindow: 200_000,
    claudeRoot: null,
    account: null,
    rotation: null,
    receipts: [],
    questions: [],
    permissions: [],
    notices: [],
    items: Array.from({ length: copyEnd - copyStart }, (_, i) => makeItem(copyStart + i)),
    startIndex: copyStart,
    endIndex: copyEnd,
    totalItems: copyEnd,
    hasMoreBefore: copyStart > 0,
    hasMoreAfter: false,
    omittedItems: copyStart,
    prefixFp: copyPrefixFp,
    startFp: `sfp-${copyStart}`,
  };

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/auth/status") {
        return Response.json({ authRequired: false, user: null, desktopApp: false });
      }
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "bubble", fontSize: "default", language: "en" });
      }
      if (url.pathname === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "cache" });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [], presets: [] });
      if (url.pathname === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === `/api/sessions/acp/${sessionId}/seen`) {
        seenCalls.push(Date.now());
        return Response.json({ accepted: true, previousReadAt: "2026-11-08T09:00:00Z" });
      }
      if (url.pathname === `/api/sessions/acp/${sessionId}/first-unread`) {
        firstUnreadCalls.push(url.search);
        return Response.json({ index: liveTotal - 4, count: 4 });
      }
      if (url.pathname === `/api/sessions/acp/${sessionId}/history`) {
        historyCalls.push(url.search);
        if (onHistory) return await onHistory(url);
        return Response.json({
          sig: `live:${liveTotal}`,
          items: Array.from({ length: 100 }, (_, i) => makeItem(Math.max(0, copyStart - 100) + i)),
          startIndex: Math.max(0, copyStart - 100),
          endIndex: copyStart,
          totalItems: liveTotal,
          hasMoreBefore: copyStart - 100 > 0,
        });
      }
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const s = new FakeSocket(url);
      sockets.push(s);
      return s;
    },
  };

  resetKnownFeedIndexes();
  forgetAuthStatus();
  registry.closeMachine(LOCAL, { evenTheHome: true });
  await cacheSet("feeds", [key]);
  await cacheSet(feedCopyKey(key), { v: COPY_SCHEMA, owner: null, value: cachedFeedState });

  const info: MachineInfo = { key: LOCAL, name: LOCAL, state: "online", since: 0, canManage: true, live: "live" };
  registry.openMachine(LOCAL, transport, {
    info: constantStore(info),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  registry.setShell("local", LOCAL);
  localStorage.clear();

  let setMounted!: (mounted: boolean) => void;
  function DetailShell() {
    const [mounted, setMountedState] = React.useState(true);
    setMounted = setMountedState;
    return mounted ? <SessionDetail /> : <div data-list-view="">list</div>;
  }

  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: DetailShell });
  const listRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => <div data-list-view="">list</div> });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([detailRoute, listRoute]),
    history: router.createMemoryHistory({ initialEntries: [`/sessions/acp/${sessionId}`] }),
  });
  await routes.load();

  const page = createRoot(container as never);
  await React.act(async () => {
    page.render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={routes} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((r) => setTimeout(r, 40));
  });

  return {
    machine: LOCAL,
    sessionId,
    sockets,
    seenCalls,
    firstUnreadCalls,
    historyCalls,
    setMounted,
    unmount: async () => {
      await React.act(async () => page.unmount());
      registry.closeMachine(LOCAL, { evenTheHome: true });
      resetKnownFeedIndexes();
      forgetAuthStatus();
    },
  };
}

test("local device copy (no fromCopy) leaving and re-entering during cached -> reconnecting backoff withholds /seen and re-pins on live", async (t) => {
  let trackedScrollTop = 0;
  let trackedScrollHeight = 650;
  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  Object.defineProperty(window.Element.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? 600 : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollHeight : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollTop : 0;
    },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        const maxTop = Math.max(0, trackedScrollHeight - 600);
        trackedScrollTop = Math.max(0, Math.min(Number(v), maxTop));
      }
    },
  });
  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
  });

  const h = await mountLocalDeviceCopySession({
    sessionId: "sess-local-reenter-backoff",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("cached local device copy mounted", () => container.querySelector(".transcript-scroll") !== null, 2000);
  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("initial sub sent", () => hub.sent.some((m) => m.type === "sub"), 2000);
  const sub1 = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  // Server sends `closed` while the local IndexedDB device copy (no `fromCopy`) is on screen:
  // feed enters `connection === "reconnecting"` backoff while still awaiting its first live frame.
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({ sub: sub1, type: "closed" });
  });
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 40))));

  // Leave to session list and re-enter during the reconnect backoff window.
  await React.act(async () => h.setMounted(false));
  await until("list view mounted", () => container.querySelector("[data-list-view]") !== null, 2000);
  await React.act(async () => h.setMounted(true));
  await until("reopened transcript during backoff", () => container.querySelector(".transcript-scroll") !== null, 2000);

  // Wait past useReportSeen's 300ms debounce while still showing the unconfirmed device copy.
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 420))));
  assert.equal(h.seenCalls.length, 0, "remount during cached -> reconnecting must not POST /seen on the stale device copy");
  assert.equal(h.firstUnreadCalls.length, 0, "remount during cached -> reconnecting must not query /first-unread");
  assert.equal(h.historyCalls.length, 0, "remount during cached -> reconnecting must not auto-top-up /history");

  // Minor touch jitter while still waiting for live after remount.
  const scroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  trackedScrollHeight = 1200;
  await React.act(async () => {
    trackedScrollTop = 600;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    trackedScrollTop = 588;
    scroller.dispatchEvent(new window.Event("scroll"));
  });

  // Backoff retry connects and delivers live delta + state -> must re-pin to live bottom
  // and fire exactly 1 arrival POST /seen + 1 GET /first-unread.
  await until("retry sub sent", () => hub.sent.filter((m) => m.type === "sub").length >= 2, 3000);
  const subFrames = hub.sent.filter((m) => m.type === "sub");
  const sub2 = (subFrames[subFrames.length - 1]!.feeds as { sub: number }[])[0]!.sub;

  trackedScrollHeight = 7200;
  await React.act(async () => {
    hub.frame({
      sub: sub2,
      type: "delta",
      sig: "live:1350",
      fromIndex: 1284,
      items: Array.from({ length: 66 }, (_, i) => makeItem(1284 + i, "2026-11-08T09:30:00Z")),
      endIndex: 1350,
      totalItems: 1350,
      prefixFp: "fp-1347",
    });
    hub.frame({
      sub: sub2,
      type: "state",
      summary: makeRow(h.sessionId, "2026-11-08T10:00:00Z", 4),
      canSend: true,
      sendBlockReason: null,
      cliChoice: null,
      injection: null,
      contextTokens: null,
      contextWindow: 200_000,
      claudeRoot: null,
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });

  assert.equal(trackedScrollTop, 6600, "remounted cached -> reconnecting -> live must re-pin to live bottom");
  await until("POST /seen fired after live sync", () => h.seenCalls.length >= 1, 2000);
  await until("GET /first-unread fired after live sync", () => h.firstUnreadCalls.length >= 1, 2000);
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 350))));
  assert.equal(h.seenCalls.length, 1, "POST /seen must fire exactly once after live sync");

  // Once live, a subsequent `closed` -> `reconnecting` drop must NOT re-latch `awaitingLive`:
  // scrolling up and returning to bottom still reports /seen.
  await React.act(async () => hub.frame({ sub: sub2, type: "closed" }));
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 60))));
  await React.act(async () => {
    trackedScrollTop = 1000;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    trackedScrollTop = 6600;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await until("POST /seen still reports after live -> reconnecting", () => h.seenCalls.length >= 2, 2000);
});

test("feed awaitingLive persists across cached -> reconnecting -> stop -> reattach and clears on first live frame", async (t) => {
  const poolSockets: FakeSocket[] = [];
  let persistSaves = 0;
  const cachedState: FeedState = {
    sig: "cached:1287",
    summary: makeRow("pool-awaiting-live"),
    injection: null,
    canSend: false,
    sendBlockReason: null,
    cliChoice: null,
    contextTokens: null,
    contextWindow: 200_000,
    claudeRoot: null,
    account: null,
    rotation: null,
    receipts: [],
    questions: [],
    permissions: [],
    notices: [],
    items: Array.from({ length: 100 }, (_, i) => makeItem(1187 + i)),
    startIndex: 1187,
    endIndex: 1287,
    totalItems: 1287,
    hasMoreBefore: true,
    hasMoreAfter: false,
    omittedItems: 1187,
    prefixFp: "fp-1284",
    startFp: "sfp-1187",
  };
  const pool = createSessionFeedPool({
    persist: {
      load: async () => cachedState,
      save: () => {
        persistSaves++;
      },
    },
    socketUrl: async (path) => `ws://test${path}`,
    openSocket: (url) => {
      const ws = new FakeSocket(url);
      poolSockets.push(ws);
      return ws;
    },
    noteFailure: () => {},
    fetchHistory: async () => ({ status: 500 }),
    fetchState: async () => null,
  });
  t.after(() => pool.dispose());

  const feed = pool.feed("acp", "pool-awaiting-live");
  const release1 = pool.acquire(feed, { current: true });
  await until("hydrated cached copy", () => feed.getView().data !== null, 1000);
  assert.equal(feed.getView().connection, "cached");
  assert.equal(feed.getView().awaitingLive, true);

  await until("first socket opened", () => poolSockets.length >= 1, 1000);
  const ws1 = poolSockets[0]!;
  ws1.open();
  // Server sends `closed` -> connection flips to "reconnecting", awaitingLive stays true.
  ws1.frame({ type: "closed" });
  assert.equal(feed.getView().connection, "reconnecting");
  assert.equal(feed.getView().awaitingLive, true);

  // Detach and stop the feed (simulating ws.onclose while hidden or idle expiry):
  // re-attaching must restore connection="cached" and keep awaitingLive=true (never falsely "live").
  release1();
  feed.stop();
  assert.equal(persistSaves, 0, "unconfirmed cached copy must not be re-persisted during reconnecting");
  assert.equal(feed.getView().awaitingLive, true);

  const release2 = pool.acquire(feed, { current: true });
  t.after(() => release2());
  assert.equal(feed.getView().connection, "cached", "restarting an unconfirmed feed must stay in cached, not live");
  assert.equal(feed.getView().awaitingLive, true);

  await until("second socket opened", () => poolSockets.length >= 2, 1000);
  const ws2 = poolSockets[1]!;
  ws2.open();
  ws2.frame({
    type: "delta",
    sig: "live:1290",
    fromIndex: 1284,
    items: Array.from({ length: 6 }, (_, i) => makeItem(1284 + i)),
    endIndex: 1290,
    totalItems: 1290,
    prefixFp: "fp-1287",
  });
  assert.equal(feed.getView().connection, "live");
  assert.equal(feed.getView().awaitingLive, false);

  // A later `closed` after live must NOT set awaitingLive back to true.
  ws2.frame({ type: "closed" });
  assert.equal(feed.getView().connection, "reconnecting");
  assert.equal(feed.getView().awaitingLive, false);
});

test("non-fitting delta (!grown) holds awaitingLive during resync and clears it on resync timeout so /seen and history loading recover", async (t) => {
  // 1) Pool-level check: cached copy receives a non-fitting delta -> triggers resync while
  // keeping awaitingLive=true; when resync times out, awaitingLive clears so the feed is not wedged.
  const poolSockets: FakeSocket[] = [];
  let poolHistoryCalls = 0;
  const cachedState: FeedState = {
    sig: "cached:1287",
    summary: makeRow("pool-resync-timeout"),
    injection: null,
    canSend: false,
    sendBlockReason: null,
    cliChoice: null,
    contextTokens: null,
    contextWindow: 200_000,
    claudeRoot: null,
    account: null,
    rotation: null,
    receipts: [],
    questions: [],
    permissions: [],
    notices: [],
    items: Array.from({ length: 100 }, (_, i) => makeItem(1187 + i)),
    startIndex: 1187,
    endIndex: 1287,
    totalItems: 1287,
    hasMoreBefore: true,
    hasMoreAfter: false,
    omittedItems: 1187,
    prefixFp: "fp-1284",
    startFp: "sfp-1187",
  };
  const pool = createSessionFeedPool(
    {
      persist: {
        load: async () => cachedState,
        save: () => {},
      },
      socketUrl: async (path) => `ws://test${path}`,
      openSocket: (url) => {
        const ws = new FakeSocket(url);
        poolSockets.push(ws);
        return ws;
      },
      noteFailure: () => {},
      fetchHistory: async () => {
        poolHistoryCalls++;
        return {
          status: 200,
          page: {
            sig: "cached:1287",
            items: Array.from({ length: 100 }, (_, i) => makeItem(1087 + i)),
            startIndex: 1087,
            endIndex: 1187,
            totalItems: 1287,
            hasMoreBefore: true,
            startFp: "sfp-1087",
          },
        };
      },
      fetchState: async () => null,
    },
    { resyncTimeoutMs: 60 },
  );
  t.after(() => pool.dispose());

  const feed = pool.feed("acp", "pool-resync-timeout");
  const release = pool.acquire(feed, { current: true });
  t.after(() => release());
  await until("hydrated cached copy", () => feed.getView().data !== null, 1000);
  await until("socket opened", () => poolSockets.length >= 1, 1000);
  const ws = poolSockets[0]!;
  ws.open();

  // Send a non-fitting delta (fromIndex 1310 > endIndex 1287 -> applyTranscriptDelta returns null).
  ws.frame({
    type: "delta",
    sig: "live:1315",
    fromIndex: 1310,
    items: Array.from({ length: 5 }, (_, i) => makeItem(1310 + i)),
    endIndex: 1315,
    totalItems: 1315,
    prefixFp: "fp-1312",
  });
  await until("resync requested", () => ws.sent.some((m) => m.type === "resync"), 1000);
  assert.equal(feed.getView().isResyncing, true);
  assert.equal(feed.getView().awaitingLive, true, "awaitingLive stays true while resync is in flight");

  await until("resync timed out", () => feed.getView().historyError === "session resync timed out", 1000);
  assert.equal(feed.getView().isResyncing, false);
  assert.equal(feed.getView().awaitingLive, false, "resync timeout must clear awaitingLive so view is not wedged");

  await feed.loadEarlier();
  assert.equal(poolHistoryCalls, 1, "loadEarlier must succeed after resync timeout");
  assert.equal(feed.getView().data?.startIndex, 1087);

  // 2) View-level check: clamp only DEFAULT_RESYNC_TIMEOUT_MS (10_000ms) -> 500ms so we can verify
  // that /seen is withheld while resync is in flight (past 300ms debounce) and recovers on timeout.
  const origSetTimeout = globalThis.setTimeout;
  globalThis.setTimeout = ((fn: (...args: unknown[]) => void, ms?: number, ...args: unknown[]) =>
    origSetTimeout(fn, ms === 10_000 ? 500 : ms, ...args)) as typeof setTimeout;
  t.after(() => {
    globalThis.setTimeout = origSetTimeout;
  });

  let trackedScrollTop = 0;
  const trackedScrollHeight = 650;
  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  Object.defineProperty(window.Element.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? 600 : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollHeight : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollTop : 0;
    },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        const maxTop = Math.max(0, trackedScrollHeight - 600);
        trackedScrollTop = Math.max(0, Math.min(Number(v), maxTop));
      }
    },
  });
  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
  });

  const h = await mountLocalDeviceCopySession({
    sessionId: "sess-resync-timeout",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
  });
  t.after(() => h.unmount());

  await until("cached local device copy mounted", () => container.querySelector(".transcript-scroll") !== null, 2000);
  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("initial sub sent", () => hub.sent.some((m) => m.type === "sub"), 2000);
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;

  // Deliver non-fitting delta -> !grown queues resync (500ms clamped timeout).
  await React.act(async () => {
    hub.frame({ type: "hello" });
    hub.frame({
      sub,
      type: "delta",
      sig: "live:1350",
      fromIndex: 1310,
      items: Array.from({ length: 5 }, (_, i) => makeItem(1310 + i)),
      endIndex: 1315,
      totalItems: 1315,
      prefixFp: "fp-1312",
    });
  });
  await until("resync frame sent", () => hub.sent.some((m) => m.type === "resync"), 1000);

  // Wait 360ms (past 300ms /seen debounce, before 500ms resync timeout): /seen must stay withheld.
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 360))));
  assert.equal(h.seenCalls.length, 0, "must not POST /seen while resync from !grown delta is still in flight");
  assert.equal(h.historyCalls.length, 0, "must not auto-top-up /history while resync is still in flight");

  // Once the 500ms resync timeout fires, awaitingLive clears and /seen + earlier-history retry recover.
  await until("POST /seen recovers after resync timeout", () => h.seenCalls.length >= 1, 2000);
  const retryBtn = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).find((b) =>
    b.textContent?.includes("retry loading earlier history"),
  );
  assert.ok(retryBtn, "retry loading earlier history button must appear after resync timeout");
  await React.act(async () => retryBtn.click());
  await until("earlier history request fires after resync timeout", () => h.historyCalls.length >= 1, 2000);
});

test("cached copy manual loadEarlier 409 -> resync timeout keeps awaitingLive true and withholds /seen", async (t) => {
  // 1) Pool-level check: while connection === "cached" (no live frame has ever arrived),
  // a manual loadEarlier receiving 409 triggers resync; if that resync times out,
  // awaitingLive MUST remain true and connection MUST remain "cached" (including across stop/start).
  const poolSockets: FakeSocket[] = [];
  const cachedState: FeedState = {
    sig: "cached:1287",
    summary: makeRow("pool-cached-409-timeout"),
    injection: null,
    canSend: false,
    sendBlockReason: null,
    cliChoice: null,
    contextTokens: null,
    contextWindow: 200_000,
    claudeRoot: null,
    account: null,
    rotation: null,
    receipts: [],
    questions: [],
    permissions: [],
    notices: [],
    items: Array.from({ length: 100 }, (_, i) => makeItem(1187 + i)),
    startIndex: 1187,
    endIndex: 1287,
    totalItems: 1287,
    hasMoreBefore: true,
    hasMoreAfter: false,
    omittedItems: 1187,
    prefixFp: "fp-1284",
    startFp: "sfp-1187",
  };
  const pool = createSessionFeedPool(
    {
      persist: {
        load: async () => cachedState,
        save: () => {},
      },
      socketUrl: async (path) => `ws://test${path}`,
      openSocket: (url) => {
        const ws = new FakeSocket(url);
        poolSockets.push(ws);
        return ws;
      },
      noteFailure: () => {},
      fetchHistory: async () => ({ status: 409, error: "transcript_changed" }),
      fetchState: async () => null,
    },
    { resyncTimeoutMs: 60 },
  );
  t.after(() => pool.dispose());

  const feed = pool.feed("acp", "pool-cached-409-timeout");
  const release1 = pool.acquire(feed, { current: true });
  await until("hydrated cached copy", () => feed.getView().data !== null, 1000);
  await until("socket opened", () => poolSockets.length >= 1, 1000);
  const ws1 = poolSockets[0]!;
  ws1.open();

  // No live frame has arrived yet: connection === "cached", awaitingLive === true.
  await feed.loadEarlier();
  await until("409 triggered resync", () => ws1.sent.some((m) => m.type === "resync"), 1000);
  assert.equal(feed.getView().connection, "cached");
  assert.equal(feed.getView().awaitingLive, true);

  await until("resync timed out", () => feed.getView().historyError === "session resync timed out", 1000);
  assert.equal(feed.getView().isResyncing, false);
  assert.equal(feed.getView().connection, "cached", "409 resync timeout before any live frame must stay cached");
  assert.equal(feed.getView().awaitingLive, true, "409 resync timeout on cached copy must keep awaitingLive true");

  // Stopping and restarting must also stay in cached, never faking live.
  release1();
  feed.stop();
  const release2 = pool.acquire(feed, { current: true });
  t.after(() => release2());
  assert.equal(feed.getView().connection, "cached");
  assert.equal(feed.getView().awaitingLive, true);

  // 2) View-level check: clicking "load earlier history" while cached -> 409 -> resync timeout
  // must NOT fire POST /seen on the stale cached copy.
  const origSetTimeout = globalThis.setTimeout;
  globalThis.setTimeout = ((fn: (...args: unknown[]) => void, ms?: number, ...args: unknown[]) =>
    origSetTimeout(fn, ms === 10_000 ? 500 : ms, ...args)) as typeof setTimeout;
  t.after(() => {
    globalThis.setTimeout = origSetTimeout;
  });

  let trackedScrollTop = 0;
  const trackedScrollHeight = 1200;
  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  Object.defineProperty(window.Element.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? 600 : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollHeight : 0;
    },
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    configurable: true,
    get() {
      return this.classList?.contains("transcript-scroll") ? trackedScrollTop : 0;
    },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        const maxTop = Math.max(0, trackedScrollHeight - 600);
        trackedScrollTop = Math.max(0, Math.min(Number(v), maxTop));
      }
    },
  });
  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
  });

  const h = await mountLocalDeviceCopySession({
    sessionId: "sess-cached-409-timeout",
    copyStart: 1187,
    copyEnd: 1287,
    copyPrefixFp: "fp-1284",
    liveTotal: 1350,
    onHistory: () => Response.json({ error: "transcript_changed" }, { status: 409 }),
  });
  t.after(() => h.unmount());

  await until("cached local device copy mounted", () => container.querySelector(".transcript-scroll") !== null, 2000);
  const hub = h.sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => {
    hub.open();
    hub.frame({ type: "hello" });
  });
  await until("initial sub sent", () => hub.sent.some((m) => m.type === "sub"), 2000);

  // Manually click "load earlier history" while still cached (no live frame yet).
  const loadBtn = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).find((b) =>
    b.textContent?.includes("load earlier history"),
  );
  assert.ok(loadBtn, "load earlier history button must be rendered");
  await React.act(async () => loadBtn.click());
  await until("409 history call recorded", () => h.historyCalls.length >= 1, 2000);
  await until("resync frame sent after 409", () => hub.sent.some((m) => m.type === "resync"), 2000);

  // Wait past 500ms resync timeout + 300ms /seen debounce: /seen must remain 0 while still cached.
  await until("resync timeout shown", () => container.textContent?.includes("session resync timed out") ?? false, 2000);
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 400))));
  assert.equal(h.seenCalls.length, 0, "409 resync timeout while still cached must not POST /seen on the stale copy");
});
