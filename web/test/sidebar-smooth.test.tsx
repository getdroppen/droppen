// Regression tests for sidebar smoothness:
// 1. Shared `useTicker` clock (1 setInterval per cadence, 0 mount double-renders, live refresh, clean teardown)
// 2. Single shared `<ContextMenu>` across the whole sidebar (1 document contextmenu listener),
//    every SessionRow & GroupHeader menu item (pin/unpin, rename, copy id/agent name, archive,
//    new session here, archive all, read-only), highlight ring (`data-popup-open`), and keyboard nav (Arrows/Escape)
// 3. `GroupHeader` memoization (untouched groups skip re-render on delta, changed group updates),
//    start-time group ordering with in-group session movement, and `SessionChildRow` `through` memo
// 4. Filter input (title/cwd case-insensitive), pinning above groups, `readLocally` zero-alloc no-op
// 5. `Panel` collapse/expand and rAF-throttled drag-to-resize
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { JsonFakeSocket as FakeSocket } from "./fake-socket.js";
import { installLiveDom, until } from "./live-dom.js";

const container = installLiveDom({ act: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");

// Let ResizeObserver report a real viewport box for the virtualized sidebar container.
class SizingResizeObserver {
  constructor(private readonly cb: ResizeObserverCallback) {}
  observe(target: Element) {
    const h = (target as HTMLElement).className?.includes("overflow-y-auto") ? 900 : 53;
    const rect = { x: 0, y: 0, top: 0, left: 0, right: 300, bottom: h, width: 300, height: h, toJSON() {} } as DOMRectReadOnly;
    this.cb(
      [{ target, contentRect: rect, borderBoxSize: [{ blockSize: h, inlineSize: 300 }], contentBoxSize: [{ blockSize: h, inlineSize: 300 }], devicePixelContentBoxSize: [] } as unknown as ResizeObserverEntry],
      this as unknown as ResizeObserver,
    );
  }
  unobserve() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver = SizingResizeObserver;
(window as unknown as Record<string, unknown>).ResizeObserver = SizingResizeObserver;
(globalThis as Record<string, unknown>).DOMRect ??= class FakeDOMRect {
  constructor(
    public x = 0,
    public y = 0,
    public width = 0,
    public height = 0,
  ) {}
  get top() {
    return this.y;
  }
  get left() {
    return this.x;
  }
  get right() {
    return this.x + this.width;
  }
  get bottom() {
    return this.y + this.height;
  }
  static fromRect(r?: { x?: number; y?: number; width?: number; height?: number }) {
    return new FakeDOMRect(r?.x ?? 0, r?.y ?? 0, r?.width ?? 0, r?.height ?? 0);
  }
  toJSON() {
    return { x: this.x, y: this.y, width: this.width, height: this.height };
  }
};

// Align `AbortController` to jsdom's realm so Base UI's `{ signal }` listener
// cleanup works natively without stripping `signal`.
if (typeof window.AbortController === "function") {
  (globalThis as unknown as { AbortController: typeof AbortController }).AbortController = window.AbortController;
  (globalThis as unknown as { AbortSignal: typeof AbortSignal }).AbortSignal = window.AbortSignal;
}

// Track `document.addEventListener("contextmenu", ...)` counts, passing all
// listener options (including `signal`) through untouched.
let activeDocContextListeners = 0;
const origDocAdd = document.addEventListener.bind(document);
const origDocRemove = document.removeEventListener.bind(document);
document.addEventListener = ((type: string, listener: EventListenerOrEventListenerObject, opts?: unknown) => {
  if (type === "contextmenu") activeDocContextListeners++;
  return origDocAdd(type, listener, opts as AddEventListenerOptions);
}) as typeof document.addEventListener;
document.removeEventListener = ((type: string, listener: EventListenerOrEventListenerObject, opts?: unknown) => {
  if (type === "contextmenu") activeDocContextListeners = Math.max(0, activeDocContextListeners - 1);
  return origDocRemove(type, listener, opts as EventListenerOptions);
}) as typeof document.removeEventListener;

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});

const { Profiler, act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { useTicker } = await import("../src/lib/ticker.js");
const { Panel, PanelHeader } = await import("../src/components/panel.js");
const { readLocally } = await import("../src/features/sessions/session-attention.js");
const {
  buildSessionList,
  compareSessions,
  matchesQuery,
} = await import("../src/features/sessions/session-list-model.js");
const { GroupHeader, SessionChildRow, SessionRowMenu, SessionsLayout } = await import("../src/features/sessions/sessions-layout.js");
const { ContextMenu, ContextMenuTrigger } = await import("../src/components/ui/context-menu.js");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];
type SessionChild = import("../src/api/schema.js").components["schemas"]["SessionChild"];

function makeSession(over: Partial<SessionSummary> & Pick<SessionSummary, "id">): SessionSummary {
  return {
    source: "claude",
    title: `Session ${over.id}`,
    cwd: "/home/demo/alpha",
    filePath: `/tmp/${over.id}.jsonl`,
    gitBranch: "main",
    repoKey: null,
    createdAt: "2026-12-01T00:00:00.000Z",
    updatedAt: "2026-12-01T00:10:00.000Z",
    sizeBytes: 1024,
    scope: "owned",
    status: "idle",
    activity: "idle",
    attentionAt: null,
    unread: false,
    unreadCount: 0,
    pinned: false,
    resident: null,
    claudeRoot: "managed",
    agentName: null,
    acpAgent: null,
    children: [],
    ...over,
  } as SessionSummary;
}

const sockets: FakeSocket[] = [];
const apiCalls: { method: string; path: string }[] = [];
let sessionGrouping: "flat" | "directory" = "directory";

const transport = {
  fetch: async (req: Request) => {
    const path = new URL(req.url).pathname;
    apiCalls.push({ method: req.method, path });
    if (path === "/api/prefs") {
      return Response.json({
        composerSend: "enter",
        sessionGrouping,
        transcriptStyle: "flat",
        fontSize: "default",
        language: "en",
        renderMath: true,
        renderDiagrams: true,
      });
    }
    if (path.endsWith("/archive") || path.endsWith("/pin") || path.endsWith("/title")) {
      return Response.json({ ok: true });
    }
    return Response.json({});
  },
  socketUrl: async (p: string) => p,
  openSocket: (url: string) => {
    const s = new FakeSocket(url);
    sockets.push(s);
    return s;
  },
};

registry.openMachine(LOCAL, transport as never, {
  info: constantStore({
    key: LOCAL,
    name: "local",
    state: "online" as const,
    since: 0,
    canManage: true,
    live: "live" as const,
  }),
  ensureLive: () => undefined,
  hold: () => () => undefined,
  dispose: () => undefined,
});

/* ── 1. Shared `useTicker` clock ────────────────────────────────────────── */

test("useTicker shares one setInterval per cadence, avoids mount double-renders, refreshes on tick, and tears down cleanly", async (t) => {
  const scheduled = new Map<number, { fn: () => void; ms: number }>();
  let nextId = 1;
  const origSet = globalThis.setInterval;
  const origClear = globalThis.clearInterval;
  globalThis.setInterval = ((fn: () => void, ms?: number) => {
    const id = nextId++;
    scheduled.set(id, { fn, ms: ms ?? 0 });
    return id as unknown as ReturnType<typeof setInterval>;
  }) as typeof setInterval;
  globalThis.clearInterval = ((id: ReturnType<typeof setInterval>) => {
    scheduled.delete(id as unknown as number);
  }) as typeof clearInterval;
  t.after(() => {
    globalThis.setInterval = origSet;
    globalThis.clearInterval = origClear;
  });

  let commits = 0;
  function TickConsumer({ ms, active = true }: { ms: number; active?: boolean }) {
    const now = useTicker(ms, active);
    return <span data-tick={ms}>{now}</span>;
  }

  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(
      <Profiler id="tickers" onRender={() => { commits++; }}>
        {Array.from({ length: 30 }, (_, i) => (
          <TickConsumer key={`a-${i}`} ms={30_000} />
        ))}
        {Array.from({ length: 5 }, (_, i) => (
          <TickConsumer key={`b-${i}`} ms={1_000} active />
        ))}
        {Array.from({ length: 5 }, (_, i) => (
          <TickConsumer key={`c-${i}`} ms={1_000} active={false} />
        ))}
      </Profiler>,
    );
  });

  assert.equal(commits, 1, "mounting 40 ticker consumers produces 1 commit (no mount double-render)");
  assert.equal(scheduled.size, 2, "30x 30s + 5x 1s + 5x inactive share exactly 2 setInterval timers");
  const cadences = [...scheduled.values()].map((s) => s.ms).sort((a, b) => a - b);
  assert.deepEqual(cadences, [1_000, 30_000]);

  const before30k = host.querySelector('[data-tick="30000"]')?.textContent;
  await new Promise((r) => setTimeout(r, 5));
  const timer30k = [...scheduled.values()].find((s) => s.ms === 30_000)!;
  commits = 0;
  await act(async () => {
    timer30k.fn();
  });
  assert.equal(commits, 1, "all 30 consumers update together in one batched commit");
  const after30k = host.querySelector('[data-tick="30000"]')?.textContent;
  assert.notEqual(after30k, before30k, "shared clock tick advances timestamp");

  await act(async () => root.unmount());
  assert.equal(scheduled.size, 0, "unmounting the last consumer clears every shared interval");
});

