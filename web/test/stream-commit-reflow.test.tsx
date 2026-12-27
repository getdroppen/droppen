// Regression tests for streaming commit, memoization, and forced-reflow fixes:
// 1. One React commit per streaming delta (no DeliveryStore second commit)
// 2. lastContentBottom skipped while pinned=true, still active when unpinned
// 3. state frames skip the stick-to-bottom layout effect unless sticky panel changes
// 4. StepGroup skips re-renders on unrelated PairingContext changes and updates on externalResults changes
// 5. TranscriptBubble skips re-renders on historical bubbles and updates on live flip / cross-run results
// 6. Closed search skips idle DOM/CSS.highlights work while open search paints and clears
// 7. Stick-to-bottom (including BackgroundTaskPanel resize), prepend anchoring, and search fold-open keep working
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { JsonFakeSocket as FakeSocket } from "./fake-socket.js";
import { installLiveDom, propsOf } from "./live-dom.js";
import { transcriptItem as item } from "./session-fixtures.js";

const container = installLiveDom({ act: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");

class InspectableResizeObserver {
  static instances = new Set<InspectableResizeObserver>();
  observed = new Set<Element>();
  unobserved: Element[] = [];
  constructor(readonly cb: ResizeObserverCallback) {
    InspectableResizeObserver.instances.add(this);
  }
  observe(el: Element) {
    this.observed.add(el);
  }
  unobserve(el: Element) {
    this.observed.delete(el);
    this.unobserved.push(el);
  }
  disconnect() {
    this.observed.clear();
    InspectableResizeObserver.instances.delete(this);
  }
  trigger(el: Element) {
    if (!this.observed.has(el)) return;
    this.cb([{ target: el } as ResizeObserverEntry], this as unknown as ResizeObserver);
  }
}
(globalThis as Record<string, unknown>).ResizeObserver = InspectableResizeObserver;
(window as unknown as { Range: { prototype: Record<string, unknown> } }).Range.prototype.getBoundingClientRect ??= () => ({
  top: 0, bottom: 20, left: 0, right: 80, width: 80, height: 20, x: 0, y: 0, toJSON() {},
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
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { SessionDetail, SessionDetailInner } = await import("../src/features/sessions/session-detail.js");
const { OPEN_FOLD_EVENT } = await import("../src/features/sessions/session-search.js");
const { PairingContext } = await import("../src/features/sessions/transcript-context.js");
const { externalResultsForGroup, pairToolResults } = await import("../src/features/sessions/transcript-groups.js");
const { StepGroup } = await import("../src/features/sessions/transcript-rows.js");

const sockets: FakeSocket[] = [];
let transcriptStyle: "flat" | "bubble" = "flat";
let historyResponse: Record<string, unknown> | null = null;
let searchResponse: Record<string, unknown> | null = null;

const transport = {
  fetch: async (req: Request) => {
    const path = new URL(req.url).pathname;
    if (path.endsWith("/history") && historyResponse) {
      return Response.json(historyResponse);
    }
    if (path.endsWith("/search") && searchResponse) {
      return Response.json(searchResponse);
    }
    const answers: Record<string, unknown> = {
      "/api/prefs": {
        composerSend: "enter",
        sessionGrouping: "flat",
        transcriptStyle,
        fontSize: "default",
        language: "en",
        renderMath: true,
        renderDiagrams: true,
      },
      "/api/composer-prefs": { defaults: {}, sessions: {} },
      "/api/models": {
        models: [{ id: "model-a", label: "Model A", efforts: ["low", "high"], defaultEffort: "high" }],
        source: "cache",
      },
      "/api/accounts": { accounts: [], defaultAccountId: null, defaultCodexAccountId: null },
      "/api/stats/quota": { accounts: [], claude: null, codex: null },
      "/api/acp-agents": { agents: [] },
    };
    const v = answers[path];
    return v === undefined ? Response.json({ error: "not found" }, { status: 404 }) : Response.json(v);
  },
  socketUrl: async (p: string) => p,
  openSocket: (url: string) => {
    const s = new FakeSocket(url);
    sockets.push(s);
    return s;
  },
};

registry.openMachine(
  LOCAL,
  transport as never,
  {
    info: constantStore({ key: LOCAL, name: "local", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  },
);

function summaryOf(id: string, working: boolean, sizeBytes: number, updatedAt: string) {
  return {
    source: "claude",
    id,
    title: "Streaming regression session",
    cwd: "/home/demo/project",
    filePath: "/x.jsonl",
    gitBranch: "main",
    repoKey: null,
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt,
    sizeBytes,
    scope: "owned",
    status: working ? "running" : "idle",
    activity: working ? "working" : "idle",
    attentionAt: null,
    unread: false,
    unreadCount: 0,
    resident: working
      ? { phase: "working", queued: 0, queuedMessages: [], background: 0, tasks: [], awaitingBackground: false, stalled: false, turnStartedAt: "2026-12-01T00:00:00Z" }
      : null,
    claudeRoot: "managed",
  };
}

function makeTurn(turn: number) {
  const t0 = Date.parse("2026-12-01T00:00:00Z") + turn * 20_000;
  const ts = (s: number) => new Date(t0 + s * 1000).toISOString();
  return [
    item({ role: "user", kind: "text", text: `User prompt ${turn}`, timestamp: ts(0) }),
    item({ role: "assistant", kind: "thinking", text: `Thought ${turn}`, timestamp: ts(1) }),
    item({ role: "assistant", kind: "tool_use", toolName: "Read", toolUseId: `t-${turn}-1`, text: "a.ts", timestamp: ts(2) }),
    item({ role: "user", kind: "tool_result", resultOf: `t-${turn}-1`, text: "ok", timestamp: ts(3) }),
    item({ role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: `t-${turn}-2`, text: "$ test", timestamp: ts(4) }),
    item({ role: "user", kind: "tool_result", resultOf: `t-${turn}-2`, text: "pass", timestamp: ts(5) }),
    item({ role: "assistant", kind: "text", text: `Answer ${turn} finished.`, timestamp: ts(6) }),
  ];
}

const nativeRaf = globalThis.requestAnimationFrame;

function freezeIntervals(t: test.TestContext) {
  // jsdom implements requestAnimationFrame on top of Node's setInterval; if
  // setInterval is mocked while jsdom's rAF runs, resetting mock timers drops
  // jsdom's internal interval without decrementing its active-callback count,
  // permanently wedging rAF for later tests. Route rAF through real setTimeout
  // while ambient 1 Hz visual intervals (LiveDot, ActivityBar) are frozen.
  const origRaf = globalThis.requestAnimationFrame;
  const origCaf = globalThis.cancelAnimationFrame;
  const origWinRaf = window.requestAnimationFrame;
  const origWinCaf = window.cancelAnimationFrame;
  let nextId = 1;
  const timers = new Map<number, ReturnType<typeof setTimeout>>();
  const shimRaf: typeof requestAnimationFrame = (cb) => {
    const id = nextId++;
    timers.set(
      id,
      setTimeout(() => {
        timers.delete(id);
        cb(performance.now());
      }, 16),
    );
    return id;
  };
  const shimCaf: typeof cancelAnimationFrame = (id) => {
    const timer = timers.get(id);
    if (timer !== undefined) {
      clearTimeout(timer);
      timers.delete(id);
    }
  };
  globalThis.requestAnimationFrame = shimRaf;
  globalThis.cancelAnimationFrame = shimCaf;
  window.requestAnimationFrame = shimRaf;
  window.cancelAnimationFrame = shimCaf;
  t.mock.timers.enable({ apis: ["setInterval"] });
  return () => {
    for (const timer of timers.values()) clearTimeout(timer);
    timers.clear();
    globalThis.requestAnimationFrame = origRaf;
    globalThis.cancelAnimationFrame = origCaf;
    window.requestAnimationFrame = origWinRaf;
    window.cancelAnimationFrame = origWinCaf;
    t.mock.timers.reset();
  };
}

async function actUntil(what: string, check: () => boolean, budgetMs = 5_000) {
  const deadline = Date.now() + budgetMs;
  while (!check()) {
    if (Date.now() > deadline) assert.fail(`timed out waiting for ${what}`);
    await React.act(async () => void (await new Promise((r) => setTimeout(r, 10))));
  }
}

async function mountSession(sessionId: string, style: "flat" | "bubble", initialItems: ReturnType<typeof item>[], startIndex = 0) {
  transcriptStyle = style;
  const host = document.createElement("div");
  container.appendChild(host);
  const commits: number[] = [];
  const Profiled = () => (
    <React.Profiler id="sd" onRender={(_id, _phase, dur) => commits.push(dur)}>
      <SessionDetail />
    </React.Profiler>
  );
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: Profiled });
  const listRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => null });
  const rtr = router.createRouter({
    routeTree: rootRoute.addChildren([detailRoute, listRoute]),
    history: router.createMemoryHistory({ initialEntries: [`/sessions/claude/${sessionId}`] }),
  });
  await rtr.load();
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const page = createRoot(host);
  await React.act(async () => {
    page.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={rtr} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
  await actUntil("events socket", () => sockets.some((s) => s.url.includes("/api/events")));
  const mux = [...sockets].reverse().find((s) => s.url.includes("/api/events"))!;
  if (mux.readyState === 0) {
    await React.act(async () => {
      mux.open();
      mux.frame({ type: "hello" });
    });
  }
  await actUntil(`sub for ${sessionId}`, () =>
    mux.sent.some((m) => m.type === "sub" && Array.isArray(m.feeds) && (m.feeds as { id: string }[]).some((f) => f.id === sessionId)),
  );
  const subMsg = [...mux.sent].reverse().find((m) => m.type === "sub" && Array.isArray(m.feeds) && (m.feeds as { id: string }[]).some((f) => f.id === sessionId));
  const subId = (subMsg?.feeds as { id: string; sub: number }[]).find((f) => f.id === sessionId)!.sub;
  const sig = `live:${sessionId}`;
  await React.act(async () => {
    mux.frame({
      sub: subId,
      type: "snapshot",
      sig,
      summary: summaryOf(sessionId, true, 10_000, "2026-12-01T00:10:00Z"),
      startIndex,
      endIndex: startIndex + initialItems.length,
      totalItems: startIndex + initialItems.length,
      items: initialItems,
      prefixFp: "fp-0",
      hasMoreBefore: startIndex > 0,
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 1000,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });
  // Wait until no React Query fetches are in flight, any scheduled animation
  // frame (when unmocked) has run, and two consecutive turns produce zero new
  // commits.
  const settle = async (what = "session to settle", budgetMs = 5_000) => {
    let settledTurns = 0;
    const settleDeadline = Date.now() + budgetMs;
    while (settledTurns < 2) {
      if (Date.now() > settleDeadline) {
        assert.fail(`timed out waiting for ${what} (isFetching=${qc.isFetching()})`);
      }
      const before = commits.length;
      await React.act(async () => {
        if (globalThis.requestAnimationFrame === nativeRaf) {
          await new Promise<void>((r) => nativeRaf(() => r()));
        } else {
          await new Promise((r) => setTimeout(r, 10));
        }
      });
      if (qc.isFetching() === 0 && commits.length === before) {
        settledTurns++;
      } else {
        settledTurns = 0;
      }
    }
  };
  // Wait for the transcript DOM, every mount-time React Query waterfall
  // (e.g. /api/prefs and /api/composer-prefs -> per-session composer-prefs /
  // /api/accounts/start), and any follow-up commits they schedule to settle.
  await actUntil("transcript mount", () => host.querySelector(".transcript-scroll") !== null);
  await settle("mount queries");
  return {
    host,
    mux,
    subId,
    sig,
    commits,
    settle,
    unmount: async () => {
      await React.act(async () => page.unmount());
      qc.clear();
      host.remove();
    },
  };
}

test("StepGroup does not re-render when PairingContext changes on unrelated deltas", async (t) => {
  const host = document.createElement("div");
  container.appendChild(host);
  const page = createRoot(host);
  t.after(async () => {
    await React.act(async () => page.unmount());
    host.remove();
  });

  const groupItems = [
    item({ kind: "thinking", text: "step 1", timestamp: "2026-12-01T00:00:00Z" }),
    item({ kind: "tool_use", toolName: "Read", toolUseId: "g-1", text: "a.ts", timestamp: "2026-12-01T00:00:01Z" }),
    item({ role: "user", kind: "tool_result", resultOf: "g-1", text: "ok", timestamp: "2026-12-01T00:00:02Z" }),
    item({ kind: "tool_use", toolName: "Bash", toolUseId: "g-2", text: "$ test", timestamp: "2026-12-01T00:00:03Z" }),
    item({ role: "user", kind: "tool_result", resultOf: "g-2", text: "ok", timestamp: "2026-12-01T00:00:04Z" }),
  ];

  let groupRenders = 0;
  let updatePairing: ((next: ReturnType<typeof pairToolResults>) => void) | null = null;
  const MemoProfilerBoundary = React.memo(function MemoProfilerBoundary() {
    return (
      <React.Profiler id="sg" onRender={() => { groupRenders++; }}>
        <StepGroup items={groupItems} base={0} />
      </React.Profiler>
    );
  });
  function Harness() {
    const [pairing, setPairing] = React.useState(() => pairToolResults(groupItems));
    updatePairing = setPairing;
    return (
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <PairingContext.Provider value={pairing}>
          <MemoProfilerBoundary />
        </PairingContext.Provider>
      </QueryClientProvider>
    );
  }

  await React.act(async () => {
    page.render(<Harness />);
  });
  const afterMount = groupRenders;
  assert.equal(afterMount, 1, "initial mount renders StepGroup once");
  await React.act(async () => {
    updatePairing?.(pairToolResults([...groupItems, item({ role: "assistant", kind: "text", text: "later delta 1" })]));
  });
  await React.act(async () => {
    updatePairing?.(
      pairToolResults([
        ...groupItems,
        item({ role: "assistant", kind: "text", text: "later delta 1" }),
        item({ role: "assistant", kind: "text", text: "later delta 2" }),
      ]),
    );
  });
  assert.equal(groupRenders, afterMount, "StepGroup memo must hold across PairingContext identity churn");
});

test("StepGroup re-renders and updates its summary when externalResults changes", async (t) => {
  const host = document.createElement("div");
  container.appendChild(host);
  const page = createRoot(host);
  t.after(async () => {
    await React.act(async () => page.unmount());
    host.remove();
  });

  const groupItems = [
    item({ kind: "thinking", text: "step 1", timestamp: "2026-12-01T00:00:00Z" }),
    item({ kind: "tool_use", toolName: "Read", toolUseId: "ext-1", text: "a.ts", timestamp: "2026-12-01T00:00:01Z" }),
    item({ role: "user", kind: "tool_result", resultOf: "ext-1", text: "ok", timestamp: "2026-12-01T00:00:02Z" }),
    item({ kind: "tool_use", toolName: "Bash", toolUseId: "ext-2", text: "$ test", timestamp: "2026-12-01T00:00:03Z" }),
  ];
  const failedOutside = item({
    role: "user",
    kind: "tool_result",
    resultOf: "ext-2",
    text: "Exit code: 1",
    isError: true,
    timestamp: "2026-12-01T00:00:05Z",
  });

  let renders = 0;
  let setExternal: ((m: ReadonlyMap<string, ReturnType<typeof item>> | undefined) => void) | null = null;
  function Harness() {
    const [ext, setExt] = React.useState<ReadonlyMap<string, ReturnType<typeof item>> | undefined>(undefined);
    setExternal = setExt;
    return (
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <React.Profiler id="sg-ext" onRender={() => { renders++; }}>
          <StepGroup items={groupItems} base={0} externalResults={ext} />
        </React.Profiler>
      </QueryClientProvider>
    );
  }

  await React.act(async () => {
    page.render(<Harness />);
  });
  const summary = () => host.querySelector("details[data-step-group] > summary")?.textContent ?? "";
  assert.doesNotMatch(summary(), /1 failed/, "initially has no failed badge before external result arrives");
  const afterInitial = renders;

  const pairing = pairToolResults([...groupItems, failedOutside]);
  await React.act(async () => {
    setExternal?.(externalResultsForGroup(groupItems, pairing));
  });
  assert.ok(renders > afterInitial, "StepGroup re-renders when externalResults changes");
  assert.match(summary(), /1 failed/, "summary updates to display the out-of-group failed result");
  assert.match(summary(), /5\.0s/, "summary updates to include the out-of-group result duration");
});

test("streaming deltas commit once, skip lastContentBottom while pinned, and state frames skip stick-to-bottom layoutEffect", async (t) => {
  const initial = [...makeTurn(0), ...makeTurn(1), ...makeTurn(2)];
  const sessionId = "90000000-0000-0000-0000-000000000001";
  const restoreTimers = freezeIntervals(t);
  let view: Awaited<ReturnType<typeof mountSession>> | undefined;
  t.after(async () => {
    try {
      await view?.unmount();
    } finally {
      restoreTimers();
    }
  });
  view = await mountSession(sessionId, "flat", initial, 0);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  assert.ok(scroller, "transcript scroller is mounted");

  // Mock layout box past LANDING_MS so only steady-state behavior is measured.
  let scrollHeight = 5000;
  let scrollTop = 4200;
  let scrollTopWrites = 0;
  let qsaDataTi = 0;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => {
      scrollTopWrites++;
      scrollTop = v;
    },
    configurable: true,
  });
  const origQsa = scroller.querySelectorAll.bind(scroller);
  scroller.querySelectorAll = ((sel: string) => {
    if (sel === "[data-ti]") qsaDataTi++;
    return origQsa(sel);
  }) as typeof scroller.querySelectorAll;

  // Wait past LANDING_MS (1200ms) so rowStartAtTop landing window has ended.
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 1250))));

  // 1. Five streaming deltas while pinned=true: exactly 1 commit each, 0 lastContentBottom DOM queries, stick-to-bottom active.
  view.commits.length = 0;
  qsaDataTi = 0;
  scrollTopWrites = 0;
  let endIndex = initial.length;
  for (let i = 0; i < 5; i++) {
    scrollHeight += 80;
    await React.act(async () => {
      view.mux.frame({
        sub: view.subId,
        type: "delta",
        sig: view.sig,
        fromIndex: endIndex,
        endIndex: endIndex + 1,
        totalItems: endIndex + 1,
        items: [item({ role: "assistant", kind: "text", text: `Stream line ${i}`, timestamp: `2026-12-01T00:11:0${i}Z` })],
        prefixFp: "fp-0",
      });
    });
    endIndex++;
  }
  assert.equal(view.commits.length, 5, "each delta must produce exactly one React commit (no DeliveryStore second commit)");
  assert.equal(qsaDataTi, 0, "lastContentBottom must not query [data-ti] while pinned=true");
  assert.equal(scrollTopWrites, 5, "pinned stream must still stick to bottom on each delta");
  assert.equal(scrollTop, scrollHeight - 800, "scrollTop follows clamped maxScrollTop");

  // 2. Five state frames (only sizeBytes/updatedAt change): layoutEffect skipped completely (0 scrollTop writes, 0 qsa).
  view.commits.length = 0;
  qsaDataTi = 0;
  scrollTopWrites = 0;
  for (let i = 0; i < 5; i++) {
    await React.act(async () => {
      view.mux.frame({
        sub: view.subId,
        type: "state",
        summary: summaryOf(sessionId, true, 12_000 + i * 512, `2026-12-01T00:12:0${i}Z`),
        canSend: true,
        sendBlockReason: null,
        cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
        injection: null,
        contextTokens: 2000 + i * 100,
        contextWindow: 200_000,
        claudeRoot: "managed",
        account: null,
        rotation: null,
        receipts: [],
        questions: [],
      });
    });
  }
  assert.equal(scrollTopWrites, 0, "state frames that leave items unchanged must skip stick-to-bottom layoutEffect");
  assert.equal(qsaDataTi, 0, "state frames must not query [data-ti]");

  // 3. Scrolling up unpins and calls lastContentBottom so the jump-to-bottom button still works.
  // Mock the last row's viewport bottom below the viewport edge (like a real browser layout).
  const allRows = scroller.querySelectorAll<HTMLElement>("[data-ti]");
  const lastRow = allRows[allRows.length - 1]!;
  lastRow.getBoundingClientRect = () => ({ top: 4300, bottom: 4400, left: 0, right: 800, width: 800, height: 100, x: 0, y: 4300, toJSON() {} } as DOMRect);
  scrollTop = 1000;
  qsaDataTi = 0;
  await React.act(async () => {
    propsOf(scroller).onScroll?.();
  });
  assert.ok(qsaDataTi > 0, "unpinned scroll still measures lastContentBottom");
  const jumpBtn = view.host.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]');
  assert.ok(jumpBtn && !jumpBtn.className.includes("invisible"), "jump-to-bottom button still appears when scrolled up");
  const band = jumpBtn.closest<HTMLElement>("[data-composer-band]");
  assert.ok(band, "floating jump overlay carries data-composer-band for floating notice clearance");
  assert.ok(
    band.className.includes("absolute") && band.className.includes("pointer-events-none"),
    "floating jump overlay is absolutely positioned with pointer-events-none",
  );
  assert.ok(
    !band.className.includes("h-8") && !band.className.includes("border-t"),
    "floating jump overlay does not render a full-width strip",
  );
  assert.ok(
    jumpBtn.className.includes("pointer-events-auto") &&
      jumpBtn.className.includes("rounded-md") &&
      jumpBtn.className.includes("bg-pop") &&
      jumpBtn.className.includes("shadow-popover"),
    "jump button uses floating popover surface and re-enables pointer events",
  );

  // 4. OPEN_FOLD_EVENT still expands a collapsed StepGroup for search jumps.
  const closedGroup = view.host.querySelector<HTMLDetailsElement>("details[data-step-group]:not([open])");
  assert.ok(closedGroup, "historical StepGroup starts collapsed");
  await React.act(async () => {
    const WinEvent = closedGroup.ownerDocument.defaultView!.Event;
    closedGroup.dispatchEvent(new WinEvent(OPEN_FOLD_EVENT));
  });
  assert.equal(closedGroup.open, true, "OPEN_FOLD_EVENT opens collapsed StepGroup");
});

