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
  COMPOSER_BAND_SELECTOR,
  DESKTOP_COMPOSER_SELECTOR,
  computeFloatingBottomStyle,
  measureBottomChrome,
  useFloatingBottom,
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

test("desktop widths (>= 768px) lift notices above bottom-docked composer and leave non-composer pages untouched", () => {
  for (const width of [768, 1225, 1280, 1440]) {
    const mobile = width < 768;
    // Without a bottom-docked composer (Settings, Devices, etc.), return null so static classes stay intact.
    const toastNoComposer = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 0,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 56,
      stackAboveToast: false,
    });
    const downloadsNoComposer = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 0,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 56,
      stackAboveToast: true,
    });
    assert.equal(toastNoComposer, null, `desktop ${width}px without composer must not override toast bottom`);
    assert.equal(downloadsNoComposer, null, `desktop ${width}px without composer must not override downloads bottom`);

    // With a bottom-docked composer, lift toast above composer and stack downloads above toast.
    const toast = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 220,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 56,
      stackAboveToast: false,
    });
    assert.ok(toast, `desktop ${width}px with composer must lift toast`);
    assert.equal(toast.bottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 228px)");

    const downloads = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 220,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 56,
      stackAboveToast: true,
    });
    assert.ok(downloads, `desktop ${width}px with composer must stack downloads above toast`);
    assert.equal(downloads.bottom, "calc(max(calc(12px + env(safe-area-inset-bottom, 0px)), 228px) + 64px)");
    assert.equal(downloads.availablePx, 900 - 228 - 64 - 8);

    // When toast dismisses on desktop, downloads fall back to sitting directly above the composer.
    const downloadsAlone = computeFloatingBottomStyle({
      mobile,
      active: true,
      clearance: 220,
      visibleTop: 0,
      viewportHeight: 900,
      toastHeight: 0,
      stackAboveToast: true,
    });
    assert.ok(downloadsAlone);
    assert.equal(downloadsAlone.bottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 228px)");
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

  // When dock + control strip + toast fill the entire short viewport, stacked bottom clamps at visibleTop (never negative top).
  const saturated = computeFloatingBottomStyle({
    mobile: true,
    active: true,
    clearance: 439,
    visibleTop: 0,
    viewportHeight: 520,
    toastHeight: 72,
    stackAboveToast: true,
  });
  assert.ok(saturated);
  assert.equal(saturated.bottom, "calc(max(calc(12px + env(safe-area-inset-bottom, 0px)), 447px) + 73px)");
  assert.equal(saturated.availablePx, 0);
  assert.equal(saturated.maxHeight, "0px");
});

test("bottom chrome selectors include full bottom dock wrappers and bars above composer", () => {
  assert.match(BOTTOM_CHROME_SELECTOR, /\.pb-safe/);
  assert.match(BOTTOM_CHROME_SELECTOR, /nav\.pb-safe/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-activity-bar\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-permissions-dock\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-composer-tray\]/);
  assert.match(BOTTOM_CHROME_SELECTOR, /\[data-composer\]/);
  assert.match(DESKTOP_COMPOSER_SELECTOR, /\[data-activity-bar\]/);
  assert.match(DESKTOP_COMPOSER_SELECTOR, /\[data-permissions-dock\]/);
  assert.match(DESKTOP_COMPOSER_SELECTOR, /\[data-composer-tray\]/);
  assert.match(DESKTOP_COMPOSER_SELECTOR, /\[data-composer\]/);
  assert.match(DESKTOP_COMPOSER_SELECTOR, /\[data-testid='composer-read-only'\]/);
  assert.doesNotMatch(DESKTOP_COMPOSER_SELECTOR, /nav\.pb-safe/);
  assert.doesNotMatch(DESKTOP_COMPOSER_SELECTOR, /action-bar/);
});