test("useTicker preserves last active tick when deactivated, handles invalid intervals stably, and refreshes stale clock on visibilitychange", async (t) => {
  const scheduled = new Map<number, { fn: () => void; ms: number }>();
  let nextId = 1;
  const origSet = globalThis.setInterval;
  const origClear = globalThis.clearInterval;
  const origNow = Date.now;
  let fakeNow = 1_700_000_000_000;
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

  function Probe({ ms, active }: { ms: number; active: boolean }) {
    const now = useTicker(ms, active);
    return <span data-now="">{now}</span>;
  }

  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  // 1. Active -> tick advances -> inactive freezes at last active tick (NOT mount time).
  await act(async () => root.render(<Probe ms={1_000} active />));
  const mountTs = Number(host.querySelector("[data-now]")?.textContent);
  assert.equal(mountTs, 1_700_000_000_000);

  fakeNow += 5_000;
  const timer = [...scheduled.values()][0]!;
  await act(async () => timer.fn());
  const tickedTs = Number(host.querySelector("[data-now]")?.textContent);
  assert.equal(tickedTs, 1_700_000_005_000);

  await act(async () => root.render(<Probe ms={1_000} active={false} />));
  assert.equal(
    Number(host.querySelector("[data-now]")?.textContent),
    tickedTs,
    "deactivating freezes at last observed tick instead of reverting to mount time",
  );
  assert.equal(scheduled.size, 0, "deactivating last subscriber clears interval");

  // 2. Reactivate and simulate throttled background tab returning to foreground.
  await act(async () => root.render(<Probe ms={1_000} active />));
  visState = "hidden";
  fakeNow += 10_000;
  visState = "visible";
  await act(async () => {
    document.dispatchEvent(new window.Event("visibilitychange"));
  });
  assert.equal(
    Number(host.querySelector("[data-now]")?.textContent),
    1_700_000_015_000,
    "returning to visible tab immediately refreshes stale shared clock",
  );

  // 3. Invalid intervals (0, negative, NaN) return a stable cached value even
  // when Date.now() advances on every call (catching uncached getSnapshot loops)
  // and register 0 timers.
  Date.now = () => ++fakeNow;
  for (const bad of [0, -100, Number.NaN]) {
    let badCommits = 0;
    await act(async () => {
      root.render(
        <Profiler id="bad-interval" onRender={() => { badCommits++; }}>
          <Probe ms={bad} active />
        </Profiler>,
      );
    });
    assert.equal(badCommits, 1, `invalid interval ${String(bad)} renders once stably without loop`);
    assert.equal(scheduled.size, 0, `invalid interval ${String(bad)} registers 0 timers`);
  }
});