test("unpinned prepend anchoring preserves scroll offset after loading earlier history", async (t) => {
  const initial = [...makeTurn(10), ...makeTurn(11)];
  const earlier = [...makeTurn(8), ...makeTurn(9)];
  const sessionId = "90000000-0000-0000-0000-000000000002";
  historyResponse = {
    sig: `live:${sessionId}`,
    items: earlier,
    startIndex: 56,
    endIndex: 70,
    totalItems: 70 + initial.length,
    hasMoreBefore: true,
    startFp: "fp-56",
  };
  const view = await mountSession(sessionId, "flat", initial, 70);
  t.after(async () => {
    historyResponse = null;
    await view.unmount();
  });

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 2000;
  let scrollTop = 1200;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  // Scroll up to unpin, then load earlier history; grow scrollHeight only when the
  // history response arrives (after the loading state render, matching real DOM layout).
  scrollTop = 200;
  await React.act(async () => {
    propsOf(scroller).onScroll?.();
  });
  const earlierBtn = [...view.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("load earlier history"),
  );
  assert.ok(earlierBtn, "load earlier history button is present");
  let resolveHistory!: () => void;
  let historyRequested = false;
  const origFetch = transport.fetch;
  transport.fetch = async (req: Request) => {
    if (new URL(req.url).pathname.endsWith("/history") && historyResponse) {
      await new Promise<void>((r) => {
        resolveHistory = r;
        historyRequested = true;
      });
      scrollHeight = 3500;
      return Response.json(historyResponse);
    }
    return origFetch(req);
  };
  try {
    await React.act(async () => {
      earlierBtn.click();
    });
    await actUntil("history request in flight", () => historyRequested);
    await React.act(async () => {
      resolveHistory();
    });
    await actUntil("prepended history rendered", () => view.host.querySelector('[data-ti="56"]') !== null);
    await view.settle("prepend anchor");
  } finally {
    transport.fetch = origFetch;
  }
  // Original scrollTop (200) + added height (3500 - 2000 = 1500) = 1700.
  assert.equal(scrollTop, 1700, "prepend anchor shifts scrollTop by the prepended height delta");
});

