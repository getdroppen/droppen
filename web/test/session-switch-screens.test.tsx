// Session switch waterfall elimination, intent prefetch, hidden keep-alive
// screen pause/catch-up (Option A), background-tab pause, and split-pane
// render isolation.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { installLiveDom, until } from "./live-dom.js";

const container = installLiveDom({ act: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
(globalThis as Record<string, unknown>).ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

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
const {
  createSessionFeedPool,
  HYDRATE_WAIT_MS,
} = await import("../src/features/sessions/session-feed-pool.js");
type FeedPoolDeps = import("../src/features/sessions/session-feed-pool.js").FeedPoolDeps;
type FeedSocket = import("../src/features/sessions/session-feed-pool.js").FeedSocket;
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
const { createGlobalFeedStore, GlobalFeedContext, GlobalFeedProvider, feedHubFor, machineFeedFor } = await import("../src/app/global-feed.js");
const { PaneVisibilityProvider } = await import("../src/app/pane-visibility.js");
const { PaneTreeView } = await import("../src/app/pane-tree-view.js");
const { paneTreeApi } = await import("../src/app/pane-tree.js");
type LeafNode = import("../src/app/pane-tree.js").LeafNode;
type PaneTreeState = import("../src/app/pane-tree.js").PaneTreeState;
const { useFirstUnread } = await import("../src/features/sessions/first-unread-view.js");
const { SessionDetailInner } = await import("../src/features/sessions/session-detail.js");
const { useCloudMode } = await import("../src/features/machines/copy-mode.js");
const { useCopyView } = await import("../src/features/cloud/context.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { sessionDraftKey, writeSessionDraft, readSessionDraftSnapshot } = await import("../src/features/sessions/session-draft.js");
const { useTicker } = await import("../src/lib/ticker.js");
type Transport = import("../src/lib/transport/types.js").Transport;
type MachineInfo = import("../src/lib/machines/runtime.js").MachineInfo;
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];

class FakeSocket implements FeedSocket {
  readyState = 0;
  closed = false;
  sent: string[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  constructor(readonly url: string) {}
  send(data: string) {
    this.sent.push(data);
  }
  close() {
    if (this.closed) return;
    this.closed = true;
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
  assert.ok(HYDRATE_WAIT_MS <= 50, `bounded fallback wait is tight (${HYDRATE_WAIT_MS}ms)`);
});

test("pool.prefetch warms socket ahead of acquire, respects idleSockets cap, and draws instantly on switch", async (t) => {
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
  const pool = createSessionFeedPool(deps, { cached: 8, idleSockets: 2, idleMs: 60_000 });
  t.after(() => pool.dispose());

  // Hover/pointerdown on s1, s2, s3: idleSockets=2 evicts oldest prefetched socket (s1).
  pool.prefetch("claude", "s1", 5_000);
  await flush();
  pool.prefetch("claude", "s2", 5_000);
  await flush();
  pool.prefetch("claude", "s3", 5_000);
  await flush();

  assert.equal(sockets.length, 3);
  assert.equal(sockets[0]!.closed, true, "oldest prefetched socket evicted to respect idleSockets cap");
  assert.equal(sockets[1]!.closed, false);
  assert.equal(sockets[2]!.closed, false);

  // s3 finishes snapshot before user releases click -> acquire draws immediately with 0 extra sockets.
  sockets[2]!.open();
  sockets[2]!.frame(makeSnapshot("s3", 4));
  const feed3 = pool.feed("claude", "s3");
  const release3 = pool.acquire(feed3, { current: true });
  await flush();
  assert.equal(sockets.length, 3, "acquire reuses prefetched socket");
  assert.equal(feed3.getView().data?.items.length, 4, "prefetched window is available on first frame");

  // Unopened prefetched s2 closes after its short idle timeout.
  t.mock.timers.tick(5_100);
  await flush();
  assert.equal(sockets[1]!.closed, true, "unopened prefetched socket closes after prefetch idleMs");
  assert.equal(sockets[2]!.closed, false, "acquired socket stays open");
  release3();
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

/* ── 3. Option A hidden screen & background tab pause + single catch-up ────── */

test("hidden keep-alive screen pauses WS renders and 1s timers, catches up messages/permissions/questions in 1 commit, and preserves scroll", async (t) => {
  const machine = "m-option-a";
  const sessionId = "sess-opt-a";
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

  // Cold-loading header shows session title immediately without blank chrome flash.
  assert.ok((container.textContent ?? "").includes(`Session ${sessionId}`), "header title shown during cold load");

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

  // Hide the keep-alive screen (Option A: DOM kept, visibility -> false).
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