/* ── 2. `GroupHeader` memoization & `readLocally` zero-alloc ────────────── */

test("GroupHeader memo skips untouched groups with fresh list arrays and updates when a session in the group changes", async (t) => {
  let s1Reads = 0;
  const s1 = makeSession({ id: "g-1", title: "Alpha one" });
  Object.defineProperty(s1, "unreadCount", {
    enumerable: true,
    configurable: true,
    get() {
      s1Reads++;
      return 0;
    },
  });
  const s2 = makeSession({ id: "g-2", title: "Alpha two" });
  const onToggle = () => undefined;

  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  const drawHeader = (list: SessionSummary[]) => (
    <GroupHeader dir="/home/demo/alpha" collapseKey="owned:/home/demo/alpha" list={list} isOpen onToggle={onToggle} />
  );

  await act(async () => root.render(drawHeader([s1, s2])));
  assert.ok(s1Reads > 0, "initial render reads groupAttention from s1");

  // Fresh array instance holding the exact same session references (what buildSessionList emits on an unrelated delta).
  const readsAfterMount = s1Reads;
  await act(async () => root.render(drawHeader([s1, s2])));
  assert.equal(s1Reads, readsAfterMount, "GroupHeader memo skips re-render when fresh list has identical session references");

  // Positive update path: one session in the group receives unread messages.
  const s2Unread = makeSession({ id: "g-2", title: "Alpha two", unread: true, unreadCount: 3 });
  await act(async () => root.render(drawHeader([s1, s2Unread])));
  assert.ok(s1Reads > readsAfterMount, "GroupHeader re-renders when a session in its group changes");
  assert.equal(host.querySelector("[data-unread]")?.getAttribute("data-unread"), "3");
});