test("state frames that mount or resize BackgroundTaskPanel keep a pinned transcript at the bottom", async (t) => {
  const initial = [...makeTurn(0), ...makeTurn(1), ...makeTurn(2)];
  const sessionId = "90000000-0000-0000-0000-000000000005";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 5000;
  let clientHeight = 800;
  let scrollTop = 4200;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => clientHeight, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  await React.act(async () => void (await new Promise((r) => setTimeout(r, 1250))));

  // 1. State frame mounts BackgroundTaskPanel above `.transcript-scroll`, shrinking its clientHeight by 80px.
  const baseSummary = summaryOf(sessionId, true, 12_000, "2026-12-01T00:12:00Z");
  clientHeight = 720;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "state",
      summary: {
        ...baseSummary,
        resident: {
          ...baseSummary.resident!,
          background: 1,
          tasks: [
            {
              id: "task-1",
              toolUseId: "tu-bg-1",
              description: "Background build",
              startedAt: "2026-12-01T00:12:00Z",
              taskType: "local_bash",
            },
          ],
        },
      },
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 2000,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });
  assert.equal(scrollTop, 4280, "BackgroundTaskPanel appearing re-sticks scrollTop to clamped maxScrollTop (5000 - 720)");

  // Verify BackgroundTaskPanel sits outside `.transcript-scroll` as a non-sticky preceding sibling.
  const panel = view.host.querySelector<HTMLElement>("[data-background-panel]")!;
  assert.ok(panel, "BackgroundTaskPanel root is mounted");
  assert.equal(scroller.contains(panel), false, "BackgroundTaskPanel must render outside .transcript-scroll");
  assert.equal(
    panel.nextElementSibling,
    scroller.parentElement,
    "BackgroundTaskPanel sits directly above the transcript overlay container",
  );
  assert.equal(
    scroller.parentElement?.firstElementChild,
    scroller,
    ".transcript-scroll is the first child of the transcript overlay container",
  );
  assert.equal(panel.className.includes("sticky"), false, "BackgroundTaskPanel must not use position: sticky");
  const ro = [...InspectableResizeObserver.instances].find((inst) => inst.observed.has(scroller));
  assert.ok(ro, "scroller ResizeObserver is active");

  // 2. A second state frame adds another task row, growing the sibling panel by 40px -> scroller clientHeight shrinks by 40px.
  clientHeight = 680;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "state",
      summary: {
        ...baseSummary,
        updatedAt: "2026-12-01T00:12:05Z",
        resident: {
          ...baseSummary.resident!,
          background: 2,
          tasks: [
            {
              id: "task-1",
              toolUseId: "tu-bg-1",
              description: "Background build",
              startedAt: "2026-12-01T00:12:00Z",
              taskType: "local_bash",
            },
            {
              id: "task-2",
              toolUseId: "tu-bg-2",
              description: "Background lint",
              startedAt: "2026-12-01T00:12:05Z",
              taskType: "local_bash",
            },
          ],
        },
      },
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 2100,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
    ro.trigger(scroller);
  });
  assert.equal(scrollTop, 4320, "ResizeObserver on scroller re-sticks scrollTop when sibling panel shrinks clientHeight");

  // 3. Clearing background tasks unmounts the panel and restores scroller clientHeight to 800.
  clientHeight = 800;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "state",
      summary: summaryOf(sessionId, true, 12_500, "2026-12-01T00:12:10Z"),
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 2200,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });
  assert.equal(view.host.querySelector("[data-background-panel]"), null, "clearing tasks unmounts BackgroundTaskPanel");
  assert.equal(scrollTop, 4200, "unmounting panel clamps scrollTop back to 5000 - 800");
});

test("shrinking a mounted BackgroundTaskPanel on a short transcript triggers automatic history top-up", async (t) => {
  const initial = [...makeTurn(10)];
  const earlier = [...makeTurn(9)];
  const sessionId = "90000000-0000-0000-0000-000000000006";
  historyResponse = {
    sig: `live:${sessionId}`,
    items: earlier,
    startIndex: 63,
    endIndex: 70,
    totalItems: 70 + initial.length,
    hasMoreBefore: true,
    startFp: "fp-63",
  };
  const view = await mountSession(sessionId, "flat", initial, 70);
  t.after(async () => {
    historyResponse = null;
    await view.unmount();
  });

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 950;
  let clientHeight = 720;
  let scrollTop = 230;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => clientHeight, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  let historyRequests = 0;
  const origFetch = transport.fetch;
  transport.fetch = async (req: Request) => {
    if (new URL(req.url).pathname.endsWith("/history") && historyResponse) {
      historyRequests++;
      scrollHeight = 1600;
      return Response.json(historyResponse);
    }
    return origFetch(req);
  };
  t.after(() => {
    transport.fetch = origFetch;
  });

  const baseSummary = summaryOf(sessionId, true, 12_000, "2026-12-01T00:12:00Z");
  // Mount the panel with two tasks; scroller fills its 720px viewport (950 > 720 + 80), so no top-up yet.
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "state",
      summary: {
        ...baseSummary,
        resident: {
          ...baseSummary.resident!,
          background: 2,
          tasks: [
            { id: "task-1", toolUseId: "tu-bg-1", description: "Background build", startedAt: "2026-12-01T00:12:00Z", taskType: "local_bash" },
            { id: "task-2", toolUseId: "tu-bg-2", description: "Background lint", startedAt: "2026-12-01T00:12:01Z", taskType: "local_bash" },
          ],
        },
      },
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 2000,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });
  assert.equal(historyRequests, 0, "no top-up while viewport is full");

  const ro = [...InspectableResizeObserver.instances].find((inst) => inst.observed.has(scroller));
  assert.ok(ro, "ResizeObserver is observing the scroller");

  // State frame drops one task, shrinking the sibling panel so the scroller's clientHeight grows
  // to 900px (950 <= 900 + 80); RO on scroller triggers top-up immediately.
  clientHeight = 900;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "state",
      summary: {
        ...baseSummary,
        updatedAt: "2026-12-01T00:12:05Z",
        resident: {
          ...baseSummary.resident!,
          background: 1,
          tasks: [
            { id: "task-1", toolUseId: "tu-bg-1", description: "Background build", startedAt: "2026-12-01T00:12:00Z", taskType: "local_bash" },
          ],
        },
      },
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 2100,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
    ro.trigger(scroller);
  });
  await actUntil("automatic history top-up", () => historyRequests > 0);
  await view.settle("history top-up");
  assert.equal(historyRequests, 1, "shrinking the sibling panel grows scroller clientHeight and triggers history top-up");
});

test("bubble mode skips historical bubble re-renders, commits once per delta, and updates on cross-run results and live flip", async (t) => {
  // Turn 0 has an unanswered Bash tool call (`t-cross`) inside its StepGroup so
  // we can verify a later cross-run tool_result updates the historical bubble.
  const turn0WithUnanswered = [
    item({ role: "user", kind: "text", text: "User prompt 0", timestamp: "2026-12-01T00:00:00Z" }),
    item({ role: "assistant", kind: "thinking", text: "Thought 0", timestamp: "2026-12-01T00:00:01Z" }),
    item({ role: "assistant", kind: "tool_use", toolName: "Read", toolUseId: "t-0-1", text: "a.ts", timestamp: "2026-12-01T00:00:02Z" }),
    item({ role: "user", kind: "tool_result", resultOf: "t-0-1", text: "ok", timestamp: "2026-12-01T00:00:03Z" }),
    item({ role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: "t-cross", text: "$ slow", timestamp: "2026-12-01T00:00:04Z" }),
    item({ role: "assistant", kind: "text", text: "Answer 0 finished.", timestamp: "2026-12-01T00:00:06Z" }),
  ];
  const initial = [...turn0WithUnanswered, ...makeTurn(1), ...makeTurn(2)];
  const sessionId = "90000000-0000-0000-0000-000000000003";
  const restoreTimers = freezeIntervals(t);
  let view: Awaited<ReturnType<typeof mountSession>> | undefined;
  t.after(async () => {
    try {
      await view?.unmount();
    } finally {
      restoreTimers();
    }
  });
  view = await mountSession(sessionId, "bubble", initial, 0);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 4000;
  let scrollTop = 3200;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  assert.ok(view.host.textContent?.includes("User prompt 0"));
  assert.ok(view.host.textContent?.includes("Answer 2 finished."));

  // Record every ISO timestamp passed through `formatTime` (`Date.prototype.toLocaleString`)
  // during 4 streaming deltas into the tail assistant bubble: none of the 5 earlier
  // bubbles' timestamps may be formatted (only the active tail bubble + header updatedAt).
  const origFormatDesc = Object.getOwnPropertyDescriptor(Intl.DateTimeFormat.prototype, "format")!;
  const formattedIso: string[] = [];
  Object.defineProperty(Intl.DateTimeFormat.prototype, "format", {
    configurable: true,
    get() {
      const bound = origFormatDesc.get!.call(this);
      return (date?: Date | number) => {
        if (date instanceof Date) formattedIso.push(date.toISOString());
        return bound(date);
      };
    },
  });
  view.commits.length = 0;
  let endIndex = initial.length;
  try {
    for (let i = 0; i < 4; i++) {
      scrollHeight += 60;
      await React.act(async () => {
        view.mux.frame({
          sub: view.subId,
          type: "delta",
          sig: view.sig,
          fromIndex: endIndex,
          endIndex: endIndex + 1,
          totalItems: endIndex + 1,
          items: [item({ role: "assistant", kind: "text", text: `Bubble stream ${i}`, timestamp: `2026-12-01T00:11:0${i}Z` })],
          prefixFp: "fp-0",
        });
      });
      endIndex++;
    }
  } finally {
    Object.defineProperty(Intl.DateTimeFormat.prototype, "format", origFormatDesc);
  }
  assert.equal(view.commits.length, 4, "bubble mode commits once per streaming delta");
  assert.ok(view.host.textContent?.includes("Bubble stream 3"));
  const historicalBubbleTimes = [
    "2026-12-01T00:00:00.000Z", // turn 0 user
    "2026-12-01T00:00:01.000Z", // turn 0 assistant
    "2026-12-01T00:00:20.000Z", // turn 1 user
    "2026-12-01T00:00:21.000Z", // turn 1 assistant
    "2026-12-01T00:00:40.000Z", // turn 2 user
  ];
  for (const ts of historicalBubbleTimes) {
    assert.equal(
      formattedIso.includes(ts),
      false,
      `historical TranscriptBubble (${ts}) must skip re-rendering during streaming deltas`,
    );
  }
  assert.equal(
    formattedIso.filter((ts) => ts === "2026-12-01T00:00:41.000Z").length,
    4,
    "only the active tail TranscriptBubble re-renders on each of the 4 deltas",
  );

  // Positive update path 1: a cross-run failed tool_result updates the historical bubble's StepGroup summary.
  const firstStepSummary = () => view.host.querySelectorAll("details[data-step-group] > summary")[0]?.textContent ?? "";
  assert.doesNotMatch(firstStepSummary(), /1 failed/, "historical StepGroup starts without failure badge");
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "delta",
      sig: view.sig,
      fromIndex: endIndex,
      endIndex: endIndex + 1,
      totalItems: endIndex + 1,
      items: [
        item({
          role: "user",
          kind: "tool_result",
          resultOf: "t-cross",
          text: "Exit code: 1",
          isError: true,
          timestamp: "2026-12-01T00:11:10Z",
        }),
      ],
      prefixFp: "fp-0",
    });
  });
  endIndex++;
  assert.match(firstStepSummary(), /1 failed/, "cross-run tool_result updates historical TranscriptBubble StepGroup");

  // Positive update path 2: historical StepGroup before assistant prose stays
  // collapsed while live, and a new active tail StepGroup opens while live and
  // folds when live flips false.
  const priorGroups = view.host.querySelectorAll<HTMLDetailsElement>("details[data-step-group]");
  assert.equal(
    priorGroups[priorGroups.length - 1]!.open,
    false,
    "finished StepGroup before assistant prose must not reopen while live",
  );
  const liveSteps = [
    item({ role: "assistant", kind: "tool_use", toolName: "Read", toolUseId: "ls-1", text: "x.ts", timestamp: "2026-12-01T00:11:11Z" }),
    item({ role: "user", kind: "tool_result", resultOf: "ls-1", text: "ok", timestamp: "2026-12-01T00:11:12Z" }),
    item({ role: "assistant", kind: "tool_use", toolName: "Edit", toolUseId: "ls-2", text: "x.ts", timestamp: "2026-12-01T00:11:13Z" }),
    item({ role: "user", kind: "tool_result", resultOf: "ls-2", text: "ok", timestamp: "2026-12-01T00:11:14Z" }),
    item({ role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: "ls-3", text: "$ test", timestamp: "2026-12-01T00:11:15Z" }),
    item({ role: "user", kind: "tool_result", resultOf: "ls-3", text: "ok", timestamp: "2026-12-01T00:11:16Z" }),
    item({ role: "assistant", kind: "tool_use", toolName: "Grep", toolUseId: "ls-4", text: "foo", timestamp: "2026-12-01T00:11:17Z" }),
  ];
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "delta",
      sig: view.sig,
      fromIndex: endIndex,
      endIndex: endIndex + liveSteps.length,
      totalItems: endIndex + liveSteps.length,
      items: liveSteps,
      prefixFp: "fp-0",
    });
  });
  endIndex += liveSteps.length;
  const groups = view.host.querySelectorAll<HTMLDetailsElement>("details[data-step-group]");
  const tailGroup = groups[groups.length - 1]!;
  assert.equal(tailGroup.open, false, "active tail StepGroup defaults to collapsed while session is live");
  assert.ok(view.host.textContent?.includes("Grep"), "newest active tool stays visible outside the collapsed group");
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "state",
      summary: summaryOf(sessionId, false, 15_000, "2026-12-01T00:11:20Z"),
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 3000,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });
  assert.equal(tailGroup.open, false, "tail StepGroup stays folded inside TranscriptBubble when live flips false");
  assert.ok(
    tailGroup.querySelector("summary")?.textContent?.includes("4 steps"),
    "turning idle folds the exposed liveTailCut step into the tail StepGroup",
  );
});

