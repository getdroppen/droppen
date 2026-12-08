// Top-scroll history error guard: once loading earlier history fails (error,
// timeout, empty page, or persistent cursor drift), repeated top scroll events
// must preserve `historyError` and never auto-retry in a spinner loop. Only an
// explicit click on the retry control clears the error and fetches again.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after } from "node:test";
import { installLiveDom, until } from "./live-dom.js";
import { MemoryStorage } from "./storage.js";

const container = installLiveDom({ act: true });
Object.defineProperty(globalThis, "localStorage", { configurable: true, value: new MemoryStorage() });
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
type Transport = import("../src/lib/transport/types.js").Transport;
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

function makeItem(index: number) {
  return {
    role: index % 2 === 0 ? ("user" as const) : ("assistant" as const),
    kind: "text" as const,
    text: `Synthetic message #${index}`,
    detail: null,
    isError: false,
    meta: null,
    question: null,
    timestamp: "2026-11-08T08:00:00Z",
    toolName: null,
    truncated: false,
  };
}

function makeRow(id: string) {
  return {
    source: "claude" as const,
    id,
    title: "Synthetic long session",
    cwd: "/home/demo/work",
    filePath: `/home/demo/${id}.jsonl`,
    gitBranch: "main",
    repoKey: null,
    createdAt: "2026-11-08T00:00:00Z",
    updatedAt: "2026-11-08T10:00:00Z",
    sizeBytes: 4096,
    scope: "owned" as const,
    status: "idle" as const,
    activity: "idle" as const,
    attentionAt: null,
    unread: false,
    unreadCount: 0,
    resident: null,
  };
}

function setupScrollMetrics(el: HTMLElement, initial: { scrollHeight: number; clientHeight: number; scrollTop: number }) {
  const box = { ...initial };
  Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => box.scrollHeight });
  Object.defineProperty(el, "clientHeight", { configurable: true, get: () => box.clientHeight });
  Object.defineProperty(el, "scrollTop", {
    configurable: true,
    get: () => box.scrollTop,
    set: (v: number) => {
      box.scrollTop = v;
    },
  });
  return box;
}

async function mountLiveSession(options: {
  machine: string;
  sessionId: string;
  onHistory: (url: URL, callIndex: number, sockets: FakeSocket[]) => Promise<Response> | Response;
}) {
  const { machine, sessionId, onHistory } = options;
  const sockets: FakeSocket[] = [];
  const historyCalls: string[] = [];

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
      if (url.pathname === `/api/sessions/claude/${sessionId}/seen`) return Response.json({ accepted: true });
      if (url.pathname === `/api/sessions/claude/${sessionId}/first-unread`) return Response.json({ index: null, count: 0 });
      if (url.pathname === `/api/sessions/claude/${sessionId}/history`) {
        historyCalls.push(url.search);
        return await onHistory(url, historyCalls.length, sockets);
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
  registry.openMachine(machine, transport, {
    info: constantStore(info),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  registry.setShell("local", machine);
  localStorage.clear();

  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: SessionDetail });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([detailRoute]),
    history: router.createMemoryHistory({ initialEntries: [`/sessions/claude/${sessionId}`] }),
  });
  await routes.load();

  const root = createRoot(container as never);
  await React.act(async () => {
    root.render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <MachineProvider machine={machine}>
          <GlobalFeedProvider>
            <router.RouterProvider router={routes} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((r) => setTimeout(r, 20));
  });

  await until("feed socket opened", () => sockets.some((s) => s.url.startsWith("/api/events")));
  const ws = sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => ws.open());
  await until("session sub sent", () => ws.sent.some((m) => m.type === "sub"));
  const sub = (ws.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;
  await React.act(async () => {
    ws.frame({ type: "hello" });
    ws.frame({
      sub,
      type: "snapshot",
      sig: "live:300",
      summary: makeRow(sessionId),
      canSend: true,
      sendBlockReason: null,
      items: Array.from({ length: 100 }, (_, i) => makeItem(200 + i)),
      startIndex: 200,
      endIndex: 300,
      totalItems: 300,
      hasMoreBefore: true,
      omittedItems: 200,
      prefixFp: "pfx@297",
      startFp: "start@200",
    });
    await new Promise((r) => setTimeout(r, 20));
  });

  await until("transcript scroller mounted", () => container.querySelector(".transcript-scroll") !== null);
  const scroller = container.querySelector<HTMLElement>(".transcript-scroll")!;
  const box = setupScrollMetrics(scroller, { scrollHeight: 4000, clientHeight: 700, scrollTop: 3300 });
  // Establish pinned bottom baseline so the next upward scroll unpins cleanly.
  await React.act(async () => {
    box.scrollTop = 3300;
    scroller.dispatchEvent(new window.Event("scroll"));
  });

  const scrollTo = async (top: number) => {
    await React.act(async () => {
      box.scrollTop = top;
      scroller.dispatchEvent(new window.Event("scroll"));
      await new Promise((r) => setTimeout(r, 30));
    });
  };

  return {
    scroller,
    box,
    ws,
    sub,
    sockets,
    historyCalls,
    scrollTo,
    unmount: async () => {
      await React.act(async () => root.unmount());
      registry.closeMachine(machine, { evenTheHome: true });
    },
  };
}

