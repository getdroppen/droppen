// Split-pane hotkeys, xterm Ctrl+D isolation, and rail app close button
// keyboard reachability on the root layout.
import * as React from "react";
import assert from "node:assert/strict";
import { register } from "node:module";
import test from "node:test";
import { bootLiveTest, noopSocket } from "./live-harness.js";

// Ensure TanStack Router runs in browser mode so `<Link>` renders standard anchors.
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

const { container, createRoot, QueryClient, QueryClientProvider, router, LOCAL, registry, openLocalMachine } = await bootLiveTest({
  act: true,
  localStorage: true,
  resizeObserver: true,
  visible: true,
});

window.scrollTo = () => undefined;

// Control `(min-width: 768px)` dynamically per test.
let isDesktop = true;
const mediaListeners = new Set<() => void>();
window.matchMedia = ((query: string) => ({
  get matches() {
    return query.includes("768px") ? isDesktop : false;
  },
  media: query,
  onchange: null,
  addEventListener: (_type: string, fn: () => void) => mediaListeners.add(fn),
  removeEventListener: (_type: string, fn: () => void) => mediaListeners.delete(fn),
  addListener: (fn: () => void) => mediaListeners.add(fn),
  removeListener: (fn: () => void) => mediaListeners.delete(fn),
  dispatchEvent: () => false,
})) as unknown as Window["matchMedia"];

function setPlatform(platform: string, userAgent: string) {
  Object.defineProperty(navigator, "platform", { configurable: true, value: platform });
  Object.defineProperty(navigator, "userAgent", { configurable: true, value: userAgent });
}

// Start on macOS before importing `RootLayout` so platform checks see macOS.
setPlatform("MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");

const { RootLayout } = await import("../src/app/root-layout.js");
const { getUnsavedStateReasons, resetUnsavedStateForTests } = await import("../src/lib/unsaved-state.js");
const { mq } = await import("../src/lib/machines/query.js");

function makeTransport() {
  return {
    fetch: async (input: RequestInfo | URL) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.includes("/api/apps")) {
        return Response.json({ apps: [{ id: "app-1", type: "vscode", title: "Editor", createdAt: "2026-10-01T00:00:00Z" }] });
      }
      if (url.includes("/api/screens")) return Response.json({ listRevision: 1, screens: [] });
      if (url.includes("/api/prefs")) return Response.json({ fontSize: "default", language: "en" });
      if (url.includes("/api/plugins")) return Response.json({ plugins: [] });
      if (url.includes("/api/setup")) return Response.json({ tools: [] });
      return Response.json({});
    },
    socketUrl: async (path: string) => `ws://device.test${path}`,
    openSocket: () => noopSocket(),
  };
}

async function mountRoot(desktop: boolean) {
  isDesktop = desktop;
  resetUnsavedStateForTests();
  window.history.replaceState(null, "", "/sessions");
  openLocalMachine(makeTransport());
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client.setQueryData(mq(LOCAL, "apps"), [{ id: "app-1", type: "vscode", title: "Editor", createdAt: "2026-10-01T00:00:00Z" }]);
  client.setQueryData(mq(LOCAL, "screens"), { listRevision: 1, screens: [] });

  const rootRoute = router.createRootRoute({
    component: () => React.createElement(RootLayout),
  });
  const sessionsRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/sessions",
    component: () =>
      React.createElement(
        "div",
        null,
        React.createElement("input", { "data-testid": "editor-input", type: "text" }),
        React.createElement("div", { className: "xterm" }, React.createElement("textarea", { "data-testid": "xterm-input" })),
      ),
  });
  const appsRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/apps/$id",
    component: () => React.createElement("div", null, "app"),
  });
  const routeTree = rootRoute.addChildren([sessionsRoute, appsRoute]);
  const memoryHistory = router.createMemoryHistory({ initialEntries: ["/sessions"] });
  const testRouter = router.createRouter({ routeTree, history: memoryHistory });
  await testRouter.load();

  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  await React.act(async () => {
    root.render(
      React.createElement(
        QueryClientProvider,
        { client },
        React.createElement(router.RouterProvider, { router: testRouter }),
      ),
    );
  });

  return {
    host,
    paneCount: () => host.querySelectorAll("[data-pane-id]").length,
    async unmount() {
      await React.act(async () => root.unmount());
      host.remove();
      client.clear();
      resetUnsavedStateForTests();
    },
  };
}