test("search highlights skip idle scans while closed, paint matches when open, and clear on close", async (t) => {
  const g = globalThis as Record<string, unknown>;
  const prevCSS = g.CSS;
  const prevHighlight = g.Highlight;
  let highlightSets = 0;
  const registryMap = new Map<string, Set<Range>>();
  const fakeHighlights = {
    get: (k: string) => registryMap.get(k),
    set: (k: string, v: Set<Range>) => {
      highlightSets++;
      registryMap.set(k, v);
      return fakeHighlights;
    },
    delete: (k: string) => registryMap.delete(k),
  };
  class FakeHighlight extends Set<Range> {
    priority = 0;
  }
  g.CSS = { highlights: fakeHighlights };
  g.Highlight = FakeHighlight;

  const initial = [...makeTurn(0), ...makeTurn(1), ...makeTurn(2)];
  const sessionId = "90000000-0000-0000-0000-000000000004";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(async () => {
    searchResponse = null;
    await view.unmount();
    if (prevCSS === undefined) delete g.CSS;
    else g.CSS = prevCSS;
    if (prevHighlight === undefined) delete g.Highlight;
    else g.Highlight = prevHighlight;
  });

  const rows = view.host.querySelector<HTMLElement>(".transcript-rows")!;
  assert.ok(rows, "transcript rows container is mounted");
  let activeQueryCalls = 0;
  const origRowsQsa = rows.querySelectorAll.bind(rows);
  rows.querySelectorAll = ((sel: string) => {
    if (sel === "[data-search-active]") activeQueryCalls++;
    return origRowsQsa(sel);
  }) as typeof rows.querySelectorAll;

  // 1. Streaming deltas while search is closed must neither scan [data-search-active] nor touch CSS.highlights.
  let endIndex = initial.length;
  for (let i = 0; i < 3; i++) {
    await React.act(async () => {
      view.mux.frame({
        sub: view.subId,
        type: "delta",
        sig: view.sig,
        fromIndex: endIndex,
        endIndex: endIndex + 1,
        totalItems: endIndex + 1,
        items: [item({ role: "assistant", kind: "text", text: `Idle stream ${i}`, timestamp: `2026-12-01T00:13:0${i}Z` })],
        prefixFp: "fp-0",
      });
    });
    endIndex++;
  }
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 120))));
  assert.equal(activeQueryCalls, 0, "closed search must not scan [data-search-active] during streaming");
  assert.equal(highlightSets, 0, "closed search must not rewrite CSS.highlights during streaming");

  // 2. Opening search and running a query still highlights matches and marks the active row.
  // Answer 0 is at index 6, Answer 2 is at index 20 (each makeTurn has 7 items).
  searchResponse = {
    matches: [
      { index: 6, role: "assistant", kind: "text", field: "text", snippet: "Answer 0 finished.", timestamp: "2026-12-01T00:00:06Z" },
      { index: 20, role: "assistant", kind: "text", field: "text", snippet: "Answer 2 finished.", timestamp: "2026-12-01T00:00:46Z" },
    ],
    total: 2,
    truncated: false,
  };
  const openBtn = view.host.querySelector<HTMLButtonElement>('button[aria-label="search in this session"]')!;
  assert.ok(openBtn, "search open button exists");
  await React.act(async () => {
    openBtn.click();
  });
  const input = view.host.querySelector<HTMLInputElement>("input[data-session-search-input]")!;
  assert.ok(input, "search input opens");
  await React.act(async () => {
    propsOf(input).onChange?.({ currentTarget: { value: "Answer" } });
  });
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 260))));
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 140))));

  assert.equal(
    rows.querySelector("[data-search-active]")?.getAttribute("data-ti"),
    "20",
    "newest matching row is marked with data-search-active",
  );
  assert.ok((registryMap.get("rh-search-active")?.size ?? 0) > 0, "active match range is painted in CSS.highlights");
  assert.ok((registryMap.get("rh-search-hit")?.size ?? 0) > 0, "non-active match ranges are painted in CSS.highlights");

  // 3. Closing search clears both data-search-active and CSS.highlights, and returns streaming to zero idle work.
  const closeBtn = view.host.querySelector<HTMLButtonElement>('button[aria-label="close search"]')!;
  assert.ok(closeBtn, "search close button exists");
  await React.act(async () => {
    closeBtn.click();
  });
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 140))));
  assert.equal(rows.querySelector("[data-search-active]"), null, "closing search clears data-search-active");
  assert.equal(registryMap.get("rh-search-active")?.size ?? 0, 0, "closing search clears active highlight");
  assert.equal(registryMap.get("rh-search-hit")?.size ?? 0, 0, "closing search clears hit highlights");

  activeQueryCalls = 0;
  highlightSets = 0;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "delta",
      sig: view.sig,
      fromIndex: endIndex,
      endIndex: endIndex + 1,
      totalItems: endIndex + 1,
      items: [item({ role: "assistant", kind: "text", text: "Post-close stream", timestamp: "2026-12-01T00:14:00Z" })],
      prefixFp: "fp-0",
    });
  });
  await React.act(async () => void (await new Promise((r) => setTimeout(r, 140))));
  assert.equal(activeQueryCalls, 0, "deltas after closing search skip [data-search-active] scans");
  assert.equal(highlightSets, 0, "deltas after closing search skip CSS.highlights updates");
});

test(
  "bubble mode skips re-rendering all existing TranscriptBubbles when prepending a 100-item history page",
  { timeout: 20_000 },
  async (t) => {
  // Build 200 items = 20 turns of 10 items each (user + thinking + Read/result + Bash/result + answer + follow-up),
  // using distinct timestamps per bubble so `formatTime` (`Date.prototype.toLocaleString`) identifies exact bubble renders.
  const baseEpoch = Date.parse("2026-12-01T01:00:00.000Z");
  const isoAt = (idx: number) => new Date(baseEpoch + idx * 1000).toISOString();
  const makePage = (startTurn: number, turnCount: number, unansweredTurn = -1) => {
    const out: ReturnType<typeof item>[] = [];
    for (let tIdx = startTurn; tIdx < startTurn + turnCount; tIdx++) {
      const base = tIdx * 10;
      out.push(
        item({ role: "user", kind: "text", text: `Prompt ${tIdx}`, timestamp: isoAt(base) }),
        item({ role: "assistant", kind: "thinking", text: `Thought ${tIdx}`, timestamp: isoAt(base + 1) }),
        item({ role: "assistant", kind: "tool_use", toolName: "Read", toolUseId: `p-${tIdx}-r`, text: `f${tIdx}.ts`, timestamp: isoAt(base + 2) }),
        item({ role: "user", kind: "tool_result", resultOf: `p-${tIdx}-r`, text: "ok", timestamp: isoAt(base + 3) }),
        item({ role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: `p-${tIdx}-b`, text: `$ test ${tIdx}`, timestamp: isoAt(base + 4) }),
        ...(tIdx === unansweredTurn
          ? [item({ role: "assistant", kind: "text", text: `Waiting on bash ${tIdx}`, timestamp: isoAt(base + 5) })]
          : [item({ role: "user", kind: "tool_result", resultOf: `p-${tIdx}-b`, text: "pass", timestamp: isoAt(base + 5) })]),
        item({ role: "assistant", kind: "text", text: `Answer ${tIdx}`, timestamp: isoAt(base + 6) }),
        ...(tIdx % 2 === 1
          ? [item({ role: "system", kind: "system", text: `System notice ${tIdx}`, timestamp: isoAt(base + 7) })]
          : [item({ role: "assistant", kind: "text", text: `Detail ${tIdx}`, timestamp: isoAt(base + 7) })]),
        item({ role: "user", kind: "text", text: `Follow-up ${tIdx}`, timestamp: isoAt(base + 8) }),
        item({ role: "assistant", kind: "text", text: `Ack ${tIdx}`, timestamp: isoAt(base + 9) }),
      );
    }
    return out;
  };

  // Initial window holds items [100..199] (turns 10..19); turn 12 has an unanswered Bash tool (`p-12-b`).
  const earlierPage = makePage(0, 10); // 100 items, indices [0..99]
  const initialPage = makePage(10, 10, 12); // 100 items, indices [100..199]
  assert.equal(earlierPage.length, 100);
  assert.equal(initialPage.length, 100);

  const sessionId = "90000000-0000-0000-0000-000000000099";
  historyResponse = {
    sig: `live:${sessionId}`,
    items: earlierPage,
    startIndex: 0,
    endIndex: 100,
    totalItems: 200,
    hasMoreBefore: false,
  };
  t.after(() => {
    historyResponse = null;
  });

  const view = await mountSession(sessionId, "bubble", initialPage, 100);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 6000;
  let scrollTop = 5200;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  // Record DOM identity of existing rows (including a system row at 117) before prepend
  // so we prove neither bubbles nor system rows are remounted when prepending.
  const existingRow100 = view.host.querySelector('[data-ti="100"]');
  const existingSystemRow117 = view.host.querySelector('[data-ti="117"]');
  const existingRow199 = view.host.querySelector('[data-ti="199"]');
  assert.ok(existingRow100 && existingSystemRow117 && existingRow199, "initial window [100..199] including system row is mounted");

  // Collect timestamps belonging to existing bubbles [100..199] vs newly prepended bubbles [0..99].
  const existingBubbleTimes = new Set<string>();
  for (let tIdx = 10; tIdx < 20; tIdx++) {
    const base = tIdx * 10;
    existingBubbleTimes.add(isoAt(base));     // user prompt
    existingBubbleTimes.add(isoAt(base + 1)); // assistant run
    existingBubbleTimes.add(isoAt(base + 8)); // user follow-up
    existingBubbleTimes.add(isoAt(base + 9)); // assistant ack
  }
  const prependedBubbleTimes = new Set<string>();
  for (let tIdx = 0; tIdx < 10; tIdx++) {
    const base = tIdx * 10;
    prependedBubbleTimes.add(isoAt(base));
    prependedBubbleTimes.add(isoAt(base + 1));
    prependedBubbleTimes.add(isoAt(base + 8));
    prependedBubbleTimes.add(isoAt(base + 9));
  }

  // Trigger real history prepend via the "load earlier" control while recording every `formatTime` call.
  const earlierBtn = [...view.host.querySelectorAll("button")].find((b) =>
    /earlier|load/i.test(b.textContent ?? ""),
  );
  assert.ok(earlierBtn, "load earlier button is mounted when hasMoreBefore is true");
  const origFormatDesc = Object.getOwnPropertyDescriptor(Intl.DateTimeFormat.prototype, "format")!;
  const formattedIso: string[] = [];
  Object.defineProperty(Intl.DateTimeFormat.prototype, "format", {
    configurable: true,
    get() {
      const bound = origFormatDesc.get!.call(this);
      return (date?: Date | number) => {
        if (date instanceof Date) formattedIso.push(date.toISOString());
        return bound(date);
      };
    },
  });
  try {
    scrollTop = 200;
    await React.act(async () => {
      earlierBtn.click();
    });
    await actUntil("prepended item 0 mounted", () => view.host.querySelector('[data-ti="0"]') !== null);
    await view.settle("100-item prepend");
  } finally {
    Object.defineProperty(Intl.DateTimeFormat.prototype, "format", origFormatDesc);
  }

  // Verify the 100-item history page mounted cleanly.
  assert.ok(view.host.querySelector('[data-ti="0"]'), "prepended item 0 mounted");
  assert.ok(view.host.querySelector('[data-ti="99"]'), "prepended item 99 mounted");
  assert.equal(view.host.querySelector('[data-ti="100"]'), existingRow100, "existing row 100 DOM node preserved");
  assert.equal(view.host.querySelector('[data-ti="117"]'), existingSystemRow117, "existing system row 117 DOM node preserved (flatMap keeps stable key)");
  assert.equal(view.host.querySelector('[data-ti="199"]'), existingRow199, "existing row 199 DOM node preserved");

  // Every existing bubble [100..199] must have 0 re-renders on prepend.
  const rerenderedExisting = formattedIso.filter((ts) => existingBubbleTimes.has(ts));
  assert.equal(
    rerenderedExisting.length,
    0,
    `existing TranscriptBubbles must render 0 times on 100-item prepend (got ${rerenderedExisting.length})`,
  );

  // Every newly prepended bubble [0..99] must have rendered exactly once.
  for (const ts of prependedBubbleTimes) {
    assert.equal(
      formattedIso.filter((x) => x === ts).length,
      1,
      `newly prepended TranscriptBubble (${ts}) should render once`,
    );
  }

  // Positive check 1: a cross-run failed tool_result arriving after prepend still updates turn 12's StepGroup
  // via absolute index keying (`externalByAbsIndex`).
  const turn12GroupSummary = () => {
    const groups = [...view.host.querySelectorAll("details[data-step-group] > summary")];
    return groups[12]?.textContent ?? "";
  };
  assert.doesNotMatch(turn12GroupSummary(), /1 failed/, "turn 12 StepGroup starts without failure badge");
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "delta",
      sig: view.sig,
      fromIndex: 200,
      endIndex: 201,
      totalItems: 201,
      items: [
        item({
          role: "user",
          kind: "tool_result",
          resultOf: "p-12-b",
          text: "Exit code: 1",
          isError: true,
          timestamp: isoAt(200),
        }),
      ],
      prefixFp: "fp-1",
    });
  });
  assert.match(turn12GroupSummary(), /1 failed/, "cross-run tool_result updates existing StepGroup after prepend");

  // Positive check 2: historical StepGroup stays collapsed while live, and an
  // active tail StepGroup after prepend folds when live flips false.
  const priorGroups = view.host.querySelectorAll<HTMLDetailsElement>("details[data-step-group]");
  assert.equal(priorGroups[priorGroups.length - 1]!.open, false, "finished StepGroup stays collapsed while live");
  const activeTailSteps = [
    item({ role: "assistant", kind: "tool_use", toolName: "Read", toolUseId: "pt-1", text: "a.ts", timestamp: isoAt(201) }),
    item({ role: "user", kind: "tool_result", resultOf: "pt-1", text: "ok", timestamp: isoAt(202) }),
    item({ role: "assistant", kind: "tool_use", toolName: "Edit", toolUseId: "pt-2", text: "a.ts", timestamp: isoAt(203) }),
    item({ role: "user", kind: "tool_result", resultOf: "pt-2", text: "ok", timestamp: isoAt(204) }),
    item({ role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: "pt-3", text: "$ test", timestamp: isoAt(205) }),
    item({ role: "user", kind: "tool_result", resultOf: "pt-3", text: "ok", timestamp: isoAt(206) }),
    item({ role: "assistant", kind: "tool_use", toolName: "Grep", toolUseId: "pt-4", text: "bar", timestamp: isoAt(207) }),
  ];
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "delta",
      sig: view.sig,
      fromIndex: 201,
      endIndex: 208,
      totalItems: 208,
      items: activeTailSteps,
      prefixFp: "fp-1",
    });
  });
  const allGroups = view.host.querySelectorAll<HTMLDetailsElement>("details[data-step-group]");
  const tailGroup = allGroups[allGroups.length - 1]!;
  assert.equal(tailGroup.open, false, "active tail StepGroup defaults to collapsed across prepend while live");
  assert.ok(view.host.textContent?.includes("Grep"), "newest active tool stays visible outside the collapsed group");
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "state",
      summary: summaryOf(sessionId, false, 15_000, isoAt(208)),
    });
  });
  assert.equal(tailGroup.open, false, "tail StepGroup stays folded when live flips false after prepend");
  assert.ok(
    tailGroup.querySelector("summary")?.textContent?.includes("4 steps"),
    "turning idle folds the exposed liveTailCut step into the tail StepGroup",
  );
});

