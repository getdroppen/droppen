// Embedded VS Code is disabled in cloud mode (my.droppen.app) because `/embed/<id>/`
// is not bridged through the cloud tunnel yet; local Droppen keeps full support.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { bootLiveTest, noopSocket } from "./live-harness.js";
import { until } from "./live-dom.js";

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const { container, openLocalMachine } = await bootLiveTest();
const { createRoot } = await import("react-dom/client");
const { isMainOutletCovered, RootLayout } = await import("../src/app/root-layout.js");
const { AppView } = await import("../src/features/apps/app-view.js");
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
const { ja } = await import("../src/i18n/ja.js");
const { createRootRoute, createRoute, createRouter, createMemoryHistory, RouterProvider } = await import("@tanstack/react-router");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");

type Transport = import("../src/lib/transport/index.js").Transport;

interface RecordedRequest {
  method: string;
  path: string;
  body: unknown;
}

function makeTransport(sent: RecordedRequest[]): Transport {
  const apps: Array<{ id: string; type: "vscode"; title: string; createdAt: string }> = [
    { id: "app-existing", type: "vscode", title: "VS Code", createdAt: "2026-10-01T00:00:00Z" },
  ];
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" || request.method === "DELETE" ? null : await request.json().catch(() => null);
      sent.push({ method: request.method, path: url.pathname, body });

      if (url.pathname === "/api/apps" && request.method === "GET") {
        return Response.json({ apps });
      }
      if (url.pathname === "/api/apps" && request.method === "POST") {
        const created = { id: "app-new", type: "vscode" as const, title: "VS Code", createdAt: "2026-10-01T00:01:00Z" };
        apps.push(created);
        return Response.json(created, { status: 200 });
      }
      if (url.pathname === "/api/screens") return Response.json({ listRevision: 1, screens: [] });
      if (url.pathname === "/api/prefs") return Response.json({ fontSize: "default", language: "en" });
      if (url.pathname === "/api/settings") return Response.json({ hostname: "studio", serverVersion: "0.2.162" });
      if (url.pathname === "/api/plugins") return Response.json({ plugins: [] });
      if (url.pathname === "/api/setup") return Response.json({ tools: [] });
      if (url.pathname === "/api/sessions") return Response.json({ sessions: [], nextCursor: null });
      return Response.json({});
    },
    socketUrl: async (p) => `ws://device.test${p}`,
    openSocket: noopSocket,
  };
}

function setCloudMeta(enabled: boolean) {
  for (const el of document.querySelectorAll('meta[name="droppen-hub"], meta[name="rh-hub"]')) {
    el.remove();
  }
  if (enabled) {
    const meta = document.createElement("meta");
    meta.setAttribute("name", "droppen-hub");
    meta.setAttribute("content", "wss://api.droppen.app");
    document.head.appendChild(meta);
  }
}

async function mountShell(sent: RecordedRequest[], initialPath: string) {
  window.history.replaceState(null, "", initialPath);
  openLocalMachine(makeTransport(sent));
  const rootRoute = createRootRoute({ component: () => <RootLayout /> });
  const sessionsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/sessions",
    component: () => <div data-testid="sessions-stub">sessions</div>,
  });
  const appRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/apps/$id",
    component: () => <AppView />,
  });
  const router = createRouter({
    routeTree: rootRoute.addChildren([sessionsRoute, appRoute]),
    history: createMemoryHistory({ initialEntries: [initialPath] }),
  });
  await router.load();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  await React.act(async () => {
    root.render(
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
  });
  return {
    router,
    async unmount() {
      await React.act(async () => root.unmount());
      host.remove();
    },
  };
}