function fireKey(target: EventTarget, init: KeyboardEventInit & { keyCode?: number }) {
  const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
  if (init.keyCode !== undefined) {
    Object.defineProperty(event, "keyCode", { configurable: true, value: init.keyCode });
  }
  return { event, notCancelled: target.dispatchEvent(event) };
}

test("macOS Ctrl+D inside an input does not split panes, while Cmd+D splits once", async (t) => {
  setPlatform("MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");
  const app = await mountRoot(true);
  t.after(() => app.unmount());

  const input = app.host.querySelector<HTMLInputElement>('[data-testid="editor-input"]')!;
  assert.ok(input);
  assert.equal(app.paneCount(), 1);

  let ctrlResult!: ReturnType<typeof fireKey>;
  await React.act(async () => {
    ctrlResult = fireKey(input, { key: "d", code: "KeyD", ctrlKey: true, metaKey: false });
  });
  assert.equal(ctrlResult.event.defaultPrevented, false, "Ctrl+D on macOS must stay available for forward-delete");
  assert.equal(app.paneCount(), 1, "Ctrl+D on macOS must not split panes");

  let cmdResult!: ReturnType<typeof fireKey>;
  await React.act(async () => {
    cmdResult = fireKey(input, { key: "d", code: "KeyD", metaKey: true, ctrlKey: false });
  });
  assert.equal(cmdResult.event.defaultPrevented, true, "Cmd+D on macOS splits panes");
  assert.equal(app.paneCount(), 2);
});

test("non-macOS Ctrl+D splits panes while Meta+D and Alt+Ctrl+D do not", async (t) => {
  setPlatform("Linux x86_64", "Mozilla/5.0 (X11; Linux x86_64)");
  const app = await mountRoot(true);
  t.after(() => app.unmount());

  const input = app.host.querySelector<HTMLInputElement>('[data-testid="editor-input"]')!;
  assert.equal(app.paneCount(), 1);

  let metaResult!: ReturnType<typeof fireKey>;
  await React.act(async () => {
    metaResult = fireKey(input, { key: "d", code: "KeyD", metaKey: true, ctrlKey: false });
  });
  assert.equal(metaResult.event.defaultPrevented, false, "Meta+D on non-macOS must not split panes");
  assert.equal(app.paneCount(), 1);

  let altResult!: ReturnType<typeof fireKey>;
  await React.act(async () => {
    altResult = fireKey(input, { key: "d", code: "KeyD", ctrlKey: true, altKey: true });
  });
  assert.equal(altResult.event.defaultPrevented, false, "Alt+Ctrl+D must not split panes");
  assert.equal(app.paneCount(), 1);

  let ctrlResult!: ReturnType<typeof fireKey>;
  await React.act(async () => {
    ctrlResult = fireKey(input, { key: "d", code: "KeyD", ctrlKey: true, metaKey: false });
  });
  assert.equal(ctrlResult.event.defaultPrevented, true, "Ctrl+D on non-macOS splits panes");
  assert.equal(app.paneCount(), 2);
});

test("repeated and IME-composing split keydowns are ignored", async (t) => {
  setPlatform("MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");
  const app = await mountRoot(true);
  t.after(() => app.unmount());

  const input = app.host.querySelector<HTMLInputElement>('[data-testid="editor-input"]')!;
  await React.act(async () => {
    fireKey(input, { key: "d", code: "KeyD", metaKey: true, repeat: true });
    fireKey(input, { key: "d", code: "KeyD", metaKey: true, isComposing: true });
    fireKey(input, { key: "d", code: "KeyD", metaKey: true, keyCode: 229 });
  });
  assert.equal(app.paneCount(), 1, "repeat and composing events must not split panes");
});

