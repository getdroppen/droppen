import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window: win, document: doc, container } = installJsdom();

// Mutable matchMedia stub so tests can toggle mobile (< 768px) vs desktop (>= 768px).
let mobileMatches = false;
win.matchMedia = ((query: string) => ({
  matches: mobileMatches && query === "(max-width: 767px)",
  media: query,
  onchange: null,
  addEventListener: () => undefined,
  removeEventListener: () => undefined,
  addListener: () => undefined,
  removeListener: () => undefined,
  dispatchEvent: () => false,
})) as unknown as Window["matchMedia"];

const React = await import("react");
const { act, useRef } = React;
const { createRoot } = await import("react-dom/client");
const {
  BOTTOM_CHROME_SELECTOR,
  computeFloatingBottomStyle,
  measureBottomChrome,
  useMobileFloatingBottom,
  useObserveFloatingToast,
} = await import("../src/lib/floating-bottom.js");
const { useKeyboardFocusMode } = await import("../src/lib/keyboard-focus.js");

function setViewportHeight(vh: number): void {
  Object.defineProperty(win, "innerHeight", { configurable: true, writable: true, value: vh });
}

function stubRect(el: Element, rect: { top: number; bottom: number; left?: number; right?: number; width?: number; height?: number }): void {
  const left = rect.left ?? 0;
  const width = rect.width ?? 390;
  const height = rect.height ?? rect.bottom - rect.top;
  const right = rect.right ?? left + width;
  el.getBoundingClientRect = () =>
    ({
      top: rect.top,
      bottom: rect.bottom,
      left,
      right,
      width,
      height,
      x: left,
      y: rect.top,
      toJSON: () => ({}),
    }) as DOMRect;
}

class FakeVisualViewport {
  offsetTop: number;
  height: number;
  readonly listeners = new Map<string, Set<EventListenerOrEventListenerObject>>();
  addCount = 0;
  removeCount = 0;

  constructor(offsetTop: number, height: number) {
    this.offsetTop = offsetTop;
    this.height = height;
  }

  addEventListener(type: string, listener: EventListenerOrEventListenerObject): void {
    this.addCount += 1;
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: EventListenerOrEventListenerObject): void {
    this.removeCount += 1;
    this.listeners.get(type)?.delete(listener);
  }

  listenerCount(type: string): number {
    return this.listeners.get(type)?.size ?? 0;
  }

  emit(type: string): void {
    for (const fn of this.listeners.get(type) ?? []) {
      if (typeof fn === "function") fn(new win.Event(type));
      else fn.handleEvent(new win.Event(type));
    }
  }
}

const origResizeObserver = globalThis.ResizeObserver;
const origMutationObserver = globalThis.MutationObserver;
const origVisualViewportDesc = Object.getOwnPropertyDescriptor(win, "visualViewport");

afterEach(() => {
  mobileMatches = false;
  container.innerHTML = "";
  for (const child of [...doc.body.children]) {
    if (child !== container) child.remove();
  }
  setViewportHeight(844);
  if (origVisualViewportDesc) Object.defineProperty(win, "visualViewport", origVisualViewportDesc);
  else Object.defineProperty(win, "visualViewport", { configurable: true, writable: true, value: undefined });
  globalThis.ResizeObserver = origResizeObserver;
  globalThis.MutationObserver = origMutationObserver;
});

test("desktop widths (>= 768px) never override floating notice positioning", () => {
  for (const width of [768, 1225, 1280, 1440]) {
    const mobile = width < 768;
    const toast = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 220,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 56,
      stackAboveToast: false,
    });
    const downloads = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 220,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 56,
      stackAboveToast: true,
    });
    assert.equal(toast, null, `desktop ${width}px must not override toast bottom`);
    assert.equal(downloads, null, `desktop ${width}px must not override downloads bottom`);
  }
});

