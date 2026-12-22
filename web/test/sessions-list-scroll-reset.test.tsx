// SessionVirtualList resets scrollTop to 0 whenever the search query,
// selected device filter, or directory grouping changes so high-priority
// sessions at the top stay visible.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { installLiveDom, until } from "./live-dom.js";

const container = installLiveDom({ act: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
window.HTMLElement.prototype.scrollTo = function (x?: number | ScrollToOptions, y?: number) {
  this.scrollTop = typeof x === "number" ? (y ?? 0) : (x?.top ?? 0);
};

class SizingResizeObserver {
  constructor(private readonly cb: ResizeObserverCallback) {}
  observe(target: Element) {
    const h = (target as HTMLElement).className?.includes("overflow-y-auto") ? 400 : 53;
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
for (const name of ["AbortController", "AbortSignal"]) {
  Object.defineProperty(globalThis, name, {
    configurable: true,
    writable: true,
    value: (window as unknown as Record<string, unknown>)[name],
  });
}

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { createGlobalFeedStore, GlobalFeedContext } = await import("../src/app/global-feed.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { mq } = await import("../src/lib/machines/query.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { SessionsLayout } = await import("../src/features/sessions/sessions-layout.js");
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];

const flush = (ms = 30) => new Promise<void>((r) => setTimeout(r, ms));

function makeSessions(count: number): SessionSummary[] {
  return Array.from({ length: count }, (_, i) => ({
    source: "claude",
    id: `s-${String(i).padStart(3, "0")}`,
    title: i % 2 === 0 ? `Alpha task ${i}` : `Beta task ${i}`,
    cwd: i % 2 === 0 ? "/home/demo/alpha" : "/home/demo/beta",
    filePath: `/tmp/s-${i}.jsonl`,
    gitBranch: "main",
    repoKey: null,
    createdAt: `2026-12-01T00:${String(i % 60).padStart(2, "0")}:00.000Z`,
    updatedAt: `2026-12-01T01:${String(i % 60).padStart(2, "0")}:00.000Z`,
    sizeBytes: 1024,
    scope: "owned",
    status: "idle",
    activity: i === 0 ? "asking" : "idle",
    asking: i === 0,
    resident: null,
    pinned: false,
    archived: false,
  })) as unknown as SessionSummary[];
}

test("SessionVirtualList resets scrollTop to 0 on filter query and grouping changes", async (t) => {
  const sessions = makeSessions(60);
  let grouping: "flat" | "directory" = "flat";

  registry.setShell("local", LOCAL);
  registry.openMachine(
    LOCAL,
    {
      fetch: async (request: Request) => {
        const url = new URL(request.url);
        if (url.pathname === "/api/prefs") return Response.json({ sessionGrouping: grouping });
        return Response.json({});
      },
      socketUrl: async (p) => p,
      openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
    },
    {
      info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    },
  );

  const feed = createGlobalFeedStore(LOCAL, { connected: true, settings: { homeDir: "/home/demo" } as never, sessions });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const rootRoute = router.createRootRoute({ component: () => <SessionsLayout /> });
  const indexRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "/", component: () => null });
  const memRouter = router.createRouter({
    routeTree: rootRoute.addChildren([indexRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/"] }),
  });
  await memRouter.load();

  const root = createRoot(container);
  t.after(async () => {
    await act(async () => root.unmount());
    queryClient.clear();
  });

  await act(async () => {
    root.render(
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedContext.Provider value={feed}>
            <router.RouterProvider router={memRouter} />
          </GlobalFeedContext.Provider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await flush(30);
  });

  const scroller = () => container.querySelector<HTMLDivElement>("div.overflow-y-auto")!;
  await until("sessions rendered", () => scroller().querySelectorAll("a").length > 0);
  Object.defineProperty(scroller(), "clientHeight", { configurable: true, value: 400 });

  // 1. Live feed updates (session status change + new session arriving) must NOT reset scrollTop
  await act(async () => {
    scroller().scrollTop = 900;
    scroller().dispatchEvent(new window.Event("scroll"));
    await flush(20);
  });
  assert.equal(scroller().scrollTop, 900);

  const updated = sessions.map((s, idx) => (idx === 0 ? { ...s, activity: "working" as const, updatedAt: "2026-12-01T02:00:00.000Z" } : s));
  const extra = makeSessions(1)[0]!;
  (extra as { id: string; title: string }).id = "s-new-live";
  (extra as { id: string; title: string }).title = "Alpha live arrived";
  await act(async () => {
    feed.publish({ sessions: [extra, ...updated] });
    await flush(40);
  });
  assert.equal(scroller().scrollTop, 900, "live feed updates must preserve scrollTop");

  // 2. Type a filter query -> scrollTop must reset to 0
  const input = container.querySelector<HTMLInputElement>('input[placeholder="filter title / path…"]')!;
  assert.ok(input, "filter input rendered");
  const nativeSetter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    nativeSetter.call(input, "Alpha");
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
    await flush(40);
  });
  assert.equal(scroller().scrollTop, 0, "scrollTop resets to 0 when filter query changes");

  // 3. Scroll down again and switch grouping from flat -> directory -> scrollTop must reset to 0
  await act(async () => {
    scroller().scrollTop = 600;
    scroller().dispatchEvent(new window.Event("scroll"));
    await flush(20);
  });
  assert.equal(scroller().scrollTop, 600);

  grouping = "directory";
  await act(async () => {
    queryClient.setQueryData(mq(LOCAL, "prefs"), { sessionGrouping: "directory" });
    await flush(40);
  });
  assert.equal(scroller().scrollTop, 0, "scrollTop resets to 0 when grouping changes");
});
