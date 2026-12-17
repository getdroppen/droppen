// Session switch waterfall elimination, intent prefetch, hidden keep-alive
// screen pause/catch-up (keep DOM, pause timers/renders), background-tab
// pause, and split-pane render isolation.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { register } from "node:module";
import test, { type TestContext } from "node:test";
import { FakeSocket } from "./fake-socket.js";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

// Stand-in for `xterm-pane.tsx` (which imports xterm CSS/canvas) that mirrors
// its `visible` prop onto a real DOM element so component-level wiring tests
// can verify `PaneLeafContent` keeps terminals visible on background tabs,
// plus browser `isServer = false` for TanStack Router's `<Link>` handlers in jsdom.
(globalThis as Record<string, unknown>).__testReact = React;
register(
  `data:text/javascript,${encodeURIComponent(
    `export async function resolve(specifier, context, next) {
      if (specifier === "@tanstack/router-core/isServer") {
        return { url: "data:text/javascript,export const isServer = false;", shortCircuit: true };
      }
      if (["xterm-pane", "xterm-pane.tsx", "xterm-pane.js"].includes(specifier.split("/").pop())) {
        return {
          url: "data:text/javascript," + encodeURIComponent(
            'export function XtermPane({ id, visible }) { return globalThis.__testReact.createElement("div", { "data-xterm-pane": id, "data-xterm-visible": String(visible), className: visible ? "relative h-full w-full" : "hidden" }); }'
          ),
          shortCircuit: true,
        };
      }
      return next(specifier, context);
    }`,
  )}`,
);

const { container, createRoot, QueryClient, QueryClientProvider, router, MachineProvider, LOCAL, registry } = await bootLiveTest({
  act: true,
  resizeObserver: true,
});
const {
  createSessionFeedPool,
  HYDRATE_WAIT_MS,
} = await import("../src/features/sessions/session-feed-pool.js");
type FeedPoolDeps = import("../src/features/sessions/session-feed-pool.js").FeedPoolDeps;
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
const { createGlobalFeedStore, GlobalFeedContext, GlobalFeedProvider, feedHubFor, machineFeedFor } = await import("../src/app/global-feed.js");
const { PaneVisibilityProvider, usePaneTreeVisible, usePaneVisible } = await import("../src/lib/pane-visibility.js");
const { isMainOutletCovered } = await import("../src/app/root-layout.js");
const { ScreensProvider, useScreenActions, useScreens } = await import("../src/app/screens.js");
const { MachineLink } = await import("../src/app/machine-route.js");
const { devicePersistFor, resetKnownFeedIndexes, warmFeedIndex } = await import("../src/features/sessions/feed-persist.js");
const { BackgroundTaskPanel } = await import("../src/features/sessions/background-panel.js");
const { PaneTreeView } = await import("../src/app/pane-tree-view.js");
const { PaneLeafContent } = await import("../src/app/secondary-pane.js");
const { paneTreeApi } = await import("../src/app/pane-tree.js");
type LeafNode = import("../src/app/pane-tree.js").LeafNode;
type PaneTreeState = import("../src/app/pane-tree.js").PaneTreeState;
const { useFirstUnread } = await import("../src/features/sessions/first-unread-view.js");
const { SessionDetailInner } = await import("../src/features/sessions/session-detail.js");
const { useCloudMode } = await import("../src/features/machines/copy-mode.js");
const { useCopyView } = await import("../src/features/cloud/context.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { sessionDraftKey, writeSessionDraft, readSessionDraftSnapshot } = await import("../src/features/sessions/session-draft.js");
const { useTicker } = await import("../src/lib/ticker.js");
type Transport = import("../src/lib/transport/types.js").Transport;
type MachineInfo = import("../src/lib/machines/runtime.js").MachineInfo;
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];

const flush = () => new Promise<void>((resolve) => setImmediate(resolve));

function makeSummary(id: string, overrides: Partial<SessionSummary> = {}): SessionSummary {
  return {
    source: "claude",
    id,
    title: `Session ${id}`,
    cwd: "/home/demo/app",
    filePath: `/tmp/${id}.jsonl`,
    gitBranch: "main",
    repoKey: null,
    createdAt: "2026-11-08T00:00:00.000Z",
    updatedAt: "2026-11-08T09:00:00.000Z",
    sizeBytes: 1024,
    scope: "owned",
    status: "idle",
    activity: "idle",
    attentionAt: null,
    unread: false,
    unreadCount: 0,
    resident: null,
    ...overrides,
  };
}

function makeItem(n: number, role: "user" | "assistant" = n % 2 === 0 ? "user" : "assistant") {
  return {
    role,
    kind: "text" as const,
    text: `message-${n}`,
    detail: null,
    isError: false,
    meta: null,
    question: null,
    timestamp: "2026-11-08T09:00:00.000Z",
    toolName: null,
    truncated: false,
  };
}

function makeSnapshot(id: string, count: number, summaryOverrides: Partial<SessionSummary> = {}) {
  const items = Array.from({ length: count }, (_, i) => makeItem(i));
  return {
    type: "snapshot",
    sig: `${id}:sig0`,
    summary: makeSummary(id, summaryOverrides),
    canSend: true,
    sendBlockReason: null,
    cliChoice: { model: "claude-sonnet-5", effort: "low", permission: "auto", at: "2026-11-08T09:00:00.000Z" },
    injection: null,
    contextTokens: 1200,
    contextWindow: 200_000,
    claudeRoot: null,
    account: null,
    rotation: null,
    receipts: [],
    questions: [],
    items,
    startIndex: 0,
    endIndex: count,
    totalItems: count,
    hasMoreBefore: false,
    prefixFp: `${id}:fp0`,
    startFp: `${id}:sfp0`,
  };
}

/* ── 1. Cold switch IDB miss skips wait & intent prefetch warms pool ───────── */

test("cold switch with persist.has(key) === false opens socket immediately with zero IDB wait", async (t) => {
  const sockets: FakeSocket[] = [];
  let loadCalls = 0;
  const deps: FeedPoolDeps = {
    persist: {
      has: () => false,
      load: async () => {
        loadCalls += 1;
        return new Promise<FeedState | null>(() => undefined);
      },
      save: () => undefined,
    },
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const s = new FakeSocket(url);
      sockets.push(s);
      return s;
    },
    noteFailure: () => undefined,
    fetchHistory: async () => ({ status: 500, error: "unused" }),
    fetchState: async () => null,
  };
  const pool = createSessionFeedPool(deps, { cached: 8, idleSockets: 3, idleMs: 60_000 });
  t.after(() => pool.dispose());

  const feed = pool.feed("claude", "cold-1");
  pool.acquire(feed, { current: true });
  await flush();

  assert.equal(loadCalls, 0, "known-miss skips IndexedDB load entirely");
  assert.equal(sockets.length, 1, "socket opens on first tick without waiting for HYDRATE_WAIT_MS");
  assert.equal(sockets[0]!.url, "/api/sessions/claude/cold-1/ws");
  assert.equal(HYDRATE_WAIT_MS, 300, "full 300ms hydrate budget preserved for cloud/device copy reads");
});