test("mobile lifts toast above bottom dock and stacks downloads above toast", () => {
  const toast = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 240,
    visibleTop: 0,
    viewportHeight: 844,
    toastHeight: 52,
    stackAboveToast: false,
  });
  assert.ok(toast);
  assert.equal(toast.bottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 248px)");

  const downloadsWithToast = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 240,
    visibleTop: 0,
    viewportHeight: 844,
    toastHeight: 52,
    stackAboveToast: true,
  });
  assert.ok(downloadsWithToast);
  assert.equal(downloadsWithToast.bottom, "calc(max(calc(12px + env(safe-area-inset-bottom, 0px)), 248px) + 60px)");
  assert.equal(downloadsWithToast.availablePx, 844 - 248 - 60 - 8);

  // When toast dismisses (toastHeight -> 0), downloads fall back to the base clearance.
  const downloadsAlone = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 240,
    visibleTop: 0,
    viewportHeight: 844,
    toastHeight: 0,
    stackAboveToast: true,
  });
  assert.ok(downloadsAlone);
  assert.equal(downloadsAlone.bottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 248px)");
  assert.equal(downloadsAlone.availablePx, 844 - 248 - 8);
});

test("mobile clamps maxHeight cleanly when soft keyboard shrinks viewport", () => {
  const res = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 360,
    visibleTop: 0,
    viewportHeight: 580,
    toastHeight: 68,
    stackAboveToast: true,
  });
  assert.ok(res);
  assert.equal(res.availablePx, 580 - 368 - 76 - 8);
  assert.equal(res.maxHeight, `${580 - 368 - 76 - 8}px`);

  // Under extreme keyboard compression, maxHeight never pushes the box above the top edge.
  const tight = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 406,
    visibleTop: 0,
    viewportHeight: 520,
    toastHeight: 72,
    stackAboveToast: true,
  });
  assert.ok(tight);
  assert.equal(tight.availablePx, 520 - 414 - 80 - 8);
  assert.equal(tight.maxHeight, "18px");
});

test("bottom chrome selector includes full bottom dock wrappers and bars above composer", () => {
  assert.match(BOTTOM_CHROME_SELECTOR, /\.pb-safe/);
  assert.match(BOTTOM_CHROME_SELECTOR, /nav\.pb-safe/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-activity-bar\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-permissions-dock\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-composer-tray\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-composer\]/);
});

test("measureBottomChrome excludes dialogs, full-height wrappers, and hidden chrome while measuring bottom docks", () => {
  setViewportHeight(844);

  // Dialog child should be ignored.
  const dialog = doc.createElement("div");
  dialog.setAttribute("role", "dialog");
  const dialogBar = doc.createElement("div");
  dialogBar.className = "pb-safe";
  stubRect(dialogBar, { top: 400, bottom: 844, height: 444 });
  dialog.appendChild(dialogBar);
  doc.body.appendChild(dialog);

  // Bottom sheet, toast, and transfer descendants should be ignored.
  for (const [attr, val] of [
    ["data-bottom-sheet", ""],
    ["data-testid", "setup-toast"],
    ["data-testid", "blob-transfers"],
  ]) {
    const wrap = doc.createElement("div");
    wrap.setAttribute(attr, val);
    const inner = doc.createElement("div");
    inner.className = "pb-safe";
    stubRect(inner, { top: 500, bottom: 844, height: 344 });
    wrap.appendChild(inner);
    doc.body.appendChild(wrap);
  }

  // Full-viewport wrapper (height >= vh - 48) should be skipped.
  const fullPage = doc.createElement("div");
  fullPage.className = "pb-safe";
  stubRect(fullPage, { top: 0, bottom: 844, height: 844 });
  doc.body.appendChild(fullPage);

  // Hidden element should be skipped.
  const hiddenBar = doc.createElement("div");
  hiddenBar.className = "pb-safe";
  hiddenBar.style.visibility = "hidden";
  stubRect(hiddenBar, { top: 520, bottom: 844, height: 324 });
  doc.body.appendChild(hiddenBar);

  // Zero-height element should be skipped.
  const zeroBar = doc.createElement("div");
  zeroBar.className = "pb-safe";
  stubRect(zeroBar, { top: 844, bottom: 844, height: 0 });
  doc.body.appendChild(zeroBar);

  // Only excluded/hidden/full-height nodes exist so far -> 0 clearance.
  const empty = measureBottomChrome();
  assert.equal(empty.clearance, 0);
  assert.equal(empty.elements.length, 0);

  // Real bottom dock (ActivityBar + Queue + Composer inside div.pb-safe) -> measured cleanly.
  const dock = doc.createElement("div");
  dock.className = "pb-safe";
  dock.setAttribute("data-testid", "real-dock");
  stubRect(dock, { top: 620, bottom: 844, height: 224 });
  doc.body.appendChild(dock);

  const measured = measureBottomChrome();
  assert.equal(measured.clearance, 224);
  assert.equal(measured.elements.length, 1);
  assert.equal(measured.elements[0]?.getAttribute("data-testid"), "real-dock");
});