test("cloud mode hides rail VS Code icons and + menu item, skips /api/apps, and shows explanation on /apps/$id without iframe", async (t) => {
  setCloudMeta(true);
  t.after(() => setCloudMeta(false));

  assert.equal(isMainOutletCovered("/apps/app-1"), false, "/apps/$id is not covered by an iframe overlay in cloud mode");
  assert.equal(isMainOutletCovered("/screens/scr-1"), true, "screens remain covered in cloud mode");

  const sent: RecordedRequest[] = [];
  const mounted = await mountShell(sent, "/apps/app-existing");
  t.after(() => mounted.unmount());

  await until("cloud app unavailable notice rendered", () => !!document.querySelector('[data-testid="cloud-app-unavailable"]'));
  const notice = document.querySelector('[data-testid="cloud-app-unavailable"]');
  assert.match(
    notice?.textContent ?? "",
    /VS Code opens only in Droppen on the device itself: in the desktop app or at its local address\./,
  );
  assert.ok(notice?.querySelector('a[href="/sessions"]'), "offers a link back to sessions");
  assert.equal(document.querySelectorAll("iframe").length, 0, "never mounts an embed iframe in cloud mode");
  assert.equal(document.querySelectorAll('nav a[href^="/apps/"]').length, 0, "rail renders no app icons in cloud mode");
  assert.deepEqual(
    sent.filter((r) => r.path.startsWith("/api/apps")),
    [],
    "cloud mode never queries GET/POST /api/apps",
  );

  // Open rail '+' menu and verify vscode is omitted while session and screen remain.
  const plusBtn = document.querySelector<HTMLButtonElement>('nav button[title="new…"]');
  assert.ok(plusBtn, "rail '+' trigger exists");
  await React.act(async () => {
    plusBtn.click();
  });
  await until("rail '+' menu items visible", () => document.querySelectorAll('[role="menuitem"]').length >= 2);
  const menuTexts = [...document.querySelectorAll('[role="menuitem"]')].map((el) => el.textContent?.trim() ?? "");
  assert.ok(menuTexts.some((txt) => /session/i.test(txt)), "session menu item present");
  assert.ok(menuTexts.some((txt) => txt === "screen"), "screen menu item present");
  assert.ok(!menuTexts.some((txt) => /vscode/i.test(txt)), "vscode menu item omitted in cloud mode");
});

test("local mode keeps VS Code in rail + menu, posts /api/apps on click, and navigates to /apps/$id", async (t) => {
  setCloudMeta(false);

  assert.equal(isMainOutletCovered("/apps/app-1"), true, "/apps/$id stays covered by AppFrames in local mode");

  const sent: RecordedRequest[] = [];
  const mounted = await mountShell(sent, "/sessions");
  t.after(() => mounted.unmount());

  await until("existing app icon rendered in local rail", () => !!document.querySelector('nav a[href="/apps/app-existing"]'));
  assert.ok(
    sent.some((r) => r.method === "GET" && r.path === "/api/apps"),
    "local mode queries GET /api/apps for rail icons",
  );

  const plusBtn = document.querySelector<HTMLButtonElement>('nav button[title="new…"]');
  assert.ok(plusBtn, "rail '+' trigger exists");
  await React.act(async () => {
    plusBtn.click();
  });
  await until("vscode menu item visible in local mode", () =>
    [...document.querySelectorAll('[role="menuitem"]')].some((el) => el.textContent?.trim() === "vscode"),
  );
  const vscodeItem = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
    (el) => el.textContent?.trim() === "vscode",
  );
  assert.ok(vscodeItem);
  await React.act(async () => {
    vscodeItem.click();
  });

  await until("POST /api/apps sent", () => sent.some((r) => r.method === "POST" && r.path === "/api/apps"));
  const post = sent.find((r) => r.method === "POST" && r.path === "/api/apps");
  assert.deepEqual(post?.body, { type: "vscode" });
  await until("navigated to created app", () => mounted.router.state.location.pathname === "/apps/app-new");
});

test("cloud VS Code notice is translated in zh-CN, zh-TW, and ja", () => {
  const key = "VS Code opens only in Droppen on the device itself: in the desktop app or at its local address.";
  for (const [lang, table] of [
    ["zh-CN", zhCN],
    ["zh-TW", zhTW],
    ["ja", ja],
  ] as const) {
    const val = table[key];
    assert.ok(typeof val === "string" && val.trim().length > 0 && val !== key, `${lang} missing translation`);
  }
});