test(
  "bubble mode skips re-rendering existing TranscriptBubbles on 100-item prepend without system rows",
  { timeout: 20_000 },
  async (t) => {
    // Variant without system rows so any regression in absolute-index memoization
    // fails immediately on the render-count assertion rather than blocking on nested-array reconciliation.
    const baseEpoch = Date.parse("2026-12-01T02:00:00.000Z");
    const isoAt = (idx: number) => new Date(baseEpoch + idx * 1000).toISOString();
    const makePlainPage = (startTurn: number, turnCount: number) => {
      const out: ReturnType<typeof item>[] = [];
      for (let tIdx = startTurn; tIdx < startTurn + turnCount; tIdx++) {
        const base = tIdx * 10;
        out.push(
          item({ role: "user", kind: "text", text: `Prompt ${tIdx}`, timestamp: isoAt(base) }),
          item({ role: "assistant", kind: "thinking", text: `Thought ${tIdx}`, timestamp: isoAt(base + 1) }),
          item({ role: "assistant", kind: "tool_use", toolName: "Read", toolUseId: `ns-${tIdx}-r`, text: `f${tIdx}.ts`, timestamp: isoAt(base + 2) }),
          item({ role: "user", kind: "tool_result", resultOf: `ns-${tIdx}-r`, text: "ok", timestamp: isoAt(base + 3) }),
          item({ role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: `ns-${tIdx}-b`, text: `$ test ${tIdx}`, timestamp: isoAt(base + 4) }),
          item({ role: "user", kind: "tool_result", resultOf: `ns-${tIdx}-b`, text: "pass", timestamp: isoAt(base + 5) }),
          item({ role: "assistant", kind: "text", text: `Answer ${tIdx}`, timestamp: isoAt(base + 6) }),
          item({ role: "assistant", kind: "text", text: `Detail ${tIdx}`, timestamp: isoAt(base + 7) }),
          item({ role: "user", kind: "text", text: `Follow-up ${tIdx}`, timestamp: isoAt(base + 8) }),
          item({ role: "assistant", kind: "text", text: `Ack ${tIdx}`, timestamp: isoAt(base + 9) }),
        );
      }
      return out;
    };

    const earlierPage = makePlainPage(0, 10);
    const initialPage = makePlainPage(10, 10);
    const sessionId = "90000000-0000-0000-0000-00000000009a";
    historyResponse = {
      sig: `live:${sessionId}`,
      items: earlierPage,
      startIndex: 0,
      endIndex: 100,
      totalItems: 200,
      hasMoreBefore: false,
    };
    t.after(() => {
      historyResponse = null;
    });

    const view = await mountSession(sessionId, "bubble", initialPage, 100);
    t.after(view.unmount);

    const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
    let scrollHeight = 6000;
    let scrollTop = 5200;
    Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
    Object.defineProperty(scroller, "scrollTop", {
      get: () => scrollTop,
      set: (v: number) => { scrollTop = v; },
      configurable: true,
    });

    const existingBubbleTimes = new Set<string>();
    const prependedBubbleTimes = new Set<string>();
    for (let tIdx = 10; tIdx < 20; tIdx++) {
      const base = tIdx * 10;
      existingBubbleTimes.add(isoAt(base));
      existingBubbleTimes.add(isoAt(base + 1));
      existingBubbleTimes.add(isoAt(base + 8));
      existingBubbleTimes.add(isoAt(base + 9));
    }
    for (let tIdx = 0; tIdx < 10; tIdx++) {
      const base = tIdx * 10;
      prependedBubbleTimes.add(isoAt(base));
      prependedBubbleTimes.add(isoAt(base + 1));
      prependedBubbleTimes.add(isoAt(base + 8));
      prependedBubbleTimes.add(isoAt(base + 9));
    }

    const earlierBtn = [...view.host.querySelectorAll("button")].find((b) =>
      /earlier|load/i.test(b.textContent ?? ""),
    );
    assert.ok(earlierBtn, "load earlier button is mounted when hasMoreBefore is true");
    const origFormatDesc = Object.getOwnPropertyDescriptor(Intl.DateTimeFormat.prototype, "format")!;
    const formattedIso: string[] = [];
    Object.defineProperty(Intl.DateTimeFormat.prototype, "format", {
      configurable: true,
      get() {
        const bound = origFormatDesc.get!.call(this);
        return (date?: Date | number) => {
          if (date instanceof Date) formattedIso.push(date.toISOString());
          return bound(date);
        };
      },
    });
    try {
      scrollTop = 200;
      await React.act(async () => {
        earlierBtn.click();
      });
      await actUntil("prepended item 0 mounted", () => view.host.querySelector('[data-ti="0"]') !== null);
      await view.settle("100-item prepend without system rows");
    } finally {
      Object.defineProperty(Intl.DateTimeFormat.prototype, "format", origFormatDesc);
    }

    assert.ok(view.host.querySelector('[data-ti="0"]'), "prepended item 0 mounted");
    const rerenderedExisting = formattedIso.filter((ts) => existingBubbleTimes.has(ts));
    assert.equal(
      rerenderedExisting.length,
      0,
      `existing TranscriptBubbles must render 0 times on 100-item prepend without system rows (got ${rerenderedExisting.length})`,
    );
    for (const ts of prependedBubbleTimes) {
      assert.equal(
        formattedIso.filter((x) => x === ts).length,
        1,
        `newly prepended TranscriptBubble (${ts}) should render once`,
      );
    }
  },
);