test("measureBottomChrome on desktop ignores left nav rail, action-bar, and mid-page composers, and takes the tallest bottom-docked composer across split panes", () => {
  setViewportHeight(900);

  // Desktop left vertical nav rail (`nav.pb-safe`) below a top banner must be ignored.
  const leftRail = doc.createElement("nav");
  leftRail.className = "pb-safe";
  stubRect(leftRail, { top: 48, bottom: 900, width: 44, height: 852 });
  doc.body.appendChild(leftRail);

  // Setup guide footer (`action-bar`) is not a composer and must be ignored on desktop.
  const actionBar = doc.createElement("footer");
  actionBar.setAttribute("data-testid", "action-bar");
  stubRect(actionBar, { top: 848, bottom: 900, width: 1200, height: 52 });
  doc.body.appendChild(actionBar);

  // Mid-page composer (new-session or upper vertical split pane) sits far above bottom edge -> ignored.
  const upperPaneDock = doc.createElement("div");
  upperPaneDock.className = "pb-safe";
  const upperComposer = doc.createElement("div");
  upperComposer.setAttribute("data-composer", "");
  upperPaneDock.appendChild(upperComposer);
  stubRect(upperPaneDock, { top: 280, bottom: 440, width: 600, height: 160 });
  stubRect(upperComposer, { top: 300, bottom: 428, width: 576, height: 128 });
  doc.body.appendChild(upperPaneDock);

  // VisualViewport subpixel/zoom inset alone must not lift non-composer desktop pages.
  const vv = new FakeVisualViewport(0, 898);
  Object.defineProperty(win, "visualViewport", { configurable: true, writable: true, value: vv });

  const nonComposer = measureBottomChrome({ mobile: false });
  assert.equal(nonComposer.clearance, 0);
  assert.equal(nonComposer.elements.length, 0);

  // Add two bottom-docked split-pane composers (inside floating canvases with 8px bottom margin).
  const leftPaneDock = doc.createElement("div");
  leftPaneDock.className = "pb-safe";
  const leftComposer = doc.createElement("div");
  leftComposer.setAttribute("data-composer", "");
  leftPaneDock.appendChild(leftComposer);
  stubRect(leftPaneDock, { top: 742, bottom: 892, width: 580, height: 150 });
  stubRect(leftComposer, { top: 770, bottom: 880, width: 556, height: 110 });
  doc.body.appendChild(leftPaneDock);

  const rightPaneDock = doc.createElement("div");
  rightPaneDock.className = "pb-safe";
  const rightComposer = doc.createElement("div");
  rightComposer.setAttribute("data-composer", "");
  rightPaneDock.appendChild(rightComposer);
  stubRect(rightPaneDock, { top: 662, bottom: 892, width: 580, height: 230 });
  stubRect(rightComposer, { top: 710, bottom: 880, width: 556, height: 170 });
  doc.body.appendChild(rightPaneDock);

  // Picks the tallest bottom-docked composer (900 - 662 = 238), still ignoring upperPaneDock (900 - 280 = 620).
  const splitMeasured = measureBottomChrome({ mobile: false });
  assert.equal(splitMeasured.clearance, 238);
  assert.ok(splitMeasured.elements.includes(leftPaneDock));
  assert.ok(splitMeasured.elements.includes(rightPaneDock));
  assert.ok(!splitMeasured.elements.includes(upperPaneDock));

  // A control strip (`[data-composer-band]`) flush above the upper (non-bottom) pane is ignored.
  const upperBand = doc.createElement("div");
  upperBand.setAttribute("data-composer-band", "");
  stubRect(upperBand, { top: 248, bottom: 280, left: 600, width: 580, height: 32 });
  doc.body.appendChild(upperBand);
  assert.equal(measureBottomChrome({ mobile: false }).clearance, 238);

  // A control strip flush above the tallest bottom-docked composer extends clearance by its 32px height.
  assert.equal(COMPOSER_BAND_SELECTOR, "[data-composer-band]");
  const rightBand = doc.createElement("div");
  rightBand.setAttribute("data-composer-band", "");
  stubRect(rightBand, { top: 630, bottom: 662, left: 0, width: 580, height: 32 });
  doc.body.appendChild(rightBand);
  const withBand = measureBottomChrome({ mobile: false });
  assert.equal(withBand.clearance, 270);
  assert.ok(withBand.elements.includes(rightBand));
  assert.ok(!withBand.elements.includes(upperBand));
});

