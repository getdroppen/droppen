import * as React from "react";
import assert from "node:assert/strict";
import { register } from "node:module";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { FakeSocket } from "./fake-socket.js";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";
import { makeI18n } from "./render.js";
import { zhCN } from "../src/i18n/zh-CN.js";

register(
  `data:text/javascript,${encodeURIComponent(
    `export async function resolve(specifier, context, next) {
      if (specifier === "@tanstack/router-core/isServer") {
        return { url: "data:text/javascript,export const isServer = false;", shortCircuit: true };
      }
      return next(specifier, context);
    }`,
  )}`,
);

const { container, createRoot, QueryClient, QueryClientProvider, router, MachineProvider, registry } = await bootLiveTest({
  act: true,
});
const { GlobalFeedProvider, feedHubFor } = await import("../src/app/global-feed.js");
const { ScreensProvider, useScreens } = await import("../src/app/screens.js");
const { createStore } = await import("../src/lib/machines/store.js");
type MachineInfo = import("../src/lib/machines/runtime.js").MachineInfo;
type ScreensApi = import("../src/app/screens.js").ScreensApi;

const flush = () => new Promise<void>((r) => setTimeout(r, 0));

function makeScreen(id: string, title = "Workspace", revision = 1) {
  return {
    id,
    title,
    emoji: "🖥️",
    revision,
    layout: { type: "leaf" as const, id: `leaf-${id}`, content: { kind: "picker" as const } },
    createdAt: "2026-11-08T09:00:00.000Z",
    updatedAt: "2026-11-08T09:00:00.000Z",
  };
}

function mountScreensHarness(
  t: test.TestContext,
  opts: {
    machine: string;
    initialPath?: string;
    initialLive?: MachineInfo["live"];
    onFetch: (req: Request) => Promise<Response>;
  },
) {
  const info = createStore<MachineInfo>({
    key: opts.machine,
    name: "Studio Mac",
    state: "online",
    since: 0,
    canManage: true,
    live: opts.initialLive ?? "copy",
  });
  let holds = 0;
  let totalHolds = 0;

  registry.openMachine(
    opts.machine,
    {
      fetch: opts.onFetch,
      socketUrl: async (p) => p,
      openSocket: (url) => new FakeSocket(url),
    },
    {
      info,
      ensureLive: () => undefined,
      hold: () => {
        holds += 1;
        totalHolds += 1;
        let released = false;
        return () => {
          if (released) return;
          released = true;
          holds -= 1;
        };
      },
      dispose: () => undefined,
    },
  );

  let latestApi!: ScreensApi;
  function Probe() {
    latestApi = useScreens();
    return null;
  }

  const rootRoute = router.createRootRoute({
    component: () => (
      <ScreensProvider>
        <Probe />
        <router.Outlet />
      </ScreensProvider>
    ),
  });
  const catchAll = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "$",
    component: () => null,
  });
  const screenRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/screens/$id",
    component: () => null,
  });
  const settingsRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/settings",
    component: () => null,
  });
  const r = router.createRouter({
    routeTree: rootRoute.addChildren([screenRoute, settingsRoute, catchAll]),
    history: router.createMemoryHistory({ initialEntries: [opts.initialPath ?? "/m/m-linux/sessions/claude/s-1"] }),
  });

  const i18n = makeI18n({
    lng: "en",
    resources: {
      en: { translation: {} },
      "zh-CN": { translation: zhCN },
    },
  });
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const root = createRoot(container as never);
  let unmounted = false;
  const unmount = () => {
    if (unmounted) return;
    unmounted = true;
    React.act(() => root.unmount());
  };
  t.after(() => {
    unmount();
    feedHubFor(opts.machine).shutdown();
    registry.closeMachine(opts.machine);
  });

  const mount = async () => {
    await r.load();
    await React.act(async () => {
      root.render(
        <I18nextProvider i18n={i18n}>
          <QueryClientProvider client={qc}>
            <MachineProvider machine={opts.machine}>
              <GlobalFeedProvider>
                <router.RouterProvider router={r} />
              </GlobalFeedProvider>
            </MachineProvider>
          </QueryClientProvider>
        </I18nextProvider>,
      );
      await flush();
    });
    await until("screens provider mounted", () => Boolean(latestApi));
  };

  return {
    mount,
    unmount,
    info,
    router: r,
    i18n,
    api: () => latestApi,
    holds: () => holds,
    totalHolds: () => totalHolds,
  };
}

test("createScreen does not navigate away if the user moved to another page while waiting for the main computer", async (t) => {
  const existing = makeScreen("scr-existing", "Workspace", 1);
  const created = makeScreen("scr-new-1", "Screen 2", 1);
  const screens = [existing];

  const h = mountScreensHarness(t, {
    machine: "m-nav-guard",
    initialPath: "/m/m-linux/sessions/claude/s-1",
    initialLive: "copy",
    onFetch: async (req) => {
      const path = new URL(req.url).pathname;
      if (path === "/api/screens" && req.method === "GET") {
        return Response.json({ listRevision: screens.length, screens });
      }
      if (path === "/api/screens" && req.method === "POST") {
        screens.push(created);
        return Response.json(created);
      }
      return Response.json({});
    },
  });
  await h.mount();
  await until("initial screens loaded", () => h.api().screens?.length === 1);

  // Start creating while on the second computer's session; main device is not yet live.
  let creating!: Promise<boolean>;
  await React.act(async () => {
    creating = h.api().createScreen();
    await flush();
  });
  await until("main computer held while waiting", () => h.holds() === 1);

  // User navigates to /settings while waiting.
  await React.act(async () => {
    await h.router.navigate({ to: "/settings" });
    await flush();
  });
  assert.equal(h.router.state.location.pathname, "/settings");

  // Main computer connects and finishes creating the screen.
  await React.act(async () => {
    h.info.set({ ...h.info.get(), live: "live" });
    const ok = await creating;
    assert.equal(ok, true);
    await flush();
  });

  // User stays on /settings, the hold is released, and the created screen is in the rail list.
  assert.equal(h.router.state.location.pathname, "/settings", "must not pull the user away from the page they moved to");
  assert.equal(h.holds(), 0);
  await until("created screen appears in list", () => h.api().screens?.some((s) => s.id === "scr-new-1") === true);
});

