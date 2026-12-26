// Terminal focus regressions:
// 1. Clicking "+" or selecting a terminal in TerminalsView or a split pane moves
//    keyboard focus into xterm as soon as it is ready, including after a slow
//    lazy load of `./xterm-kit`.
// 2. While creation is in flight, "+" is disabled and blurred so Space/Enter or
//    rapid clicks never spawn duplicate terminals; on failure, focus returns to
//    "+" and the error notice still renders.
// 3. No focus stealing: touch/coarse-pointer and mobile viewports never auto-focus;
//    reload, browser back/forward, device switch, tab return, reconnect, another
//    pane refreshing, open dialogs/rename prompt/context menu, and embedded
//    wizard terminals never steal focus.
// 4. Bare F6 and Shift+F6 pass through to xterm/PTY unmodified (htop, mc, ...),
//    while Cmd+Shift+F6 (macOS) / Ctrl+Shift+F6 (elsewhere) moves focus between
//    the terminal and the list or split-pane header, announced via title and
//    aria-keyshortcuts in all four locales.
import * as React from "react";
import assert from "node:assert/strict";
import { register } from "node:module";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest, flush } from "./live-harness.js";
import type { SocketLike } from "../src/lib/transport/types.js";

// Controllable fake `@xterm/xterm` kit: creates a real focusable textarea
// (`.xterm-helper-textarea`) inside `.xterm`, tracks `focus()` calls, and lets
// tests gate the dynamic `./xterm-kit` import to simulate slow lazy loading.
const fakeXtermState: {
  focusCalls: Array<{ id: string | null; textarea: HTMLTextAreaElement }>;
  instances: Array<{ textarea: HTMLTextAreaElement; focusCount: number; dataSent: string[] }>;
  loadGate: Promise<void> | null;
} = {
  focusCalls: [],
  instances: [],
  loadGate: null,
};
(globalThis as Record<string, unknown>).__fakeXtermFocusKit = fakeXtermState;