test("cloud-mode cold switch (persist.has() === null) waits up to HYDRATE_WAIT_MS and resumes from copy without flashing blank", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const sockets: FakeSocket[] = [];
  const saved: FeedState = {
    summary: makeSummary("cloud-1"),
    items: [makeItem(0), makeItem(1)],
    startIndex: 0,
    endIndex: 2,
    totalItems: 2,
    hasMoreBefore: false,
    canSend: true,
    sendBlockReason: null,
    cliChoice: { model: "claude-sonnet-5", effort: "low", permission: "auto", at: "2026-11-08T09:00:00.000Z" },
    injection: null,
    contextTokens: 1200,
    contextWindow: 200_000,
    claudeRoot: null,
    account: null,
    rotation: null,
    receipts: [],
    questions: [],
    permissions: [],
    sig: "cloud-1:sig0",
    prefixFp: "cloud-1:fp0",
    startFp: "cloud-1:sfp0",
    fromCopy: true,
  } as unknown as FeedState;

  let resolveCopy!: (v: FeedState | null) => void;
  const deps: FeedPoolDeps = {
    persist: {
      has: () => null,
      load: () => new Promise<FeedState | null>((resolve) => { resolveCopy = resolve; }),
      save: () => undefined,
    },
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const s = new FakeSocket(url);
      sockets.push(s);
      return s;
    },
    noteFailure: () => undefined,
    fetchHistory: async () => ({ status: 500, error: "unused" }),
    fetchState: async () => null,
  };
  const pool = createSessionFeedPool(deps, { cached: 8, idleSockets: 3, idleMs: 60_000 });
  t.after(() => pool.dispose());

  const feed = pool.feed("claude", "cloud-1");
  pool.acquire(feed, { current: true });
  await flush();

  // Simulate cloud IDB + E2EE decryption taking 80ms (> old 35ms, < 300ms HYDRATE_WAIT_MS).
  t.mock.timers.tick(80);
  await flush();
  assert.equal(sockets.length, 0, "still waiting for cloud copy at 80ms instead of dropping it early");

  resolveCopy(saved);
  await flush();
  await flush();
  assert.equal(feed.getView().data?.items.length, 2, "cloud copy hydrated before socket response");
  assert.equal(sockets.length, 1, "socket opens immediately once cloud copy resolves");
  assert.match(sockets[0]!.url, /since=2&fp=/, "socket connects with resume cursor from hydrated copy");
});

test("pool.prefetch uses a single dedicated slot, never evicts viewed LRU windows/sockets, and promotes on open", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const sockets: FakeSocket[] = [];
  const deps: FeedPoolDeps = {
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const s = new FakeSocket(url);
      sockets.push(s);
      return s;
    },
    noteFailure: () => undefined,
    fetchHistory: async () => ({ status: 500, error: "unused" }),
    fetchState: async () => null,
  };
  const pool = createSessionFeedPool(deps, { cached: 2, idleSockets: 2, idleMs: 60_000 });
  t.after(() => pool.dispose());

  // User views A and B (fills cached=2 and idleSockets=2), then leaves both idle.
  const feedA = pool.feed("claude", "viewed-a");
  const relA = pool.acquire(feedA, { current: true });
  await flush();
  sockets[0]!.open();
  sockets[0]!.frame(makeSnapshot("viewed-a", 2));
  relA();

  const feedB = pool.feed("claude", "viewed-b");
  const relB = pool.acquire(feedB, { current: true });
  await flush();
  sockets[1]!.open();
  sockets[1]!.frame(makeSnapshot("viewed-b", 3));
  relB();

  // User hovers 10 other sidebar rows -> each replaces the single dedicated prefetch slot.
  for (let i = 1; i <= 10; i++) {
    pool.prefetch("claude", `hover-${i}`, 5_000);
    await flush();
  }

  // Viewed A and B are STILL in memory AND still hold their idle sockets!
  assert.deepEqual(
    pool.held().map((f) => f.key),
    ["claude/viewed-a", "claude/viewed-b"],
    "hovering 10 rows never evicts previously viewed windows from the LRU",
  );
  assert.equal(sockets[0]!.closed, false, "viewed-a idle socket stays open");
  assert.equal(sockets[1]!.closed, false, "viewed-b idle socket stays open");
  // Previous speculative prefetches (hover-1..hover-9) were stopped immediately as new hovers replaced them.
  for (let i = 2; i < 11; i++) {
    assert.equal(sockets[i]!.closed, true, `superseded prefetch socket #${i - 1} closed`);
  }
  const latestPrefetchSocket = sockets[11]!;
  assert.equal(latestPrefetchSocket.closed, false, "latest hovered prefetch socket stays warm");

  // hover-10 finishes snapshot before user clicks -> feed()+acquire() promotes it with 0 extra sockets.
  latestPrefetchSocket.open();
  latestPrefetchSocket.frame(makeSnapshot("hover-10", 4));
  const feed10 = pool.feed("claude", "hover-10");
  const release10 = pool.acquire(feed10, { current: true });
  await flush();
  assert.equal(sockets.length, 12, "acquire reuses promoted prefetched socket");
  assert.equal(feed10.getView().data?.items.length, 4, "prefetched window is available on first frame");
  release10();

  // An unopened prefetched slot closes cleanly after its idle timeout.
  pool.prefetch("claude", "hover-ephemeral", 5_000);
  await flush();
  const ephemeralSocket = sockets[12]!;
  assert.equal(ephemeralSocket.closed, false);
  t.mock.timers.tick(5_100);
  await flush();
  assert.equal(ephemeralSocket.closed, true, "unopened prefetched socket closes after prefetch idleMs");
});

/* ── 2. GlobalFeedStore coalesced release + first-unread skip ──────────────── */

test("markReading with deferRelease coalesces A->B session switch into one store notification", async () => {
  const store = createGlobalFeedStore(LOCAL);
  const a = makeSummary("a", { unread: true, unreadCount: 2 });
  const b = makeSummary("b", { unread: true, unreadCount: 3 });
  store.publish({ connected: true, sessions: [a, b] });

  let notifications = 0;
  const off = store.subscribe(() => {
    notifications += 1;
  });

  const releaseA = store.markReading({ machine: LOCAL, source: "claude", id: "a" }, { deferRelease: true });
  assert.equal(notifications, 1);

  // Switching A -> B in the same React commit: cleanup runs releaseA(), then effect runs markReading(B).
  notifications = 0;
  releaseA();
  const releaseB = store.markReading({ machine: LOCAL, source: "claude", id: "b" }, { deferRelease: true });
  await Promise.resolve();
  assert.equal(notifications, 1, "leaving A and entering B coalesces into a single commit");

  const snap = store.getSnapshot().sessions!;
  assert.equal(snap.find((s) => s.id === "a")?.unreadCount, 2, "A restored to unread");
  assert.equal(snap.find((s) => s.id === "b")?.unreadCount, 0, "B marked read locally");
  assert.equal(store.rawSessionRow({ machine: LOCAL, source: "claude", id: "b" })?.unreadCount, 3, "raw row preserves server unread");

  // Leaving B with no next session still flushes on the microtask.
  notifications = 0;
  releaseB();
  assert.equal(notifications, 0, "deferred synchronously");
  await Promise.resolve();
  assert.equal(notifications, 1, "flushed on microtask");
  assert.equal(store.getSnapshot().sessions!.find((s) => s.id === "b")?.unreadCount, 3);
  off();
});

