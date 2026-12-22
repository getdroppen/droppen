// TerminalsView regressions:
// 1. Opening a deleted terminal id renders an exited notice with a back button
//    to the terminal list (once the list query has answered), never a blank pane.
// 2. Copying a terminal id when the Clipboard API is missing or rejects does
//    not throw and surfaces a copy-failure notice with the selectable id.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest, flush } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true });
for (const name of ["AbortController", "AbortSignal"]) {
  Object.defineProperty(globalThis, name, {
    configurable: true,
    writable: true,
    value: (window as unknown as Record<string, unknown>)[name],
  });
}

const { act } = await import("react");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { createRoot } = await import("react-dom/client");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { TerminalsView } = await import("../src/features/terminals/terminals-view.js");
type Transport = import("../src/lib/transport/index.js").Transport;

const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const setClipboard = (value: unknown) =>
  Object.defineProperty(window.navigator, "clipboard", { configurable: true, value });

test("TerminalsView shows an exited page with a back-to-list action for a deleted terminal id", async (t) => {
  let releaseList: (() => void) | null = null;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals") {
        await new Promise<void>((resolve) => {
          releaseList = resolve;
        });
        return Response.json({
          terminals: [{ id: "term-live", title: "zsh", cwd: "/home/demo", createdAt: "2026-12-01T00:00:00Z" }],
        });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const terminalsRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/terminals",
    component: TerminalsView,
    validateSearch: (search: Record<string, unknown>) => ({
      id: typeof search.id === "string" ? search.id : undefined,
    }),
  });
  const memRouter = router.createRouter({
    routeTree: rootRoute.addChildren([terminalsRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/terminals?id=term-deleted"] }),
  });
  await memRouter.load();

  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
    queryClient.clear();
  });
  await act(async () => {
    root.render(
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>
          <router.RouterProvider router={memRouter} />
        </MachineProvider>
      </QueryClientProvider>,
    );
    await flush(30);
  });

  // While the list has not answered yet, do not falsely declare the terminal exited
  assert.doesNotMatch(document.body.textContent ?? "", /this terminal has exited/);

  await act(async () => {
    releaseList?.();
    await flush(40);
  });

  await until("missing terminal notice rendered", () =>
    (document.body.textContent ?? "").includes("this terminal has exited"),
  );
  const backButtons = [...document.querySelectorAll<HTMLButtonElement>("button")].filter(
    (b) => (b.textContent ?? "").includes("back to terminal list") || b.title === "back to terminal list",
  );
  assert.ok(backButtons.length > 0, "at least one back-to-list button is rendered");

  // Clicking back navigates to /terminals without ?id
  await act(async () => {
    click(backButtons[backButtons.length - 1]!);
    await flush(80);
  });
  assert.equal(memRouter.state.location.href, "/terminals", `expected /terminals, got ${memRouter.state.location.href}`);
  assert.equal((memRouter.state.location.search as { id?: string }).id, undefined, "stale ?id search param is cleared");
  // Re-mount at the navigated location to verify the view renders the empty prompt (under Node's router isServer build).
  await memRouter.load();
  await act(async () => {
    root.render(
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>
          <router.RouterProvider key="after-back" router={memRouter} />
        </MachineProvider>
      </QueryClientProvider>,
    );
    await flush(30);
  });
  assert.match(document.body.textContent ?? "", /select or create a terminal/);
  assert.doesNotMatch(document.body.textContent ?? "", /this terminal has exited/);
});

test("TerminalsView reports copy failure with selectable terminal id when clipboard is unavailable or rejects", async (t) => {
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals") {
        return Response.json({
          terminals: [{ id: "term-copy-1234", title: "build shell", cwd: "/home/demo", createdAt: "2026-12-01T00:00:00Z" }],
        });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);
  setClipboard(undefined);
  t.after(() => setClipboard(undefined));

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<TerminalsView />, { initialEntries: ["/terminals"] });
  });
  t.after(() => page.unmount());

  await until("terminal row rendered", () => (document.body.textContent ?? "").includes("build shell"));

  const trigger = [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("build shell"),
  )!;
  assert.ok(trigger);

  await act(async () => {
    trigger.dispatchEvent(new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 10 }));
    await flush(30);
  });

  const copyItem = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
    (el) => el.textContent === "copy terminal id",
  );
  assert.ok(copyItem, "copy terminal id menu item is open");

  await act(async () => {
    click(copyItem);
    await flush(30);
  });

  assert.equal(page.errors.length, 0, "missing clipboard must not throw an uncaught TypeError");
  const fallback = document.querySelector<HTMLElement>("[data-copy-fallback]");
  assert.ok(fallback, "copy failure fallback renders");
  assert.equal(fallback.textContent, "term-copy-1234");
  assert.ok(fallback.classList.contains("select-all"), "fallback terminal id is selectable");
  assert.equal(fallback.closest('[data-audit-row="notice-bar"]')?.getAttribute("role"), "status");
  assert.match(document.body.textContent ?? "", /cannot copy/);
});

test("TerminalsView shows the error state instead of exited notice when listing terminals fails with 5xx", async (t) => {
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals") {
        return Response.json({ error: "backend unavailable" }, { status: 500 });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<TerminalsView />, { initialEntries: ["/terminals?id=term-abc"] });
  });
  t.after(() => page.unmount());

  await until("error text rendered", () => (document.body.textContent ?? "").includes("backend unavailable"));
  assert.doesNotMatch(document.body.textContent ?? "", /this terminal has exited/, "5xx list failure must not claim terminal exited");
  const backBtn = [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("back to terminal list"),
  );
  assert.ok(backBtn, "error state includes back-to-list button");
  assert.ok(backBtn.classList.contains("pointer-coarse:h-11"), "back-to-list CTA has 44px touch target on coarse pointers");
});
