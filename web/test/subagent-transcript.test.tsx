// Regression tests for subagent transcript keying, omitted-step placement,
// terminal-state final fetch, and standalone subagent page polling/memoization.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { JsonFakeSocket as FakeSocket } from "./fake-socket.js";
import { installLiveDom, propsOf, waitFor } from "./live-dom.js";
import { transcriptItem as item } from "./session-fixtures.js";

const container = installLiveDom({ act: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");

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
const { SubagentDetail } = await import("../src/features/sessions/subagent-view.js");
const { AgentTranscriptBody, SubagentTool } = await import("../src/features/sessions/transcript-rows.js");
const { LiveContext, StateLiveContext } = await import("../src/features/sessions/transcript-context.js");
import type { TranscriptItem } from "../src/features/sessions/transcript-context.js";

const HEAD_KEEP = 200;
const TAIL_KEEP = 1200;

interface AgentResponse {
  agentId: string;
  agentType: string | null;
  description: string | null;
  items: TranscriptItem[];
  omittedItems: number;
  totalItems: number;
}

const sockets: FakeSocket[] = [];
let agentResponses = new Map<string, () => AgentResponse>();
const fetchLog: string[] = [];

const transport = {
  fetch: async (req: Request) => {
    const path = new URL(req.url).pathname;
    if (req.method === "POST" && path.endsWith("/seen")) {
      return Response.json({ ok: true });
    }
    const agentMatch = path.match(/\/api\/sessions\/([^/]+)\/([^/]+)\/agents\/([^/]+)$/);
    if (agentMatch) {
      const agentId = agentMatch[3]!;
      fetchLog.push(agentId);
      const factory = agentResponses.get(agentId);
      if (factory) return Response.json(factory());
    }
    return Response.json({ error: "not found" }, { status: 404 });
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

function makeLongOutput(prefix: string, lines = 30): string {
  return Array.from({ length: lines }, (_, i) => `${prefix} line ${i + 1}`).join("\n");
}

/** Build a synthetic subagent transcript mirroring server head+tail truncation. */
function makeSubagentWindow(totalSteps: number): { items: TranscriptItem[]; omittedItems: number; totalItems: number } {
  const all: TranscriptItem[] = [];
  for (let s = 0; s < totalSteps; s++) {
    const ts = new Date(Date.UTC(2026, 10, 1, 0, 0, s)).toISOString();
    if (s % 50 === 10) {
      all.push(
        item({
          role: "assistant",
          kind: "thinking",
          text: `thinking-step-${s} reasoning details`,
          timestamp: ts,
        }),
      );
      all.push(
        item({
          role: "assistant",
          kind: "text",
          text: `note-${s}`,
          timestamp: ts,
        }),
      );
      continue;
    }
    const id = `call-${s}`;
    all.push(
      item({
        role: "assistant",
        kind: "tool_use",
        toolName: "Bash",
        toolUseId: id,
        text: `step-${s} command`,
        detail: `echo step-${s}`,
        timestamp: ts,
      }),
    );
    all.push(
      item({
        role: "user",
        kind: "tool_result",
        resultOf: id,
        text: `step-${s} ok`,
        detail: makeLongOutput(`out-${s}`, 25),
        timestamp: ts,
      }),
    );
  }
  if (all.length <= HEAD_KEEP + TAIL_KEEP) {
    return { items: all, omittedItems: 0, totalItems: all.length };
  }
  const kept = [...all.slice(0, HEAD_KEEP), ...all.slice(all.length - TAIL_KEEP)];
  return { items: kept, omittedItems: all.length - kept.length, totalItems: all.length };
}

/** Intercept poll-scale timers (>= 3000ms) so 4s polling can be asserted without waiting. */
function installPollTimerSpy() {
  const realSetInterval = globalThis.setInterval;
  const realClearInterval = globalThis.clearInterval;
  const realSetTimeout = globalThis.setTimeout;
  const realClearTimeout = globalThis.clearTimeout;
  let nextId = 900_000;
  const intervals = new Map<number, { fn: () => void; ms: number }>();
  const timeouts = new Map<number, { fn: () => void; ms: number }>();

  globalThis.setInterval = ((fn: TimerHandler, ms?: number, ...args: unknown[]) => {
    if (typeof fn === "function" && ms === 4000) {
      const id = ++nextId;
      intervals.set(id, { fn: () => (fn as (...a: unknown[]) => void)(...args), ms });
      return id as unknown as ReturnType<typeof setInterval>;
    }
    return realSetInterval(fn, ms, ...args);
  }) as typeof setInterval;

  globalThis.clearInterval = ((id: ReturnType<typeof setInterval>) => {
    if (intervals.delete(id as unknown as number)) return;
    realClearInterval(id);
  }) as typeof clearInterval;

  globalThis.setTimeout = ((fn: TimerHandler, ms?: number, ...args: unknown[]) => {
    if (typeof fn === "function" && ms === 4000) {
      const id = ++nextId;
      timeouts.set(id, { fn: () => (fn as (...a: unknown[]) => void)(...args), ms });
      return id as unknown as ReturnType<typeof setTimeout>;
    }
    return realSetTimeout(fn, ms, ...args);
  }) as typeof setTimeout;

  globalThis.clearTimeout = ((id: ReturnType<typeof setTimeout>) => {
    if (timeouts.delete(id as unknown as number)) return;
    realClearTimeout(id);
  }) as typeof clearTimeout;

  return {
    activePollTimers: () => intervals.size + timeouts.size,
    firePollTimers: () => {
      for (const entry of [...intervals.values()]) entry.fn();
      for (const [id, entry] of [...timeouts.entries()]) {
        timeouts.delete(id);
        entry.fn();
      }
    },
    restore: () => {
      globalThis.setInterval = realSetInterval;
      globalThis.clearInterval = realClearInterval;
      globalThis.setTimeout = realSetTimeout;
      globalThis.clearTimeout = realClearTimeout;
    },
  };
}

function toggleDetails(details: HTMLDetailsElement, nextOpen: boolean) {
  details.open = nextOpen;
  propsOf(details).onToggle?.({ target: details, currentTarget: details });
}

test("over-long subagent places omitted notice at the head/tail seam and preserves tool expansion across appends", async (t) => {
  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  t.after(async () => {
    await React.act(async () => root.unmount());
    host.remove();
  });

  const session = { source: "claude" as const, id: "s-long" };
  let setWindow!: (next: { items: TranscriptItem[]; omittedItems: number; totalItems: number }) => void;

  function Harness() {
    const [win, setWin] = React.useState(() => makeSubagentWindow(700)); // 1400 items (omitted = 0)
    setWindow = setWin;
    const query = {
      data: {
        agentId: "ag-long",
        agentType: "Explore",
        description: "long subagent",
        ...win,
      },
      error: null,
      isFetching: false,
      refetch: async () => ({}) as never,
    } as never;
    return (
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <LiveContext.Provider value={true}>
            <StateLiveContext.Provider value={true}>
              <AgentTranscriptBody query={query} session={session} />
            </StateLiveContext.Provider>
          </LiveContext.Provider>
        </MachineProvider>
      </QueryClientProvider>
    );
  }

  await React.act(async () => {
    root.render(<Harness />);
  });

  // Expand step-105 (item index 210, right inside the tail segment) and click "Show all".
  const findToolDetails = (stepLabel: string): HTMLDetailsElement => {
    const summary = [...host.querySelectorAll("details > summary")].find((el) => el.textContent?.includes(stepLabel));
    assert.ok(summary, `expected tool row for ${stepLabel}`);
    return summary.parentElement as HTMLDetailsElement;
  };

  const targetBefore = findToolDetails("step-105 command");
  await React.act(async () => {
    toggleDetails(targetBefore, true);
  });
  assert.equal(targetBefore.open, true, "step-105 expanded before append");

  const thinkingBefore = findToolDetails("thinking-step-110 reasoning details");
  await React.act(async () => {
    toggleDetails(thinkingBefore, true);
  });
  assert.equal(thinkingBefore.open, true, "thinking-step-110 expanded before append");

  const showAllBtn = [...targetBefore.querySelectorAll("button")].find((b) => b.textContent?.includes("Show all"));
  assert.ok(showAllBtn, "expected 'Show all' button on long output");
  await React.act(async () => {
    propsOf(showAllBtn).onClick?.({});
  });
  assert.ok(targetBefore.textContent?.includes("out-105 line 25"), "expanded output shows last line before append");

  // Append 2 new steps (4 items): total 1400 -> 1404, omittedItems 0 -> 4.
  await React.act(async () => {
    setWindow(makeSubagentWindow(702));
  });

  // 1. Omitted notice must appear AFTER the 200 head items (step-0..step-99) and BEFORE tail items (step-102..).
  const omittedNode = [...host.querySelectorAll("div")].find(
    (el) => el.children.length === 0 && el.textContent?.includes("4 earlier steps omitted"),
  );
  assert.ok(omittedNode, "omitted notice rendered when >1400 items");
  const headLast = findToolDetails("step-99 command");
  const tailFirst = findToolDetails("step-102 command");
  assert.ok(
    Boolean(headLast.compareDocumentPosition(omittedNode) & Node.DOCUMENT_POSITION_FOLLOWING),
    "omitted notice must come AFTER the last head item (step-99)",
  );
  assert.ok(
    Boolean(omittedNode.compareDocumentPosition(tailFirst) & Node.DOCUMENT_POSITION_FOLLOWING),
    "omitted notice must come BEFORE the first tail item (step-102)",
  );

  // 2. step-105 (tool_use) and thinking-step-110 (non-tool row keyed by original index)
  // must keep their exact DOM nodes, open state, and "Show all" state.
  const targetAfter1 = findToolDetails("step-105 command");
  assert.ok(targetAfter1 === targetBefore, "step-105 preserves its DOM node across head+tail truncation");
  assert.equal(targetAfter1.open, true, "step-105 stays expanded after append");
  assert.ok(targetAfter1.textContent?.includes("out-105 line 25"), "step-105 keeps 'Show all' state after append");

  const thinkingAfter1 = findToolDetails("thinking-step-110 reasoning details");
  assert.ok(thinkingAfter1 === thinkingBefore, "non-tool tail row preserves its DOM node via original index key");
  assert.equal(thinkingAfter1.open, true, "non-tool tail row stays expanded after append");

  const shiftedNeighbor = findToolDetails("step-107 command");
  assert.equal(shiftedNeighbor.open, false, "neighboring step-107 must not inherit step-105's open state");

  // Append 2 more steps (total 1404 -> 1408, omittedItems 4 -> 8): state must STILL stick to step-105 and thinking-step-110.
  await React.act(async () => {
    setWindow(makeSubagentWindow(704));
  });
  const targetAfter2 = findToolDetails("step-105 command");
  assert.ok(targetAfter2 === targetBefore, "step-105 keeps its DOM node across subsequent tail shifts");
  assert.equal(targetAfter2.open, true, "step-105 stays expanded after second append");
  assert.ok(targetAfter2.textContent?.includes("out-105 line 25"), "step-105 keeps 'Show all' after second append");
  const thinkingAfter2 = findToolDetails("thinking-step-110 reasoning details");
  assert.ok(thinkingAfter2 === thinkingBefore, "thinking-step-110 stays mounted");
  assert.equal(thinkingAfter2.open, true, "thinking-step-110 stays expanded");
  assert.equal(findToolDetails("step-109 command").open, false, "step-109 must stay collapsed");
});

test("expanded SubagentTool performs one final fetch on terminal transition and then stops polling", async (t) => {
  const timerSpy = installPollTimerSpy();
  fetchLog.length = 0;
  agentResponses = new Map();

  let serverStepCount = 1;
  agentResponses.set("ag-card", () => {
    const items = Array.from({ length: serverStepCount }, (_, i) =>
      item({ role: "assistant", kind: "text", text: `subagent step ${i + 1}`, timestamp: `2026-11-01T00:00:0${i}Z` }),
    );
    return {
      agentId: "ag-card",
      agentType: "Explore",
      description: "inspect files",
      items,
      omittedItems: 0,
      totalItems: items.length,
    };
  });

  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 5_000 } } });
  t.after(async () => {
    timerSpy.restore();
    await React.act(async () => root.unmount());
    host.remove();
  });

  const session = { source: "claude" as const, id: "s-card" };
  const agentCall = item({
    kind: "tool_use",
    toolName: "Task",
    toolUseId: "tu-card",
    agent: "ag-card",
    text: "inspect files",
  });

  let finishCard!: () => void;
  function Harness() {
    const [running, setRunning] = React.useState(true);
    finishCard = () => setRunning(false);
    return (
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <LiveContext.Provider value={running}>
            <StateLiveContext.Provider value={true}>
              <SubagentTool
                item={agentCall}
                session={session}
                residentRunning={running}
                taskStatus={running ? undefined : "completed"}
              />
            </StateLiveContext.Provider>
          </LiveContext.Provider>
        </MachineProvider>
      </QueryClientProvider>
    );
  }

  await React.act(async () => {
    root.render(<Harness />);
  });

  // Expand the card while subagent is running.
  const toggleBtn = host.querySelector("[data-subagent-card] > button") as HTMLButtonElement;
  assert.ok(toggleBtn, "subagent card toggle button exists");
  await React.act(async () => {
    propsOf(toggleBtn).onClick?.({});
    await new Promise((r) => setTimeout(r, 40));
  });
  await waitFor(() => host.textContent?.includes("subagent step 1") ?? false);
  assert.equal(fetchLog.filter((id) => id === "ag-card").length, 1, "initial open fetches once");
  assert.ok(timerSpy.activePollTimers() > 0, "active subagent card schedules a 4s poll timer");

  // Subagent writes its final step and finishes before the next 4s poll tick.
  serverStepCount = 2;
  await React.act(async () => {
    finishCard();
    await new Promise((r) => setTimeout(r, 40));
  });

  await waitFor(() => host.textContent?.includes("subagent step 2") ?? false, 400).catch(() => {});
  assert.equal(
    fetchLog.filter((id) => id === "ag-card").length,
    2,
    "terminal transition must trigger one final fetch for trailing steps",
  );
  assert.ok(host.textContent?.includes("subagent step 2"), "final step rendered after terminal fetch");
  assert.equal(timerSpy.activePollTimers(), 0, "polling timer must stop once subagent reaches terminal state");
});