test("useFirstUnread skips GET /first-unread for already-read live sessions, but queries when unread or offline", async (t) => {
  const machine = "m-first-unread";
  const requests: string[] = [];
  const transport: Transport = {
    fetch: async (req) => {
      requests.push(new URL(req.url).pathname);
      return Response.json({ index: 2, count: 1 });
    },
    socketUrl: async (path) => path,
    openSocket: (url) => new FakeSocket(url),
  };
  const info: MachineInfo = { key: machine, name: machine, state: "online", since: 0, canManage: true, live: "live" };
  registry.openMachine(machine, transport, {
    info: constantStore(info),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const store = createGlobalFeedStore(machine);
  const readRow = makeSummary("already-read", { unread: false, unreadCount: 0, updatedAt: "2026-11-08T09:00:00.000Z" });
  const unreadRow = makeSummary("has-unread", { unread: true, unreadCount: 2, updatedAt: "2026-11-08T09:05:00.000Z" });
  store.publish({ connected: true, sessions: [readRow, unreadRow] });

  let onArrivalFn: ((prev: string | null) => void) | null = null;
  function Probe({ id }: { id: string }) {
    const scrollRef = React.useRef<HTMLDivElement>(null);
    const rowsRef = React.useRef<HTMLDivElement>(null);
    const jump = useFirstUnread({
      source: "claude",
      id,
      scrollRef,
      rowsRef,
      jumpToItem: () => undefined,
      cancelJump: () => undefined,
      itemPaging: null,
      window: null,
    });
    onArrivalFn = jump.onArrival;
    return null;
  }

  const root = createRoot(container as never);
  t.after(() => {
    React.act(() => root.unmount());
    registry.closeMachine(machine);
  });

  // 1. Live + raw unreadCount===0 + updatedAt <= previousReadAt -> skipped!
  await React.act(async () => {
    root.render(
      <MachineProvider machine={machine}>
        <GlobalFeedContext.Provider value={store}>
          <Probe id="already-read" />
        </GlobalFeedContext.Provider>
      </MachineProvider>,
    );
  });
  await React.act(async () => {
    onArrivalFn?.("2026-11-08T09:01:00.000Z");
    await flush();
  });
  assert.equal(requests.length, 0, "no /first-unread request when already read and up to date");

  // 2. Disconnected -> must still ask server (feed row could be stale).
  store.publish({ connected: false });
  await React.act(async () => {
    onArrivalFn?.("2026-11-08T09:01:00.000Z");
    await flush();
  });
  assert.equal(requests.length, 1, "offline arrival still queries /first-unread");

  // 3. Connected + unread session -> must ask server even if markReading masked the visible row!
  store.publish({ connected: true });
  const stopReading = store.markReading({ machine, source: "claude", id: "has-unread" });
  await React.act(async () => {
    root.render(
      <MachineProvider machine={machine}>
        <GlobalFeedContext.Provider value={store}>
          <Probe id="has-unread" />
        </GlobalFeedContext.Provider>
      </MachineProvider>,
    );
  });
  await React.act(async () => {
    onArrivalFn?.("2026-11-08T09:01:00.000Z");
    await flush();
  });
  assert.equal(requests.length, 2, "unread session still queries /first-unread even while markReading masks it");
  stopReading();
});

/* ── 3. Keep-alive hidden screen & background tab pause + single catch-up ──── */

test("hidden keep-alive screen pauses WS renders and 1s timers, catches up messages/permissions/questions in 1 commit, and preserves scroll", async (t) => {
  const machine = "m-keepalive";
  const sessionId = "sess-keepalive";
  const sockets: FakeSocket[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const pathname = new URL(request.url).pathname;
      if (pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" });
      }
      if (pathname === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
      if (pathname.startsWith("/api/composer-prefs/")) return Response.json({});
      if (pathname === "/api/models") return Response.json({ models: [], source: "cache" });
      if (pathname === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      if (pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (pathname.endsWith("/seen")) return Response.json({ ok: true, previousReadAt: "2026-11-08T09:00:00.000Z" });
      if (pathname.endsWith("/first-unread")) return Response.json({ index: null, count: 0 });
      return Response.json({ error: "not here" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const s = new FakeSocket(url);
      sockets.push(s);
      return s;
    },
  };
  const info: MachineInfo = { key: machine, name: machine, state: "online", since: 0, canManage: true, live: "live" };
  registry.openMachine(machine, transport, {
    info: constantStore(info),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const feedStore = machineFeedFor(machine).store;
  feedStore.publish({
    connected: true,
    sessions: [makeSummary(sessionId, { status: "working", activity: "working", resident: { phase: "working", turnStartedAt: "2026-11-08T09:00:00.000Z", queued: 0, background: 0 } as never })],
  });

  // Mount inside a memory router so MachineLink works cleanly.
  let setVisibleFn!: (v: boolean) => void;
  let commits = 0;
  let tickerRenders = 0;
  function TickerProbe() {
    useTicker(1000, true);
    tickerRenders += 1;
    return null;
  }

  function Shell() {
    const [visible, setVisible] = React.useState(true);
    setVisibleFn = setVisible;
    return (
      <PaneVisibilityProvider visible={visible}>
        <React.Profiler
          id="hidden-session"
          onRender={() => {
            commits += 1;
          }}
        >
          <TickerProbe />
          <SessionDetailInner source="claude" id={sessionId} />
        </React.Profiler>
      </PaneVisibilityProvider>
    );
  }

  const rootRoute = router.createRootRoute({ component: Shell });
  const r = router.createRouter({
    routeTree: rootRoute,
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await r.load();

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const root = createRoot(container as never);
  t.after(() => {
    React.act(() => root.unmount());
    feedHubFor(machine).shutdown();
    registry.closeMachine(machine);
  });

  await React.act(async () => {
    root.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={machine}>
          <GlobalFeedProvider>
            <router.RouterProvider router={r} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await flush();
  });

  // Open the machine's shared feed hub socket and complete the hello + sub handshake.
  await until("hub socket opened", () => sockets.some((s) => s.url.startsWith("/api/events")));
  const hub = sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => {
    hub.open();
    hub.frame({ type: "hello" });
    hub.frame({
      type: "sessions:snapshot",
      sessions: [makeSummary(sessionId, { status: "working", activity: "working", resident: { phase: "working", turnStartedAt: "2026-11-08T09:00:00.000Z", queued: 0, background: 0 } as never })],
    });
    await flush();
  });

  await until("session feed subscribed", () => hub.sent.some((raw) => JSON.parse(raw).type === "sub"));
  const subMsg = JSON.parse(hub.sent.find((raw) => JSON.parse(raw).type === "sub")!) as {
    feeds: { sub: number; source: string; id: string }[];
  };
  const subId = subMsg.feeds[0]!.sub;
  const sendFeedFrame = (frame: Record<string, unknown>) => hub.frame({ ...frame, sub: subId });

  await React.act(async () => {
    sendFeedFrame(
      makeSnapshot(sessionId, 3, {
        status: "working",
        activity: "working",
        resident: { phase: "working", turnStartedAt: "2026-11-08T09:00:00.000Z", queued: 0, background: 0 } as never,
      }),
    );
    await flush();
  });
  await until("initial transcript rendered", () => (container.textContent ?? "").includes("message-2"));

  // Simulate user scrolling up into history before hiding screen.
  const scroller = container.querySelector<HTMLDivElement>(".transcript-scroll")!;
  assert.ok(scroller, "transcript scroller mounted");
  Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 2000 });
  Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 500 });
  scroller.scrollTop = 1500;
  await React.act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  scroller.scrollTop = 420;
  await React.act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });

  // Hide the keep-alive screen (keep DOM mounted, pause visibility -> false).
  await React.act(async () => {
    setVisibleFn(false);
    await flush();
  });

  // Simulate browser resetting scrollTop to 0 and clientHeight to 0 under display:none.
  Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 0 });
  scroller.scrollTop = 0;

  const commitsWhileHiddenStart = commits;
  const tickerWhileHiddenStart = tickerRenders;

  // Send 6 WS delta frames + a state frame with a pending permission and an AskUserQuestion while hidden!
  await React.act(async () => {
    for (let i = 3; i < 8; i++) {
      sendFeedFrame({
        type: "delta",
        sig: `${sessionId}:sig${i}`,
        fromIndex: i,
        items: [makeItem(i)],
        endIndex: i + 1,
        totalItems: i + 1,
        prefixFp: `${sessionId}:fp${i}`,
      });
    }
    sendFeedFrame({
      type: "delta",
      sig: `${sessionId}:sig8q`,
      fromIndex: 8,
      items: [
        {
          role: "assistant",
          kind: "tool_use",
          text: "Proceed with deploy?",
          detail: null,
          isError: false,
          meta: null,
          toolUseId: "toolu_q1",
          question: {
            questions: [
              {
                question: "Proceed with deploy?",
                header: "Confirm",
                options: [{ label: "Yes", description: "Ship it" }],
                multiSelect: false,
              },
            ],
          },
          timestamp: "2026-11-08T09:01:00.000Z",
          toolName: "AskUserQuestion",
          truncated: false,
        },
      ],
      endIndex: 9,
      totalItems: 9,
      prefixFp: `${sessionId}:fp8q`,
    });
    sendFeedFrame({
      type: "state",
      summary: makeSummary(sessionId, {
        status: "working",
        activity: "asking",
        unread: true,
        unreadCount: 6,
        resident: {
          phase: "working",
          turnStartedAt: "2026-11-08T09:00:00.000Z",
          queued: 0,
          background: 0,
        } as never,
      }),
      permissions: [
        {
          requestId: "perm-1",
          state: "pending",
          title: "Run echo ok",
          toolName: "Bash",
          kind: "execute",
          rawInput: { command: "echo ok" },
          options: [
            { id: "allow_once", kind: "allow_once", name: "Allow once" },
            { id: "reject_once", kind: "reject_once", name: "Deny" },
          ],
          askedAt: "2026-11-08T09:01:00.000Z",
        },
      ],
      questions: [
        {
          requestId: "q-1",
          toolUseId: "toolu_q1",
          state: "pending",
          questions: [
            {
              question: "Proceed with deploy?",
              header: "Confirm",
              options: [{ label: "Yes", description: "Ship it" }],
              multiSelect: false,
            },
          ],
          askedAt: "2026-11-08T09:01:00.000Z",
        },
      ],
    });
    // Also push global feed unread update — notifications/unread still track normally while hidden!
    feedStore.publish({
      sessions: [makeSummary(sessionId, { unread: true, unreadCount: 6, activity: "asking" })],
    });
    await new Promise((resolve) => setTimeout(resolve, 60));
  });

  assert.equal(commits, commitsWhileHiddenStart, "0 React commits in hidden screen during 6 deltas + state frames");
  assert.equal(tickerRenders, tickerWhileHiddenStart, "0 ticker renders while hidden");
  assert.equal(
    feedStore.getSnapshot().sessions!.find((s) => s.id === sessionId)?.unreadCount,
    6,
    "unread count in GlobalFeedStore updates normally while screen is hidden (covered session is not attentive)",
  );

  // Switch back to the screen (restore visible + layout box).
  Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 500 });
  const commitsBeforeResume = commits;
  await React.act(async () => {
    setVisibleFn(true);
    await flush();
  });

  const resumeCommits = commits - commitsBeforeResume;
  assert.ok(resumeCommits <= 2, `caught up cleanly on resume (commits=${resumeCommits})`);
  const text = container.textContent ?? "";
  assert.ok(text.includes("message-3") && text.includes("message-7"), "all missed messages rendered in order");
  assert.ok(text.indexOf("message-3") < text.indexOf("message-7"), "message ordering preserved");
  assert.ok(text.includes("Allow once") && text.includes("Run echo ok"), "pending permission arrived and renders on resume");
  assert.ok(text.includes("Proceed with deploy?"), "AskUserQuestion arrived and renders on resume");
  assert.equal(scroller.scrollTop, 420, "unpinned scrollTop restored after display:none hide/show");

  // Also test background browser tab (visibilitychange) pause & resume.
  const origDescriptor = Object.getOwnPropertyDescriptor(document, "visibilityState");
  const setDocVisibility = (state: "visible" | "hidden") => {
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state });
    document.dispatchEvent(new window.Event("visibilitychange"));
  };
  t.after(() => {
    if (origDescriptor) Object.defineProperty(document, "visibilityState", origDescriptor);
  });

  await React.act(async () => {
    setDocVisibility("hidden");
    await flush();
  });
  const commitsTabHidden = commits;
  await React.act(async () => {
    sendFeedFrame({
      type: "delta",
      sig: `${sessionId}:sig9`,
      fromIndex: 9,
      items: [makeItem(9)],
      endIndex: 10,
      totalItems: 10,
      prefixFp: `${sessionId}:fp9`,
    });
    await flush();
  });
  assert.equal(commits, commitsTabHidden, "0 React commits while browser tab is backgrounded");

  await React.act(async () => {
    setDocVisibility("visible");
    await flush();
  });
  assert.ok((container.textContent ?? "").includes("message-9"), "background tab delta caught up immediately on return");

  // Also test pinned (stickToBottom) return: scroll back to bottom, hide, receive
  // new message while hidden, switch back -> scrollTop snaps to new scrollHeight!
  scroller.scrollTop = 1500;
  await React.act(async () => {
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    setVisibleFn(false);
    await flush();
  });
  Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 0 });
  scroller.scrollTop = 0;
  await React.act(async () => {
    sendFeedFrame({
      type: "delta",
      sig: `${sessionId}:sig10`,
      fromIndex: 10,
      items: [makeItem(10)],
      endIndex: 11,
      totalItems: 11,
      prefixFp: `${sessionId}:fp10`,
    });
    await flush();
  });
  Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 500 });
  Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 2400 });
  await React.act(async () => {
    setVisibleFn(true);
    await flush();
  });
  assert.ok((container.textContent ?? "").includes("message-10"), "new message rendered on pinned return");
  assert.equal(scroller.scrollTop, 1900, "stickToBottom clamps scrollTop to maxScrollTop (2400 - 500) on return");

  // Returning from display:none schedules a next-frame rAF clamp guard that fixes stale overshoot,
  // and cancels cleanly if the pane is hidden again before the frame fires.
  const origRaf = globalThis.requestAnimationFrame;
  const origCaf = globalThis.cancelAnimationFrame;
  let nextRaf = 1;
  const pendingRafs = new Map<number, FrameRequestCallback>();
  const cancelledRafs: number[] = [];
  globalThis.requestAnimationFrame = (cb) => {
    const id = nextRaf++;
    pendingRafs.set(id, cb);
    return id;
  };
  globalThis.cancelAnimationFrame = (id) => {
    cancelledRafs.push(id);
    pendingRafs.delete(id);
  };
  try {
    await React.act(async () => {
      setVisibleFn(false);
      await flush();
    });
    pendingRafs.clear();
    cancelledRafs.length = 0;
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 0 });
    scroller.scrollTop = 0;
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 500 });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 2400 });
    await React.act(async () => {
      setVisibleFn(true);
      await flush();
    });
    assert.ok(pendingRafs.size >= 1, "returning from display:none schedules a next-frame clamp guard");
    scroller.scrollTop = 2156;
    await React.act(async () => {
      for (const [id, cb] of [...pendingRafs.entries()]) {
        pendingRafs.delete(id);
        cb(16);
      }
    });
    assert.equal(scroller.scrollTop, 1900, "next-frame clamp guard clamps stale overshoot on display:none return");

    await React.act(async () => {
      setVisibleFn(false);
      await flush();
    });
    pendingRafs.clear();
    cancelledRafs.length = 0;
    await React.act(async () => {
      setVisibleFn(true);
      await flush();
    });
    const scheduledIds = [...pendingRafs.keys()];
    assert.ok(scheduledIds.length >= 1, "second display:none return schedules a next-frame clamp guard");
    await React.act(async () => {
      setVisibleFn(false);
      await flush();
    });
    assert.ok(
      scheduledIds.some((id) => cancelledRafs.includes(id)),
      "hiding pane again cancels pending return clamp rAF",
    );
    assert.equal(pendingRafs.size, 0);
  } finally {
    globalThis.requestAnimationFrame = origRaf;
    globalThis.cancelAnimationFrame = origCaf;
  }

  // Draft persistence across session keys stays intact.
  const draftKey = sessionDraftKey({ machine, source: "claude", id: sessionId });
  await React.act(async () => {
    writeSessionDraft(localStorage, draftKey, "keep this draft");
  });
  assert.equal(readSessionDraftSnapshot(localStorage, draftKey).text, "keep this draft");
});