test("SessionChildRow memo skips fresh equal through arrays and updates when through changes", async (t) => {
  let nameReads = 0;
  const rootSession = makeSession({ id: "parent-1" });
  const child: SessionChild = {
    kind: "agent",
    id: "child-1",
    name: "Researcher",
    role: "explorer",
    status: "working",
    unread: false,
    updatedAt: "2026-12-01T00:10:00.000Z",
    children: [],
  };
  Object.defineProperty(child, "name", {
    enumerable: true,
    configurable: true,
    get() {
      nameReads++;
      return "Researcher";
    },
  });
  const onToggle = () => undefined;

  const host = container.appendChild(document.createElement("div"));
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  let currentThrough: boolean[] = [true, false];
  let triggerUpdate: (() => void) | null = null;
  const Wrapper = () => {
    const [, setTick] = React.useState(0);
    triggerUpdate = () => setTick((n) => n + 1);
    return (
      <SessionChildRow
        child={child}
        root={rootSession}
        depth={3}
        expandKey="local|claude/parent-1/child-1"
        isOpen={false}
        nested
        onToggle={onToggle}
        remote={false}
        last={false}
        through={[...currentThrough]}
      />
    );
  };
  const indexRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "/", component: Wrapper });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "/sessions/$source/$id/agents/$agentId", component: () => null });
  const rtr = router.createRouter({
    routeTree: rootRoute.addChildren([indexRoute, detailRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await rtr.load();
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(
      <MachineProvider machine={LOCAL}>
        <router.RouterProvider router={rtr} />
      </MachineProvider>,
    );
  });
  assert.ok(nameReads > 0, "initial render reads child.name");
  const readsAfterMount = nameReads;

  // Parent re-renders with a fresh `[true, false]` array: comparator skips re-render.
  await act(async () => triggerUpdate?.());
  assert.equal(nameReads, readsAfterMount, "SessionChildRow skips re-render when fresh through array has identical values");

  // Parent re-renders with a changed `through` array: comparator triggers re-render.
  currentThrough = [true, true];
  await act(async () => triggerUpdate?.());
  assert.ok(nameReads > readsAfterMount, "SessionChildRow re-renders when through array values change");
});

test("SessionRowMenu hides mutating actions and agent name on read-only remote rows", async (t) => {
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  const remoteSession = makeSession({ id: "remote-1", agentName: "remote-worker", pinned: false });
  await act(async () => {
    root.render(
      <ContextMenu open>
        <ContextMenuTrigger>
          <div>row</div>
        </ContextMenuTrigger>
        <SessionRowMenu
          session={remoteSession}
          readOnly
          pinPending={false}
          onPin={() => undefined}
          onRename={() => undefined}
          onArchive={() => undefined}
        />
      </ContextMenu>,
    );
    await new Promise((r) => setTimeout(r, 20));
  });
  const labels = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].map((el) => el.textContent);
  assert.deepEqual(labels, ["copy session id"], "read-only remote row only offers copy session id");
});

test("readLocally returns the exact input array with zero allocations when nothing needs clearing", () => {
  const clean = [
    makeSession({ id: "r-1", unread: false, unreadCount: 0 }),
    makeSession({ id: "r-2", unread: true, unreadCount: 2 }),
  ];
  // Reading r-1 (already read): nothing changes -> exact same reference.
  assert.equal(readLocally(clean, new Set(["local|claude/r-1"]), LOCAL), clean);
  // Reading r-2 (unread): returns a new array with r-2 cleared and r-1 preserved by identity.
  const cleared = readLocally(clean, new Set(["local|claude/r-2"]), LOCAL);
  assert.notEqual(cleared, clean);
  assert.equal(cleared[0], clean[0]);
  assert.equal(cleared[1]?.unread, false);
  assert.equal(cleared[1]?.unreadCount, 0);
});

test("matchesQuery caches lowercased text and handles mutations safely; compareSessions matches ISO descending order", () => {
  const s = makeSession({ id: "m-1", title: "Build Pipeline", cwd: "/Work/Alpha" });
  assert.equal(matchesQuery(s, "pipeline"), true);
  assert.equal(matchesQuery(s, "work/alpha"), true);
  assert.equal(matchesQuery(s, "beta"), false);
  // Even if mutated in place, cache invalidates on rawTitle change.
  const mutated = s as { title: string };
  mutated.title = "Beta Release";
  assert.equal(matchesQuery(s, "beta"), true);
  assert.equal(matchesQuery(s, "pipeline"), false);

  const older = makeSession({ id: "o", updatedAt: "2026-12-01T00:01:00.000Z" });
  const newer = makeSession({ id: "n", updatedAt: "2026-12-01T00:05:00.000Z" });
  assert.ok(compareSessions(newer, older) < 0);
  assert.ok(compareSessions(older, newer) > 0);
  assert.equal(compareSessions(older, older), 0);

  // Grouped start-time ordering: group order stays by newest createdAt while sessions jump inside their group.
  const gOldLoud = makeSession({
    id: "old-loud",
    cwd: "/home/demo/old",
    createdAt: "2026-11-01T00:00:00.000Z",
    updatedAt: "2026-12-01T10:00:00.000Z",
    unread: true,
    unreadCount: 5,
  });
  const gOldQuiet = makeSession({
    id: "old-quiet",
    cwd: "/home/demo/old",
    createdAt: "2026-11-01T00:01:00.000Z",
    updatedAt: "2026-11-01T00:01:00.000Z",
  });
  const gNewQuiet = makeSession({
    id: "new-quiet",
    cwd: "/home/demo/new",
    createdAt: "2026-12-01T09:00:00.000Z",
    updatedAt: "2026-12-01T09:00:00.000Z",
  });
  const sorted = [gOldQuiet, gNewQuiet, gOldLoud].sort(compareSessions);
  const model = buildSessionList({
    sessions: sorted,
    source: "all",
    query: "",
    grouped: true,
    collapsedDirs: new Set(),
    homeDir: "/home/demo",
  });
  const headers = model.rows.filter((r) => r.type === "header").map((r) => r.dir);
  assert.deepEqual(headers, ["/home/demo/new", "/home/demo/old"], "newer-started group stays ahead of louder older group");
  const oldGroupRows = model.rows.filter((r) => r.type === "session" && r.session.cwd === "/home/demo/old").map((r) => r.session.id);
  assert.deepEqual(oldGroupRows, ["old-loud", "old-quiet"], "loud session jumps to top inside its own group");
});