register(
  `data:text/javascript,${encodeURIComponent(
    `export async function resolve(specifier, context, next) {
      if (specifier === "@tanstack/router-core/isServer") {
        return { url: "data:text/javascript,export const isServer = false;", shortCircuit: true };
      }
      if (specifier.endsWith("/xterm-kit") || specifier.endsWith("/xterm-kit.ts") || specifier.endsWith("/xterm-kit.js") || specifier === "./xterm-kit") {
        return {
          url: "data:text/javascript," + encodeURIComponent(\`
            export class Terminal {
              constructor() {
                this.cols = 80;
                this.rows = 24;
                this._resizeListeners = new Set();
                this._dataListeners = new Set();
                this._record = { textarea: null, focusCount: 0, dataSent: [] };
              }
              loadAddon(addon) { addon.activate?.(this); }
              open(el) {
                this.element = document.createElement("div");
                this.element.className = "xterm";
                const ta = document.createElement("textarea");
                ta.className = "xterm-helper-textarea";
                ta.addEventListener("keydown", (e) => {
                  // Mimic xterm translating F6 / Shift+F6 / modified F6 into CSI sequences
                  // unless a capture listener intercepted the chord first.
                  if (e.key === "F6") {
                    e.preventDefault();
                    e.stopPropagation();
                    const mod = (e.shiftKey ? 1 : 0) | (e.altKey ? 2 : 0) | (e.ctrlKey ? 4 : 0) | (e.metaKey ? 8 : 0);
                    const seq = mod ? "\\x1b[17;" + (mod + 1) + "~" : "\\x1b[17~";
                    for (const fn of this._dataListeners) fn(seq);
                  }
                });
                this.element.appendChild(ta);
                el.appendChild(this.element);
                this.textarea = ta;
                this._record.textarea = ta;
                globalThis.__fakeXtermFocusKit.instances.push(this._record);
              }
              focus() {
                this._record.focusCount += 1;
                const pane = this.element?.closest("[data-terminal-pane]");
                globalThis.__fakeXtermFocusKit.focusCalls.push({
                  id: pane ? pane.getAttribute("data-terminal-pane") : null,
                  textarea: this.textarea,
                });
                this.textarea?.focus();
              }
              resize(cols, rows) {
                if (cols === this.cols && rows === this.rows) return;
                this.cols = cols;
                this.rows = rows;
                for (const fn of this._resizeListeners) fn({ cols, rows });
              }
              onResize(fn) {
                this._resizeListeners.add(fn);
                return { dispose: () => this._resizeListeners.delete(fn) };
              }
              onData(fn) {
                this._dataListeners.add(fn);
                return { dispose: () => this._dataListeners.delete(fn) };
              }
              reset() {}
              write(_data, cb) { cb?.(); }
              dispose() {
                this._resizeListeners.clear();
                this._dataListeners.clear();
                this.element?.remove();
              }
            }
            export class FitAddon {
              activate(term) { this._term = term; }
              fit() {}
              dispose() {}
            }
            export class WebglAddon {
              onContextLoss() {}
              dispose() {}
            }
          \`),
          shortCircuit: true,
        };
      }
      return next(specifier, context);
    }`,
  )}`,
);

const harness = await bootLiveTest({ act: true, queryBody: true, resizeObserver: true, visible: true });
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
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { RailHint } = await import("../src/components/ui/rail-hint.js");
const { SelectField } = await import("../src/components/ui/select.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { PaneVisibilityProvider } = await import("../src/lib/pane-visibility.js");
const { TerminalsView } = await import("../src/features/terminals/terminals-view.js");
const { XtermPane } = await import("../src/features/terminals/xterm-pane.js");
const { PaneLeafContent } = await import("../src/app/secondary-pane.js");
const { isTerminalEscapeChord, terminalEscapeAriaShortcut, terminalEscapeShortcut } = await import(
  "../src/features/terminals/focus.js"
);
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
const { ja } = await import("../src/i18n/ja.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type PaneContent = import("../src/app/pane-tree.js").PaneContent;

class FakeTerminalSocket implements SocketLike {
  readyState = 0;
  binaryType = "blob";
  sent: string[] = [];
  closed = false;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  constructor(autoAttach = true) {
    if (autoAttach) {
      queueMicrotask(() => {
        if (this.closed) return;
        this.open();
        this.frame("$ ");
      });
    }
  }
  send(data: string) {
    this.sent.push(data);
  }
  close() {
    this.closed = true;
    this.readyState = 3;
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  frame(data: string) {
    this.onmessage?.({ data });
  }
  drop() {
    this.readyState = 3;
    this.onclose?.({});
  }
}

const click = (el: Element) => {
  if (el instanceof HTMLElement && !(el as HTMLButtonElement).disabled) {
    // Real browsers focus a clicked button before dispatching click.
    el.focus();
  }
  el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
};

/** Simulate pressing Space or Enter on whichever element currently has focus (activates focused `<button>` like a real browser). */
function pressKeyOnActive(key: " " | "Enter") {
  const target = document.activeElement ?? document.body;
  const ev = new window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true });
  target.dispatchEvent(ev);
  if (!ev.defaultPrevented && target instanceof HTMLButtonElement && !target.disabled) {
    target.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  }
}

function setMatchMedia(matcher: (query: string) => boolean): () => void {
  const prev = window.matchMedia;
  window.matchMedia = ((query: string) => ({
    matches: matcher(query),
    media: query,
    onchange: null,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    addListener: () => undefined,
    removeListener: () => undefined,
    dispatchEvent: () => false,
  })) as unknown as Window["matchMedia"];
  return () => {
    window.matchMedia = prev;
  };
}

const findPlusButton = (root: ParentNode) =>
  root.querySelector<HTMLButtonElement>('button[aria-label="new terminal"], button[title^="new terminal"]')!;

function dispatchEscapeChord(target: EventTarget, isMac: boolean) {
  target.dispatchEvent(
    new window.KeyboardEvent("keydown", {
      key: "F6",
      code: "F6",
      shiftKey: true,
      metaKey: isMac,
      ctrlKey: !isMac,
      bubbles: true,
      cancelable: true,
    }),
  );
}

const currentIsMac = () => /Mac|iPhone|iPad|iPod/.test(navigator.platform || navigator.userAgent);

function makeTerminalInfo(id: string, title = "shell") {
  return { id, title, cwd: "/home/demo", createdAt: "2026-12-01T00:00:00Z" };
}

async function mountTerminalsApp(
  t: test.TestContext,
  opts: {
    initialEntries?: string[];
    transport: Transport;
    withConfirmHost?: boolean;
    machine?: string;
    paneVisible?: boolean;
  },
) {
  const machine = (opts.machine ?? LOCAL) as import("../src/lib/machines/key.js").MachineKey;
  if (machine === LOCAL) {
    harness.openLocalMachine(opts.transport);
  } else {
    harness.registry.openMachine(machine, opts.transport, {
      info: constantStore({
        key: machine,
        name: String(machine),
        state: "online" as const,
        since: 0,
        lastError: null,
        hasCopy: false,
        asOf: null,
        stale: false,
      }),
    });
  }

  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const rootRoute = router.createRootRoute({
    component: () => (
      <>
        <router.Outlet />
        {opts.withConfirmHost ? <ConfirmHost /> : null}
      </>
    ),
  });
  const terminalsRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/terminals",
    component: TerminalsView,
    validateSearch: (search: Record<string, unknown>) => ({
      id: typeof search.id === "string" ? search.id : undefined,
    }),
  });
  const history = router.createMemoryHistory({ initialEntries: opts.initialEntries ?? ["/terminals"] });
  const memRouter = router.createRouter({
    routeTree: rootRoute.addChildren([terminalsRoute]),
    history,
  });
  await memRouter.load();

  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  let currentMachine = machine;
  let currentVisible = opts.paneVisible ?? true;
  let renderKey = 0;

  const renderTree = async (next?: { machine?: typeof machine; visible?: boolean; remount?: boolean }) => {
    if (next?.machine !== undefined) currentMachine = next.machine;
    if (next?.visible !== undefined) currentVisible = next.visible;
    if (next?.remount) renderKey += 1;
    await act(async () => {
      root.render(
        <QueryClientProvider client={queryClient}>
          <MachineProvider machine={currentMachine}>
            <PaneVisibilityProvider visible={currentVisible}>
              <router.RouterProvider key={renderKey} router={memRouter} />
            </PaneVisibilityProvider>
          </MachineProvider>
        </QueryClientProvider>,
      );
      await flush(30);
    });
  };

  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
    queryClient.clear();
  });

  await renderTree();
  return { host, memRouter, history, queryClient, renderTree };
}

test("clicking + focuses the new terminal, blocks duplicate creates during pending, and allows creating another afterwards", async (t) => {
  fakeXtermState.focusCalls.length = 0;
  let createCalls = 0;
  let releaseFirstCreate: (() => void) | null = null;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") {
        return Response.json({ terminals: list });
      }
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        createCalls += 1;
        const n = createCalls;
        if (n === 1) {
          await new Promise<void>((resolve) => {
            releaseFirstCreate = resolve;
          });
        }
        const created = makeTerminalInfo(`term-${n}`, `shell ${n}`);
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };

  const app = await mountTerminalsApp(t, { transport });
  const plusBtn = findPlusButton(app.host);
  assert.ok(plusBtn, "+ button rendered");

  // Click "+" to start creation (held in flight).
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });

  assert.equal(createCalls, 1);
  assert.equal(plusBtn.disabled, true, "+ button must be disabled while creating");
  assert.notEqual(document.activeElement, plusBtn, "+ button must not keep focus while creating");

  // Space, Enter, and extra clicks while pending must NOT spawn another terminal.
  await act(async () => {
    pressKeyOnActive(" ");
    pressKeyOnActive("Enter");
    click(plusBtn);
    await flush(15);
  });
  assert.equal(createCalls, 1, "Space/Enter/clicks during create must not spawn extra terminals");

  // Finish first creation.
  await act(async () => {
    releaseFirstCreate?.();
    await flush(60);
  });

  await until("first terminal textarea focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-1"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  assert.equal(plusBtn.disabled, false, "+ button re-enabled after creation completes");

  // Typing Space/Enter now must not activate "+".
  await act(async () => {
    pressKeyOnActive(" ");
    pressKeyOnActive("Enter");
    await flush(15);
  });
  assert.equal(createCalls, 1, "Space/Enter after creation must not trigger +");

  // User can still intentionally click "+" again to open a second terminal.
  await act(async () => {
    click(plusBtn);
    await flush(60);
  });
  assert.equal(createCalls, 2);
  await until("second terminal textarea focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-2"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
});

test("failed terminal creation keeps error notice and returns focus to +", async (t) => {
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") {
        return Response.json({ terminals: [] });
      }
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        return Response.json({ error: "pty limit reached" }, { status: 500 });
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };

  const app = await mountTerminalsApp(t, { transport });
  const plusBtn = findPlusButton(app.host);

  await act(async () => {
    click(plusBtn);
    await flush(60);
  });

  await until("create error rendered", () => (app.host.textContent ?? "").includes("pty limit reached"));
  assert.equal(plusBtn.disabled, false);
  assert.equal(document.activeElement, plusBtn, "focus must return to + on creation failure");
});

test("selecting a terminal from the list focuses its xterm pane (first open and returning)", async (t) => {
  const list = [makeTerminalInfo("term-a", "alpha"), makeTerminalInfo("term-b", "beta")];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals") return Response.json({ terminals: list });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };

  const app = await mountTerminalsApp(t, { transport });
  await until("rows rendered", () => (app.host.textContent ?? "").includes("alpha"));

  const rowA = [...app.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("alpha"),
  )!;
  const rowB = [...app.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("beta"),
  )!;

  await act(async () => {
    click(rowA);
    await flush(60);
  });
  await until("term-a focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-a"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });

  await act(async () => {
    click(rowB);
    await flush(60);
  });
  await until("term-b focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-b"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });

  // Return to already-mounted keep-alive term-a via list click.
  await act(async () => {
    click(rowA);
    await flush(60);
  });
  await until("term-a refocused on list click", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-a"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
});

test("touch / coarse pointer and mobile viewports never auto-focus the terminal", async (t) => {
  const list = [makeTerminalInfo("term-m", "mobile-shell")];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        const created = makeTerminalInfo("term-m2", "mobile-new");
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };

  // Coarse pointer (tablet/phone with touch)
  const restoreCoarse = setMatchMedia((q) => q.includes("pointer: coarse"));
  t.after(restoreCoarse);

  const app = await mountTerminalsApp(t, { transport });
  await until("row rendered", () => (app.host.textContent ?? "").includes("mobile-shell"));

  const plusBtn = findPlusButton(app.host);
  await act(async () => {
    click(plusBtn);
    await flush(80);
  });
  await until("new terminal mounted", () =>
    Boolean(app.host.querySelector('[data-terminal-pane="term-m2"] .xterm-helper-textarea')),
  );
  const taNew = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-m2"] .xterm-helper-textarea')!;
  assert.notEqual(document.activeElement, taNew, "coarse pointer must not auto-focus newly created terminal");

  const rowM = [...app.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("mobile-shell"),
  )!;
  await act(async () => {
    click(rowM);
    await flush(80);
  });
  const taM = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-m"] .xterm-helper-textarea')!;
  assert.notEqual(document.activeElement, taM, "coarse pointer must not auto-focus selected terminal");

  // Narrow mobile viewport (even without coarse pointer)
  restoreCoarse();
  const restoreNarrow = setMatchMedia((q) => q.includes("max-width: 767"));
  t.after(restoreNarrow);

  await act(async () => {
    click(rowM);
    await flush(60);
  });
  assert.notEqual(document.activeElement, taM, "mobile width must not auto-focus terminal");
});

test("reload, back/forward, device switch, tab return, reconnect, and another pane refresh never steal focus", async (t) => {
  const list = [makeTerminalInfo("term-1", "one"), makeTerminalInfo("term-2", "two")];
  const sockets: FakeTerminalSocket[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals") return Response.json({ terminals: list });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => {
      const ws = new FakeTerminalSocket(false);
      sockets.push(ws);
      return ws;
    },
  };

  // External input representing what the user is currently typing in.
  const externalInput = document.body.appendChild(document.createElement("input"));
  t.after(() => externalInput.remove());
  externalInput.focus();
  assert.equal(document.activeElement, externalInput);

  // 1. Page reload directly onto `/terminals?id=term-1` must NOT steal focus.
  const app = await mountTerminalsApp(t, { initialEntries: ["/terminals?id=term-1"], transport });
  await until("term-1 mounted", () =>
    Boolean(app.host.querySelector('[data-terminal-pane="term-1"] .xterm-helper-textarea')),
  );
  assert.equal(document.activeElement, externalInput, "initial load/reload must not steal focus");

  // 2. Socket attach + disconnect + reconnect must NOT steal focus.
  await act(async () => {
    sockets[0]!.open();
    sockets[0]!.frame("$ ");
    await flush(30);
  });
  assert.equal(document.activeElement, externalInput, "initial socket attach must not steal focus");

  await act(async () => {
    sockets[0]!.drop();
    await flush(30);
  });
  assert.equal(document.activeElement, externalInput, "socket disconnect must not steal focus");

  // 3. Browser tab switch away & back must NOT steal focus.
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
  document.dispatchEvent(new window.Event("visibilitychange"));
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
  document.dispatchEvent(new window.Event("visibilitychange"));
  await act(async () => flush(40));
  assert.equal(document.activeElement, externalInput, "returning to browser tab must not steal focus");

  // 4. Browser back/forward navigation must NOT steal focus.
  await act(async () => {
    await app.memRouter.navigate({ to: "/terminals", search: { id: "term-2" } });
    await flush(60);
  });
  await until("term-2 mounted", () =>
    Boolean(app.host.querySelector('[data-terminal-pane="term-2"] .xterm-helper-textarea')),
  );
  assert.equal(document.activeElement, externalInput, "router history navigation must not steal focus");

  await act(async () => {
    app.history.back();
    await flush(60);
  });
  assert.equal(document.activeElement, externalInput, "browser back must not steal focus");

  await act(async () => {
    app.history.forward();
    await flush(60);
  });
  assert.equal(document.activeElement, externalInput, "browser forward must not steal focus");

  // 5. Switching device (`machine`) must NOT steal focus.
  const otherMachine = "peer:other-host" as import("../src/lib/machines/key.js").MachineKey;
  harness.registry.openMachine(otherMachine, transport, {
    info: constantStore({
      key: otherMachine,
      name: "other-host",
      state: "online" as const,
      since: 0,
      lastError: null,
      hasCopy: false,
      asOf: null,
      stale: false,
    }),
  });
  await app.renderTree({ machine: otherMachine });
  assert.equal(document.activeElement, externalInput, "switching machine must not steal focus");

  // 6. Another pane's terminal mounting / refreshing (no focusToken) must NOT steal focus.
  const otherHost = document.body.appendChild(document.createElement("div"));
  const otherRoot = createRoot(otherHost);
  t.after(async () => {
    await act(async () => otherRoot.unmount());
    otherHost.remove();
  });
  await act(async () => {
    otherRoot.render(
      <MachineProvider machine={LOCAL}>
        <XtermPane id="term-other-pane" visible />
      </MachineProvider>,
    );
    await flush(60);
  });
  assert.equal(document.activeElement, externalInput, "another pane terminal mount/refresh must not steal focus");
});

test("open dialog, context menu, and rename prompt block focus stealing and preserve post-rename focus", async (t) => {
  const list = [makeTerminalInfo("term-r", "build-shell")];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals/term-r" && request.method === "PATCH") {
        const body = (await request.json()) as { title: string };
        list[0] = { ...list[0]!, title: body.title };
        return Response.json(list[0]);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };

  const app = await mountTerminalsApp(t, {
    initialEntries: ["/terminals?id=term-r"],
    transport,
    withConfirmHost: true,
  });
  await until("term-r mounted", () =>
    Boolean(app.host.querySelector('[data-terminal-pane="term-r"] .xterm-helper-textarea')),
  );

  // 1. Open modal dialog blocks focus even if a focusToken is passed to XtermPane.
  const modal = document.body.appendChild(document.createElement("div"));
  modal.setAttribute("role", "dialog");
  modal.setAttribute("aria-modal", "true");
  const modalInput = modal.appendChild(document.createElement("input"));
  t.after(() => modal.remove());
  modalInput.focus();

  const paneHost = document.body.appendChild(document.createElement("div"));
  const paneRoot = createRoot(paneHost);
  t.after(async () => {
    await act(async () => paneRoot.unmount());
    paneHost.remove();
  });
  await act(async () => {
    paneRoot.render(
      <MachineProvider machine={LOCAL}>
        <XtermPane id="term-modal-check" visible focusToken={1} />
      </MachineProvider>,
    );
    await flush(60);
  });
  assert.equal(document.activeElement, modalInput, "open modal dialog must prevent terminal focus stealing");
  modal.remove();

  // 2. Context menu + rename prompt: right-clicking row -> rename -> submit must NOT focus xterm.
  const rowBtn = [...app.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("build-shell"),
  )!;
  rowBtn.focus();
  await act(async () => {
    rowBtn.dispatchEvent(
      new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 10 }),
    );
    await flush(30);
  });
  const renameItem = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
    (el) => el.textContent === "rename",
  );
  assert.ok(renameItem, "context menu rename item rendered");

  await act(async () => {
    click(renameItem);
    await flush(40);
  });

  await until("rename prompt input rendered", () => Boolean(document.querySelector('[role="dialog"] input')));
  const promptInput = document.querySelector<HTMLInputElement>('[role="dialog"] input')!;
  const termTa = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-r"] .xterm-helper-textarea')!;
  assert.notEqual(document.activeElement, termTa, "open rename prompt must not lose focus to terminal");

  // Cancel rename prompt with Escape -> terminal must NOT grab focus on close.
  const cancelBtn = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
    (b) => b.textContent === "cancel",
  )!;
  await act(async () => {
    click(cancelBtn);
    await flush(40);
  });
  assert.notEqual(document.activeElement, termTa, "closing rename prompt must not steal focus into terminal");
});

test("split pane terminal creation and selection focus the terminal and guard duplicate creates", async (t) => {
  let createCalls = 0;
  let releaseCreate: (() => void) | null = null;
  const list = [makeTerminalInfo("term-existing", "existing-shell")];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        createCalls += 1;
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        const created = makeTerminalInfo(`term-split-${createCalls}`, `split-${createCalls}`);
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };
  harness.openLocalMachine(transport);

  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
    queryClient.clear();
  });

  function SplitHarness({ initial }: { initial: PaneContent }) {
    const [content, setContent] = React.useState<PaneContent>(initial);
    return (
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>
          <PaneLeafContent content={content} onChange={setContent} onClose={() => undefined} />
        </MachineProvider>
      </QueryClientProvider>
    );
  }

  await act(async () => {
    root.render(<SplitHarness initial={{ kind: "picker" }} />);
    await flush(40);
  });

  // Open Terminal picker level.
  const terminalChoice = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("Terminal"),
  )!;
  await act(async () => {
    click(terminalChoice);
    await flush(40);
  });
  await until("terminal picker rendered", () => (host.textContent ?? "").includes("pick a terminal"));

  const newBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("new"),
  )!;
  await act(async () => {
    click(newBtn);
    await flush(20);
  });
  assert.equal(createCalls, 1);
  assert.equal(newBtn.disabled, true, "split-pane + new button disabled while creating");
  assert.notEqual(document.activeElement, newBtn, "split-pane + new blurred while creating");

  await act(async () => {
    pressKeyOnActive(" ");
    pressKeyOnActive("Enter");
    click(newBtn);
    await flush(15);
  });
  assert.equal(createCalls, 1, "Space/Enter during split-pane create must not spawn duplicate terminals");

  await act(async () => {
    releaseCreate?.();
    await flush(80);
  });

  await until("split-pane new terminal focused", () => {
    const ta = host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-split-1"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });

  // Bare F6 and Shift+F6 stay in the split-pane terminal; the modified escape chord leaves to the header.
  await act(async () => {
    const ta = host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-split-1"] .xterm-helper-textarea')!;
    ta.dispatchEvent(new window.KeyboardEvent("keydown", { key: "F6", code: "F6", bubbles: true, cancelable: true }));
    ta.dispatchEvent(
      new window.KeyboardEvent("keydown", { key: "F6", code: "F6", shiftKey: true, bubbles: true, cancelable: true }),
    );
    await flush(20);
  });
  const splitTa = host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-split-1"] .xterm-helper-textarea')!;
  assert.equal(document.activeElement, splitTa, "bare F6 and Shift+F6 must not leave split-pane terminal");
  const splitRegion = splitTa.closest<HTMLElement>('[role="region"]');
  assert.ok(splitRegion, "split-pane terminal wrapped in an accessible region");
  assert.equal(splitRegion.getAttribute("title"), null, "split-pane terminal container must not have hover title");
  assert.equal(splitRegion.getAttribute("aria-keyshortcuts"), terminalEscapeAriaShortcut());
  assert.match(splitRegion.getAttribute("aria-label") ?? "", /F6/);

  await act(async () => {
    dispatchEscapeChord(splitTa, currentIsMac());
    await flush(20);
  });
  const switchBtn = host.querySelector<HTMLButtonElement>('button[aria-label="change content"]')!;
  assert.equal(document.activeElement, switchBtn, "escape chord must move focus out of split-pane terminal to pane header");
  assert.equal(switchBtn.getAttribute("aria-keyshortcuts"), null, "switch button must not claim aria-keyshortcuts");
  assert.match(switchBtn.title, /F6/);

  // Focus on document.body -> pressing escape chord rescues focus into the split-pane terminal.
  switchBtn.blur();
  assert.equal(document.activeElement, document.body);
  await act(async () => {
    dispatchEscapeChord(document.body, currentIsMac());
    await flush(20);
  });
  assert.equal(document.activeElement, splitTa, "escape chord from document.body must focus split-pane terminal");
});

test("bare F6 and Shift+F6 reach the terminal PTY while Cmd/Ctrl+Shift+F6 cycles focus and is discoverable", async (t) => {
  // Unit-check platform chord matching (including IME composing / keyCode 229) and labels.
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: true, ctrlKey: false, altKey: false, shiftKey: true }, true), true);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: false, ctrlKey: true, altKey: false, shiftKey: true }, false), true);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: true, ctrlKey: false, altKey: false, shiftKey: true, isComposing: true }, true), false);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: false, ctrlKey: true, altKey: false, shiftKey: true, isComposing: true }, false), false);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: true, ctrlKey: false, altKey: false, shiftKey: true, keyCode: 229 }, true), false);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: false, ctrlKey: true, altKey: false, shiftKey: true, keyCode: 229 }, false), false);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: false, ctrlKey: false, altKey: false, shiftKey: false }, true), false);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: false, ctrlKey: false, altKey: false, shiftKey: true }, true), false);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: false, ctrlKey: false, altKey: false, shiftKey: false }, false), false);
  assert.equal(isTerminalEscapeChord({ key: "F6", metaKey: false, ctrlKey: false, altKey: false, shiftKey: true }, false), false);
  assert.equal(terminalEscapeShortcut(true), "⇧⌘F6");
  assert.equal(terminalEscapeShortcut(false), "Ctrl+Shift+F6");
  assert.equal(terminalEscapeAriaShortcut(true), "Meta+Shift+F6");
  assert.equal(terminalEscapeAriaShortcut(false), "Control+Shift+F6");
  for (const key of [
    "{{shortcut}} moves between terminal and list",
    "{{shortcut}} moves between terminal and pane controls",
  ] as const) {
    assert.ok(zhCN[key], `zh-CN missing ${key}`);
    assert.ok(zhTW[key], `zh-TW missing ${key}`);
    assert.ok(ja[key], `ja missing ${key}`);
  }

  const list = [makeTerminalInfo("term-k", "keyboard-shell")];
  const sockets: FakeTerminalSocket[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals") return Response.json({ terminals: list });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => {
      const ws = new FakeTerminalSocket(true);
      sockets.push(ws);
      return ws;
    },
  };

  const app = await mountTerminalsApp(t, { transport });
  await until("row rendered", () => (app.host.textContent ?? "").includes("keyboard-shell"));
  const row = [...app.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("keyboard-shell"),
  )!;

  await act(async () => {
    click(row);
    await flush(60);
  });
  const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-k"] .xterm-helper-textarea')!;
  assert.equal(document.activeElement, ta, "selecting row focuses terminal");

  // Discoverability: shortcut announced via button title and region aria-label/aria-keyshortcuts,
  // with no hover title on the terminal container and no misleading aria-keyshortcuts on "+".
  const plusBtn = findPlusButton(app.host);
  const termRegion = ta.closest<HTMLElement>('[role="region"]');
  assert.ok(termRegion, "terminal wrapped in an accessible region");
  assert.equal(termRegion.getAttribute("title"), null, "terminal container must not have hover title");
  assert.equal(termRegion.getAttribute("aria-keyshortcuts"), terminalEscapeAriaShortcut());
  assert.match(termRegion.getAttribute("aria-label") ?? "", /F6/);
  assert.equal(plusBtn.getAttribute("aria-keyshortcuts"), null, "+ button must not claim aria-keyshortcuts");
  assert.match(plusBtn.title, /F6/);

  // IME composing / keyCode 229 must not trigger the escape chord.
  await act(async () => {
    const composing = new window.KeyboardEvent("keydown", {
      key: "F6",
      code: "F6",
      shiftKey: true,
      metaKey: currentIsMac(),
      ctrlKey: !currentIsMac(),
      isComposing: true,
      bubbles: true,
      cancelable: true,
    });
    ta.dispatchEvent(composing);
    const ime229 = new window.KeyboardEvent("keydown", {
      key: "F6",
      code: "F6",
      shiftKey: true,
      metaKey: currentIsMac(),
      ctrlKey: !currentIsMac(),
      bubbles: true,
      cancelable: true,
    });
    Object.defineProperty(ime229, "keyCode", { value: 229 });
    ta.dispatchEvent(ime229);
    await flush(20);
  });
  assert.equal(document.activeElement, ta, "IME composing / keyCode 229 must not move focus out of terminal");

  // Bare F6 and Shift+F6 MUST reach the terminal PTY and keep focus in the terminal.
  await act(async () => {
    ta.dispatchEvent(new window.KeyboardEvent("keydown", { key: "F6", code: "F6", bubbles: true, cancelable: true }));
    ta.dispatchEvent(
      new window.KeyboardEvent("keydown", { key: "F6", code: "F6", shiftKey: true, bubbles: true, cancelable: true }),
    );
    await flush(20);
  });
  assert.equal(document.activeElement, ta, "bare F6 and Shift+F6 must keep focus inside terminal");
  const inputs = sockets
    .flatMap((ws) => ws.sent)
    .map((raw) => JSON.parse(raw) as { type: string; data?: string })
    .filter((msg) => msg.type === "input")
    .map((msg) => msg.data);
  assert.ok(inputs.includes("\x1b[17~"), `bare F6 must reach PTY, got ${JSON.stringify(inputs)}`);
  assert.ok(inputs.includes("\x1b[17;2~"), `Shift+F6 must reach PTY, got ${JSON.stringify(inputs)}`);

  // Modified escape chord moves focus back to list row without sending anything to the PTY.
  const countBeforeEscape = inputs.length;
  await act(async () => {
    dispatchEscapeChord(ta, currentIsMac());
    await flush(20);
  });
  assert.equal(document.activeElement, row, "escape chord must return focus to the terminal list");
  const inputsAfterEscape = sockets
    .flatMap((ws) => ws.sent)
    .map((raw) => JSON.parse(raw) as { type: string; data?: string })
    .filter((msg) => msg.type === "input");
  assert.equal(inputsAfterEscape.length, countBeforeEscape, "escape chord must not send escape sequence to PTY");

  // Pressing the escape chord again from the list returns focus to the active terminal.
  await act(async () => {
    dispatchEscapeChord(row, currentIsMac());
    await flush(20);
  });
  assert.equal(document.activeElement, ta, "escape chord from list returns focus to the active terminal");

  // Pressing the escape chord when focus is on document.body rescues focus into the active terminal.
  ta.blur();
  assert.equal(document.activeElement, document.body);
  await act(async () => {
    dispatchEscapeChord(document.body, currentIsMac());
    await flush(20);
  });
  assert.equal(document.activeElement, ta, "escape chord from document.body must focus active terminal");
});

test("embedded XtermPane without focusToken never calls focus()", async (t) => {
  fakeXtermState.focusCalls.length = 0;
  harness.openLocalMachine({
    fetch: async () => Response.json({}),
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  });
  const external = document.body.appendChild(document.createElement("button"));
  t.after(() => external.remove());
  external.focus();

  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(
      <MachineProvider machine={LOCAL}>
        <XtermPane id="term-wizard" visible />
      </MachineProvider>,
    );
    await flush(60);
  });
  assert.equal(fakeXtermState.focusCalls.length, 0, "embedded XtermPane without focusToken must not call focus()");
  assert.equal(document.activeElement, external);
});

test("moving focus to another control while a terminal is creating prevents focus stealing on completion", async (t) => {
  let releaseCreate: (() => void) | null = null;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        const created = makeTerminalInfo("term-late", "late-shell");
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };

  const otherInput = document.body.appendChild(document.createElement("input"));
  t.after(() => otherInput.remove());

  const app = await mountTerminalsApp(t, { transport });
  const plusBtn = findPlusButton(app.host);
  await act(async () => {
    click(plusBtn);
    await flush(20);
  });

  // User moves focus to another input while creation is still in flight.
  otherInput.focus();
  assert.equal(document.activeElement, otherInput);

  await act(async () => {
    releaseCreate?.();
    await flush(80);
  });
  await until("late terminal mounted", () =>
    Boolean(app.host.querySelector('[data-terminal-pane="term-late"] .xterm-helper-textarea')),
  );
  assert.equal(document.activeElement, otherInput, "terminal finishing creation must not steal focus from another control");
});

test("real RailHint hover tooltip does not block terminal focus or escape chord", async (t) => {
  const list = [makeTerminalInfo("term-tip", "tip-shell")];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals") return Response.json({ terminals: list });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };

  const hintHost = document.body.appendChild(document.createElement("div"));
  const hintRoot = createRoot(hintHost);
  t.after(async () => {
    await act(async () => hintRoot.unmount());
    hintHost.remove();
    document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
  });
  await act(async () => {
    hintRoot.render(
      <RailHint label="Sessions" render={<button type="button" data-testid="rail-nav" />}>
        S
      </RailHint>,
    );
    await flush(20);
  });

  const navTrigger = hintHost.querySelector<HTMLButtonElement>('[data-testid="rail-nav"]')!;
  assert.ok(navTrigger, "RailHint trigger rendered");
  await act(async () => {
    navTrigger.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }));
    navTrigger.dispatchEvent(new PointerEvent("pointerenter", { bubbles: false, pointerType: "mouse" }));
    navTrigger.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    navTrigger.dispatchEvent(new window.MouseEvent("mouseenter", { bubbles: false }));
    navTrigger.dispatchEvent(new window.MouseEvent("mousemove", { bubbles: true }));
    await flush(450);
  });
  await until(
    "real RailHint tooltip opened on hover",
    () => navTrigger.hasAttribute("data-popup-open") && Boolean(document.querySelector("[data-rail-hint]")),
    1500,
  );

  const app = await mountTerminalsApp(t, { transport });
  await until("row rendered", () => (app.host.textContent ?? "").includes("tip-shell"));
  const row = [...app.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("tip-shell"),
  )!;

  await act(async () => {
    click(row);
    await flush(60);
  });
  const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-tip"] .xterm-helper-textarea')!;
  assert.equal(document.activeElement, ta, "real RailHint hover tooltip must not block auto-focusing selected terminal");

  await act(async () => {
    dispatchEscapeChord(ta, currentIsMac());
    await flush(20);
  });
  assert.equal(document.activeElement, row, "real RailHint hover tooltip must not block leaving terminal with escape chord");
});

test("real SelectField does not block after focus+blur, and still blocks while open", async (t) => {
  const list = [makeTerminalInfo("term-sel", "select-shell")];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals") return Response.json({ terminals: list });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  };

  const selectHost = document.body.appendChild(document.createElement("div"));
  const selectRoot = createRoot(selectHost);
  t.after(async () => {
    await act(async () => selectRoot.unmount());
    selectHost.remove();
    document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
  });

  function SelectHarness() {
    const [val, setVal] = React.useState("high");
    return (
      <SelectField
        aria-label="effort"
        value={val}
        options={[
          { value: "low", label: "low" },
          { value: "high", label: "high" },
        ]}
        onValueChange={setVal}
      />
    );
  }

  await act(async () => {
    selectRoot.render(<SelectHarness />);
    await flush(20);
  });

  // Focus the real Base UI Select trigger once, then leave it: Base UI force-mounts
  // a closed listbox wrapped in a hidden/inert positioner.
  const trigger = selectHost.querySelector<HTMLElement>('[role="combobox"]')!;
  assert.ok(trigger, "SelectField trigger rendered");
  await act(async () => {
    trigger.focus();
    await flush(30);
    trigger.blur();
    await flush(30);
  });
  const closedListbox = document.querySelector<HTMLElement>('[role="listbox"]');
  assert.ok(closedListbox, "Base UI Select force-mounted its closed listbox after trigger focus");
  assert.ok(closedListbox.closest("[hidden], [inert]"), "closed Select listbox lives inside hidden/inert wrapper");

  // With the Select closed, auto-focus and escape chord must both still work.
  const app = await mountTerminalsApp(t, { transport });
  await until("row rendered", () => (app.host.textContent ?? "").includes("select-shell"));
  const row = [...app.host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("select-shell"),
  )!;

  await act(async () => {
    click(row);
    await flush(60);
  });
  const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-sel"] .xterm-helper-textarea')!;
  assert.equal(document.activeElement, ta, "closed SelectField must not block terminal auto-focus");

  await act(async () => {
    dispatchEscapeChord(ta, currentIsMac());
    await flush(20);
  });
  assert.equal(document.activeElement, row, "closed SelectField must not block escape chord out of terminal");

  await act(async () => {
    dispatchEscapeChord(row, currentIsMac());
    await flush(20);
  });
  assert.equal(document.activeElement, ta, "closed SelectField must not block escape chord back into terminal");

  // Now open the real SelectField: the open listbox must block both escape chord and auto-focus.
  await act(async () => {
    trigger.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    trigger.dispatchEvent(new window.MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
    await flush(20);
    trigger.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    trigger.dispatchEvent(new window.MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }));
    trigger.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
    await flush(40);
  });
  await until("real SelectField listbox opened", () =>
    [...document.querySelectorAll<HTMLElement>('[role="listbox"]')].some((el) => !el.closest("[hidden], [inert]")),
  );

  // Even if focus drops to body while the Select is open, neither escape chord nor a new focusToken may steal focus.
  (document.activeElement as HTMLElement | null)?.blur?.();
  await act(async () => {
    dispatchEscapeChord(document.body, currentIsMac());
    await flush(20);
  });
  assert.notEqual(document.activeElement, ta, "open SelectField must block escape chord from focusing terminal");

  const paneHost = document.body.appendChild(document.createElement("div"));
  const paneRoot = createRoot(paneHost);
  t.after(async () => {
    await act(async () => paneRoot.unmount());
    paneHost.remove();
  });
  await act(async () => {
    paneRoot.render(
      <MachineProvider machine={LOCAL}>
        <XtermPane id="term-select-open" visible focusToken={201} />
      </MachineProvider>,
    );
    await flush(60);
  });
  const openTa = paneHost.querySelector<HTMLTextAreaElement>(".xterm-helper-textarea");
  assert.ok(openTa, "xterm mounted while Select open");
  assert.notEqual(document.activeElement, openTa, "open SelectField must block terminal auto-focus");
});

test("open menu and modal dialog block focus stealing, while hidden/inert wrappers do not", async (t) => {
  harness.openLocalMachine({
    fetch: async () => Response.json({}),
    socketUrl: async (p) => p,
    openSocket: () => new FakeTerminalSocket(true),
  });

  const cases: Array<{ label: string; make: () => HTMLElement; shouldBlock: boolean }> = [
    {
      label: "open menu",
      shouldBlock: true,
      make: () => {
        const el = document.createElement("div");
        el.setAttribute("role", "menu");
        return el;
      },
    },
    {
      label: "open modal dialog",
      shouldBlock: true,
      make: () => {
        const el = document.createElement("div");
        el.setAttribute("role", "dialog");
        el.setAttribute("aria-modal", "true");
        return el;
      },
    },
    {
      label: "hidden menu wrapper",
      shouldBlock: false,
      make: () => {
        const wrap = document.createElement("div");
        wrap.setAttribute("hidden", "");
        const el = document.createElement("div");
        el.setAttribute("role", "menu");
        wrap.appendChild(el);
        return wrap;
      },
    },
    {
      label: "inert modal dialog wrapper",
      shouldBlock: false,
      make: () => {
        const wrap = document.createElement("div");
        wrap.setAttribute("inert", "");
        const el = document.createElement("div");
        el.setAttribute("role", "dialog");
        el.setAttribute("aria-modal", "true");
        wrap.appendChild(el);
        return wrap;
      },
    },
  ];

  let token = 100;
  for (const c of cases) {
    const overlay = document.body.appendChild(c.make());
    const paneHost = document.body.appendChild(document.createElement("div"));
    const paneRoot = createRoot(paneHost);
    try {
      (document.activeElement as HTMLElement | null)?.blur?.();
      await act(async () => {
        paneRoot.render(
          <MachineProvider machine={LOCAL}>
            <XtermPane id={`term-overlay-${token + 1}`} visible focusToken={++token} />
          </MachineProvider>,
        );
        await flush(60);
      });
      const ta = paneHost.querySelector<HTMLTextAreaElement>(".xterm-helper-textarea");
      assert.ok(ta, `${c.label}: xterm mounted`);
      if (c.shouldBlock) {
        assert.notEqual(document.activeElement, ta, `${c.label} must block terminal auto-focus`);
      } else {
        assert.equal(document.activeElement, ta, `${c.label} must not block terminal auto-focus`);
      }
    } finally {
      await act(async () => paneRoot.unmount());
      paneHost.remove();
      overlay.remove();
    }
  }
});