/* ── 4. Split-screen sibling pane isolation ────────────────────────────────── */

test("PaneTreeView isolates sibling panes: updating pane A causes 0 re-renders in unchanged pane B", async (t) => {
  const machine = "m-split";
  registry.openMachine(
    machine,
    { fetch: async () => Response.json({}), socketUrl: async (p) => p, openSocket: (u) => new FakeSocket(u) },
    { info: constantStore({ key: machine, name: machine, state: "online", since: 0, canManage: true, live: "live" }), ensureLive: () => undefined, hold: () => () => undefined, dispose: () => undefined },
  );

  const renders = { a: 0, b: 0 };
  function CountingPane({ slot, label }: { slot: "a" | "b"; label: string }) {
    renders[slot] += 1;
    return <div data-slot={slot}>{label}</div>;
  }

  let updateState!: (fn: (s: PaneTreeState) => PaneTreeState) => void;
  let bumpParent!: () => void;

  function SplitHarness() {
    const [, setTick] = React.useState(0);
    bumpParent = () => setTick((n) => n + 1);
    const [tree, setTree] = React.useState<PaneTreeState>({
      focusedId: "pane-a",
      root: {
        type: "split",
        id: "split-1",
        direction: "row",
        ratio: 0.5,
        children: [
          { type: "leaf", id: "pane-a", content: { kind: "session", source: "claude", id: "s-1" } },
          { type: "leaf", id: "pane-b", content: { kind: "session", source: "claude", id: "s-2" } },
        ],
      },
    });
    updateState = setTree;
    const api = React.useMemo(() => paneTreeApi(tree, () => undefined), [tree]);
    const renderLeaf = React.useCallback((leaf: LeafNode) => {
      const slot = leaf.id === "pane-a" ? "a" : "b";
      const label = leaf.content.kind === "session" ? leaf.content.id : leaf.content.kind;
      return <CountingPane slot={slot} label={label} />;
    }, []);
    return <PaneTreeView api={api} renderLeaf={renderLeaf} />;
  }

  const root = createRoot(container as never);
  t.after(() => {
    React.act(() => root.unmount());
    registry.closeMachine(machine);
  });
  await React.act(async () => {
    root.render(
      <MachineProvider machine={machine}>
        <SplitHarness />
      </MachineProvider>,
    );
  });
  assert.equal(renders.a, 1);
  assert.equal(renders.b, 1);

  // Re-render parent (like route pathname change on main pane) -> 0 renders in sibling pane B.
  await React.act(async () => bumpParent());
  assert.equal(renders.b, 1, "parent re-render does not re-render memoized sibling pane");

  // Update pane A's session content -> pane A updates, pane B stays at 1 render!
  await React.act(async () => {
    updateState((prev) => ({
      ...prev,
      root: {
        ...(prev.root as Extract<PaneTreeState["root"], { type: "split" }>),
        children: [
          { type: "leaf", id: "pane-a", content: { kind: "session", source: "claude", id: "s-99" } },
          (prev.root as Extract<PaneTreeState["root"], { type: "split" }>).children[1],
        ],
      },
    }));
  });
  assert.equal(renders.a, 2, "updated pane A re-rendered");
  assert.equal(renders.b, 1, "unchanged sibling pane B had 0 re-renders");
});