test("re-expanding a SubagentTool that finished while collapsed issues only one GET", async (t) => {
  const timerSpy = installPollTimerSpy();
  fetchLog.length = 0;
  agentResponses = new Map();

  let serverStepCount = 1;
  agentResponses.set("ag-collapse", () => {
    const items = Array.from({ length: serverStepCount }, (_, i) =>
      item({ role: "assistant", kind: "text", text: `collapse step ${i + 1}`, timestamp: `2026-11-01T00:02:0${i}Z` }),
    );
    return {
      agentId: "ag-collapse",
      agentType: "Explore",
      description: "collapsed finish",
      items,
      omittedItems: 0,
      totalItems: items.length,
    };
  });

  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 0 } } });
  t.after(async () => {
    timerSpy.restore();
    await React.act(async () => root.unmount());
    host.remove();
  });

  const session = { source: "claude" as const, id: "s-collapse" };
  const agentCall = item({
    kind: "tool_use",
    toolName: "Task",
    toolUseId: "tu-collapse",
    agent: "ag-collapse",
    text: "collapsed finish",
  });

  let finishCard!: () => void;
  function Harness() {
    const [running, setRunning] = React.useState(true);
    finishCard = () => setRunning(false);
    return (
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <LiveContext.Provider value={running}>
            <StateLiveContext.Provider value={true}>
              <SubagentTool
                item={agentCall}
                session={session}
                residentRunning={running}
                taskStatus={running ? undefined : "completed"}
              />
            </StateLiveContext.Provider>
          </LiveContext.Provider>
        </MachineProvider>
      </QueryClientProvider>
    );
  }

  await React.act(async () => {
    root.render(<Harness />);
  });

  const toggleBtn = host.querySelector("[data-subagent-card] > button") as HTMLButtonElement;
  assert.ok(toggleBtn, "subagent card toggle button exists");

  // 1. Expand while running -> initial GET (#1).
  await React.act(async () => {
    propsOf(toggleBtn).onClick?.({});
    await new Promise((r) => setTimeout(r, 40));
  });
  await waitFor(() => host.textContent?.includes("collapse step 1") ?? false);
  assert.equal(fetchLog.filter((id) => id === "ag-collapse").length, 1, "initial open fetches once");

  // 2. Collapse card while running.
  await React.act(async () => {
    propsOf(toggleBtn).onClick?.({});
    await new Promise((r) => setTimeout(r, 20));
  });

  // 3. Subagent finishes while card is collapsed -> must not fetch while closed.
  serverStepCount = 2;
  await React.act(async () => {
    finishCard();
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.equal(fetchLog.filter((id) => id === "ag-collapse").length, 1, "no fetch while card is collapsed");

  // 4. Re-expand card -> useQuery's mount fetch covers it; must issue only 1 GET (total 2), not 2 GETs (total 3).
  await React.act(async () => {
    propsOf(toggleBtn).onClick?.({});
    await new Promise((r) => setTimeout(r, 60));
  });
  await waitFor(() => host.textContent?.includes("collapse step 2") ?? false);
  assert.equal(
    fetchLog.filter((id) => id === "ag-collapse").length,
    2,
    "re-expanding after collapsing through terminal transition must issue exactly one GET",
  );
  assert.equal(timerSpy.activePollTimers(), 0, "no poll timer scheduled after completion");
});

