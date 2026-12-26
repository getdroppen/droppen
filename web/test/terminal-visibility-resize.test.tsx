// Terminal visibility & PTY resize behavior across screens:
// hidden instances never push their size (including on websocket open), and
// becoming visible again re-asserts the pane's grid size even when FitAddon
// sees unchanged dimensions and does not fire `onResize`.
import * as React from "react";
import assert from "node:assert/strict";
import { register } from "node:module";
import test, { type TestContext } from "node:test";
import { bootLiveTest } from "./live-harness.js";
import type { SocketLike } from "../src/lib/transport/types.js";

// Fake `@xterm/xterm` + `@xterm/addon-fit` kit so `XtermPane` runs in jsdom
// with controllable proposed dimensions and realistic `FitAddon.fit()` behavior
// (only firing `onResize` when cols or rows actually change).
const fakeKitState = {
  targetCols: 120,
  targetRows: 40,
  fitCalls: 0,
  lastTerm: null as { emitData(data: string): void } | null,
};
(globalThis as Record<string, unknown>).__fakeXtermKit = fakeKitState;

register(
  `data:text/javascript,${encodeURIComponent(
    `export async function resolve(specifier, context, next) {
      if (specifier.endsWith("/xterm-kit") || specifier.endsWith("/xterm-kit.ts") || specifier.endsWith("/xterm-kit.js") || specifier === "./xterm-kit") {
        return {
          url: "data:text/javascript," + encodeURIComponent(\`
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
                globalThis.__fakeXtermKit.lastTerm = this;
              }
              emitData(data, isUserInput = true) {
                if (isUserInput) {
                  for (const fn of this._userInputListeners) fn();
                }
                for (const fn of this._dataListeners) fn(data);
              }
              loadAddon(addon) { addon.activate?.(this); }
              open(el) { this.element = el; }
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
              }
            }
            export class FitAddon {
              activate(term) { this._term = term; }
              fit() {
                const st = globalThis.__fakeXtermKit;
                st.fitCalls += 1;
                if (this._term) this._term.resize(st.targetCols, st.targetRows);
              }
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

const { container, createRoot, MachineProvider, LOCAL, registry, openLocalMachine } = await bootLiveTest({
  act: true,
  resizeObserver: true,
  visible: true,
});

const { linkTerminal, XtermPane } = await import("../src/features/terminals/xterm-pane.js");
const { PaneVisibilityProvider } = await import("../src/lib/pane-visibility.js");

class FakeSocket implements SocketLike {
  readyState = 0;
  binaryType = "blob";
  sent: string[] = [];
  closed = false;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  send(data: string) {
    this.sent.push(data);
  }
  close() {
    this.closed = true;
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  frame(data: string) {
    this.onmessage?.({ data });
  }
  resizes() {
    return this.sent
      .map((raw) => JSON.parse(raw) as { type: string; cols?: number; rows?: number })
      .filter((msg) => msg.type === "resize");
  }
  keys() {
    return this.sent
      .map((raw) => JSON.parse(raw) as { type: string; data?: string })
      .flatMap((msg) => (msg.type === "input" && typeof msg.data === "string" ? [msg.data] : []));
  }
}

const settle = () => new Promise<void>((done) => setImmediate(done));

test("hidden linkTerminal does not send resize on open or via resize()", async (t: TestContext) => {
  const sockets: FakeSocket[] = [];
  let visible = false;
  const link = linkTerminal({
    id: "term-1",
    transport: () => ({
      socketUrl: async (path: string) => `ws://device.test${path}`,
      openSocket: () => {
        const ws = new FakeSocket();
        sockets.push(ws);
        return ws;
      },
    }),
    screen: {
      cols: 120,
      rows: 40,
      reset() {},
      write() {},
      writeReplay(_data, onDone) {
        onDone?.();
      },
    },
    setLink() {},
    failed() {},
    visible: () => visible,
    stale: () => () => undefined,
  });
  t.after(() => link.dispose());

  await settle();
  const ws = sockets[0]!;
  ws.open();
  ws.frame("$ ");
  assert.deepEqual(ws.resizes(), [], "hidden terminal must not send resize in onopen");

  link.resize(120, 40);
  assert.deepEqual(ws.resizes(), [], "hidden terminal must not send resize via resize()");

  visible = true;
  link.resize(120, 40);
  assert.deepEqual(ws.resizes(), [{ type: "resize", cols: 120, rows: 40 }], "visible terminal sends resize");
});