/* ── 5. Cloud hooks: stable subscribe & WeakMap multi-machine useCopyView ─── */

test("useCloudMode and useCopyView keep stable subscriptions and cache per-mirror snapshots without thrashing", async (t) => {
  let modeSubscribes = 0;
  const transport = {
    current: "live" as const,
    onMode: () => {
      modeSubscribes += 1;
      return () => undefined;
    },
  };

  let mirrorASubscribes = 0;
  let mirrorBSubscribes = 0;
  const makeMirror = (freshestMs: number, countFn: () => void) => ({
    loaded: true,
    hasCopy: true,
    freshestMs,
    onChange: () => {
      countFn();
      return () => undefined;
    },
    whenLoaded: () => Promise.resolve(),
  });
  const mirrorA = makeMirror(1000, () => {
    mirrorASubscribes += 1;
  });
  const mirrorB = makeMirror(2000, () => {
    mirrorBSubscribes += 1;
  });

  const snapshotsA: unknown[] = [];
  const snapshotsB: unknown[] = [];
  let rerender!: () => void;

  function CloudProbe() {
    const [, setN] = React.useState(0);
    rerender = () => setN((n) => n + 1);
    useCloudMode(transport as never);
    snapshotsA.push(useCopyView(mirrorA as never));
    snapshotsB.push(useCopyView(mirrorB as never));
    return null;
  }

  const root = createRoot(container as never);
  t.after(() => React.act(() => root.unmount()));
  await React.act(async () => {
    root.render(<CloudProbe />);
  });
  await React.act(async () => rerender());
  await React.act(async () => rerender());

  assert.equal(modeSubscribes, 1, "useCloudMode subscribes once across re-renders");
  assert.equal(mirrorASubscribes, 1, "useCopyView(mirrorA) subscribes once across re-renders");
  assert.equal(mirrorBSubscribes, 1, "useCopyView(mirrorB) subscribes once across re-renders");
  assert.equal(snapshotsA[0], snapshotsA.at(-1), "mirrorA keeps stable CopyView identity even with mirrorB mounted");
  assert.equal(snapshotsB[0], snapshotsB.at(-1), "mirrorB keeps stable CopyView identity even with mirrorA mounted");
});

/* ── 6. Terminal visibility stays true in background tab ───────────────────── */

test("PaneLeafContent keeps XtermPane visible on background tabs via usePaneTreeVisible and hides it only when its screen hides", async (t) => {
  const origDescriptor = Object.getOwnPropertyDescriptor(document, "visibilityState");
  const setDocVisibility = (state: "visible" | "hidden") => {
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state });
    document.dispatchEvent(new window.Event("visibilitychange"));
  };
  t.after(() => {
    if (origDescriptor) Object.defineProperty(document, "visibilityState", origDescriptor);
  });

  const machine = "m-term-vis";
  registry.openMachine(
    machine,
    {
      fetch: async (req: Request) => {
        const pathname = new URL(req.url).pathname;
        if (pathname === "/api/terminals") {
          return Response.json({ terminals: [{ id: "term-1", title: "zsh" }] });
        }
        return Response.json({});
      },
      socketUrl: async (p) => p,
      openSocket: (url) => new FakeSocket(url),
    },
    {
      info: constantStore({ key: machine, name: machine, state: "online", since: 0, canManage: true, live: "live" }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    },
  );

  let observed = { tree: true, full: true };
  let setTreeVis!: (v: boolean) => void;
  function Probe() {
    observed = { tree: usePaneTreeVisible(), full: usePaneVisible() };
    return null;
  }
  function Host() {
    const [treeVis, setTree] = React.useState(true);
    setTreeVis = setTree;
    return (
      <PaneVisibilityProvider visible={treeVis}>
        <Probe />
        <PaneLeafContent
          content={{ kind: "terminal", id: "term-1" }}
          onChange={() => undefined}
          onClose={() => undefined}
        />
      </PaneVisibilityProvider>
    );
  }

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const root = createRoot(container as never);
  t.after(() => {
    React.act(() => root.unmount());
    registry.closeMachine(machine);
  });
  await React.act(async () => {
    setDocVisibility("visible");
    root.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={machine}>
          <Host />
        </MachineProvider>
      </QueryClientProvider>,
    );
    await flush();
  });
  await until("terminal pane mounted", () => container.querySelector('[data-xterm-pane="term-1"]') !== null);
  const termEl = () => container.querySelector<HTMLElement>('[data-xterm-pane="term-1"]')!;
  assert.deepEqual(observed, { tree: true, full: true });
  assert.equal(termEl().dataset.xtermVisible, "true");
  assert.notEqual(termEl().className, "hidden");

  // Backgrounding the browser tab pauses `usePaneVisible`, while `PaneLeafContent`
  // passes `usePaneTreeVisible()` to `XtermPane` so the terminal is NOT hidden.
  await React.act(async () => {
    setDocVisibility("hidden");
    await flush();
  });
  assert.deepEqual(observed, { tree: true, full: false });
  assert.equal(termEl().dataset.xtermVisible, "true", "background browser tab keeps XtermPane visible");
  assert.notEqual(termEl().className, "hidden", "background browser tab does not apply display:none to terminal");

  // Hiding the screen tree itself hides both the hook and XtermPane.
  await React.act(async () => {
    setDocVisibility("visible");
    setTreeVis(false);
    await flush();
  });
  assert.deepEqual(observed, { tree: false, full: false });
  assert.equal(termEl().dataset.xtermVisible, "false", "hidden screen sets XtermPane visible=false");
  assert.equal(termEl().className, "hidden");
});