test("re-expanding within staleTime after finishing while collapsed fetches trailing steps once", async (t) => {
  const timerSpy = installPollTimerSpy();
  fetchLog.length = 0;
  agentResponses = new Map();

  let serverStepCount = 1;
  agentResponses.set("ag-collapse-fresh", () => {
    const items = Array.from({ length: serverStepCount }, (_, i) =>
      item({
        role: "assistant",
        kind: "text",
        text: `fresh collapse step ${i + 1}`,
        timestamp: `2026-11-01T00:03:0${i}Z`,
      }),
    );
    return {
      agentId: "ag-collapse-fresh",
      agentType: "Explore",
      description: "collapsed finish within staleTime",
      items,
      omittedItems: 0,
      totalItems: items.length,
    };
  });

  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 5_000 } } });
  t.after(async () => {
    timerSpy.restore();
    await React.act(async () => root.unmount());
    host.remove();
  });

  const session = { source: "claude" as const, id: "s-collapse-fresh" };
  const agentCall = item({
    kind: "tool_use",
    toolName: "Task",
    toolUseId: "tu-collapse-fresh",
    agent: "ag-collapse-fresh",
    text: "collapsed finish within staleTime",
  });

  let finishCard!: () => void;
  function Harness() {
    const [running, setRunning] = React.useState(true);
    finishCard = () => setRunning(false);
    return (
      <QueryClientProvider client={qc}>
        <MachineProvider machine={LOCAL}>
          <LiveContext.Provider value={running}>
            <StateLiveContext.Provider value={true}>
              <SubagentTool
                item={agentCall}
                session={session}
                residentRunning={running}
                taskStatus={running ? undefined : "completed"}
              />
            </StateLiveContext.Provider>
          </LiveContext.Provider>
        </MachineProvider>
      </QueryClientProvider>
    );
  }

  await React.act(async () => {
    root.render(<Harness />);
  });

  const toggleBtn = host.querySelector("[data-subagent-card] > button") as HTMLButtonElement;
  assert.ok(toggleBtn, "subagent card toggle button exists");

  // 1. Expand while running -> initial GET (#1); cached data stays fresh for 5s.
  await React.act(async () => {
    propsOf(toggleBtn).onClick?.({});
    await new Promise((r) => setTimeout(r, 40));
  });
  await waitFor(() => host.textContent?.includes("fresh collapse step 1") ?? false);
  assert.equal(fetchLog.filter((id) => id === "ag-collapse-fresh").length, 1, "initial open fetches once");

  // 2. Collapse card while running.
  await React.act(async () => {
    propsOf(toggleBtn).onClick?.({});
    await new Promise((r) => setTimeout(r, 20));
  });

  // 3. Subagent finishes while card is collapsed -> must not fetch while closed.
  serverStepCount = 2;
  await React.act(async () => {
    finishCard();
    await new Promise((r) => setTimeout(r, 40));
  });
  assert.equal(fetchLog.filter((id) => id === "ag-collapse-fresh").length, 1, "no fetch while card is collapsed");

  // 4. Re-expand within 5s staleTime -> useQuery skips mount fetch, so pendingFinal
  // must issue the single final GET and render the trailing step.
  await React.act(async () => {
    propsOf(toggleBtn).onClick?.({});
    await new Promise((r) => setTimeout(r, 60));
  });
  await waitFor(() => host.textContent?.includes("fresh collapse step 2") ?? false, 400).catch(() => {});
  assert.equal(
    fetchLog.filter((id) => id === "ag-collapse-fresh").length,
    2,
    "re-expanding within staleTime must issue exactly one final GET",
  );
  assert.ok(
    host.textContent?.includes("fresh collapse step 2"),
    "trailing step written while collapsed must appear after re-expanding",
  );
  assert.equal(timerSpy.activePollTimers(), 0, "no poll timer scheduled after completion");
});