test("measureBottomChrome incorporates visualViewport offsetTop and keyboardInset", () => {
  setViewportHeight(844);
  const vv = new FakeVisualViewport(24, 500);
  Object.defineProperty(win, "visualViewport", { configurable: true, writable: true, value: vv });

  // keyboardInset = 844 - (24 + 500) = 320; visibleTop = 24.
  const kbOnly = measureBottomChrome();
  assert.equal(kbOnly.visibleTop, 24);
  assert.equal(kbOnly.clearance, 320);
  assert.equal(kbOnly.viewportHeight, 844);

  // A shorter bottom dock (200px) does not reduce clearance below keyboardInset (320px).
  const smallDock = doc.createElement("div");
  smallDock.className = "pb-safe";
  stubRect(smallDock, { top: 644, bottom: 844, height: 200 });
  doc.body.appendChild(smallDock);
  assert.equal(measureBottomChrome().clearance, 320);

  // A taller bottom dock (390px) above keyboardInset lifts clearance to 390px.
  stubRect(smallDock, { top: 454, bottom: 844, height: 390 });
  assert.equal(measureBottomChrome().clearance, 390);
});

test("useMobileFloatingBottom attaches observers/listeners on mobile and pairs every cleanup on unmount", () => {
  mobileMatches = true;
  setViewportHeight(844);

  const dock = doc.createElement("div");
  dock.className = "pb-safe";
  stubRect(dock, { top: 644, bottom: 844, height: 200 });
  doc.body.appendChild(dock);

  const vv = new FakeVisualViewport(12, 540);
  Object.defineProperty(win, "visualViewport", { configurable: true, writable: true, value: vv });

  let roCreated = 0;
  let roActive = 0;
  let roDisconnects = 0;
  globalThis.ResizeObserver = class {
    observeCount = 0;
    constructor() {
      roCreated += 1;
      roActive += 1;
    }
    observe() {
      this.observeCount += 1;
    }
    unobserve() {}
    disconnect() {
      roDisconnects += 1;
      roActive -= 1;
    }
  } as unknown as typeof ResizeObserver;

  let moCreated = 0;
  let moActive = 0;
  let moDisconnects = 0;
  globalThis.MutationObserver = class {
    constructor() {
      moCreated += 1;
      moActive += 1;
    }
    observe() {}
    disconnect() {
      moDisconnects += 1;
      moActive -= 1;
    }
    takeRecords() {
      return [];
    }
  } as unknown as typeof MutationObserver;

  const resizeListeners = new Set<EventListenerOrEventListenerObject>();
  const origAdd = win.addEventListener.bind(win);
  const origRemove = win.removeEventListener.bind(win);
  win.addEventListener = ((type: string, fn: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
    if (type === "resize") resizeListeners.add(fn);
    return origAdd(type, fn, opts);
  }) as typeof win.addEventListener;
  win.removeEventListener = ((type: string, fn: EventListenerOrEventListenerObject, opts?: boolean | EventListenerOptions) => {
    if (type === "resize") resizeListeners.delete(fn);
    return origRemove(type, fn, opts);
  }) as typeof win.removeEventListener;

  let latestBottom = "";
  let latestAvailable = -1;
  function Probe() {
    const style = useMobileFloatingBottom(true);
    latestBottom = style?.bottom ?? "";
    latestAvailable = style?.availablePx ?? -1;
    return null;
  }

  const root = createRoot(container);
  try {
    act(() => {
      root.render(React.createElement(Probe));
    });

    // keyboardInset = 844 - (12 + 540) = 292 > dock 200 => clearance 292 => basePx 300.
    assert.equal(latestBottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 300px)");
    assert.equal(latestAvailable, 844 - 12 - 300 - 8);
    assert.equal(roCreated, 1);
    assert.equal(roActive, 1);
    assert.equal(moCreated, 1);
    assert.equal(moActive, 1);
    assert.equal(resizeListeners.size, 1);
    assert.equal(vv.listenerCount("resize"), 1);
    assert.equal(vv.listenerCount("scroll"), 1);

    act(() => {
      root.unmount();
    });

    assert.equal(roDisconnects, 1);
    assert.equal(roActive, 0);
    assert.equal(moDisconnects, 1);
    assert.equal(moActive, 0);
    assert.equal(resizeListeners.size, 0);
    assert.equal(vv.listenerCount("resize"), 0);
    assert.equal(vv.listenerCount("scroll"), 0);
    assert.equal(vv.addCount, vv.removeCount);
  } finally {
    win.addEventListener = origAdd;
    win.removeEventListener = origRemove;
  }
});