/* ── 7. MainOutlet occlusion matcher ───────────────────────────────────────── */

test("isMainOutletCovered matches screen/app overlays and leaves routed session/machine paths visible", () => {
  assert.equal(isMainOutletCovered("/screens/scr-1"), true);
  assert.equal(isMainOutletCovered("/apps/vscode-1"), true);
  assert.equal(isMainOutletCovered("/sessions"), false);
  assert.equal(isMainOutletCovered("/sessions/claude/s1"), false);
  assert.equal(isMainOutletCovered("/m/dev-1/sessions/claude/s1"), false);
  assert.equal(isMainOutletCovered("/m/dev-1/screens/scr-1"), false);
});

/* ── 8. feed-persist warmFeedIndex error/timeout vs missing key ────────────── */

test("warmFeedIndex leaves failed/timed-out IDB reads unknown (null), while missing key (null) records empty miss", async (t) => {
  resetKnownFeedIndexes();
  t.after(() => resetKnownFeedIndexes());

  // Failed/timed-out cacheTransact resolves to `undefined` -> must NOT mark index empty!
  await warmFeedIndex("feeds", (async () => undefined) as never);
  assert.equal(
    devicePersistFor(LOCAL).has?.("claude/any"),
    null,
    "failed/timed-out warm leaves has() unknown (null) so open() still tries load()",
  );

  // Genuine missing key (`request.result === undefined` -> callback passes `null`) records empty index.
  await warmFeedIndex("feeds", (async (_mode, act) =>
    new Promise((resolve) => {
      const store = {
        get: () => {
          const req = { result: undefined as unknown, onsuccess: null as (() => void) | null };
          queueMicrotask(() => req.onsuccess?.());
          return req;
        },
      };
      act(store as never, resolve);
    })) as never);
  assert.equal(
    devicePersistFor(LOCAL).has?.("claude/any"),
    false,
    "confirmed missing index key marks uncached sessions as definite miss (false)",
  );

  // Existing index array reports true for present keys and false for absent keys.
  resetKnownFeedIndexes();
  await warmFeedIndex("feeds", (async (_mode, act) =>
    new Promise((resolve) => {
      const store = {
        get: () => {
          const req = { result: ["claude/present"] as unknown, onsuccess: null as (() => void) | null };
          queueMicrotask(() => req.onsuccess?.());
          return req;
        },
      };
      act(store as never, resolve);
    })) as never);
  assert.equal(devicePersistFor(LOCAL).has?.("claude/present"), true);
  assert.equal(devicePersistFor(LOCAL).has?.("claude/absent"), false);
});

/* ── 9. MachineLink hover debounce, mouseleave/unmount cancel, pointerdown ─── */

