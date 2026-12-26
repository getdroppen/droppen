// Pre-mount keystroke suppression for newly created and lazily opened terminals:
// - Typing while POST /api/terminals or the lazy xterm chunk is in flight drops
//   those pre-mount keys on the page root; when the terminal takes focus, the
//   rest of that unfinished command is suppressed so no half-command ever runs.
// - Ending the pre-mount line with Enter or Ctrl-C, or pausing for 1 s, lets
//   the next command go through whole.
// - Typing nothing (or only standalone modifiers / shortcuts) during creation
//   keeps immediate post-mount typing intact, with zero keys lost.
// - Failed creation, route/visibility changes, device switches, and moving to
//   another input void the pre-mount record so later terminals are unaffected.
// - Touch and mobile viewports skip auto-focus and pre-mount tracking.
import * as React from "react";
import assert from "node:assert/strict";
import { register } from "node:module";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest, flush } from "./live-harness.js";
import type { SocketLike } from "../src/lib/transport/types.js";

// Controllable fake `./xterm-kit`: exposes `_core.coreService.onUserInput` and
// converts keydowns on `.xterm-helper-textarea` into user-input `onData` events
// just like real xterm, while allowing the first dynamic import to be held.
const fakeKitState: {
  loadGate: Promise<void> | null;
} = {
  loadGate: null,
};
(globalThis as Record<string, unknown>).__fakeXtermCreateKeysKit = fakeKitState;