test("after a history error, repeated top scrolling keeps historyError visible and does not auto-retry until Retry is clicked", async (t) => {
  let failNext = true;
  const h = await mountLiveSession({
    machine: "m-err-loop-1",
    sessionId: "sess-err-loop-1",
    onHistory: (_url) => {
      if (failNext) {
        return Response.json({ error: "loading history timed out" }, { status: 504 });
      }
      return Response.json({
        sig: "live:300",
        items: Array.from({ length: 100 }, (_, i) => makeItem(100 + i)),
        startIndex: 100,
        endIndex: 200,
        totalItems: 300,
        hasMoreBefore: true,
        startFp: "start@100",
      });
    },
  });
  t.after(() => h.unmount());

  // First scroll into the top trigger zone starts a load which fails.
  await h.scrollTo(40);
  await until("historyError banner rendered", () => container.querySelector('[data-signal="failed"]') !== null);
  assert.equal(h.historyCalls.length, 1);
  assert.match(container.querySelector('[data-signal="failed"]')!.textContent ?? "", /loading history timed out/);
  const retryBtn = [...container.querySelectorAll("button")].find((b) =>
    (b.textContent ?? "").includes("retry loading earlier history"),
  );
  assert.ok(retryBtn, "retry button is rendered");

  // Repeated bounce scroll events near the top must NOT swallow historyError or trigger new requests.
  for (const top of [10, 0, 25, 80, 5, 0]) {
    await h.scrollTo(top);
  }
  assert.equal(h.historyCalls.length, 1, "top scroll bounce must not auto-retry while historyError is set");
  assert.ok(container.querySelector('[data-signal="failed"]'), "historyError stays visible across top scroll events");
  assert.ok(
    [...container.querySelectorAll("button")].some((b) => (b.textContent ?? "").includes("retry loading earlier history")),
    "button remains in retry state rather than spinner",
  );

  // Explicit user click on Retry clears the error and fetches the earlier page.
  failNext = false;
  await React.act(async () => {
    retryBtn.click();
    await new Promise((r) => setTimeout(r, 30));
  });
  await until("earlier items loaded after manual retry", () => (container.textContent ?? "").includes("Synthetic message #100"));
  assert.equal(h.historyCalls.length, 2, "manual click issues exactly one retry");
  assert.equal(container.querySelector('[data-signal="failed"]'), null, "historyError cleared on success");
});

test("after empty pages or persistent cursor drift, top scroll keeps historyError visible without looping", async (t) => {
  // Empty page: initial + 1 automatic retry = 2 calls -> surfaces historyError; top scroll does not trigger call #3.
  const hEmpty = await mountLiveSession({
    machine: "m-err-loop-empty",
    sessionId: "sess-err-loop-empty",
    onHistory: (url) => {
      const before = Number(url.searchParams.get("before"));
      return Response.json({
        sig: "live:300",
        items: [],
        startIndex: before,
        endIndex: before,
        totalItems: 300,
        hasMoreBefore: true,
        startFp: `start@${before}`,
      });
    },
  });
  t.after(() => hEmpty.unmount());

  await hEmpty.scrollTo(20);
  await until("empty page error rendered", () => container.querySelector('[data-signal="failed"]') !== null);
  assert.equal(hEmpty.historyCalls.length, 2, "initial attempt + 1 bounded auto-retry");
  assert.match(container.querySelector('[data-signal="failed"]')!.textContent ?? "", /empty history response/);

  await hEmpty.scrollTo(5);
  await hEmpty.scrollTo(0);
  assert.equal(hEmpty.historyCalls.length, 2, "subsequent top scrolls do not loop after empty-page error");
  assert.ok(container.querySelector('[data-signal="failed"]'));
  await hEmpty.unmount();

  // Persistent cursor drift: initial + 1 automatic retry = 2 calls -> surfaces historyError; top scroll does not trigger call #3.
  let driftSub = 1;
  const hDrift = await mountLiveSession({
    machine: "m-err-loop-drift",
    sessionId: "sess-err-loop-drift",
    onHistory: (url, callIndex, sockets) => {
      const before = Number(url.searchParams.get("before"));
      const nextStart = before - 10;
      const ws = sockets.find((s) => s.url.startsWith("/api/events"))!;
      ws.frame({
        sub: driftSub,
        type: "reset",
        sig: `live:drift-${callIndex}`,
        items: Array.from({ length: 300 - nextStart }, (_, i) => makeItem(nextStart + i)),
        startIndex: nextStart,
        endIndex: 300,
        totalItems: 300,
        hasMoreBefore: true,
        prefixFp: "pfx@297",
        startFp: `start@${nextStart}`,
      });
      return Response.json({
        sig: `live:stale-${callIndex}`,
        items: Array.from({ length: 100 }, (_, i) => makeItem(before - 100 + i)),
        startIndex: before - 100,
        endIndex: before,
        totalItems: 300,
        hasMoreBefore: true,
        startFp: `start@${before - 100}`,
      });
    },
  });
  driftSub = hDrift.sub;
  t.after(() => hDrift.unmount());

  await hDrift.scrollTo(20);
  await until("cursor drift error rendered", () => container.querySelector('[data-signal="failed"]') !== null);
  assert.equal(hDrift.historyCalls.length, 2, "initial attempt + 1 bounded auto-retry on cursor drift");
  assert.match(container.querySelector('[data-signal="failed"]')!.textContent ?? "", /session changed while loading history/);

  await hDrift.scrollTo(10);
  await hDrift.scrollTo(0);
  assert.equal(hDrift.historyCalls.length, 2, "subsequent top scrolls do not loop after drift error");
  assert.ok(container.querySelector('[data-signal="failed"]'));
});