test("measureBottomChrome on mobile includes a flush [data-composer-band] above the composer dock", () => {
  setViewportHeight(844);

  const nav = doc.createElement("nav");
  nav.className = "pb-safe";
  stubRect(nav, { top: 796, bottom: 844, width: 390, height: 48 });
  doc.body.appendChild(nav);

  const dock = doc.createElement("div");
  dock.className = "pb-safe";
  stubRect(dock, { top: 522, bottom: 796, width: 390, height: 274 });
  doc.body.appendChild(dock);

  const band = doc.createElement("div");
  band.setAttribute("data-composer-band", "");
  stubRect(band, { top: 490, bottom: 522, width: 390, height: 32 });
  doc.body.appendChild(band);

  // Clearance extends to the top of the control strip (844 - 490 = 354).
  const measured = measureBottomChrome({ mobile: true });
  assert.equal(measured.clearance, 354);
  assert.ok(measured.elements.includes(band));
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

test("useFloatingBottom attaches observers/listeners on mobile and pairs every cleanup on unmount", () => {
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
    const style = useFloatingBottom(true);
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

test("inactive floating hooks attach zero observers or listeners on desktop, and desktop non-composer pages stay null", () => {
  mobileMatches = false;
  setViewportHeight(900);

  const vv = new FakeVisualViewport(0, 900);
  Object.defineProperty(win, "visualViewport", { configurable: true, writable: true, value: vv });

  let roCreated = 0;
  let roActive = 0;
  let moCreated = 0;
  let moActive = 0;
  globalThis.ResizeObserver = class {
    constructor() {
      roCreated += 1;
      roActive += 1;
    }
    observe() {}
    unobserve() {}
    disconnect() {
      roActive -= 1;
    }
  } as unknown as typeof ResizeObserver;
  globalThis.MutationObserver = class {
    constructor() {
      moCreated += 1;
      moActive += 1;
    }
    observe() {}
    disconnect() {
      moActive -= 1;
    }
    takeRecords() {
      return [];
    }
  } as unknown as typeof MutationObserver;

  let resizeAdded = 0;
  let resizeRemoved = 0;
  const origAdd = win.addEventListener.bind(win);
  const origRemove = win.removeEventListener.bind(win);
  win.addEventListener = ((type: string, fn: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
    if (type === "resize") resizeAdded += 1;
    return origAdd(type, fn, opts);
  }) as typeof win.addEventListener;
  win.removeEventListener = ((type: string, fn: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
    if (type === "resize") resizeRemoved += 1;
    return origRemove(type, fn, opts);
  }) as typeof win.removeEventListener;

  let gotStyleNull = false;
  function DesktopProbe({ active }: { active: boolean }) {
    const ref = useRef<HTMLDivElement>(null);
    const floatingStyle = useFloatingBottom(active);
    useObserveFloatingToast(ref, active && floatingStyle !== null);
    gotStyleNull = floatingStyle === null;
    return React.createElement("div", { ref });
  }

  const root = createRoot(container);
  try {
    // Inactive notice attaches zero observers/listeners.
    act(() => {
      root.render(React.createElement(DesktopProbe, { active: false }));
    });
    assert.equal(gotStyleNull, true);
    assert.equal(roCreated, 0);
    assert.equal(moCreated, 0);
    assert.equal(resizeAdded, 0);
    assert.equal(vv.addCount, 0);

    // Active notice on a desktop page without a composer still yields null and skips toast ResizeObserver.
    act(() => {
      root.render(React.createElement(DesktopProbe, { active: true }));
    });
    assert.equal(gotStyleNull, true);
    assert.equal(roCreated, 1);

    act(() => {
      root.unmount();
    });
    assert.equal(roActive, 0);
    assert.equal(moActive, 0);
    assert.equal(resizeAdded, resizeRemoved);
    assert.equal(vv.addCount, vv.removeCount);
  } finally {
    win.addEventListener = origAdd;
    win.removeEventListener = origRemove;
  }
});

test("useFloatingBottom lifts toast and stacks downloads above toast on desktop with composer, and resets on dismiss", () => {
  mobileMatches = false;
  setViewportHeight(900);

  const dock = doc.createElement("div");
  dock.className = "pb-safe";
  const composer = doc.createElement("div");
  composer.setAttribute("data-composer", "");
  dock.appendChild(composer);
  stubRect(dock, { top: 700, bottom: 892, width: 900, height: 192 });
  stubRect(composer, { top: 740, bottom: 880, width: 876, height: 140 });
  doc.body.appendChild(dock);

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
      if (this.isToast) toastRoActive -= 1;
    }
  } as unknown as typeof ResizeObserver;

  let toastBottom = "";
  let downloadsBottom = "";
  function DesktopPair({ showToast }: { showToast: boolean }) {
    const toastRef = useRef<HTMLDivElement>(null);
    const toastStyle = useFloatingBottom(showToast);
    useObserveFloatingToast(toastRef, showToast && toastStyle !== null);
    const dlStyle = useFloatingBottom(true, { stackAboveToast: true });
    toastBottom = toastStyle?.bottom ?? "";
    downloadsBottom = dlStyle?.bottom ?? "";
    return showToast
      ? React.createElement("div", {
          "data-probe": "toast",
          ref: (node: HTMLDivElement | null) => {
            toastRef.current = node;
            if (node) stubRect(node, { top: 644, bottom: 692, height: 48 });
          },
        })
      : null;
  }

  const root = createRoot(container);
  act(() => {
    root.render(React.createElement(DesktopPair, { showToast: true }));
  });
  // Dock top 700 -> clearance 200 -> basePx 208; toast height 48 -> stackOffset 56.
  assert.equal(toastBottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 208px)");
  assert.equal(downloadsBottom, "calc(max(calc(12px + env(safe-area-inset-bottom, 0px)), 208px) + 56px)");
  assert.equal(toastRoActive, 1);

  act(() => {
    root.render(React.createElement(DesktopPair, { showToast: false }));
  });
  assert.equal(toastRoActive, 0);
  assert.equal(downloadsBottom, "max(calc(12px + env(safe-area-inset-bottom, 0px)), 208px)");

  act(() => {
    root.unmount();
  });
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
    const toastStyle = useFloatingBottom(showToast);
    useObserveFloatingToast(toastRef, showToast && toastStyle !== null);
    const dlStyle = useFloatingBottom(true, { stackAboveToast: true });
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
