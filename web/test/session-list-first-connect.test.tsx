// The session list on a first visit, with nothing kept on the device: while
// the list's socket is on its way — a ticket, an upgrade, the server's `hello`
// — it is loading, not failed. "failed to load sessions" is for a try that
// failed, and goes once one works.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { JsonFakeSocket as FakeSocket } from "./fake-socket.js";
import { installLiveDom } from "./live-dom.js";
import { until } from "./stream-fixtures.js";

const container = installLiveDom({ act: true });
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");

class StillResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver = StillResizeObserver;
(window as unknown as Record<string, unknown>).ResizeObserver = StillResizeObserver;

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
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { SessionsLayout } = await import("../src/features/sessions/sessions-layout.js");

const sockets: FakeSocket[] = [];
const transport = {
  fetch: async () => Response.json({}),
  socketUrl: async (path: string) => path,
  openSocket: (url: string) => {
    const socket = new FakeSocket(url);
    sockets.push(socket);
    return socket;
  },
};
registry.openMachine(LOCAL, transport as never, {
  info: constantStore({ key: LOCAL, name: "local", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
  ensureLive: () => undefined,
  hold: () => () => undefined,
  dispose: () => undefined,
});

const settle = (ms = 20) => act(async () => void (await new Promise((resolve) => setTimeout(resolve, ms))));
const events = () => [...sockets].reverse().find((s) => s.url.includes("/api/events"));

test("a list with nothing kept is loading while its socket waits for hello, failed only once a try fails, and back when one works", async (t) => {
  const host = container.appendChild(document.createElement("div"));
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const sessionsRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: SessionsLayout });
  const indexRoute = router.createRoute({ getParentRoute: () => sessionsRoute, path: "/", component: () => null });
  const rtr = router.createRouter({
    routeTree: rootRoute.addChildren([sessionsRoute.addChildren([indexRoute])]),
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
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
  await settle(40);

  const failed = () => host.querySelector('[data-signal="failed"]');
  const spinning = () => host.querySelector(".animate-spin");
  const first = events();
  assert.ok(first, "the list's socket is dialled");
  assert.ok(spinning() && !failed(), "dialling: loading");

  await act(async () => first.open());
  await settle();
  assert.ok(spinning() && !failed(), "upgraded, no hello yet: still loading");

  // Gone before its hello: a try that failed.
  await act(async () => first.close());
  await settle();
  assert.ok(failed() && !spinning(), "a try failed: said so");

  // The next one works.
  await until(() => events() !== first, "a new try", 5_000);
  const next = events()!;
  await act(async () => {
    next.open();
    next.frame({ type: "hello", features: ["sub", "ping"], compress: null });
    next.frame({ type: "sessions:snapshot", sessions: [] });
  });
  await settle();
  assert.ok(!failed() && !spinning(), "connected and listed: neither");
  assert.ok(host.textContent?.includes("no sessions yet"), "the list, empty");
});