test("changing language keeps the screen save queue intact and translates subsequent errors in the new language", async (t) => {
  const existing = makeScreen("scr-lang", "Workspace", 1);
  const inFlightPatches: Array<{ resolve: () => void; body: Record<string, unknown> }> = [];
  let maxConcurrentPatches = 0;
  let activePatches = 0;

  const h = mountScreensHarness(t, {
    machine: "m-lang-queue",
    initialLive: "live",
    onFetch: async (req) => {
      const path = new URL(req.url).pathname;
      if (path === "/api/screens" && req.method === "GET") {
        return Response.json({ listRevision: 1, screens: [existing] });
      }
      if (path === "/api/screens/scr-lang" && req.method === "PATCH") {
        const body = (await req.json()) as Record<string, unknown>;
        activePatches += 1;
        maxConcurrentPatches = Math.max(maxConcurrentPatches, activePatches);
        if (body.title === "Fail After Lang") {
          activePatches -= 1;
          return Response.json({ error: "boom", hint: "locked" }, { status: 500 });
        }
        await new Promise<void>((resolve) => {
          inFlightPatches.push({ resolve, body });
        });
        activePatches -= 1;
        existing.revision += 1;
        if (typeof body.title === "string") existing.title = body.title;
        return Response.json({ ...existing });
      }
      return Response.json({});
    },
  });
  await h.mount();
  await until("initial screen loaded", () => h.api().screens?.length === 1);

  // Start first rename (blocks on server response).
  const firstRename = h.api().renameScreen("scr-lang", "First Title");
  await until("first PATCH in flight", () => inFlightPatches.length === 1);

  // Switch i18n language while the first write is still in flight.
  await React.act(async () => {
    await h.i18n.changeLanguage("zh-CN");
    await flush();
  });

  // Enqueue a second rename right after the language change.
  const secondRename = h.api().renameScreen("scr-lang", "Second Title");
  await flush();
  assert.equal(inFlightPatches.length, 1, "second rename must wait behind the in-flight write in the same queue");
  assert.equal(maxConcurrentPatches, 1);

  // Let both writes complete in order.
  inFlightPatches[0]!.resolve();
  await firstRename;
  await until("second PATCH sent after first completed", () => inFlightPatches.length === 2);
  assert.equal(inFlightPatches[1]!.body.baseRevision, 2, "second write reads the revision left by the first");
  inFlightPatches[1]!.resolve();
  await secondRename;
  assert.equal(maxConcurrentPatches, 1);

  // Subsequent error uses the updated language (zh-CN).
  await assert.rejects(
    h.api().renameScreen("scr-lang", "Fail After Lang"),
    (err: unknown) => err instanceof Error && err.message.includes("屏幕没能更新") && err.message.includes("locked"),
  );
  assert.equal(h.holds(), 0);
});

test("createScreen, renameScreen, and removeScreen release the machine hold when the write request throws", async (t) => {
  const existing = makeScreen("scr-err", "Workspace", 1);
  const h = mountScreensHarness(t, {
    machine: "m-write-throw",
    initialLive: "live",
    onFetch: async (req) => {
      const path = new URL(req.url).pathname;
      if (path === "/api/screens" && req.method === "GET") {
        return Response.json({ listRevision: 1, screens: [existing] });
      }
      throw new Error("network down");
    },
  });
  await h.mount();
  await until("initial screen loaded", () => h.api().screens?.length === 1);

  await React.act(async () => {
    assert.equal(await h.api().createScreen(), false);
  });
  assert.equal(h.holds(), 0, "createScreen releases hold when POST throws");

  await assert.rejects(h.api().renameScreen("scr-err", "Next"));
  assert.equal(h.holds(), 0, "renameScreen releases hold when PATCH throws");

  await React.act(async () => {
    assert.equal(await h.api().removeScreen("scr-err"), false);
  });
  assert.equal(h.holds(), 0, "removeScreen releases hold when DELETE throws");
});

test("unmounting ScreensProvider aborts an in-flight wait, releases the hold, and sends no POST", async (t) => {
  let postCount = 0;
  const h = mountScreensHarness(t, {
    machine: "m-unmount-abort",
    initialLive: "copy",
    onFetch: async (req) => {
      const path = new URL(req.url).pathname;
      if (path === "/api/screens" && req.method === "GET") {
        return Response.json({ listRevision: 1, screens: [] });
      }
      if (path === "/api/screens" && req.method === "POST") {
        postCount += 1;
        return Response.json(makeScreen("scr-late"));
      }
      return Response.json({});
    },
  });
  await h.mount();

  let creating!: Promise<boolean>;
  await React.act(async () => {
    creating = h.api().createScreen();
    await flush();
  });
  await until("main computer held while waiting", () => h.holds() === 1);

  h.unmount();
  assert.equal(await creating, false);
  assert.equal(h.holds(), 0, "hold is released when the wait aborts on unmount");

  // Even if the machine later comes live, no POST is sent.
  h.info.set({ ...h.info.get(), live: "live" });
  await flush();
  assert.equal(postCount, 0);
});