test("desktop (>= 768px) attaches zero observers or listeners for both floating hooks", () => {
  mobileMatches = false;
  setViewportHeight(900);

  const vv = new FakeVisualViewport(0, 900);
  Object.defineProperty(win, "visualViewport", { configurable: true, writable: true, value: vv });

  let roCreated = 0;
  let moCreated = 0;
  globalThis.ResizeObserver = class {
    constructor() {
      roCreated += 1;
    }
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
  globalThis.MutationObserver = class {
    constructor() {
      moCreated += 1;
    }
    observe() {}
    disconnect() {}
    takeRecords() {
      return [];
    }
  } as unknown as typeof MutationObserver;

  let resizeAdded = 0;
  const origAdd = win.addEventListener.bind(win);
  win.addEventListener = ((type: string, fn: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
    if (type === "resize") resizeAdded += 1;
    return origAdd(type, fn, opts);
  }) as typeof win.addEventListener;

  let gotStyleNull = false;
  function DesktopToastProbe() {
    const ref = useRef<HTMLDivElement>(null);
    const mobileStyle = useMobileFloatingBottom(true);
    // Mirrors SetupToasts: only observe toast height while mobile elevation is active.
    useObserveFloatingToast(ref, mobileStyle !== null);
    gotStyleNull = mobileStyle === null;
    return React.createElement("div", { ref });
  }

  const root = createRoot(container);
  try {
    act(() => {
      root.render(React.createElement(DesktopToastProbe));
    });
    assert.equal(gotStyleNull, true);
    assert.equal(roCreated, 0);
    assert.equal(moCreated, 0);
    assert.equal(resizeAdded, 0);
    assert.equal(vv.addCount, 0);
    act(() => {
      root.unmount();
    });
  } finally {
    win.addEventListener = origAdd;
  }
});

test("useObserveFloatingToast stacks downloads above toast on mobile and resets + disconnects on dismiss", () => {
  mobileMatches = true;
  setViewportHeight(844);

  const dock = doc.createElement("div");
  dock.className = "pb-safe";
  stubRect(dock, { top: 644, bottom: 844, height: 200 });
  doc.body.appendChild(dock);

  let toastRoDisconnects = 0;
  let toastRoActive = 0;
  globalThis.ResizeObserver = class {
    isToast = false;
    observe(target: Element) {
      if (target.getAttribute("data-probe") === "toast") {
        this.isToast = true;
        toastRoActive += 1;
      }
    }
    unobserve() {}
    disconnect() {
      if (this.isToast) {
        toastRoDisconnects += 1;
        toastRoActive -= 1;
      }
    }
  } as unknown as typeof ResizeObserver;

  let downloadsBottom = "";
  function Pair({ showToast }: { showToast: boolean }) {
    const toastRef = useRef<HTMLDivElement>(null);
    const toastStyle = useMobileFloatingBottom(showToast);
    useObserveFloatingToast(toastRef, showToast && toastStyle !== null);
    const dlStyle = useMobileFloatingBottom(true, { stackAboveToast: true });
    downloadsBottom = dlStyle?.bottom ?? "";
    return showToast
      ? React.createElement("div", {
          "data-probe": "toast",
          ref: (node: HTMLDivElement | null) => {
            toastRef.current = node;
            if (node) stubRect(node, { top: 580, bottom: 636, height: 56 });
          },
        })
      : null;
  }

  const root = createRoot(container);
  act(() => {
    root.render(React.createElement(Pair, { showToast: true }));
  });
  // Dock 200 -> basePx 208; toast 56 -> stackOffset 64.
  assert.equal(downloadsBottom, "calc(max(calc(12px + env(safe-area-inset-bottom, 0px)), 208px) + 64px)");
  assert.equal(toastRoActive, 1);

  act(() => {
    root.render(React.createElement(Pair, { showToast: false }));
  });
  assert.equal(toastRoDisconnects, 1);
  assert.equal(toastRoActive, 0);
  assert.equal(downloadsBottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 208px)");

  act(() => {
    root.unmount();
  });
});

test("useKeyboardFocusMode flips on Tab, resets on pointerdown, and removes listeners on unmount", () => {
  let keydownCount = 0;
  let pointerdownCount = 0;
  const origAdd = win.addEventListener.bind(win);
  const origRemove = win.removeEventListener.bind(win);
  win.addEventListener = ((type: string, fn: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
    if (type === "keydown") keydownCount += 1;
    if (type === "pointerdown") pointerdownCount += 1;
    return origAdd(type, fn, opts);
  }) as typeof win.addEventListener;
  win.removeEventListener = ((type: string, fn: EventListenerOrEventListenerObject, opts?: boolean | EventListenerOptions) => {
    if (type === "keydown") keydownCount -= 1;
    if (type === "pointerdown") pointerdownCount -= 1;
    return origRemove(type, fn, opts);
  }) as typeof win.removeEventListener;

  let mode = true;
  function Probe() {
    mode = useKeyboardFocusMode();
    return null;
  }

  const root = createRoot(container);
  try {
    act(() => {
      root.render(React.createElement(Probe));
    });
    assert.equal(mode, false);
    assert.equal(keydownCount, 1);
    assert.equal(pointerdownCount, 1);

    act(() => {
      win.dispatchEvent(new win.KeyboardEvent("keydown", { key: "Enter" }));
    });
    assert.equal(mode, false);

    act(() => {
      win.dispatchEvent(new win.KeyboardEvent("keydown", { key: "Tab" }));
    });
    assert.equal(mode, true);

    act(() => {
      win.dispatchEvent(new win.Event("pointerdown"));
    });
    assert.equal(mode, false);

    act(() => {
      root.unmount();
    });
    assert.equal(keydownCount, 0);
    assert.equal(pointerdownCount, 0);
  } finally {
    win.addEventListener = origAdd;
    win.removeEventListener = origRemove;
  }
});