register(
  `data:text/javascript,${encodeURIComponent(
    `export async function resolve(specifier, context, next) {
      if (specifier === "@tanstack/router-core/isServer") {
        return { url: "data:text/javascript,export const isServer = false;", shortCircuit: true };
      }
      if (
        specifier.endsWith("/xterm-kit") ||
        specifier.endsWith("/xterm-kit.ts") ||
        specifier.endsWith("/xterm-kit.js") ||
        specifier === "./xterm-kit"
      ) {
        return {
          url: "data:text/javascript," + encodeURIComponent(\`
            const gate = globalThis.__fakeXtermCreateKeysKit?.loadGate;
            if (gate) await gate;

            export class Terminal {
              constructor() {
                this.cols = 80;
                this.rows = 24;
                this._resizeListeners = new Set();
                this._dataListeners = new Set();
                this._userInputListeners = new Set();
                this._core = {
                  coreService: {
                    onUserInput: (fn) => {
                      this._userInputListeners.add(fn);
                      return { dispose: () => this._userInputListeners.delete(fn) };
                    },
                  },
                };
              }
              loadAddon(addon) { addon.activate?.(this); }
              _emitUserData(seq) {
                for (const fn of this._userInputListeners) fn();
                for (const fn of this._dataListeners) fn(seq);
              }
              open(el) {
                this.element = document.createElement("div");
                this.element.className = "xterm";
                const ta = document.createElement("textarea");
                ta.className = "xterm-helper-textarea";
                ta.addEventListener("keydown", (e) => {
                  if (e.defaultPrevented || e.metaKey) return;
                  if (e.ctrlKey && !e.altKey) {
                    if (!e.shiftKey && (e.key === "c" || e.key === "C")) {
                      this._emitUserData(String.fromCharCode(3));
                    }
                    return;
                  }
                  if (e.altKey) {
                    if (e.key === "Enter") this._emitUserData(String.fromCharCode(27, 13));
                    return;
                  }
                  if (e.key === "Enter") {
                    this._emitUserData(String.fromCharCode(13));
                  } else if (e.key === "Backspace") {
                    this._emitUserData(String.fromCharCode(127));
                  } else if ([...e.key].length === 1) {
                    this._emitUserData(e.key);
                  }
                });
                this.element.appendChild(ta);
                el.appendChild(this.element);
                this.textarea = ta;
              }
              focus() {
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
                this._userInputListeners.clear();
                this.element?.remove();
              }
            }
            export class FitAddon {
              activate() {}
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
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { PaneVisibilityProvider } = await import("../src/lib/pane-visibility.js");
const { TerminalsView } = await import("../src/features/terminals/terminals-view.js");
const { PaneLeafContent } = await import("../src/app/secondary-pane.js");
const { PARTIAL_COMMAND_IDLE_MS } = await import("../src/features/terminals/early-input.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type PaneContent = import("../src/app/pane-tree.js").PaneContent;
type MachineKey = import("../src/lib/machines/key.js").MachineKey;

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
  inputText(): string {
    return this.sent
      .map((m) => JSON.parse(m) as { type: string; data?: string })
      .flatMap((m) => (m.type === "input" && typeof m.data === "string" ? [m.data] : []))
      .join("");
  }
}

function makeTerminalInfo(id: string, title = "shell") {
  return { id, title, cwd: "/home/demo", createdAt: "2026-12-01T00:00:00Z" };
}

function click(el: Element) {
  if (el instanceof HTMLElement && !(el as HTMLButtonElement).disabled) {
    el.focus();
  }
  el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
}

function dispatchKey(key: string, init: KeyboardEventInit = {}): KeyboardEvent {
  const target = document.activeElement ?? document.body;
  const ev = new window.KeyboardEvent("keydown", {
    key,
    bubbles: true,
    cancelable: true,
    ...init,
  });
  target.dispatchEvent(ev);
  return ev;
}

function typeText(text: string) {
  for (const ch of text) {
    dispatchKey(ch);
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

function useClockOffset(t: test.TestContext) {
  let offset = 0;
  const origNow = performance.now.bind(performance);
  const origDateNow = Date.now.bind(Date);
  performance.now = () => origNow() + offset;
  Date.now = () => origDateNow() + offset;
  t.after(() => {
    performance.now = origNow;
    Date.now = origDateNow;
  });
  return {
    advance(ms: number) {
      offset += ms;
    },
  };
}

const findPlusButton = (root: ParentNode) =>
  root.querySelector<HTMLButtonElement>('button[aria-label="new terminal"], button[title^="new terminal"]')!;

async function mountTerminalsApp(
  t: test.TestContext,
  opts: {
    transport: Transport;
    machine?: MachineKey;
    paneVisible?: boolean;
  },
) {
  const machine = opts.machine ?? LOCAL;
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
      ensureLive: () => undefined,
      dispose: () => undefined,
    });
  }

  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const rootRoute = router.createRootRoute({
    component: () => <router.Outlet />,
  });
  const terminalsRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/terminals",
    component: TerminalsView,
    validateSearch: (search: Record<string, unknown>) => ({
      id: typeof search.id === "string" ? search.id : undefined,
    }),
  });
  const machineTerminalsRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "/m/$machine/terminals",
    component: TerminalsView,
    validateSearch: (search: Record<string, unknown>) => ({
      id: typeof search.id === "string" ? search.id : undefined,
    }),
  });
  const history = router.createMemoryHistory({ initialEntries: ["/terminals"] });
  const memRouter = router.createRouter({
    routeTree: rootRoute.addChildren([terminalsRoute, machineTerminalsRoute]),
    history,
  });
  await memRouter.load();

  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  let currentMachine = machine;
  let currentVisible = opts.paneVisible ?? true;
  let unmounted = false;

  const renderTree = async (next?: { machine?: MachineKey; visible?: boolean }) => {
    if (next?.machine !== undefined) currentMachine = next.machine;
    if (next?.visible !== undefined) currentVisible = next.visible;
    await act(async () => {
      root.render(
        <QueryClientProvider client={queryClient}>
          <MachineProvider machine={currentMachine}>
            <PaneVisibilityProvider visible={currentVisible}>
              <router.RouterProvider router={memRouter} />
            </PaneVisibilityProvider>
          </MachineProvider>
        </QueryClientProvider>,
      );
      await flush(30);
    });
  };

  const unmount = async () => {
    if (unmounted) return;
    unmounted = true;
    await act(async () => root.unmount());
    host.remove();
    queryClient.clear();
  };

  t.after(unmount);

  await renderTree();
  return { host, memRouter, history, queryClient, renderTree, unmount };
}

// MUST run first while `./xterm-kit` has not yet been dynamically imported.
test("selecting a terminal while xterm-kit is lazily loading suppresses the rest of an unfinished command", async (t) => {
  let releaseKit!: () => void;
  fakeKitState.loadGate = new Promise<void>((resolve) => {
    releaseKit = resolve;
  });

  const sockets: FakeTerminalSocket[] = [];
  const list = [makeTerminalInfo("term-lazy", "lazy-shell")];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") {
        return Response.json({ terminals: list });
      }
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
  await until("terminal row rendered", () => (app.host.textContent ?? "").includes("lazy-shell"));
  const row = app.host.querySelector<HTMLButtonElement>('[data-terminal-row="term-lazy"]')!;

  await act(async () => {
    click(row);
    await flush(20);
  });

  // xterm-kit is still loading; pane is not mounted yet.
  assert.equal(app.host.querySelector(".xterm-helper-textarea"), null);

  // User starts typing a command on the page while xterm-kit is held.
  typeText("echo ");

  // Release xterm-kit; pane mounts and claims focus.
  await act(async () => {
    releaseKit();
    fakeKitState.loadGate = null;
    await flush(60);
  });
  await until("lazy terminal focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-lazy"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });

  // User immediately finishes the second half + Enter: server must receive nothing.
  typeText("lazy tail");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "", "second half of command started during lazy xterm load must not be sent");

  // Next command after Enter goes through whole.
  typeText("pwd");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "pwd\r");
});

test("TerminalsView + create: typing before POST resolves drops the rest of that command; pausing 1 s lets the next command through whole", async (t) => {
  const clock = useClockOffset(t);
  let createCalls = 0;
  let releaseCreate: (() => void) | null = null;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];
  const sockets: FakeTerminalSocket[] = [];

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        createCalls += 1;
        const n = createCalls;
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        const created = makeTerminalInfo(`term-c-${n}`, `shell ${n}`);
        list.unshift(created);
        return Response.json(created);
      }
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
  const plusBtn = findPlusButton(app.host);

  // 1. Half-command ended with Enter -> server gets zero bytes.
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  typeText("echo ");
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-c-1 focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-c-1"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });

  typeText("pause400 one two three");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "", "half-command across + creation must never be sent");

  // 2. Half-command abandoned without Enter, then 1 s pause -> next command delivered whole.
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  typeText("echo ");
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-c-2 focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-c-2"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });

  typeText("abandoned");
  await flush(10);
  assert.equal(sockets[1]!.inputText(), "", "continuation without Enter stays suppressed");

  clock.advance(PARTIAL_COMMAND_IDLE_MS);
  typeText("echo whole");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[1]!.inputText(), "echo whole\r", "command after 1 s pause goes through whole");
});

test("split pane + new: typing before POST resolves drops the rest of that command; pausing 1 s lets the next command through whole", async (t) => {
  const clock = useClockOffset(t);
  let createCalls = 0;
  let releaseCreate: (() => void) | null = null;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];
  const sockets: FakeTerminalSocket[] = [];

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        createCalls += 1;
        const n = createCalls;
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        const created = makeTerminalInfo(`term-split-${n}`, `split ${n}`);
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => {
      const ws = new FakeTerminalSocket(true);
      sockets.push(ws);
      return ws;
    },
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

  function SplitHarness() {
    const [content, setContent] = React.useState<PaneContent>({ kind: "picker" });
    return (
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>
          <PaneVisibilityProvider visible>
            <PaneLeafContent content={content} onChange={setContent} onClose={() => undefined} />
          </PaneVisibilityProvider>
        </MachineProvider>
      </QueryClientProvider>
    );
  }

  await act(async () => {
    root.render(<SplitHarness />);
    await flush(30);
  });

  const openTerminalPickerAndClickNew = async () => {
    const terminalChoice = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      (b.textContent ?? "").includes("Terminal"),
    )!;
    await act(async () => {
      click(terminalChoice);
      await flush(30);
    });
    const newBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      (b.textContent ?? "").includes("new"),
    )!;
    await act(async () => {
      click(newBtn);
      await flush(15);
    });
  };

  // 1. Half-command ended with Enter -> 0 bytes sent.
  await openTerminalPickerAndClickNew();
  typeText("echo ");
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-split-1 focused", () => {
    const ta = host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-split-1"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("split second half");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "", "split-pane half-command must never be sent");

  // Switch back to picker and test the 1 s idle pause path.
  const switchBtn = host.querySelector<HTMLButtonElement>('button[aria-label="change content"]')!;
  await act(async () => {
    click(switchBtn);
    await flush(30);
  });

  await openTerminalPickerAndClickNew();
  typeText("echo ");
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-split-2 focused", () => {
    const ta = host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-split-2"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("tail");
  await flush(10);
  assert.equal(sockets[1]!.inputText(), "");

  clock.advance(PARTIAL_COMMAND_IDLE_MS);
  typeText("ls");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[1]!.inputText(), "ls\r", "split-pane command after 1 s pause goes through whole");
});

test("completing a command with Enter or Ctrl-C during creation lets the next command after mount go through whole", async (t) => {
  let createCalls = 0;
  let releaseCreate: (() => void) | null = null;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];
  const sockets: FakeTerminalSocket[] = [];

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        createCalls += 1;
        const n = createCalls;
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        const created = makeTerminalInfo(`term-done-${n}`, `done ${n}`);
        list.unshift(created);
        return Response.json(created);
      }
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
  const plusBtn = findPlusButton(app.host);

  // Case 1: complete line ended with Enter before mount.
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  typeText("echo dropped");
  dispatchKey("Enter");
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-done-1 focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-done-1"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("echo after enter");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "echo after enter\r");

  // Case 2: line cancelled with Ctrl-C before mount.
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  typeText("rm -rf /tmp");
  dispatchKey("c", { ctrlKey: true });
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-done-2 focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-done-2"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("echo after ctrlc");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[1]!.inputText(), "echo after ctrlc\r");
});

test("no keys (or only modifiers and shortcuts) during creation delivers immediate post-mount typing whole without losing a key", async (t) => {
  let createCalls = 0;
  let releaseCreate: (() => void) | null = null;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];
  const sockets: FakeTerminalSocket[] = [];

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        createCalls += 1;
        const n = createCalls;
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        const created = makeTerminalInfo(`term-clean-${n}`, `clean ${n}`);
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => {
      // Hold first frame manually to verify early-input buffering still delivers every key.
      const ws = new FakeTerminalSocket(false);
      sockets.push(ws);
      return ws;
    },
  };

  const app = await mountTerminalsApp(t, { transport });
  const plusBtn = findPlusButton(app.host);

  // Case 1: zero keys during creation.
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-clean-1 focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-clean-1"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("echo zero loss");
  dispatchKey("Enter");
  await act(async () => {
    sockets[0]!.open();
    sockets[0]!.frame("$ ");
    await flush(20);
  });
  assert.equal(sockets[0]!.inputText(), "echo zero loss\r");

  // Case 2: standalone modifiers and shortcuts during creation (and verify events are never defaultPrevented).
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  const shortcutSeen: string[] = [];
  const onShortcut = (e: KeyboardEvent) => {
    if (e.metaKey && e.key === "k") shortcutSeen.push("meta+k");
  };
  window.addEventListener("keydown", onShortcut);
  t.after(() => window.removeEventListener("keydown", onShortcut));

  const eShift = dispatchKey("Shift");
  const eCtrl = dispatchKey("Control");
  const eMeta = dispatchKey("Meta");
  const eShortcut = dispatchKey("k", { metaKey: true });
  const eCtrlShortcut = dispatchKey("d", { ctrlKey: true, shiftKey: true });
  assert.equal(eShift.defaultPrevented, false);
  assert.equal(eCtrl.defaultPrevented, false);
  assert.equal(eMeta.defaultPrevented, false);
  assert.equal(eShortcut.defaultPrevented, false);
  assert.equal(eCtrlShortcut.defaultPrevented, false);
  assert.deepEqual(shortcutSeen, ["meta+k"]);

  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-clean-2 focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-clean-2"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("echo modifiers ok");
  dispatchKey("Enter");
  await act(async () => {
    sockets[1]!.open();
    sockets[1]!.frame("$ ");
    await flush(20);
  });
  assert.equal(sockets[1]!.inputText(), "echo modifiers ok\r");
});

test("failed creation, page leave, device switch, and typing in another input void the pre-mount record and never affect later terminals", async (t) => {
  let failNext = false;
  let holdNext = false;
  let releaseCreate: (() => void) | null = null;
  let seq = 0;
  const listA: ReturnType<typeof makeTerminalInfo>[] = [];
  const listB: ReturnType<typeof makeTerminalInfo>[] = [];
  const socketsA: FakeTerminalSocket[] = [];
  const socketsB: FakeTerminalSocket[] = [];

  const makeTransport = (list: ReturnType<typeof makeTerminalInfo>[], sockets: FakeTerminalSocket[]): Transport => ({
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        if (holdNext) {
          holdNext = false;
          await new Promise<void>((resolve) => {
            releaseCreate = resolve;
          });
        }
        if (failNext) {
          failNext = false;
          return Response.json({ error: "boom" }, { status: 500 });
        }
        const created = makeTerminalInfo(`term-v-${++seq}`, `shell ${seq}`);
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => {
      const ws = new FakeTerminalSocket(true);
      sockets.push(ws);
      return ws;
    },
  });

  const transportA = makeTransport(listA, socketsA);
  const transportB = makeTransport(listB, socketsB);
  const machineB = "remote-b" as MachineKey;
  harness.registry.openMachine(machineB, transportB, {
    info: constantStore({
      key: machineB,
      name: "remote-b",
      state: "online" as const,
      since: 0,
      lastError: null,
      hasCopy: false,
      asOf: null,
      stale: false,
    }),
    ensureLive: () => undefined,
    dispose: () => undefined,
  });

  const app = await mountTerminalsApp(t, { transport: transportA });
  const plusBtn = findPlusButton(app.host);

  // 1. Creation fails after user typed on page -> next create works cleanly.
  holdNext = true;
  failNext = true;
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  typeText("echo fail");
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("create error shown", () => (app.host.textContent ?? "").includes("boom"));

  await act(async () => {
    click(plusBtn);
    await flush(60);
  });
  await until("term-v-1 focused after prior failure", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-v-1"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("echo after fail");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(socketsA.at(-1)!.inputText(), "echo after fail\r");

  // 2. Focusing another input while creation is pending voids the record and prevents auto-focus;
  //    once the user clicks into the terminal themselves, typing works cleanly.
  const otherInput = document.body.appendChild(document.createElement("input"));
  t.after(() => otherInput.remove());
  holdNext = true;
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  typeText("echo ");
  otherInput.focus();
  typeText("search text");
  otherInput.blur();
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-v-2 mounted after other input", () =>
    Boolean(app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-v-2"] .xterm-helper-textarea')),
  );
  const taV2 = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-v-2"] .xterm-helper-textarea')!;
  assert.notEqual(document.activeElement, taV2, "voided pre-mount tracker must not auto-focus the new terminal");
  taV2.focus();
  typeText("echo after input");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(socketsA.at(-1)!.inputText(), "echo after input\r");

  // 3. Device switch while creation is pending voids the record.
  holdNext = true;
  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  typeText("echo old device");
  await app.renderTree({ machine: machineB });
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });

  const plusB = findPlusButton(app.host);
  await act(async () => {
    click(plusB);
    await flush(60);
  });
  await until("machine B terminal focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-visible="true"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("echo new device");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(socketsB.at(-1)!.inputText(), "echo new device\r");

  // 4. Leaving / hiding page while creation is pending voids the record.
  await app.renderTree({ machine: LOCAL });
  holdNext = true;
  await act(async () => {
    click(findPlusButton(app.host));
    await flush(15);
  });
  typeText("echo hidden");
  await app.renderTree({ visible: false });
  releaseCreate?.();
  releaseCreate = null;
  await flush(40);
  await app.renderTree({ visible: true });

  await act(async () => {
    click(findPlusButton(app.host));
    await flush(60);
  });
  await until("terminal focused after returning to page", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-visible="true"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("echo returned");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(socketsA.at(-1)!.inputText(), "echo returned\r");
});

test("touch and mobile viewports skip auto-focus and pre-mount suppression", async (t) => {
  const restoreCoarse = setMatchMedia((q) => q.includes("pointer: coarse"));
  t.after(restoreCoarse);

  let releaseCreate: (() => void) | null = null;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];
  const sockets: FakeTerminalSocket[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        const created = makeTerminalInfo("term-touch", "touch-shell");
        list.unshift(created);
        return Response.json(created);
      }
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
  const plusBtn = findPlusButton(app.host);

  await act(async () => {
    click(plusBtn);
    await flush(15);
  });
  typeText("echo ");
  await act(async () => {
    releaseCreate?.();
    await flush(60);
  });
  await until("touch terminal mounted", () =>
    Boolean(app.host.querySelector('[data-terminal-pane="term-touch"] .xterm-helper-textarea')),
  );
  const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-touch"] .xterm-helper-textarea')!;
  assert.notEqual(document.activeElement, ta, "touch device must not auto-focus");

  // Manual tap/focus into the terminal immediately accepts typing without pre-mount suppression.
  ta.focus();
  typeText("echo touch ok");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "echo touch ok\r");
});

test("pausing 1 s before mount completes still suppresses immediate post-attach tail until Enter or 1 s after attach", async (t) => {
  const clock = useClockOffset(t);
  let releaseCreate: (() => void) | null = null;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];
  const sockets: FakeTerminalSocket[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        const created = makeTerminalInfo("term-idle-pre", "idle-shell");
        list.unshift(created);
        return Response.json(created);
      }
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
  await act(async () => {
    click(findPlusButton(app.host));
    await flush(15);
  });

  // Type unfinished prefix, then pause 1 s before POST even resolves.
  typeText("echo stale");
  clock.advance(PARTIAL_COMMAND_IDLE_MS);

  await act(async () => {
    releaseCreate?.();
    await flush(60);
  });
  await until("idle-pre terminal focused", () => {
    const ta = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-idle-pre"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });

  // Immediately continuing after attach must still drop the tail (1 s counts from attach, not pre-mount).
  typeText(" tail");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "");

  // Next command after Enter goes through whole.
  typeText("echo fresh");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "echo fresh\r");
});

test("returning to an existing terminal, focusing another input, or selecting another row while + is pending prevents the new terminal from stealing focus", async (t) => {
  let holdNext = false;
  let releaseCreate: (() => void) | null = null;
  let seq = 0;
  const list = [makeTerminalInfo("term-old", "old"), makeTerminalInfo("term-other", "other")];
  const socketsById = new Map<string, FakeTerminalSocket>();
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        if (holdNext) {
          holdNext = false;
          await new Promise<void>((resolve) => {
            releaseCreate = resolve;
          });
        }
        const created = makeTerminalInfo(`term-m1-${++seq}`, `new ${seq}`);
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: (url) => {
      const ws = new FakeTerminalSocket(true);
      socketsById.set(url.split("/")[3]!, ws);
      return ws;
    },
  };

  const app = await mountTerminalsApp(t, { transport });
  await until("existing rows rendered", () => Boolean(app.host.querySelector('[data-terminal-row="term-old"]')));

  // 1. Click back into existing terminal A while + is pending; simulate real browser blurring hidden pane on switch.
  await act(async () => {
    click(app.host.querySelector('[data-terminal-row="term-old"]')!);
    await flush(60);
  });
  holdNext = true;
  await act(async () => {
    click(findPlusButton(app.host));
    await flush(15);
  });
  app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-old"] textarea')!.focus();
  typeText("echo hel");

  const blurHidden = new window.MutationObserver(() => {
    const active = document.activeElement as HTMLElement | null;
    if (active?.closest('[data-visible="false"]')) active.blur();
  });
  blurHidden.observe(document.body, { subtree: true, attributes: true, childList: true });
  t.after(() => blurHidden.disconnect());

  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(80);
  });
  typeText("lo");
  dispatchKey("Enter");
  await flush(20);
  blurHidden.disconnect();

  const newTa1 = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-m1-1"] textarea')!;
  assert.notEqual(document.activeElement, newTa1, "new terminal must not steal focus after user returned to old terminal");
  assert.equal(socketsById.get("term-old")!.inputText(), "echo hel");
  assert.equal(socketsById.get("term-m1-1")!.inputText(), "", "half-command tail must never run in the new terminal");

  // 2. Focus another input, blur back to body, and type on page root while + is pending -> new terminal must not steal focus.
  const searchInput = document.body.appendChild(document.createElement("input"));
  t.after(() => searchInput.remove());
  holdNext = true;
  await act(async () => {
    click(findPlusButton(app.host));
    await flush(15);
  });
  searchInput.focus();
  searchInput.blur();
  typeText("echo hel");
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(80);
  });
  typeText("lo");
  dispatchKey("Enter");
  await flush(20);
  const newTa2 = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-m1-2"] textarea')!;
  assert.notEqual(document.activeElement, newTa2, "new terminal must not auto-focus after focus visited another input");
  assert.equal(socketsById.get("term-m1-2")!.inputText(), "");

  // 3. Selecting another terminal row while + is pending voids auto-focus for the later-arriving new terminal.
  holdNext = true;
  await act(async () => {
    click(findPlusButton(app.host));
    await flush(15);
  });
  await act(async () => {
    click(app.host.querySelector('[data-terminal-row="term-other"]')!);
    await flush(60);
  });
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(80);
  });
  const newTa3 = app.host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-m1-3"] textarea')!;
  assert.notEqual(document.activeElement, newTa3, "new terminal must not steal focus after user picked another row");
});

test("re-selecting a mounted mid-line terminal with keys typed in the switch gap does not splice commands after Enter", async (t) => {
  const list = [makeTerminalInfo("term-ka-a", "ka-a"), makeTerminalInfo("term-ka-b", "ka-b")];
  const socketsById = new Map<string, FakeTerminalSocket>();
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: (url) => {
      const ws = new FakeTerminalSocket(true);
      socketsById.set(url.split("/")[3]!, ws);
      return ws;
    },
  };

  const app = await mountTerminalsApp(t, { transport });
  await until("rows rendered", () => Boolean(app.host.querySelector('[data-terminal-row="term-ka-a"]')));

  await act(async () => {
    click(app.host.querySelector('[data-terminal-row="term-ka-a"]')!);
    await flush(60);
  });
  typeText("echo hel");
  assert.equal(socketsById.get("term-ka-a")!.inputText(), "echo hel");

  await act(async () => {
    click(app.host.querySelector('[data-terminal-row="term-ka-b"]')!);
    await flush(60);
  });

  // Click back to terminal A and drop a key on body during the render gap before A focuses.
  await act(async () => {
    click(app.host.querySelector('[data-terminal-row="term-ka-a"]')!);
    typeText("x");
    await flush(60);
  });
  typeText("y");
  dispatchKey("Enter");
  typeText("ls");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(
    socketsById.get("term-ka-a")!.inputText(),
    "echo hel",
    "Enter must not clear residual-line suppression and splice ls onto echo hel",
  );
});

test("split pane failed create and backing out of picker void the pre-mount record and prevent late auto-focus", async (t) => {
  let failNext = false;
  let releaseCreate: (() => void) | null = null;
  let seq = 0;
  const list: ReturnType<typeof makeTerminalInfo>[] = [];
  const sockets: FakeTerminalSocket[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/terminals" && request.method === "GET") return Response.json({ terminals: list });
      if (url.pathname === "/api/terminals" && request.method === "POST") {
        await new Promise<void>((resolve) => {
          releaseCreate = resolve;
        });
        if (failNext) {
          failNext = false;
          return Response.json({ error: "split boom" }, { status: 500 });
        }
        const created = makeTerminalInfo(`term-sp-v-${++seq}`, `sp ${seq}`);
        list.unshift(created);
        return Response.json(created);
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: () => {
      const ws = new FakeTerminalSocket(true);
      sockets.push(ws);
      return ws;
    },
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

  function SplitHarness() {
    const [content, setContent] = React.useState<PaneContent>({ kind: "picker" });
    return (
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={LOCAL}>
          <PaneVisibilityProvider visible>
            <PaneLeafContent content={content} onChange={setContent} onClose={() => undefined} />
          </PaneVisibilityProvider>
        </MachineProvider>
      </QueryClientProvider>
    );
  }

  await act(async () => {
    root.render(<SplitHarness />);
    await flush(30);
  });

  const terminalChoice = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("Terminal"),
  )!;
  await act(async () => {
    click(terminalChoice);
    await flush(30);
  });

  // 1. Failed create after typing on page -> later create works cleanly.
  failNext = true;
  const newBtn = () =>
    [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) => (b.textContent ?? "").includes("new"))!;
  await act(async () => {
    click(newBtn());
    await flush(15);
  });
  typeText("echo doomed");
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("split create error shown", () => (host.textContent ?? "").includes("split boom"));

  await act(async () => {
    click(newBtn());
    await flush(15);
  });
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(60);
  });
  await until("term-sp-v-1 focused", () => {
    const ta = host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-sp-v-1"] .xterm-helper-textarea');
    return Boolean(ta && document.activeElement === ta);
  });
  typeText("echo split recovered");
  dispatchKey("Enter");
  await flush(20);
  assert.equal(sockets[0]!.inputText(), "echo split recovered\r");

  // 2. Clicking Back in the split-pane terminal picker while + new is pending voids auto-focus when POST later resolves.
  const switchBtn = host.querySelector<HTMLButtonElement>('button[aria-label="change content"]')!;
  await act(async () => {
    click(switchBtn);
    await flush(30);
  });
  const termChoice2 = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    (b.textContent ?? "").includes("Terminal"),
  )!;
  await act(async () => {
    click(termChoice2);
    await flush(30);
  });
  await act(async () => {
    click(newBtn());
    await flush(15);
  });
  typeText("echo backed out");
  // Click the Back button in PickerShell header (the first button in the picker header).
  const backBtn = host.querySelector<HTMLButtonElement>("div.rounded-md header button")!;
  await act(async () => {
    click(backBtn);
    await flush(30);
  });
  await act(async () => {
    releaseCreate?.();
    releaseCreate = null;
    await flush(80);
  });
  await until("term-sp-v-2 mounted after backing out", () =>
    Boolean(host.querySelector('[data-terminal-pane="term-sp-v-2"] .xterm-helper-textarea')),
  );
  const taSp2 = host.querySelector<HTMLTextAreaElement>('[data-terminal-pane="term-sp-v-2"] .xterm-helper-textarea')!;
  assert.notEqual(document.activeElement, taSp2, "backing out of picker must prevent late created terminal from stealing focus");
});