function findSessionPropOnFiber(domNode: Element): unknown {
  const fiberKey = Object.keys(domNode).find((k) => k.startsWith("__reactFiber$"));
  assert.ok(fiberKey, "expected React fiber on DOM node");
  let fiber = (domNode as unknown as Record<string, Record<string, unknown>>)[fiberKey];
  while (fiber) {
    const props = fiber.memoizedProps as Record<string, unknown> | undefined;
    if (props && "subagentSession" in props && props.subagentSession) {
      return props.subagentSession;
    }
    fiber = fiber.return as Record<string, unknown> | undefined;
  }
  return undefined;
}

test("SubagentDetail does not poll when done, refetches once on completion, and keeps session ref stable", async (t) => {
  const timerSpy = installPollTimerSpy();
  fetchLog.length = 0;
  agentResponses = new Map();

  let serverStepCount = 1;
  agentResponses.set("ag-page", () => {
    const items = Array.from({ length: serverStepCount }, (_, i) =>
      item({ role: "assistant", kind: "text", text: `page step ${i + 1}`, timestamp: `2026-11-01T00:01:0${i}Z` }),
    );
    return {
      agentId: "ag-page",
      agentType: "Explore",
      description: "standalone page agent",
      items,
      omittedItems: 0,
      totalItems: items.length,
    };
  });

  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 5_000 } } });
  t.after(async () => {
    timerSpy.restore();
    await React.act(async () => root.unmount());
    host.remove();
  });

  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const agentRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "sessions/$source/$id/agents/$agentId",
    component: SubagentDetail,
  });
  const detailRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "sessions/$source/$id",
    component: () => null,
  });
  const rtr = router.createRouter({
    routeTree: rootRoute.addChildren([agentRoute, detailRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/sessions/claude/s-page/agents/ag-page"] }),
  });
  await rtr.load();

  await React.act(async () => {
    root.render(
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
  const sendSummary = async (status: "working" | "done", updatedAt: string, title = "Parent session") => {
    await React.act(async () => {
      if (mux.readyState === 0) {
        mux.open();
        mux.frame({ type: "hello" });
      }
      mux.frame({
        type: "sessions:snapshot",
        sessions: [
          {
            source: "claude",
            id: "s-page",
            title,
            cwd: "/tmp/demo",
            filePath: "/tmp/demo.jsonl",
            gitBranch: "main",
            repoKey: null,
            createdAt: "2026-11-01T00:00:00Z",
            updatedAt,
            sizeBytes: 100,
            scope: "owned",
            status: status === "working" ? "running" : "idle",
            activity: status === "working" ? "working" : "idle",
            attentionAt: null,
            unread: false,
            unreadCount: 0,
            resident: null,
            children: [
              {
                id: "ag-page",
                kind: "agent",
                name: "Explore agent",
                role: "Explore",
                status,
                updatedAt,
                unread: false,
                children: [],
              },
            ],
          },
        ],
      });
      await new Promise((r) => setTimeout(r, 40));
    });
  };

  // Start with self.status = "done": must NOT leave a 4s poll timer running.
  await sendSummary("done", "2026-11-01T00:01:00Z");
  await waitFor(() => host.textContent?.includes("page step 1") ?? false);
  assert.ok(host.textContent?.includes("Explore agent"), "header shows subagent name from GlobalFeed tree");
  assert.equal(timerSpy.activePollTimers(), 0, "done subagent page must not schedule 4s polling");

  // Unrelated parent-title re-render must keep the `session` object reference stable for ItemRow memoization.
  const firstMsg = [...host.querySelectorAll("p")].find((p) => p.textContent?.includes("page step 1"));
  assert.ok(firstMsg, "rendered message paragraph found");
  const sessionBefore = findSessionPropOnFiber(firstMsg);
  assert.ok(sessionBefore, "expected subagentSession prop on ItemRow fiber");
  await sendSummary("done", "2026-11-01T00:01:00Z", "Parent session renamed");
  const sessionAfter = findSessionPropOnFiber(firstMsg);
  assert.ok(sessionAfter === sessionBefore, "SubagentDetail must keep session reference stable across re-renders");

  // Transition to "working": starts polling. Then finish to "done": triggers one final fetch and stops polling.
  await sendSummary("working", "2026-11-01T00:01:05Z");
  assert.ok(timerSpy.activePollTimers() > 0, "working subagent page schedules 4s polling");

  const countBeforeDone = fetchLog.filter((id) => id === "ag-page").length;
  serverStepCount = 2;
  await sendSummary("done", "2026-11-01T00:01:10Z");
  await waitFor(() => host.textContent?.includes("page step 2") ?? false, 400).catch(() => {});
  assert.equal(
    fetchLog.filter((id) => id === "ag-page").length,
    countBeforeDone + 1,
    "standalone page fetches final steps when transitioning working -> done",
  );
  assert.ok(host.textContent?.includes("page step 2"), "standalone page shows final step");
  assert.equal(timerSpy.activePollTimers(), 0, "standalone page stops polling after done");
});
