// Split divider and sidebar panel drag-resize cleanup when a drag is
// interrupted by pointercancel / lostpointercapture or when the component
// unmounts mid-drag.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { bootLiveTest, noopSocket } from "./live-harness.js";

const { container, createRoot, MachineProvider, LOCAL, registry, openLocalMachine } = await bootLiveTest({
  act: true,
  localStorage: true,
  resizeObserver: true,
});

const { PaneTreeView } = await import("../src/app/pane-tree-view.js");
const { Panel } = await import("../src/components/panel.js");
const { safeLocalStorage } = await import("../src/lib/storage.js");
const { GlobalFeedContext, createGlobalFeedStore } = await import("../src/app/global-feed.js");
type PaneTreeApi = import("../src/app/pane-tree.js").PaneTreeApi;

function installManualRaf() {
  let nextId = 1;
  const callbacks = new Map<number, FrameRequestCallback>();
  const origRaf = window.requestAnimationFrame;
  const origCancel = window.cancelAnimationFrame;
  const raf = (cb: FrameRequestCallback) => {
    const id = nextId++;
    callbacks.set(id, cb);
    return id;
  };
  const cancel = (id: number) => {
    callbacks.delete(id);
  };
  window.requestAnimationFrame = raf;
  window.cancelAnimationFrame = cancel;
  globalThis.requestAnimationFrame = raf;
  globalThis.cancelAnimationFrame = cancel;
  return {
    pending: () => callbacks.size,
    flush: () => {
      const entries = [...callbacks.entries()];
      callbacks.clear();
      for (const [, cb] of entries) cb(performance.now());
    },
    restore: () => {
      window.requestAnimationFrame = origRaf;
      window.cancelAnimationFrame = origCancel;
      globalThis.requestAnimationFrame = origRaf;
      globalThis.cancelAnimationFrame = origCancel;
    },
  };
}

function pointerEvent(type: string, clientX: number) {
  const ev = new MouseEvent(type, { bubbles: true, cancelable: true, clientX });
  Object.defineProperty(ev, "pointerId", { configurable: true, value: 1 });
  return ev;
}

function makeSplitApi(onResize: (splitId: string, ratio: number) => void): PaneTreeApi {
  return {
    root: {
      type: "split",
      id: "split-1",
      direction: "row",
      ratio: 0.5,
      children: [
        { type: "leaf", id: "left", content: { kind: "picker" } },
        { type: "leaf", id: "right", content: { kind: "picker" } },
      ],
    },
    hasSplit: true,
    focusedId: "left",
    setFocused() {},
    splitFocused() {},
    closePane() {},
    setPaneContent() {},
    resizeSplit: onResize,
  };
}