test("narrow viewport (<768px) does not split or mark split-panes unsaved", async (t) => {
  setPlatform("MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");
  const app = await mountRoot(false);
  t.after(() => app.unmount());

  assert.deepEqual(getUnsavedStateReasons().filter((r) => r === "split-panes"), []);

  let result!: ReturnType<typeof fireKey>;
  await React.act(async () => {
    result = fireKey(window, { key: "d", code: "KeyD", metaKey: true });
  });
  assert.equal(result.event.defaultPrevented, false, "narrow viewport should not swallow Cmd+D");
  assert.deepEqual(
    getUnsavedStateReasons().filter((r) => r === "split-panes"),
    [],
    "narrow viewport must not create a hidden split marked as unsaved",
  );
});

test("split hotkey ignores events originating inside .xterm", async (t) => {
  setPlatform("MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");
  const app = await mountRoot(true);
  t.after(() => app.unmount());

  const xtermInput = app.host.querySelector<HTMLTextAreaElement>('[data-testid="xterm-input"]')!;
  assert.ok(xtermInput);

  let result!: ReturnType<typeof fireKey>;
  await React.act(async () => {
    result = fireKey(xtermInput, { key: "d", code: "KeyD", metaKey: true });
  });
  assert.equal(result.event.defaultPrevented, false, "split hotkey must exempt .xterm targets");
  assert.equal(app.paneCount(), 1);
});

test("xterm 6 intercepts Ctrl+D for EOF and stops propagation before window keydown listeners", async (t) => {
  const { Terminal } = await import("@xterm/xterm/lib/xterm.mjs");
  const termHost = document.createElement("div");
  container.appendChild(termHost);
  const term = new Terminal({ cols: 80, rows: 24 });
  t.after(() => {
    term.dispose();
    termHost.remove();
  });

  // Minimal canvas 2d context stub so xterm can open in jsdom without native canvas.
  const origGetContext = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = (() => ({
    measureText: () => ({ width: 8 }),
    fillRect() {},
    clearRect() {},
    save() {},
    restore() {},
    scale() {},
    translate() {},
    beginPath() {},
    moveTo() {},
    lineTo() {},
    stroke() {},
    fillText() {},
    createImageData: () => ({ data: new Uint8ClampedArray(4) }),
    putImageData() {},
  })) as unknown as typeof HTMLCanvasElement.prototype.getContext;
  t.after(() => {
    HTMLCanvasElement.prototype.getContext = origGetContext;
  });

  term.open(termHost);
  const textarea = termHost.querySelector("textarea");
  assert.ok(textarea, "xterm renders its helper textarea inside .xterm");
  assert.ok(textarea.closest(".xterm"), "helper textarea is inside .xterm");

  const data: string[] = [];
  const sub = term.onData((chunk: string) => data.push(chunk));
  t.after(() => sub.dispose());

  let windowSawKey = false;
  const onWindowKey = () => {
    windowSawKey = true;
  };
  window.addEventListener("keydown", onWindowKey);
  t.after(() => window.removeEventListener("keydown", onWindowKey));

  const ev = new KeyboardEvent("keydown", {
    key: "d",
    code: "KeyD",
    ctrlKey: true,
    bubbles: true,
    cancelable: true,
  });
  Object.defineProperty(ev, "keyCode", { configurable: true, value: 68 });
  textarea.dispatchEvent(ev);

  assert.deepEqual(data, ["\x04"], "xterm 6 emits EOF (\\x04) on Ctrl+D");
  assert.equal(windowSawKey, false, "xterm 6 calls stopPropagation so window hotkeys do not see Ctrl+D");
});

test("rail app close button is revealed on keyboard focus within its group", async (t) => {
  setPlatform("MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");
  const app = await mountRoot(true);
  t.after(() => app.unmount());

  const closeBtn = app.host.querySelector<HTMLButtonElement>('button[title="close Editor"]');
  assert.ok(closeBtn, "app close button renders in the rail");
  const classes = closeBtn.className.split(/\s+/);
  assert.ok(classes.includes("group-hover:flex"), "mouse hover behavior stays intact");
  assert.ok(
    classes.includes("group-focus-within:flex"),
    `close button must reveal on group-focus-within for keyboard reachability, got: ${closeBtn.className}`,
  );
});