/* ── 3. Shared ContextMenu (1 document listener), every action, filter, keyboard ─ */

test("SessionsLayout mounts 1 shared ContextMenu listener, supports every row/group menu action, filter, pin, and keyboard Escape", async (t) => {
  sessionGrouping = "directory";
  apiCalls.length = 0;

  const copied: string[] = [];
  const origClip = Object.getOwnPropertyDescriptor(window.navigator, "clipboard");
  Object.defineProperty(window.navigator, "clipboard", {
    configurable: true,
    value: { writeText: async (text: string) => { copied.push(text); } },
  });
  // The browser's own confirm as the macOS app's WKWebView has it: answered at
  // once, with no. Archiving a folder asks in the app's dialog instead.
  const origConfirm = window.confirm;
  window.confirm = () => false;
  t.after(() => {
    if (origClip) Object.defineProperty(window.navigator, "clipboard", origClip);
    window.confirm = origConfirm;
  });

  // Ensure virtualizer renders items in jsdom by giving the scroll container a non-zero height.
  const origGetRect = HTMLElement.prototype.getBoundingClientRect;
  const origClientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight");
  HTMLElement.prototype.getBoundingClientRect = function () {
    if (this.className.includes("overflow-y-auto")) {
      return { top: 0, left: 0, right: 300, bottom: 900, width: 300, height: 900, x: 0, y: 0, toJSON() {} } as DOMRect;
    }
    return origGetRect.call(this);
  };
  Object.defineProperty(HTMLElement.prototype, "clientHeight", {
    configurable: true,
    get() {
      return this.className?.includes("overflow-y-auto") ? 900 : 0;
    },
  });
  t.after(() => {
    HTMLElement.prototype.getBoundingClientRect = origGetRect;
    if (origClientHeight) Object.defineProperty(HTMLElement.prototype, "clientHeight", origClientHeight);
  });

  const sessions: SessionSummary[] = [
    makeSession({
      id: "s-alpha-1",
      title: "Fix sidebar menu",
      cwd: "/home/demo/alpha",
      createdAt: "2026-12-01T02:00:00.000Z",
      updatedAt: "2026-12-01T02:05:00.000Z",
      agentName: "alpha-agent",
      children: [
        {
          kind: "agent",
          id: "sub-alpha-1",
          name: "Subagent explorer",
          role: "research",
          status: "idle",
          unread: false,
          updatedAt: "2026-12-01T02:04:00.000Z",
          children: [],
        },
      ],
    }),
    makeSession({
      id: "s-alpha-2",
      title: "Cleanup tests",
      cwd: "/home/demo/alpha",
      createdAt: "2026-12-01T01:50:00.000Z",
      updatedAt: "2026-12-01T01:55:00.000Z",
    }),
    makeSession({
      id: "s-beta-1",
      title: "Deploy release",
      cwd: "/home/demo/beta",
      createdAt: "2026-12-01T01:00:00.000Z",
      updatedAt: "2026-12-01T01:05:00.000Z",
    }),
    ...Array.from({ length: 20 }, (_, i) =>
      makeSession({
        id: `s-extra-${i}`,
        title: `Extra session ${i}`,
        cwd: `/home/demo/proj-${i % 5}`,
        createdAt: `2026-11-20T00:${String(i).padStart(2, "0")}:00.000Z`,
        updatedAt: `2026-11-20T00:${String(i).padStart(2, "0")}:00.000Z`,
      }),
    ),
  ];

  const baseDocListeners = activeDocContextListeners;
  const host = container.appendChild(document.createElement("div"));
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const sessionsRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: SessionsLayout });
  const indexRoute = router.createRoute({ getParentRoute: () => sessionsRoute, path: "/", component: () => null });
  const newRoute = router.createRoute({ getParentRoute: () => sessionsRoute, path: "new", component: () => <div data-new-session="" /> });
  const detailRoute = router.createRoute({ getParentRoute: () => sessionsRoute, path: "$source/$id", component: () => null });
  const rtr = router.createRouter({
    routeTree: rootRoute.addChildren([sessionsRoute.addChildren([indexRoute, newRoute, detailRoute])]),
    history: router.createMemoryHistory({ initialEntries: ["/sessions"] }),
  });
  await rtr.load();
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const page = createRoot(host);
  t.after(async () => {
    await act(async () => page.unmount());
    host.remove();
  });

  await act(async () => {
    page.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={rtr} />
            <ConfirmHost />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((r) => setTimeout(r, 40));
  });

  const mux = [...sockets].reverse().find((s) => s.url.includes("/api/events"))!;
  await act(async () => {
    if (mux.readyState === 0) {
      mux.open();
      mux.frame({ type: "hello" });
    }
    mux.frame({ type: "sessions:snapshot", sessions });
    await new Promise((r) => setTimeout(r, 50));
  });

  // Verify shared context menu uses ONLY 1 document contextmenu listener regardless of visible row count.
  const mountedCtxRows = host.querySelectorAll("[data-ctx-row]").length;
  assert.ok(mountedCtxRows >= 10, `expected >=10 virtualized rows mounted, got ${mountedCtxRows}`);
  assert.equal(
    activeDocContextListeners - baseDocListeners,
    1,
    `entire sidebar with ${mountedCtxRows} mounted rows registers only 1 document contextmenu listener`,
  );

  // Right-click owned SessionRow with agentName.
  const openRowMenu = async (rowEl: Element) => {
    const ev = new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 50, clientY: 80 });
    await act(async () => {
      rowEl.dispatchEvent(ev);
      await new Promise((r) => setTimeout(r, 30));
    });
    assert.equal(ev.defaultPrevented, true, "contextmenu on menu target calls preventDefault");
    return [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')];
  };

  const alphaRow = host.querySelector('[data-ctx-row="local|claude/s-alpha-1"]')!;
  assert.ok(alphaRow, "alpha-1 row is mounted");
  let items = await openRowMenu(alphaRow);
  assert.deepEqual(
    items.map((el) => el.textContent),
    ["pin session", "rename", "copy session id", "copy agent name", "archive session"],
  );
  assert.equal(host.querySelectorAll("[data-ctx-row][data-popup-open]").length, 1, "only the right-clicked row carries data-popup-open");
  assert.equal(alphaRow.hasAttribute("data-popup-open"), true);

  // Keyboard ArrowDown highlights items and Escape closes the menu and clears data-popup-open.
  const popup = document.querySelector<HTMLElement>('[role="menu"]') ?? document;
  await act(async () => {
    popup.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.ok(
    items.some((el) => el.hasAttribute("data-highlighted") || document.activeElement === el),
    "ArrowDown navigates menu items by keyboard",
  );
  await act(async () => {
    document.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.equal(document.querySelectorAll('[role="menuitem"]').length, 0, "Escape closes shared context menu");
  assert.equal(alphaRow.hasAttribute("data-popup-open"), false, "closing menu clears highlight ring");

  // Right-clicking empty list whitespace (outside any [data-ctx-row]) must preserve browser native context menu.
  const listEl = host.querySelector<HTMLElement>(".overflow-y-auto")!;
  const emptyEv = new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 50, clientY: 850 });
  await act(async () => {
    listEl.dispatchEvent(emptyEv);
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.equal(emptyEv.defaultPrevented, false, "right-clicking empty list space preserves browser native contextmenu");
  assert.equal(document.querySelectorAll('[role="menuitem"]').length, 0, "right-clicking empty list space opens no custom menu");

  // Expand alpha-1 subagents and verify SessionChildRow preserves native context menu and iOS touch callout.
  const expandBtn = alphaRow.querySelector<HTMLButtonElement>("[data-tree-toggle]")!;
  assert.ok(expandBtn, "alpha-1 subagent chevron is present");
  await act(async () => {
    expandBtn.click();
    await new Promise((r) => setTimeout(r, 20));
  });
  const childRow = host.querySelector<HTMLElement>('[data-subagent-row="agent"]')!;
  assert.ok(childRow, "subagent child row is mounted");
  assert.match(childRow.className, /\[-webkit-touch-callout:default\]/, "SessionChildRow restores iOS touch callout");
  const childEv = new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 50, clientY: 130 });
  await act(async () => {
    childRow.dispatchEvent(childEv);
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.equal(childEv.defaultPrevented, false, "right-clicking SessionChildRow preserves browser native contextmenu");
  assert.equal(document.querySelectorAll('[role="menuitem"]').length, 0, "right-clicking SessionChildRow opens no custom menu");
  // Touchstart must still reach SessionChildRow so TanStack Link intent preloading runs on touch devices.
  let childTouchHits = 0;
  const onChildTouch = () => { childTouchHits++; };
  childRow.addEventListener("touchstart", onChildTouch);
  const touchEv = new window.Event("touchstart", { bubbles: true, cancelable: true });
  Object.defineProperty(touchEv, "touches", { value: [{ clientX: 50, clientY: 130 }] });
  const touchEndEv = new window.Event("touchend", { bubbles: true, cancelable: true });
  await act(async () => {
    childRow.dispatchEvent(touchEv);
    childRow.dispatchEvent(touchEndEv);
    await new Promise((r) => setTimeout(r, 20));
  });
  childRow.removeEventListener("touchstart", onChildTouch);
  assert.equal(childTouchHits, 1, "touchstart reaches SessionChildRow so link intent preloading still runs");

  // Long-pressing (>500ms) a non-menu area (SessionChildRow) must never reopen a
  // stale row's menu even if another row's contextmenu ran while the timer was armed.
  const longPressEv = new window.Event("touchstart", { bubbles: true, cancelable: true });
  Object.defineProperty(longPressEv, "touches", { value: [{ clientX: 50, clientY: 130 }] });
  await act(async () => {
    childRow.dispatchEvent(longPressEv);
    await new Promise((r) => setTimeout(r, 20));
  });
  await openRowMenu(alphaRow);
  await act(async () => {
    document.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await new Promise((r) => setTimeout(r, 560));
    childRow.dispatchEvent(new window.Event("touchend", { bubbles: true, cancelable: true }));
  });
  assert.equal(document.querySelectorAll('[role="menuitem"]').length, 0, "long-press on non-menu area never reopens stale row menu");
  assert.equal(alphaRow.hasAttribute("data-popup-open"), false, "long-press on non-menu area leaves no highlight ring on prior row");

  // Fold subagents back so subsequent assertions see the standard row layout.
  await act(async () => {
    expandBtn.click();
    await new Promise((r) => setTimeout(r, 20));
  });

  // Copy session id & agent name.
  items = await openRowMenu(alphaRow);
  await act(async () => {
    items.find((el) => el.textContent === "copy session id")!.click();
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.equal(copied[0], "s-alpha-1");

  items = await openRowMenu(alphaRow);
  await act(async () => {
    items.find((el) => el.textContent === "copy agent name")!.click();
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.equal(copied[1], "alpha-agent");

  // Pin action posts to /pin and reflects "unpin session" after delta.
  items = await openRowMenu(alphaRow);
  await act(async () => {
    items.find((el) => el.textContent === "pin session")!.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.ok(apiCalls.some((c) => c.path.includes("s-alpha-1/pin")), "pin calls /pin endpoint");

  await act(async () => {
    mux.frame({
      type: "sessions:delta",
      upserts: [makeSession({ ...sessions[0]!, pinned: true })],
      removed: [],
    });
    await new Promise((r) => setTimeout(r, 30));
  });
  const pinnedAlphaRow = host.querySelector('[data-ctx-row="local|claude/s-alpha-1"]')!;
  items = await openRowMenu(pinnedAlphaRow);
  assert.equal(items[0]?.textContent, "unpin session", "pinned session offers unpin session");

  // Click Rename -> opens RenameSessionDialog.
  await act(async () => {
    items.find((el) => el.textContent === "rename")!.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  const renameInput = document.querySelector<HTMLInputElement>('input[value="Fix sidebar menu"], [role="dialog"] input');
  assert.ok(renameInput, "rename menu item opens RenameSessionDialog");
  await act(async () => {
    document.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await new Promise((r) => setTimeout(r, 30));
  });

  // Click archive session on beta-1 -> posts to /archive.
  const betaRow = host.querySelector('[data-ctx-row="local|claude/s-beta-1"]')!;
  items = await openRowMenu(betaRow);
  assert.equal(betaRow.hasAttribute("data-popup-open"), true, "beta-1 carries highlight ring while menu is open");
  assert.deepEqual(
    items.map((el) => el.textContent),
    ["pin session", "rename", "copy session id", "archive session"],
    "beta-1 menu omits copy agent name because agentName is null",
  );
  await act(async () => {
    items.find((el) => el.textContent === "archive session")!.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  // First the device is asked which scheduled tasks still send to it.
  await until("archive session calls /archive endpoint", () => apiCalls.some((c) => c.path.includes("s-beta-1/archive")));

  // If the targeted session is removed by a live delta while its menu is open, the menu closes cleanly.
  const extraRow = host.querySelector('[data-ctx-row="local|claude/s-extra-0"]');
  assert.ok(extraRow, "extra-0 row is mounted");
  await openRowMenu(extraRow);
  assert.ok(document.querySelectorAll('[role="menuitem"]').length > 0);
  await act(async () => {
    mux.frame({ type: "sessions:delta", upserts: [], removed: ["claude/s-extra-0"] });
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.equal(document.querySelectorAll('[role="menuitem"]').length, 0, "removing targeted row closes shared menu");

  // Right-click GroupHeader -> offers "new session here" & "archive all (1)" (since s-alpha-1 is pinned above the group).
  const alphaHeader = host.querySelector('[data-ctx-row="h:owned:/home/demo/alpha"]')!;
  assert.ok(alphaHeader, "alpha GroupHeader is mounted");
  items = await openRowMenu(alphaHeader);
  assert.deepEqual(
    items.map((el) => el.textContent),
    ["new session here", "archive all (1)"],
  );
  assert.equal(alphaHeader.hasAttribute("data-popup-open"), true);

  await act(async () => {
    items.find((el) => el.textContent === "archive all (1)")!.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  await until("the question", () => document.querySelector('[role="dialog"]') !== null);
  const ask = document.querySelector('[role="dialog"]');
  assert.ok(ask, "archive all asks in the app's own dialog, not by a browser confirm WKWebView answers no to unseen");
  assert.match(ask.textContent ?? "", /Archive all 1 sessions under "alpha"\?/);
  assert.ok(!apiCalls.some((c) => c.path.includes("s-alpha-2/archive")), "nothing is archived before the answer");
  await act(async () => {
    [...ask.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "archive")!.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.ok(apiCalls.some((c) => c.path.includes("s-alpha-2/archive")), "archive all archives folder's sessions");

  // Clicking "new session here" navigates to /sessions/new with cwd search param.
  items = await openRowMenu(alphaHeader);
  await act(async () => {
    items.find((el) => el.textContent === "new session here")!.click();
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.equal(rtr.state.location.pathname, "/sessions/new");
  assert.equal((rtr.state.location.search as { cwd?: string }).cwd, "/home/demo/alpha");

  // Filter input narrows the list by title/cwd and restores on clear.
  const filterInput = host.querySelector<HTMLInputElement>('input[placeholder="filter title / path…"]')!;
  assert.ok(filterInput, "filter input is present");
  const nativeSetter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    nativeSetter.call(filterInput, "deploy");
    filterInput.dispatchEvent(new window.Event("input", { bubbles: true }));
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.ok(host.querySelector('[data-ctx-row="local|claude/s-beta-1"]'), "matching session stays visible");
  assert.equal(host.querySelector('[data-ctx-row="local|claude/s-alpha-1"]'), null, "non-matching session filtered out");

  await act(async () => {
    nativeSetter.call(filterInput, "no-such-match-xyz");
    filterInput.dispatchEvent(new window.Event("input", { bubbles: true }));
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.match(host.textContent ?? "", /no sessions match/);
  // Right-clicking the empty notice preserves browser native context menu.
  const noticeEv = new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 50, clientY: 120 });
  await act(async () => {
    listEl.firstElementChild!.dispatchEvent(noticeEv);
    await new Promise((r) => setTimeout(r, 20));
  });
  assert.equal(noticeEv.defaultPrevented, false, "right-clicking empty notice preserves browser native contextmenu");
  assert.equal(document.querySelectorAll('[role="menuitem"]').length, 0);
});

/* ── 4. Panel collapse/expand & rAF-throttled drag-to-resize ────────────── */

test("Panel supports collapse/expand and rAF-throttled drag-to-resize with clamping", async (t) => {
  localStorage.removeItem("rh.panel.sessions");
  localStorage.removeItem("rh.panel.width.sessions");

  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(
      <Panel collapseKey="sessions">
        <PanelHeader title="Sessions" />
        <div>body</div>
      </Panel>,
    );
  });

  // Collapse & expand
  const collapseBtn = host.querySelector<HTMLButtonElement>('button[title="collapse panel"]')!;
  await act(async () => collapseBtn.click());
  assert.equal(localStorage.getItem("rh.panel.sessions"), "1");
  const expandBtn = host.querySelector<HTMLButtonElement>('button[title="expand panel"]')!;
  assert.ok(expandBtn, "collapsed strip shows expand button");
  await act(async () => expandBtn.click());
  assert.equal(localStorage.getItem("rh.panel.sessions"), "0");

  // Drag resize handle
  const handle = host.querySelector<HTMLDivElement>('div[title="drag to resize"]')!;
  assert.ok(handle, "resize handle exists");
  const aside = host.querySelector<HTMLElement>("aside")!;
  await act(async () => {
    handle.dispatchEvent(new window.MouseEvent("pointerdown", { bubbles: true, clientX: 300 }));
    handle.dispatchEvent(new window.MouseEvent("pointermove", { bubbles: true, clientX: 360 }));
    handle.dispatchEvent(new window.MouseEvent("pointermove", { bubbles: true, clientX: 420 }));
    handle.dispatchEvent(new window.MouseEvent("pointerup", { bubbles: true, clientX: 420 }));
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.equal(aside.style.getPropertyValue("--panel-w"), "424px", "panel width updates to startWidth(304) + delta(120)");
  assert.equal(localStorage.getItem("rh.panel.width.sessions"), "424");
});