async function mountSplit(onResize: (splitId: string, ratio: number) => void) {
  openLocalMachine({
    fetch: async () => Response.json({}),
    socketUrl: async (p) => `ws://device.test${p}`,
    openSocket: () => noopSocket(),
  });
  const feed = createGlobalFeedStore();
  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  const api = makeSplitApi(onResize);

  await React.act(async () => {
    root.render(
      React.createElement(
        MachineProvider,
        { machine: LOCAL },
        React.createElement(
          GlobalFeedContext.Provider,
          { value: feed },
          React.createElement(PaneTreeView, {
            api,
            renderLeaf: (leaf) => React.createElement("div", null, leaf.id),
          }),
        ),
      ),
    );
  });

  const divider = host.querySelector<HTMLDivElement>(".cursor-col-resize")!;
  assert.ok(divider, "SplitDivider renders");
  divider.parentElement!.getBoundingClientRect = () =>
    ({ left: 0, top: 0, width: 1000, height: 600, right: 1000, bottom: 600, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;
  divider.setPointerCapture = () => undefined;

  return {
    divider,
    async unmount() {
      await React.act(async () => root.unmount());
      host.remove();
    },
  };
}

for (const interruptEvent of ["pointercancel", "lostpointercapture"] as const) {
  test(`SplitDivider finishes drag on ${interruptEvent} so later pointermove does not resize`, async (t) => {
    const raf = installManualRaf();
    t.after(() => raf.restore());
    const resizes: Array<[string, number]> = [];
    const view = await mountSplit((id, ratio) => resizes.push([id, ratio]));
    t.after(() => view.unmount());

    view.divider.dispatchEvent(pointerEvent("pointerdown", 500));
    view.divider.dispatchEvent(pointerEvent("pointermove", 600));
    raf.flush();
    assert.deepEqual(resizes, [["split-1", 0.6]]);

    view.divider.dispatchEvent(pointerEvent(interruptEvent, 600));
    const afterInterrupt = resizes.length;

    // Hovering across the divider without holding the button must not keep dragging.
    view.divider.dispatchEvent(pointerEvent("pointermove", 800));
    raf.flush();
    assert.equal(resizes.length, afterInterrupt, `pointermove after ${interruptEvent} must not trigger resize`);
  });
}

test("SplitDivider cancels pending rAF and detaches listeners on unmount mid-drag", async (t) => {
  const raf = installManualRaf();
  t.after(() => raf.restore());
  const resizes: Array<[string, number]> = [];
  const view = await mountSplit((id, ratio) => resizes.push([id, ratio]));

  const divider = view.divider;
  divider.dispatchEvent(pointerEvent("pointerdown", 500));
  divider.dispatchEvent(pointerEvent("pointermove", 700));
  assert.equal(raf.pending(), 1, "resize rAF is pending before unmount");

  await view.unmount();
  assert.equal(raf.pending(), 0, "unmount cancels pending resize rAF");
  raf.flush();
  assert.deepEqual(resizes, [], "unmount must not flush stale resize");

  divider.dispatchEvent(pointerEvent("pointermove", 850));
  raf.flush();
  assert.deepEqual(resizes, [], "pointermove on unmounted divider must not call onResize");
});

async function mountPanel() {
  safeLocalStorage()?.clear();
  const host = document.createElement("div");
  container.appendChild(host);
  const root = createRoot(host);
  await React.act(async () => {
    root.render(React.createElement(Panel, { collapseKey: "sessions" }, React.createElement("div", null, "list")));
  });
  const aside = host.querySelector<HTMLElement>("aside")!;
  const grip = host.querySelector<HTMLDivElement>('[title="drag to resize"]')!;
  assert.ok(aside && grip, "Panel and resize grip render");
  grip.setPointerCapture = () => undefined;
  return {
    aside,
    grip,
    width: () => aside.style.getPropertyValue("--panel-w"),
    async unmount() {
      await React.act(async () => root.unmount());
      host.remove();
    },
  };
}

for (const interruptEvent of ["pointercancel", "lostpointercapture"] as const) {
  test(`Panel finishes resize on ${interruptEvent} so later pointermove does not change width`, async (t) => {
    const raf = installManualRaf();
    t.after(() => raf.restore());
    const panel = await mountPanel();
    t.after(() => panel.unmount());

    assert.equal(panel.width(), "304px");
    await React.act(async () => {
      panel.grip.dispatchEvent(pointerEvent("pointerdown", 304));
      panel.grip.dispatchEvent(pointerEvent("pointermove", 360));
      raf.flush();
    });
    assert.equal(panel.width(), "360px");

    await React.act(async () => {
      panel.grip.dispatchEvent(pointerEvent(interruptEvent, 360));
    });

    await React.act(async () => {
      panel.grip.dispatchEvent(pointerEvent("pointermove", 500));
      raf.flush();
    });
    assert.equal(panel.width(), "360px", `pointermove after ${interruptEvent} must not keep resizing panel`);
  });
}

test("Panel detaches drag listeners and cancels rAF when unmounted mid-drag", async (t) => {
  const raf = installManualRaf();
  t.after(() => raf.restore());
  const panel = await mountPanel();

  const grip = panel.grip;
  grip.dispatchEvent(pointerEvent("pointerdown", 304));
  grip.dispatchEvent(pointerEvent("pointermove", 400));
  assert.equal(raf.pending(), 1);

  await panel.unmount();
  assert.equal(raf.pending(), 0, "unmount cancels pending rAF");

  // Even when no rAF was pending at unmount, pointermove after unmount must not
  // fire a leaked listener and schedule a new rAF.
  const panel2 = await mountPanel();
  const grip2 = panel2.grip;
  await React.act(async () => {
    grip2.dispatchEvent(pointerEvent("pointerdown", 304));
    grip2.dispatchEvent(pointerEvent("pointermove", 380));
    raf.flush();
  });
  assert.equal(raf.pending(), 0);
  await panel2.unmount();

  grip2.dispatchEvent(pointerEvent("pointermove", 450));
  assert.equal(raf.pending(), 0, "unmount removes pointermove listener from grip");
});