test("XtermPane re-asserts its cols/rows when returning to view even if dimensions did not change", async (t) => {
  fakeKitState.targetCols = 120;
  fakeKitState.targetRows = 40;
  fakeKitState.fitCalls = 0;

  const sockets: FakeSocket[] = [];
  openLocalMachine({
    fetch: async () => Response.json({}),
    socketUrl: async (path: string) => `ws://device.test${path}`,
    openSocket: () => {
      const ws = new FakeSocket();
      sockets.push(ws);
      return ws;
    },
  });

  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  t.after(async () => {
    await React.act(async () => root.unmount());
    host.remove();
  });

  const render = async (visible: boolean) => {
    await React.act(async () => {
      root.render(
        React.createElement(
          MachineProvider,
          { machine: LOCAL },
          React.createElement(XtermPane, { id: "term-shared", visible }),
        ),
      );
    });
    // Allow LazyChunk's dynamic import and effects to flush.
    await React.act(async () => {
      await new Promise((r) => setTimeout(r, 30));
    });
  };

  // Screen A mounts visible at 120x40.
  await render(true);
  assert.equal(sockets.length, 1);
  const ws = sockets[0]!;
  await React.act(async () => {
    ws.open();
    ws.frame("$ ");
  });
  assert.deepEqual(ws.resizes(), [{ type: "resize", cols: 120, rows: 40 }]);

  // Switch away to Screen B (which resizes the shared PTY to 70x40 on the server).
  ws.sent.length = 0;
  await render(false);
  assert.deepEqual(ws.resizes(), [], "hiding pane must not send resize");

  // Switch back to Screen A: its local xterm is still 120x40, so fit() is a no-op
  // for onResize, yet the pane must actively re-sync 120x40 to the PTY.
  await render(true);
  assert.deepEqual(
    ws.resizes(),
    [{ type: "resize", cols: 120, rows: 40 }],
    "returning to view must re-send current cols/rows even when fit() sees no local change",
  );

  // Switch away, resize viewport while hidden (to 95x32), then return:
  // fit() changes cols/rows and fires onResize — resize should be sent once, not duplicated.
  ws.sent.length = 0;
  await render(false);
  fakeKitState.targetCols = 95;
  fakeKitState.targetRows = 32;
  await render(true);
  assert.deepEqual(
    ws.resizes(),
    [{ type: "resize", cols: 95, rows: 32 }],
    "returning to view after a real resize sends the new dimensions once",
  );
});

test("XtermPane discards buffered early keys when hidden, moved to another screen, or switched to another terminal", async (t) => {
  const sockets: FakeSocket[] = [];
  openLocalMachine({
    fetch: async () => Response.json({}),
    socketUrl: async (path: string) => `ws://device.test${path}`,
    openSocket: () => {
      const ws = new FakeSocket();
      sockets.push(ws);
      return ws;
    },
  });

  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  t.after(async () => {
    await React.act(async () => root.unmount());
    host.remove();
  });

  const renderPane = async (id: string, visible: boolean, treeVisible = true) => {
    await React.act(async () => {
      root.render(
        React.createElement(
          MachineProvider,
          { machine: LOCAL },
          React.createElement(
            PaneVisibilityProvider,
            { visible: treeVisible },
            React.createElement(XtermPane, { id, visible }),
          ),
        ),
      );
    });
    await React.act(async () => {
      await new Promise((r) => setTimeout(r, 30));
    });
  };

  // 1. Keep-alive hide (`visible` flips false before first frame) discards keys already typed.
  await renderPane("term-hide", true);
  const wsHide = sockets.at(-1)!;
  wsHide.open();
  fakeKitState.lastTerm!.emitData("echo hide");
  fakeKitState.lastTerm!.emitData("\r");
  await renderPane("term-hide", false);
  await React.act(async () => wsHide.frame("$ "));
  assert.deepEqual(wsHide.keys(), [], "hiding XtermPane before first frame discards early keys");

  // 2. Mounted hidden (or hidden with nothing typed) then shown before first frame still buffers fresh input.
  await renderPane("term-resumed-vis", false);
  const wsResumedVis = sockets.at(-1)!;
  wsResumedVis.open();
  await renderPane("term-resumed-vis", true);
  fakeKitState.lastTerm!.emitData("echo after-show");
  fakeKitState.lastTerm!.emitData("\r");
  await React.act(async () => wsResumedVis.frame("$ "));
  assert.deepEqual(wsResumedVis.keys(), ["echo after-show\r"], "showing a pane during its initial dial re-opens buffering");

  // 3. Switching to another terminal (`id` changes before first frame).
  await renderPane("term-a", true);
  const wsA = sockets.at(-1)!;
  wsA.open();
  fakeKitState.lastTerm!.emitData("echo switch-a");
  fakeKitState.lastTerm!.emitData("\r");
  await renderPane("term-b", true);
  await React.act(async () => wsA.frame("$ "));
  assert.deepEqual(wsA.keys(), [], "switching terminal id discards early keys on the old socket");

  // 4. Covering screen hides the pane tree (`PaneVisibilityProvider visible={false}`) and showing again re-opens buffering.
  const wsB = sockets.at(-1)!;
  wsB.open();
  fakeKitState.lastTerm!.emitData("echo cover-screen");
  fakeKitState.lastTerm!.emitData("\r");
  await renderPane("term-b", true, false);
  await React.act(async () => wsB.frame("$ "));
  assert.deepEqual(wsB.keys(), [], "hiding the pane tree before first frame discards early keys");

  await renderPane("term-tree-reopen", true, false);
  const wsTreeReopen = sockets.at(-1)!;
  wsTreeReopen.open();
  await renderPane("term-tree-reopen", true, true);
  fakeKitState.lastTerm!.emitData("echo tree-reopen");
  fakeKitState.lastTerm!.emitData("\r");
  await React.act(async () => wsTreeReopen.frame("$ "));
  assert.deepEqual(wsTreeReopen.keys(), ["echo tree-reopen\r"], "re-showing the pane tree during initial dial re-opens buffering");
});