test("switching between two instant-chat sessions without remounting preserves each session's own scroll & pin state", async (t) => {
  const idA = "90000000-0000-0000-0000-0000000000a1";
  const idB = "90000000-0000-0000-0000-0000000000b2";
  const itemsA = [...makeTurn(0), ...makeTurn(1), ...makeTurn(2)];
  const itemsB = [...makeTurn(10), ...makeTurn(11), ...makeTurn(12)];

  transcriptStyle = "flat";
  const host = document.createElement("div");
  container.appendChild(host);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const page = createRoot(host);

  let activeId = idA;
  let setActiveId!: (next: string) => void;
  function ChatHost() {
    const [cur, setCur] = React.useState(activeId);
    setActiveId = setCur;
    // Deliberately omit `key` to verify SessionDetailInner itself never leaks
    // departing session A's scroll state into session B on prop change.
    return <SessionDetailInner source="claude" id={cur} chat />;
  }
  const rootRoute = router.createRootRoute({ component: ChatHost });
  const rtr = router.createRouter({
    routeTree: rootRoute,
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await rtr.load();

  t.after(async () => {
    await React.act(async () => page.unmount());
    qc.clear();
    host.remove();
  });

  await React.act(async () => {
    page.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={rtr} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((r) => setTimeout(r, 40));
  });

  const mux = [...sockets].reverse().find((s) => s.url.includes("/api/events"))!;
  if (mux.readyState === 0) {
    await React.act(async () => {
      mux.open();
      mux.frame({ type: "hello" });
      await new Promise((r) => setTimeout(r, 40));
    });
  }
  const waitSub = async (targetId: string) => {
    for (let w = 0; w < 25; w++) {
      const msg = [...mux.sent].reverse().find(
        (m) => m.type === "sub" && Array.isArray(m.feeds) && (m.feeds as { id: string }[]).some((f) => f.id === targetId),
      );
      if (msg) return (msg.feeds as { id: string; sub: number }[]).find((f) => f.id === targetId)!.sub;
      await React.act(async () => void (await new Promise((r) => setTimeout(r, 20))));
    }
    throw new Error(`sub for ${targetId} not sent`);
  };
  const sendSnap = async (targetId: string, subId: number, items: ReturnType<typeof item>[]) => {
    await React.act(async () => {
      mux.frame({
        sub: subId,
        type: "snapshot",
        sig: `live:${targetId}`,
        summary: summaryOf(targetId, true, 10_000, "2026-12-01T00:10:00Z"),
        startIndex: 0,
        endIndex: items.length,
        totalItems: items.length,
        items,
        prefixFp: "fp-0",
        hasMoreBefore: false,
        canSend: true,
        sendBlockReason: null,
        cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
        injection: null,
        contextTokens: 1000,
        contextWindow: 200_000,
        claudeRoot: "managed",
        account: null,
        rotation: null,
        receipts: [],
        questions: [],
      });
    });
  };

  // Warm session A, then warm session B so BOTH are cached in the feed pool.
  const subA = await waitSub(idA);
  await sendSnap(idA, subA, itemsA);
  await React.act(async () => setActiveId(idB));
  const subB = await waitSub(idB);
  await sendSnap(idB, subB, itemsB);

  // Now both A and B are cached: the `.transcript-scroll` node stays mounted across switches.
  // Mock realistic scroll geometry BEFORE switching B -> A so A's layout effect lands at scrollHeight (5000).
  const scroller = host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 5000;
  let scrollTop = 4200;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  // Switch B -> A (lands pinned at clamped maxScrollTop 4200), then scroll A UP to scrollTop = 320 (unpinned).
  await React.act(async () => setActiveId(idA));
  assert.equal(scrollTop, 4200, "A starts pinned at clamped bottom before scrolling up");
  await React.act(async () => {
    scrollTop = 320;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  assert.equal(scrollTop, 320);

  // Now switch the SAME SessionDetailInner instance from A -> cached B:
  // B must land pinned at clamped maxScrollTop (4200), NOT inherit A's 320!
  await React.act(async () => setActiveId(idB));
  assert.equal(scrollTop, 4200, "cached session B opens pinned at clamped bottom instead of inheriting A's scrollTop");

  // Switching back to A while unchanged restores its saved unpinned scrollTop (320).
  await React.act(async () => setActiveId(idA));
  assert.equal(scrollTop, 320, "returning to unchanged A restores its own unpinned scrollTop");

  // Leave A again, then deliver a new live message to A while viewing B:
  // new items invalidate stale SavedScroll so returning to A opens at clamped bottom (4200).
  await React.act(async () => setActiveId(idB));
  assert.equal(scrollTop, 4200, "cached session B still opens pinned at clamped bottom");
  await React.act(async () => {
    mux.frame({
      sub: subA,
      type: "delta",
      sig: `live:${idA}`,
      fromIndex: itemsA.length,
      endIndex: itemsA.length + 1,
      totalItems: itemsA.length + 1,
      items: [item({ role: "assistant", kind: "text", text: "New reply on A while away", timestamp: "2026-12-01T00:15:00Z" })],
      prefixFp: "fp-1",
    });
  });

  await React.act(async () => setActiveId(idA));
  assert.equal(scrollTop, 4200, "returning to A after new items arrived discards stale SavedScroll and pins to clamped bottom");

  // Pending shrink rAF on session A must be cancelled when switching to session B.
  const origRaf = globalThis.requestAnimationFrame;
  const origCaf = globalThis.cancelAnimationFrame;
  let nextRafId = 1;
  const pendingRafs = new Map<number, FrameRequestCallback>();
  const cancelledRafs: number[] = [];
  globalThis.requestAnimationFrame = (cb) => {
    const id = nextRafId++;
    pendingRafs.set(id, cb);
    return id;
  };
  globalThis.cancelAnimationFrame = (id) => {
    cancelledRafs.push(id);
    pendingRafs.delete(id);
  };
  t.after(() => {
    globalThis.requestAnimationFrame = origRaf;
    globalThis.cancelAnimationFrame = origCaf;
  });

  await React.act(async () => void (await new Promise((r) => setTimeout(r, 1250))));
  const ro = [...InspectableResizeObserver.instances].find((inst) => inst.observed.has(scroller))!;
  assert.ok(ro, "scroller ResizeObserver is active for session switch rAF test");
  await React.act(async () => ro.trigger(scroller));
  pendingRafs.clear();

  scrollHeight = 4600;
  await React.act(async () => ro.trigger(scroller));
  assert.equal(pendingRafs.size, 1, "shrink on session A schedules a clamp rAF");
  const rafFromSessionA = [...pendingRafs.keys()][0]!;
  await React.act(async () => setActiveId(idB));
  assert.ok(cancelledRafs.includes(rafFromSessionA), "switching sessions cancels pending clamp rAF from departing session");
  assert.equal(pendingRafs.has(rafFromSessionA), false, "departing session's clamp rAF is no longer pending");
});

test("unpinned head-trim from live deltas compensates scrollTop so the anchored row stays at the same viewport offset", async (t) => {
  // Mount 750 simple text items [0..750) in flat layout.
  const initial = Array.from({ length: 750 }, (_, i) =>
    item({
      role: i % 2 === 0 ? "user" : "assistant",
      kind: "text",
      text: `Row ${i}`,
      timestamp: new Date(Date.parse("2026-12-01T00:00:00Z") + i * 1000).toISOString(),
    }),
  );
  const sessionId = "90000000-0000-0000-0000-0000000000c3";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  const rowsBox = view.host.querySelector<HTMLElement>(".transcript-rows")!;
  const ROW_H = 50;
  let scrollTop = 750 * ROW_H - 800;

  const firstIndexInDom = () => {
    const attr = rowsBox.querySelector("[data-ti]")?.getAttribute("data-ti");
    return attr ? Number(attr) : 0;
  };
  const countInDom = () => rowsBox.querySelectorAll("[data-ti]").length;

  // Dynamic rect calculation matching real layout: row `ti` sits at `(ti - currentStart) * ROW_H - scrollTop`.
  Object.defineProperty(scroller, "scrollHeight", { get: () => countInDom() * ROW_H, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });
  const origRect = window.Element.prototype.getBoundingClientRect;
  window.Element.prototype.getBoundingClientRect = function (this: Element) {
    if (this === scroller) {
      return { top: 0, bottom: 800, left: 0, right: 600, width: 600, height: 800, x: 0, y: 0, toJSON() {} } as DOMRect;
    }
    const tiAttr = this.getAttribute?.("data-ti");
    if (tiAttr !== null) {
      const ti = Number(tiAttr);
      const top = (ti - firstIndexInDom()) * ROW_H - scrollTop;
      return { top, bottom: top + ROW_H, left: 0, right: 600, width: 600, height: ROW_H, x: 0, y: top, toJSON() {} } as DOMRect;
    }
    return origRect.call(this);
  };
  t.after(() => {
    window.Element.prototype.getBoundingClientRect = origRect;
  });

  // Establish baseline pinned bottom scroll position (`lastScrollTop = 36700`),
  // then scroll UP to row 680 (`34000 < 36700`) so `pinAfterScroll` unpins.
  await React.act(async () => {
    scrollTop = 750 * ROW_H - 800;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    scrollTop = 680 * ROW_H;
    scroller.dispatchEvent(new window.Event("scroll"));
  });
  const row680Before = view.host.querySelector('[data-ti="680"]')!.getBoundingClientRect().top;
  assert.equal(row680Before, 0, "row 680 sits at viewport top before live head-trim");

  // Push 100 live items ([750..850)) -> total 850 > 800 -> head trims [0..250) leaving [250..850) (600 items).
  const batch = Array.from({ length: 100 }, (_, i) =>
    item({
      role: "assistant",
      kind: "text",
      text: `Live ${750 + i}`,
      timestamp: new Date(Date.parse("2026-12-01T01:00:00Z") + i * 1000).toISOString(),
    }),
  );
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "delta",
      sig: view.sig,
      fromIndex: 750,
      endIndex: 850,
      totalItems: 850,
      items: batch,
      prefixFp: "fp-850",
    });
  });

  assert.equal(countInDom(), 600, "window head-trimmed to 600 items");
  assert.equal(firstIndexInDom(), 250, "new window starts at 250");
  assert.equal(scrollTop, (680 - 250) * ROW_H, "scrollTop compensated for 250 trimmed rows");
  const row680After = view.host.querySelector('[data-ti="680"]')!.getBoundingClientRect().top;
  assert.equal(row680After, 0, "anchored row 680 remains at exact viewport offset (0px jump)");
});