test("MachineLink debounces hover prefetch (250ms), cancels on leave/unmount, and prefetches immediately on pointerdown", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const machine = "m-link-prefetch";
  const sockets: FakeSocket[] = [];
  registry.openMachine(
    machine,
    {
      fetch: async () => Response.json({}),
      socketUrl: async (p) => p,
      openSocket: (url) => {
        const s = new FakeSocket(url);
        sockets.push(s);
        return s;
      },
    },
    {
      info: constantStore({ key: machine, name: machine, state: "online", since: 0, canManage: true, live: "live" }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    },
  );
  // Pre-seed feed hub with an open shared socket so pool.prefetch sends a `sub` frame.
  const hub = feedHubFor(machine);
  const rootRoute = router.createRootRoute({
    component: () => (
      <MachineProvider machine={machine}>
        <MachineLink to="/sessions/$source/$id" params={{ source: "claude", id: "s-hover" }}>
          Hover Link
        </MachineLink>
        <MachineLink to="/sessions/$source/$id" params={{ source: "claude", id: "s-down" }}>
          Down Link
        </MachineLink>
        <MachineLink to="/sessions/$source/$id" params={{ source: "claude", id: "s-unmount" }}>
          Unmount Link
        </MachineLink>
      </MachineProvider>
    ),
  });
  const sessionRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/sessions/$source/$id",
    component: () => null,
  });
  const r = router.createRouter({
    routeTree: rootRoute.addChildren([sessionRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await r.load();

  const root = createRoot(container as never);
  t.after(() => {
    React.act(() => root.unmount());
    hub.shutdown();
    registry.closeMachine(machine);
  });

  await React.act(async () => {
    root.render(<router.RouterProvider router={r} />);
    await flush();
  });

  const links = [...container.querySelectorAll("a")];
  const hoverLink = links.find((a) => a.textContent === "Hover Link")!;
  const downLink = links.find((a) => a.textContent === "Down Link")!;
  const unmountLink = links.find((a) => a.textContent === "Unmount Link")!;
  assert.ok(hoverLink && downLink && unmountLink);

  // Quick hover (< 250ms) then mouseleave cancels timer -> 0 sockets opened.
  await React.act(async () => {
    hoverLink.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    t.mock.timers.tick(150);
    hoverLink.dispatchEvent(new window.MouseEvent("mouseout", { bubbles: true }));
    t.mock.timers.tick(200);
    await flush();
  });
  assert.equal(sockets.length, 0, "brief hover (<250ms) cancelled by mouseleave opens 0 sockets");

  // Sustained hover (>= 250ms) triggers session prefetch right at the debounce threshold.
  await React.act(async () => {
    hoverLink.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    t.mock.timers.tick(249);
    await flush();
  });
  assert.equal(sockets.length, 0, "hover does not prefetch before 250ms");
  await React.act(async () => {
    t.mock.timers.tick(1);
    await flush();
  });
  assert.equal(sockets.length, 1, "sustained 250ms hover opens shared hub socket for prefetch");
  const hubSock = sockets[0]!;
  await React.act(async () => {
    hubSock.open();
    hubSock.frame({ type: "hello" });
    await flush();
  });
  const sentSubIds = () =>
    hubSock.sent
      .map((raw) => JSON.parse(raw) as { type?: string; feeds?: { id?: string }[] })
      .filter((m) => m.type === "sub")
      .flatMap((m) => (m.feeds ?? []).map((f) => f.id));
  assert.ok(sentSubIds().includes("s-hover"), "sustained 250ms hover subscribes to hovered session");

  // pointerdown prefetches immediately without waiting 250ms.
  await React.act(async () => {
    downLink.dispatchEvent(new window.Event("pointerdown", { bubbles: true }));
    await flush();
  });
  assert.ok(sentSubIds().includes("s-down"), "pointerdown triggers immediate session prefetch");

  // Hover then unmount before 250ms cleans up timer cleanly -> no prefetch for unmounted link.
  await React.act(async () => {
    unmountLink.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    t.mock.timers.tick(100);
    root.unmount();
    t.mock.timers.tick(300);
    await flush();
  });
  assert.ok(!sentSubIds().includes("s-unmount"), "unmount clears pending hover timer cleanly");
});

/* ── 10. ScreensProvider stability, screen isolation, WS polling & resync ──── */

test("ScreensProvider keeps ScreensActionsContext stable across edits, isolates screen B treeApi, pauses polling on live WS, and resyncs on reconnect", async (t) => {
  const scheduled = new Map<number, { fn: () => void; ms: number }>();
  let nextIntervalId = 1;
  const origSetInterval = globalThis.setInterval;
  const origClearInterval = globalThis.clearInterval;
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    const id = nextIntervalId++;
    scheduled.set(id, { fn, ms: ms ?? 0 });
    return id as unknown as ReturnType<typeof setInterval>;
  }) as typeof setInterval;
  globalThis.clearInterval = ((id: ReturnType<typeof setInterval>) => {
    scheduled.delete(id as unknown as number);
  }) as typeof clearInterval;
  t.after(() => {
    globalThis.setInterval = origSetInterval;
    globalThis.clearInterval = origClearInterval;
  });
  const pollTimers = () => [...scheduled.values()].filter((s) => s.ms === 15_000);

  const machine = "m-screens-prov";
  const sockets: FakeSocket[] = [];
  let screenGetCount = 0;
  const makeScreen = (id: string, sessionId: string) => ({
    id,
    title: `Screen ${id}`,
    emoji: "",
    order: id === "scr-a" ? 0 : 1,
    revision: 1,
    updatedAt: "2026-11-08T09:00:00.000Z",
    tree: {
      focusedId: `leaf-${id}`,
      root: { type: "leaf", id: `leaf-${id}`, content: { kind: "session", source: "claude", id: sessionId } },
    },
  });
  let serverScreens = [makeScreen("scr-a", "sa-1"), makeScreen("scr-b", "sb-1")];

  registry.openMachine(
    machine,
    {
      fetch: async (req: Request) => {
        const pathname = new URL(req.url).pathname;
        if (pathname === "/api/screens" && req.method === "GET") {
          screenGetCount += 1;
          return Response.json({ listRevision: screenGetCount, screens: serverScreens });
        }
        if (pathname.startsWith("/api/screens/") && req.method === "PUT") {
          return Response.json({ revision: 2 });
        }
        return Response.json({});
      },
      socketUrl: async (p) => p,
      openSocket: (url) => {
        const s = new FakeSocket(url);
        sockets.push(s);
        return s;
      },
    },
    {
      info: constantStore({ key: machine, name: machine, state: "online", since: 0, canManage: true, live: "live" }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    },
  );

  const actionRefs: unknown[] = [];
  const screenBApiRefs: unknown[] = [];
  let editScreenA!: () => void;

  function ActionsConsumer() {
    const actions = useScreenActions();
    actionRefs.push(actions);
    return null;
  }

  function ScreensProbe() {
    const { treeApiFor } = useScreens();
    const apiA = treeApiFor("scr-a");
    const apiB = treeApiFor("scr-b");
    if (apiB) screenBApiRefs.push(apiB);
    editScreenA = () => {
      apiA?.setPaneContent("leaf-scr-a", { kind: "session", source: "claude", id: "sa-2" });
    };
    return <ActionsConsumer />;
  }

  const rootRoute = router.createRootRoute({
    component: () => (
      <ScreensProvider>
        <ScreensProbe />
      </ScreensProvider>
    ),
  });
  const r = router.createRouter({
    routeTree: rootRoute,
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await r.load();

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const root = createRoot(container as never);
  t.after(() => {
    React.act(() => root.unmount());
    feedHubFor(machine).shutdown();
    registry.closeMachine(machine);
  });

  await React.act(async () => {
    root.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={machine}>
          <GlobalFeedProvider>
            <router.RouterProvider router={r} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await flush();
  });

  await until("screens fetched", () => screenBApiRefs.length >= 1);
  await until("hub socket opened", () => sockets.some((s) => s.url.startsWith("/api/events")));
  const hub = sockets.find((s) => s.url.startsWith("/api/events"))!;

  // While WS is not yet live, the 15s fallback polling interval is active and fetches screens.
  await until("15s fallback poll registered while WS disconnected", () => pollTimers().length === 1);
  const getsBeforePoll = screenGetCount;
  await React.act(async () => {
    pollTimers()[0]!.fn();
    await flush();
  });
  await until("15s fallback poll triggered GET /api/screens", () => screenGetCount > getsBeforePoll);

  // Mark WS live -> screens:resync triggers refetch once, and live WS clears the 15s polling interval.
  const getsBeforeLive = screenGetCount;
  await React.act(async () => {
    hub.open();
    hub.frame({ type: "hello" });
    hub.frame({ type: "sessions:snapshot", sessions: [] });
    await flush();
  });
  await until("screens resynced on WS snapshot", () => screenGetCount > getsBeforeLive);
  assert.equal(pollTimers().length, 0, "live WS pauses 15s fallback polling interval");
  const getsAfterLive = screenGetCount;

  // Edit screen A -> screen B keeps the exact same cached treeApi identity, and
  // ScreensActionsContext keeps the exact same object identity.
  const actionsBeforeEdit = actionRefs.at(-1);
  const screenBApiBeforeEdit = screenBApiRefs.at(-1);
  await React.act(async () => {
    editScreenA();
    await flush();
  });
  assert.equal(screenBApiRefs.at(-1), screenBApiBeforeEdit, "editing screen A preserves screen B treeApi identity");
  assert.equal(actionRefs.at(-1), actionsBeforeEdit, "ScreensActionsContext stays referentially stable across edits");

  // Reconnect WS -> sessions:snapshot emits screens:resync and refreshes screens list.
  serverScreens = [makeScreen("scr-a", "sa-2")];
  await React.act(async () => {
    hub.frame({ type: "sessions:snapshot", sessions: [] });
    await flush();
  });
  await until("screens refreshed on WS resync", () => screenGetCount > getsAfterLive);
  assert.equal(pollTimers().length, 0, "polling remains paused while WS stays connected");

  // Disconnecting WS re-enables the 15s fallback polling interval.
  await React.act(async () => {
    hub.close();
    await flush();
  });
  await until("15s fallback poll re-enabled after WS disconnect", () => pollTimers().length === 1);
});

/* ── 11. BackgroundTaskPanel pauses 30s timer while hidden and refreshes once on resume ── */

test("BackgroundTaskPanel renders once on mount, clears interval while hidden, and refreshes elapsed in one render on resume", async (t) => {
  const scheduled = new Map<number, { fn: () => void; ms: number }>();
  let nextId = 1;
  const origSet = globalThis.setInterval;
  const origClear = globalThis.clearInterval;
  const origNow = Date.now;
  let fakeNow = 1_750_000_000_000;
  Date.now = () => fakeNow;
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    const id = nextId++;
    scheduled.set(id, { fn, ms: ms ?? 0 });
    return id as unknown as ReturnType<typeof setInterval>;
  }) as typeof setInterval;
  globalThis.clearInterval = ((id: ReturnType<typeof setInterval>) => {
    scheduled.delete(id as unknown as number);
  }) as typeof clearInterval;
  t.after(() => {
    Date.now = origNow;
    globalThis.setInterval = origSet;
    globalThis.clearInterval = origClear;
  });

  let renders = 0;
  let setVis!: (v: boolean) => void;
  const panel = {
    count: 1,
    subtasks: [
      {
        id: "bg-1",
        toolUseId: "tu-1",
        description: "Build project",
        prompt: "Run build",
        status: "running" as const,
        startedAt: new Date(fakeNow - 60_000).toISOString(),
        durationMs: null,
        agentId: null,
        sessionId: null,
        outputFile: null,
        summary: null,
      },
    ],
  };

  function Host() {
    const [visible, setVisible] = React.useState(true);
    setVis = setVisible;
    return (
      <PaneVisibilityProvider visible={visible}>
        <React.Profiler
          id="bg-panel"
          onRender={() => {
            renders += 1;
          }}
        >
          <BackgroundTaskPanel panel={panel as never} />
        </React.Profiler>
      </PaneVisibilityProvider>
    );
  }

  const root = createRoot(container as never);
  t.after(() => React.act(() => root.unmount()));
  await React.act(async () => {
    root.render(<Host />);
    await flush();
  });
  assert.equal(renders, 1, "initial visible mount renders once without an extra catch-up commit");
  assert.equal(scheduled.size, 1, "visible BackgroundTaskPanel registers 1 30s interval");
  assert.match(container.textContent ?? "", /\b1m\b/, "initial render shows 1m elapsed");

  // Hide screen: interval is cleared and elapsed text stays frozen while time advances.
  await React.act(async () => {
    setVis(false);
    await flush();
  });
  assert.equal(scheduled.size, 0, "hiding screen clears BackgroundTaskPanel 30s interval");
  const rendersWhileHidden = renders;
  fakeNow += 120_000;
  await React.act(async () => {
    await flush();
  });
  assert.equal(renders, rendersWhileHidden, "0 renders while hidden");
  assert.match(container.textContent ?? "", /\b1m\b/, "elapsed stays frozen while hidden");

  // Resume screen: updates elapsed from 1m -> 3m in a single render and restarts 30s interval.
  await React.act(async () => {
    setVis(true);
    await flush();
  });
  assert.equal(renders, rendersWhileHidden + 1, "resuming from hidden refreshes in a single commit without double-render");
  assert.equal(scheduled.size, 1, "resuming restores the 30s interval");
  assert.match(container.textContent ?? "", /\b3m\b/, "resuming immediately shows updated 3m elapsed time");
});

/* ── 12. Shared useTicker clock + hidden-pane / background-tab pause ───────── */

test("useTicker preserves shared-clock semantics alongside hidden-screen and background-tab timer pausing", async (t) => {
  const scheduled = new Map<number, { fn: () => void; ms: number }>();
  let nextId = 1;
  const origSet = globalThis.setInterval;
  const origClear = globalThis.clearInterval;
  const origNow = Date.now;
  let fakeNow = 1_750_000_000_000;
  Date.now = () => fakeNow;
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    const id = nextId++;
    scheduled.set(id, { fn, ms: ms ?? 0 });
    return id as unknown as ReturnType<typeof setInterval>;
  }) as typeof setInterval;
  globalThis.clearInterval = ((id: ReturnType<typeof setInterval>) => {
    scheduled.delete(id as unknown as number);
  }) as typeof clearInterval;

  const origVis = Object.getOwnPropertyDescriptor(document, "visibilityState");
  let visState: DocumentVisibilityState = "visible";
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visState });

  t.after(() => {
    Date.now = origNow;
    globalThis.setInterval = origSet;
    globalThis.clearInterval = origClear;
    if (origVis) Object.defineProperty(document, "visibilityState", origVis);
  });

  const renders = { a: 0, b: 0 };
  function ClockProbe({ id, ms, active }: { id: "a" | "b"; ms: number; active: boolean }) {
    const now = useTicker(ms, active);
    renders[id] += 1;
    return <span data-probe={id}>{now}</span>;
  }

  let setState!: (next: { visA: boolean; visB: boolean; actA: boolean; actB: boolean; msA: number }) => void;
  function Harness() {
    const [s, _set] = React.useState({ visA: true, visB: true, actA: true, actB: true, msA: 1_000 });
    setState = _set;
    return (
      <>
        <PaneVisibilityProvider visible={s.visA}>
          <ClockProbe id="a" ms={s.msA} active={s.actA} />
        </PaneVisibilityProvider>
        <PaneVisibilityProvider visible={s.visB}>
          <ClockProbe id="b" ms={1_000} active={s.actB} />
        </PaneVisibilityProvider>
      </>
    );
  }

  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await React.act(async () => root.unmount());
    host.remove();
  });

  const read = (id: "a" | "b") => Number(host.querySelector(`[data-probe="${id}"]`)?.textContent);

  // 1. Two visible consumers share 1 setInterval in lockstep.
  await React.act(async () => root.render(<Harness />));
  assert.equal(scheduled.size, 1, "two visible consumers share one interval");
  assert.equal(read("a"), 1_750_000_000_000);
  assert.equal(read("b"), 1_750_000_000_000);

  fakeNow += 3_000;
  await React.act(async () => {
    [...scheduled.values()][0]!.fn();
  });
  assert.equal(read("a"), 1_750_000_003_000);
  assert.equal(read("b"), 1_750_000_003_000);

  // 2. Hide screen B: shared timer stays alive for A, B freezes at last tick and skips ticks.
  await React.act(async () => setState({ visA: true, visB: false, actA: true, actB: true, msA: 1_000 }));
  assert.equal(scheduled.size, 1, "shared interval stays active while screen A is still visible");
  const bRendersWhileHidden = renders.b;
  fakeNow += 4_000;
  await React.act(async () => {
    [...scheduled.values()][0]!.fn();
  });
  assert.equal(read("a"), 1_750_000_007_000, "visible screen A keeps advancing");
  assert.equal(read("b"), 1_750_000_003_000, "hidden screen B freezes at its last observed tick");
  assert.equal(renders.b, bRendersWhileHidden, "hidden screen B skips renders on ticks");

  // 3. Hide screen A as well -> 0 timers while all keep-alive screens are hidden.
  await React.act(async () => setState({ visA: false, visB: false, actA: true, actB: true, msA: 1_000 }));
  assert.equal(scheduled.size, 0, "hiding the last visible screen clears the shared interval");
  assert.equal(read("a"), 1_750_000_007_000, "screen A freezes at its last observed tick (not mount time)");

  // 4. Advance clock while hidden, resume screen B -> snaps to fresh Date.now(); resume A -> shares 1 timer.
  fakeNow += 10_000;
  await React.act(async () => setState({ visA: false, visB: true, actA: true, actB: true, msA: 1_000 }));
  assert.equal(scheduled.size, 1, "resuming screen B recreates a single shared interval");
  assert.equal(read("b"), 1_750_000_017_000, "resumed screen B snaps immediately to fresh Date.now()");

  await React.act(async () => setState({ visA: true, visB: true, actA: true, actB: true, msA: 1_000 }));
  assert.equal(scheduled.size, 1, "resuming screen A joins the existing shared interval");
  assert.equal(read("a"), 1_750_000_017_000, "resumed screen A reads lockstep timestamp");

  // 5. Backgrounding the browser tab pauses the shared interval (0 timers) and freezes values;
  // returning to foreground refreshes immediately to fresh Date.now().
  visState = "hidden";
  await React.act(async () => {
    document.dispatchEvent(new window.Event("visibilitychange"));
  });
  assert.equal(scheduled.size, 0, "background browser tab clears shared intervals");
  assert.equal(read("a"), 1_750_000_017_000, "background tab preserves last tick");

  fakeNow += 15_000;
  visState = "visible";
  await React.act(async () => {
    document.dispatchEvent(new window.Event("visibilitychange"));
  });
  assert.equal(scheduled.size, 1, "foreground return restores one shared interval");
  assert.equal(read("a"), 1_750_000_032_000, "foreground return refreshes immediately");
  assert.equal(read("b"), 1_750_000_032_000, "both consumers catch up in lockstep on foreground return");

  // 6. Deactivating (active=false) freezes on last tick and clears interval when all inactive.
  await React.act(async () => setState({ visA: true, visB: true, actA: false, actB: false, msA: 1_000 }));
  assert.equal(scheduled.size, 0, "deactivating all consumers clears the shared interval");
  assert.equal(read("a"), 1_750_000_032_000, "inactive consumer stays frozen at last tick");

  // 7. Invalid intervals (0, negative, NaN) cache safely even when Date.now() advances per call and create 0 timers.
  Date.now = () => ++fakeNow;
  for (const bad of [0, -100, Number.NaN]) {
    const before = renders.a;
    await React.act(async () => setState({ visA: true, visB: false, actA: true, actB: false, msA: bad }));
    assert.equal(renders.a - before, 1, `invalid interval ${String(bad)} renders once stably without loop`);
    assert.equal(scheduled.size, 0, `invalid interval ${String(bad)} creates 0 timers`);
  }
});
