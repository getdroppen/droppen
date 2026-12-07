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
import test, { after } from "node:test";
import { installLiveDom, until } from "./live-dom.js";

const container = installLiveDom({ act: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
document.hasFocus = () => true;
(globalThis as Record<string, unknown>).ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};
after(() => {
  setTimeout(() => process.exit(), 50);
});

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});

const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { SessionDetail } = await import("../src/features/sessions/session-detail.js");
const { createSessionFeedPool } = await import("../src/features/sessions/session-feed-pool.js");
type Transport = import("../src/lib/transport/types.js").Transport;
type AppShell = import("../src/lib/machines/runtime.js").AppShell;
type MachineInfo = import("../src/lib/machines/runtime.js").MachineInfo;

class FakeSocket {
  readyState = 0;
  binaryType = "blob";
  sent: Record<string, unknown>[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  constructor(readonly url: string) {}
  send(data: string) {
    this.sent.push(JSON.parse(data) as Record<string, unknown>);
  }
  close() {
    this.readyState = 3;
    this.onclose?.({});
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  frame(value: unknown) {
    this.onmessage?.({ data: JSON.stringify(value) });
  }
}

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
}): Promise<MountedHarness> {
  const { machine, sessionId, copyStart, copyEnd, copyPrefixFp, liveTotal } = options;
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
      if (url.pathname === `/api/sessions/acp/${sessionId}/history`) {
        historyCalls.push(url.search);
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