test("switching sessions within 150ms of scrolling saves the latest anchor instead of snapping back to an earlier pause", async (t) => {
  const idA = "90000000-0000-0000-0000-0000000000d1";
  const idB = "90000000-0000-0000-0000-0000000000d2";
  const makeRows = (count: number, prefix: string) =>
    Array.from({ length: count }, (_, i) =>
      item({
        role: i % 2 === 0 ? "user" : "assistant",
        kind: "text",
        text: `${prefix} row ${i}`,
        timestamp: new Date(Date.parse("2026-12-01T00:00:00Z") + i * 1000).toISOString(),
      }),
    );
  const itemsA = makeRows(80, "A");
  const itemsB = makeRows(40, "B");

  transcriptStyle = "flat";
  const host = document.createElement("div");
  container.appendChild(host);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const page = createRoot(host);

  let setActiveId!: (next: string) => void;
  function KeyedHost() {
    const [cur, setCur] = React.useState(idA);
    setActiveId = setCur;
    return <SessionDetailInner key={cur} source="claude" id={cur} />;
  }
  const rootRoute = router.createRootRoute({ component: KeyedHost });
  const rtr = router.createRouter({
    routeTree: rootRoute,
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await rtr.load();

  const ROW_H = 50;
  let scrollTop = 0;
  const origRect = window.Element.prototype.getBoundingClientRect;
  const attachGeometry = (scroller: HTMLElement) => {
    Object.defineProperty(scroller, "scrollHeight", {
      get: () => host.querySelectorAll(".transcript-rows [data-ti]").length * ROW_H,
      configurable: true,
    });
    Object.defineProperty(scroller, "clientHeight", { get: () => 500, configurable: true });
    Object.defineProperty(scroller, "scrollTop", {
      get: () => scrollTop,
      set: (v: number) => { scrollTop = v; },
      configurable: true,
    });
  };
  window.Element.prototype.getBoundingClientRect = function (this: Element) {
    if (this.classList?.contains("transcript-scroll")) {
      return { top: 0, bottom: 500, left: 0, right: 600, width: 600, height: 500, x: 0, y: 0, toJSON() {} } as DOMRect;
    }
    const tiAttr = this.getAttribute?.("data-ti");
    if (tiAttr !== null) {
      const ti = Number(tiAttr);
      const top = ti * ROW_H - scrollTop;
      return { top, bottom: top + ROW_H, left: 0, right: 600, width: 600, height: ROW_H, x: 0, y: top, toJSON() {} } as DOMRect;
    }
    return origRect.call(this);
  };
  t.after(async () => {
    window.Element.prototype.getBoundingClientRect = origRect;
    await React.act(async () => page.unmount());
    qc.clear();
    host.remove();
  });

  await React.act(async () => {
    page.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={rtr} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((r) => setTimeout(r, 40));
  });

  const mux = [...sockets].reverse().find((s) => s.url.includes("/api/events"))!;
  if (mux.readyState === 0) {
    await React.act(async () => {
      mux.open();
      mux.frame({ type: "hello" });
      await new Promise((r) => setTimeout(r, 40));
    });
  }
  const waitSub = async (targetId: string) => {
    for (let w = 0; w < 25; w++) {
      const msg = [...mux.sent].reverse().find(
        (m) => m.type === "sub" && Array.isArray(m.feeds) && (m.feeds as { id: string }[]).some((f) => f.id === targetId),
      );
      if (msg) return (msg.feeds as { id: string; sub: number }[]).find((f) => f.id === targetId)!.sub;
      await React.act(async () => void (await new Promise((r) => setTimeout(r, 20))));
    }
    throw new Error(`sub for ${targetId} not sent`);
  };
  const sendSnap = async (targetId: string, subId: number, items: ReturnType<typeof item>[]) => {
    await React.act(async () => {
      mux.frame({
        sub: subId,
        type: "snapshot",
        sig: `live:${targetId}`,
        summary: summaryOf(targetId, false, 10_000, "2026-12-01T00:10:00Z"),
        startIndex: 0,
        endIndex: items.length,
        totalItems: items.length,
        items,
        prefixFp: "fp-0",
        hasMoreBefore: false,
        canSend: true,
        sendBlockReason: null,
        cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
        injection: null,
        contextTokens: 1000,
        contextWindow: 200_000,
        claudeRoot: "managed",
        account: null,
        rotation: null,
        receipts: [],
        questions: [],
      });
    });
  };

  // Mount session A, establish bottom baseline, scroll to row 10 (500px), wait >160ms so anchor=10 settles.
  const subA = await waitSub(idA);
  await sendSnap(idA, subA, itemsA);
  const scrollerA1 = host.querySelector<HTMLElement>(".transcript-scroll")!;
  attachGeometry(scrollerA1);
  await React.act(async () => {
    scrollTop = 80 * ROW_H - 500;
    scrollerA1.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => {
    scrollTop = 10 * ROW_H; // row 10
    scrollerA1.dispatchEvent(new window.Event("scroll"));
    await new Promise((r) => setTimeout(r, 180));
  });

  // Now scroll to row 30 (1500px) and switch immediately (<20ms, before the 150ms debounce fires!).
  await React.act(async () => {
    scrollTop = 30 * ROW_H;
    scrollerA1.dispatchEvent(new window.Event("scroll"));
  });
  await React.act(async () => setActiveId(idB));
  const subB = await waitSub(idB);
  await sendSnap(idB, subB, itemsB);

  // Switch back to A: must restore row 30 (1500px), NOT the stale settled pause at row 10 (500px)!
  // Pre-seed the freshly mounted scroller via prototype trap? Even simpler: attachGeometry on the
  // newly mounted scroller via MutationObserver/wait? Better: intercept `scrollTop` setter on HTMLElement.prototype
  // during the remount commit so the restored value is captured directly!
  let restoredScrollTop = -1;
  const origScrollTopDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollTop")!;
  const origClientHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "clientHeight")!;
  const origScrollHeightDesc = Object.getOwnPropertyDescriptor(window.Element.prototype, "scrollHeight")!;
  Object.defineProperty(window.Element.prototype, "clientHeight", {
    get() { return this.classList?.contains("transcript-scroll") ? 500 : 0; },
    configurable: true,
  });
  Object.defineProperty(window.Element.prototype, "scrollHeight", {
    get() { return this.classList?.contains("transcript-scroll") ? this.querySelectorAll(".transcript-rows [data-ti]").length * ROW_H : 0; },
    configurable: true,
  });
  Object.defineProperty(window.Element.prototype, "scrollTop", {
    get() { return this.classList?.contains("transcript-scroll") ? scrollTop : 0; },
    set(v: number) {
      if (this.classList?.contains("transcript-scroll")) {
        scrollTop = v;
        restoredScrollTop = v;
      }
    },
    configurable: true,
  });
  t.after(() => {
    Object.defineProperty(window.Element.prototype, "scrollTop", origScrollTopDesc);
    Object.defineProperty(window.Element.prototype, "clientHeight", origClientHeightDesc);
    Object.defineProperty(window.Element.prototype, "scrollHeight", origScrollHeightDesc);
  });

  scrollTop = 0;
  await React.act(async () => setActiveId(idA));
  assert.equal(restoredScrollTop, 30 * ROW_H, "returning to A restores row 30 (1500px), not stale anchor row 10 (500px)");
});

test("touch devices render the non-shortcut boundary hint on the very first render frame without flashing Ctrl+F/Cmd+F", async (t) => {
  const origMatchMedia = window.matchMedia;
  window.matchMedia = ((query: string) => ({
    matches: query === "(pointer: coarse)",
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  })) as unknown as Window["matchMedia"];
  t.after(() => {
    window.matchMedia = origMatchMedia;
  });

  const sessionId = "90000000-0000-0000-0000-0000000000e1";
  const initial = [...makeTurn(0), ...makeTurn(1)];
  const observedBoundaryTexts: string[] = [];
  const host = document.createElement("div");
  container.appendChild(host);

  // Record every `[data-window-boundary]` text on every React commit (including the very first frame!).
  const Observer = () => (
    <React.Profiler
      id="touch-boundary"
      onRender={() => {
        const el = host.querySelector('[data-window-boundary="top"]');
        if (el?.textContent) observedBoundaryTexts.push(el.textContent);
      }}
    >
      <SessionDetailInner source="claude" id={sessionId} />
    </React.Profiler>
  );
  const rootRoute = router.createRootRoute({ component: Observer });
  const rtr = router.createRouter({
    routeTree: rootRoute,
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await rtr.load();
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const page = createRoot(host);
  t.after(async () => {
    await React.act(async () => page.unmount());
    qc.clear();
    host.remove();
  });

  await React.act(async () => {
    page.render(
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={rtr} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((r) => setTimeout(r, 40));
  });

  const mux = [...sockets].reverse().find((s) => s.url.includes("/api/events"))!;
  if (mux.readyState === 0) {
    await React.act(async () => {
      mux.open();
      mux.frame({ type: "hello" });
      await new Promise((r) => setTimeout(r, 40));
    });
  }
  let subId = 0;
  for (let w = 0; w < 25; w++) {
    const msg = [...mux.sent].reverse().find(
      (m) => m.type === "sub" && Array.isArray(m.feeds) && (m.feeds as { id: string }[]).some((f) => f.id === sessionId),
    );
    if (msg) {
      subId = (msg.feeds as { id: string; sub: number }[]).find((f) => f.id === sessionId)!.sub;
      break;
    }
    await React.act(async () => void (await new Promise((r) => setTimeout(r, 20))));
  }
  await React.act(async () => {
    mux.frame({
      sub: subId,
      type: "snapshot",
      sig: `live:${sessionId}`,
      summary: summaryOf(sessionId, false, 10_000, "2026-12-01T00:10:00Z"),
      startIndex: 100,
      endIndex: 100 + initial.length,
      totalItems: 100 + initial.length,
      items: initial,
      prefixFp: "fp-0",
      hasMoreBefore: true,
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 1000,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });

  assert.ok(observedBoundaryTexts.length >= 1, "boundary notice rendered");
  assert.ok(
    observedBoundaryTexts[0]!.includes("use search for the full session"),
    `first frame on touch device must render touch hint (got "${observedBoundaryTexts[0]}")`,
  );
  assert.ok(
    observedBoundaryTexts.every((text) => !/Ctrl\+F|⌘F/.test(text)),
    "touch device must never flash keyboard shortcut text on any frame",
  );
});

test("pinned shrink schedules a next-frame rAF clamp and cancels cleanly on user interaction or unmount", async (t) => {
  const origRaf = globalThis.requestAnimationFrame;
  const origCaf = globalThis.cancelAnimationFrame;
  let nextRafId = 1;
  const pendingRafs = new Map<number, FrameRequestCallback>();
  const cancelledRafs: number[] = [];
  globalThis.requestAnimationFrame = (cb) => {
    const id = nextRafId++;
    pendingRafs.set(id, cb);
    return id;
  };
  globalThis.cancelAnimationFrame = (id) => {
    cancelledRafs.push(id);
    pendingRafs.delete(id);
  };
  t.after(() => {
    globalThis.requestAnimationFrame = origRaf;
    globalThis.cancelAnimationFrame = origCaf;
  });

  const initial = [...makeTurn(0), ...makeTurn(1), ...makeTurn(2)];
  const sessionId = "90000000-0000-0000-0000-000000000009";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 5000;
  let scrollTop = 4200;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  await React.act(async () => void (await new Promise((r) => setTimeout(r, 1250))));
  const ro = [...InspectableResizeObserver.instances].find((inst) => inst.observed.has(scroller))!;
  assert.ok(ro, "scroller ResizeObserver is active");

  // Seed lastScrollHeightRef at 5000.
  await React.act(async () => {
    ro.trigger(scroller);
  });
  pendingRafs.clear();

  // 1. Pinned height shrink (e.g. StepGroup collapse): clamps synchronously AND schedules 1 rAF.
  scrollHeight = 4600;
  await React.act(async () => {
    ro.trigger(scroller);
  });
  assert.equal(scrollTop, 3800, "shrink clamps synchronously to 4600 - 800");
  assert.equal(pendingRafs.size, 1, "pinned shrink schedules one next-frame clamp guard");

  // Simulate compositor/browser leaving stale overshoot before the rAF runs; rAF clamps it back.
  scrollTop = 4056;
  await React.act(async () => {
    for (const [id, cb] of [...pendingRafs.entries()]) {
      pendingRafs.delete(id);
      cb(16);
    }
  });
  assert.equal(scrollTop, 3800, "rAF clamp guard corrects stale overshoot back to maxTop");

  // 2a. Wheel alone (WITHOUT unpinning / changing scrollTop) cancels a pending shrink rAF immediately.
  scrollHeight = 4300;
  await React.act(async () => {
    ro.trigger(scroller);
  });
  assert.equal(scrollTop, 3500);
  assert.equal(pendingRafs.size, 1, "second shrink schedules rAF");
  const pendingBeforeWheel = [...pendingRafs.keys()][0]!;

  await React.act(async () => {
    scroller.dispatchEvent(new window.Event("wheel"));
  });
  assert.ok(cancelledRafs.includes(pendingBeforeWheel), "wheel alone cancels pending rAF clamp even while still pinned");
  assert.equal(pendingRafs.size, 0, "no pending rAF remains after wheel");

  // 2b. Unpinning via upward scroll (WITHOUT wheel) also cancels a pending shrink rAF and preserves scrollTop.
  scrollHeight = 4150;
  await React.act(async () => {
    ro.trigger(scroller);
  });
  assert.equal(scrollTop, 3350);
  assert.equal(pendingRafs.size, 1, "third shrink schedules rAF");
  const pendingBeforeUnpin = [...pendingRafs.keys()][0]!;

  await React.act(async () => {
    scrollTop = 2000;
    propsOf(scroller).onScroll?.();
  });
  assert.ok(cancelledRafs.includes(pendingBeforeUnpin), "unpinning via scroll-up cancels pending rAF clamp");
  assert.equal(pendingRafs.size, 0, "no pending rAF remains after scroll-up unpin");
  assert.equal(scrollTop, 2000, "user scroll position is preserved");

  // 3. Re-pin, trigger a shrink, then unmount before rAF fires -> cleanup cancels the rAF cleanly.
  scrollTop = 3350;
  await React.act(async () => {
    propsOf(scroller).onScroll?.();
  });
  scrollHeight = 4000;
  await React.act(async () => {
    ro.trigger(scroller);
  });
  assert.equal(pendingRafs.size, 1, "fourth shrink schedules rAF");
  const pendingBeforeUnmount = [...pendingRafs.keys()][0]!;
  await view.unmount();
  assert.ok(cancelledRafs.includes(pendingBeforeUnmount), "unmounting cancels pending rAF clamp");
  assert.equal(pendingRafs.size, 0);
});

test("expanding and collapsing a foldable BackgroundTaskPanel re-clamps pinned scrollTop via ResizeObserver", async (t) => {
  const initial = [...makeTurn(0), ...makeTurn(1), ...makeTurn(2)];
  const sessionId = "90000000-0000-0000-0000-000000000010";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let clientHeight = 200;
  let scrollTop = 1800;
  const scrollHeight = 2000;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => clientHeight, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  await React.act(async () => void (await new Promise((r) => setTimeout(r, 1250))));
  const ro = [...InspectableResizeObserver.instances].find((inst) => inst.observed.has(scroller))!;
  assert.ok(ro, "scroller ResizeObserver is active");

  // 1. Mount 4 background tasks (folded by default -> panel takes 40px, scroller shrinks to 160px).
  const tasks = Array.from({ length: 4 }, (_, i) => ({
    id: `short-task-${i}`,
    toolUseId: `tu-short-${i}`,
    description: `Background worker ${i}`,
    startedAt: "2026-12-01T00:12:00Z",
    taskType: "local_bash",
  }));
  clientHeight = 160;
  const baseSummary = summaryOf(sessionId, true, 12_000, "2026-12-01T00:12:00Z");
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "state",
      summary: {
        ...baseSummary,
        resident: { ...baseSummary.resident!, background: tasks.length, tasks },
      },
      canSend: true,
      sendBlockReason: null,
      cliChoice: { model: "model-a", effort: "high", permission: "auto", at: "2026-12-01T00:10:00Z" },
      injection: null,
      contextTokens: 2000,
      contextWindow: 200_000,
      claudeRoot: "managed",
      account: null,
      rotation: null,
      receipts: [],
      questions: [],
    });
  });

  const panel = view.host.querySelector<HTMLElement>("[data-background-panel]")!;
  assert.ok(panel, "BackgroundTaskPanel mounts above .transcript-scroll");
  assert.ok(panel.className.includes("max-h-[min(18rem,45%)]"), "outer panel caps height to min(18rem, 45%)");
  assert.ok(panel.className.includes("overflow-y-auto"), "outer panel is scrollable so short panes never trap expanded rows");
  assert.equal(scrollTop, 1840, "folded panel re-clamps pinned scrollTop to 2000 - 160");

  // 2. Expand the folded panel: all 4 task rows and stop buttons render, panel grows to 90px (scroller shrinks to 110px).
  const toggleBtn = panel.querySelector<HTMLButtonElement>("button[aria-expanded]")!;
  assert.equal(toggleBtn.getAttribute("aria-expanded"), "false", "4-task panel starts folded");
  clientHeight = 110;
  await React.act(async () => {
    toggleBtn.click();
    ro.trigger(scroller);
  });
  assert.equal(toggleBtn.getAttribute("aria-expanded"), "true", "clicking summary expands panel");
  assert.equal(
    panel.querySelectorAll('button[aria-label="stop this background task"]').length,
    4,
    "all 4 background tasks render stop buttons inside the scrollable panel",
  );
  assert.equal(scrollTop, 1890, "expanding panel triggers ResizeObserver re-clamp to 2000 - 110");

  // 3. Collapse the panel again: scroller regains height (160px) and re-clamps scrollTop back down to 1840.
  clientHeight = 160;
  await React.act(async () => {
    toggleBtn.click();
    ro.trigger(scroller);
  });
  assert.equal(toggleBtn.getAttribute("aria-expanded"), "false", "clicking summary again folds panel");
  assert.equal(scrollTop, 1840, "collapsing panel triggers ResizeObserver re-clamp back to 2000 - 160");
});

test("unpinned live reset within 150ms of scrolling preserves position instead of kicking reader to bottom", async (t) => {
  const initial = Array.from({ length: 120 }, (_, i) =>
    item({ role: i % 2 === 0 ? "user" : "assistant", kind: "text", text: `Line ${i}`, timestamp: "2026-12-01T00:00:00Z" }),
  );
  const sessionId = "90000000-0000-0000-0000-000000000011";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 6000;
  let scrollTop = 5200;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  // Establish pinned bottom and seed layout height, then scroll up 1200px
  // (within 150ms debounce window before scrollAnchorTimer fires).
  const ro = [...InspectableResizeObserver.instances].find((inst) => inst.observed.has(scroller))!;
  await React.act(async () => {
    ro.trigger(scroller);
    propsOf(scroller).onScroll?.();
  });
  await React.act(async () => {
    scrollTop = 4000;
    propsOf(scroller).onScroll?.();
  });

  // Immediately deliver a live reset advancing startIndex 0 -> 20 while anchor timer hasn't fired
  // and jsdom has 0-height layout rects (delta === null): must NOT kick reader to bottom!
  scrollHeight = 5000;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: `${view.sig}-2`,
      items: initial.slice(20),
      startIndex: 20,
      endIndex: 120,
      totalItems: 120,
      hasMoreBefore: true,
      prefixFp: "fp-2",
    });
  });

  assert.notEqual(scrollTop, 4200, "unpinned live reader must never be kicked to bottom (4200) on reset");
  assert.equal(scrollTop, 3000, "unpinned reset preserves approximate reading position via height delta");
});

test("jump-to-bottom triggers on pointerdown, protects detached resync during 200ms inertia grace, and unpins on upward wheel", async (t) => {
  const initial = Array.from({ length: 120 }, (_, i) =>
    item({ role: i % 2 === 0 ? "user" : "assistant", kind: "text", text: `Row ${i}`, timestamp: "2026-12-01T00:00:00Z" }),
  );
  const sessionId = "90000000-0000-0000-0000-000000000012";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 6000;
  let scrollTop = 5200;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  // Seed pinned baseline at bottom, then test explicit upward wheel (-1px) immediately unpins
  // so a same-frame ResizeObserver does not yank scrollTop back to bottom.
  await React.act(async () => {
    propsOf(scroller).onScroll?.();
  });
  const ro = [...InspectableResizeObserver.instances].find((inst) => inst.observed.has(scroller))!;
  await React.act(async () => {
    const wheelUp = new window.Event("wheel");
    Object.defineProperty(wheelUp, "deltaY", { value: -1 });
    Object.defineProperty(wheelUp, "deltaX", { value: 0 });
    scroller.dispatchEvent(wheelUp);
    scrollTop = 5199;
    scrollHeight = 6040;
    ro.trigger(scroller);
  });
  assert.equal(scrollTop, 5199, "explicit upward wheel unpins immediately before same-frame ResizeObserver");

  // Scroll far up so jump-to-bottom button renders.
  await React.act(async () => {
    scrollTop = 1000;
    propsOf(scroller).onScroll?.();
  });
  const jumpBtn = () => view.host.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]');
  assert.ok(jumpBtn(), "jump button is shown while scrolled up");

  // J1 + J2: pointerdown immediately jumps synchronously to maxScrollTop and hides button even without pointerup/click.
  await React.act(async () => {
    propsOf(jumpBtn()!).onPointerDown?.({ pointerType: "mouse", button: 0, preventDefault() {} });
  });
  assert.equal(scrollTop, 5240, "pointerdown jumps instantaneously to clamped bottom (6040 - 800)");
  assert.equal(jumpBtn(), null, "jump button hides once landed at bottom");

  // Trailing -10px momentum scroll inside 200ms grace window clamps back to bottom instead of stranding midway.
  await React.act(async () => {
    scrollTop = 5230;
    propsOf(scroller).onScroll?.();
  });
  assert.equal(scrollTop, 5240, "trailing momentum drift inside 200ms grace clamps back to bottom");

  // J3: detached window (`hasMoreAfter === true`): pointerdown requests resync, keeps button visible
  // while waiting, and trailing wheel inside 200ms grace must NOT cancel pendingJumpToTail.
  scrollHeight = 6000;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: "v-detached",
      items: initial.slice(0, 100),
      startIndex: 0,
      endIndex: 100,
      totalItems: 300,
      hasMoreBefore: false,
      hasMoreAfter: true,
      prefixFp: "fp-d",
    });
  });
  scrollTop = 500;
  assert.ok(jumpBtn(), "jump button is shown on detached window");

  await React.act(async () => {
    propsOf(jumpBtn()!).onPointerDown?.({ pointerType: "mouse", button: 0, preventDefault() {} });
  });
  assert.ok(jumpBtn(), "jump button stays visible while waiting for detached tail resync");
  assert.ok(
    view.mux.sent.some((m) => m.type === "resync"),
    "pointerdown on detached window triggers tail resync",
  );

  // Fire trailing momentum wheel inside the 200ms grace window — must NOT wipe pendingJumpToTail.
  await React.act(async () => {
    const trailingWheel = new window.Event("wheel");
    Object.defineProperty(trailingWheel, "deltaY", { value: 10 });
    Object.defineProperty(trailingWheel, "deltaX", { value: 0 });
    scroller.dispatchEvent(trailingWheel);
  });

  // Deliver the live tail reset -> must land cleanly at the bottom!
  scrollHeight = 7000;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: "v-tail",
      items: initial.slice(0, 100),
      startIndex: 200,
      endIndex: 300,
      totalItems: 300,
      hasMoreBefore: true,
      hasMoreAfter: false,
      prefixFp: "fp-tail",
    });
  });
  assert.equal(scrollTop, 6200, "pendingJumpToTail survives trailing inertia wheel inside 200ms grace and lands at bottom");
  assert.equal(jumpBtn(), null, "jump button hides after detached tail resync lands at bottom");
});

test("detached tail resync delayed 400ms still lands at bottom after trailing wheel(0, +10) at 250ms, while upward wheel cancels it", async (t) => {
  const initial = Array.from({ length: 120 }, (_, i) =>
    item({ role: i % 2 === 0 ? "user" : "assistant", kind: "text", text: `Delayed row ${i}`, timestamp: "2026-12-01T00:00:00Z" }),
  );
  const sessionId = "90000000-0000-0000-0000-000000000013";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 6000;
  let scrollTop = 500;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  // Put session into detached window (`hasMoreAfter === true`).
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: "v-detached-m1",
      items: initial.slice(0, 100),
      startIndex: 0,
      endIndex: 100,
      totalItems: 400,
      hasMoreBefore: false,
      hasMoreAfter: true,
      prefixFp: "fp-m1",
    });
  });
  const jumpBtn = () => view.host.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]');
  assert.ok(jumpBtn(), "jump button is shown on detached window");

  // Trigger jump-to-bottom.
  await React.act(async () => {
    propsOf(jumpBtn()!).onPointerDown?.({ pointerType: "mouse", button: 0, preventDefault() {} });
  });

  // Wait 250ms (past the 200ms grace window) and emit trailing downward inertia wheel(0, +10).
  await new Promise((r) => setTimeout(r, 250));
  await React.act(async () => {
    const trailingDown = new window.Event("wheel");
    Object.defineProperty(trailingDown, "deltaY", { value: 10 });
    Object.defineProperty(trailingDown, "deltaX", { value: 0 });
    scroller.dispatchEvent(trailingDown);
  });

  // Resync returns at ~400ms -> must still land at bottom (bottomGap === 0) and be pinned!
  await new Promise((r) => setTimeout(r, 150));
  scrollHeight = 7200;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: "v-tail-m1",
      items: initial.slice(0, 100),
      startIndex: 300,
      endIndex: 400,
      totalItems: 400,
      hasMoreBefore: true,
      hasMoreAfter: false,
      prefixFp: "fp-m1-tail",
    });
  });
  assert.equal(scrollTop, 6400, "delayed 400ms resync lands cleanly at maxScrollTop (7200 - 800)");
  assert.equal(jumpBtn(), null, "view is pinned after delayed resync lands");

  // Conversely, an explicit upward wheel(0, -10) past 200ms DOES cancel pendingJumpToTail.
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: "v-detached-m1-2",
      items: initial.slice(0, 100),
      startIndex: 0,
      endIndex: 100,
      totalItems: 400,
      hasMoreBefore: false,
      hasMoreAfter: true,
      prefixFp: "fp-m1-2",
    });
  });
  scrollTop = 600;
  await React.act(async () => {
    propsOf(jumpBtn()!).onPointerDown?.({ pointerType: "mouse", button: 0, preventDefault() {} });
  });
  await new Promise((r) => setTimeout(r, 250));
  await React.act(async () => {
    const explicitUp = new window.Event("wheel");
    Object.defineProperty(explicitUp, "deltaY", { value: -10 });
    Object.defineProperty(explicitUp, "deltaX", { value: 0 });
    scroller.dispatchEvent(explicitUp);
  });
  scrollHeight = 7200;
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: "v-tail-m1-2",
      items: initial.slice(0, 100),
      startIndex: 300,
      endIndex: 400,
      totalItems: 400,
      hasMoreBefore: true,
      hasMoreAfter: false,
      prefixFp: "fp-m1-tail-2",
    });
  });
  assert.notEqual(scrollTop, 6400, "explicit upward wheel cancels pendingJumpToTail");
});

test("failed detached tail jump does not leave pendingJumpToTail active for a later loadLater catch-up", async (t) => {
  const initial = Array.from({ length: 100 }, (_, i) =>
    item({ role: i % 2 === 0 ? "user" : "assistant", kind: "text", text: `Tail fail row ${i}`, timestamp: "2026-12-01T00:00:00Z" }),
  );
  const sessionId = "90000000-0000-0000-0000-000000000014";
  const view = await mountSession(sessionId, "flat", initial, 0);
  t.after(view.unmount);

  const scroller = view.host.querySelector<HTMLElement>(".transcript-scroll")!;
  let scrollHeight = 6000;
  let scrollTop = 500;
  Object.defineProperty(scroller, "scrollHeight", { get: () => scrollHeight, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { get: () => 800, configurable: true });
  Object.defineProperty(scroller, "scrollTop", {
    get: () => scrollTop,
    set: (v: number) => { scrollTop = v; },
    configurable: true,
  });

  // Put session into detached window (`hasMoreAfter === true`, [0..100) of 200).
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: "v-r2l1",
      items: initial,
      startIndex: 0,
      endIndex: 100,
      totalItems: 200,
      hasMoreBefore: false,
      hasMoreAfter: true,
      prefixFp: "fp-r2l1",
    });
  });
  const jumpBtn = () => view.host.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]');
  assert.ok(jumpBtn(), "jump button shown on detached window");

  // Click jump-to-bottom -> starts resync (`isResyncing: true`), then simulate resync failing/resolving
  // while still detached (sending a still-detached reset clears isResyncing with hasMoreAfter=true).
  await React.act(async () => {
    propsOf(jumpBtn()!).onPointerDown?.({ pointerType: "mouse", button: 0, preventDefault() {} });
  });
  await React.act(async () => {
    view.mux.frame({
      sub: view.subId,
      type: "reset",
      sig: "v-r2l1",
      items: initial,
      startIndex: 0,
      endIndex: 100,
      totalItems: 200,
      hasMoreBefore: false,
      hasMoreAfter: true,
      prefixFp: "fp-r2l1",
    });
  });

  // Later, user manually clicks "load newer history" which reaches the tail [100..200).
  // `pendingJumpToTail` must have been cleared on resync failure (and by loadLater) so the view
  // stays at its reading offset instead of jumping to the bottom (6200).
  historyResponse = {
    sig: "v-r2l1",
    items: Array.from({ length: 100 }, (_, i) =>
      item({ role: i % 2 === 0 ? "user" : "assistant", kind: "text", text: `Newer row ${100 + i}`, timestamp: "2026-12-01T00:01:00Z" }),
    ),
    startIndex: 100,
    endIndex: 200,
    totalItems: 200,
    hasMoreBefore: true,
  };
  t.after(() => {
    historyResponse = null;
  });
  scrollTop = 1200;
  scrollHeight = 7000;
  const loadNewerBtn = [...view.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    /newer/i.test(b.textContent ?? ""),
  );
  assert.ok(loadNewerBtn, "load newer history button is rendered on detached window");
  await React.act(async () => {
    loadNewerBtn!.click();
  });
  await actUntil("newer history loaded", () => view.host.querySelector('[data-ti="199"]') !== null);
  await view.settle("loadLater catch-up");
  assert.notEqual(scrollTop, 6200, "manual loadLater reaching tail after failed resync must not jump to bottom");
  assert.equal(scrollTop, 1200, "reading position stays preserved when loadLater lands");
});
