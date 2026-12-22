// Floating transcript overlays: jump-to-newest (bottom-right) and first-unread
// (top-center). Verifies conditional mounting, pointer-event pass-through,
// floating surface classes, touch hit-area expansion, accessible names,
// keyboard/pointer activation, and zero focusable footprint when hidden.
import * as React from "react";
import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";
import { makeI18n } from "./render.js";

const { window: win, document: doc, container } = installJsdom();
const { act } = React;
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const {
  FirstUnreadOverlay,
  JumpToNewestOverlay,
  TranscriptOverlays,
} = await import("../src/features/sessions/transcript-overlays.js");
const {
  SetupToasts,
  dismissSetupToast,
  showSetupToast,
} = await import("../src/features/setup/toast.js");

const i18n = makeI18n({
  lng: "en",
  resources: { en: { translation: {} } },
});

const noop = () => {};

function propsOf(el: Element): Record<string, (...args: unknown[]) => void> {
  const key = Object.keys(el).find((k) => k.startsWith("__reactProps$"));
  return key ? ((el as unknown as Record<string, Record<string, (...args: unknown[]) => void>>)[key] ?? {}) : {};
}

let activeRoot: ReturnType<typeof createRoot> | null = null;

function mount(node: React.ReactNode): void {
  activeRoot = createRoot(container);
  act(() => {
    activeRoot!.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>);
  });
}

afterEach(() => {
  dismissSetupToast();
  if (activeRoot) {
    act(() => {
      activeRoot!.unmount();
    });
    activeRoot = null;
  }
  container.innerHTML = "";
  for (const child of [...doc.body.children]) {
    if (child !== container) child.remove();
  }
});

test("when both controls are hidden, TranscriptOverlays renders nothing and leaves no focusable elements", () => {
  mount(
    <TranscriptOverlays
      firstUnread={{ view: null, paging: null, jump: noop, cancel: noop }}
      jumpShown={false}
      unread={0}
      jumpPointerPendingRef={{ current: false }}
      onJump={noop}
    />,
  );
  assert.equal(container.innerHTML, "");
  assert.equal(container.querySelector("[data-composer-band]"), null);
  assert.equal(container.querySelector("[data-first-unread-overlay]"), null);
  assert.equal(container.querySelectorAll("button, [tabindex]").length, 0);
});

test("SetupToasts clamps maxHeight with overflow-y-auto above the 44px touch jump band on a compressed 520px viewport", () => {
  const origMatchMedia = win.matchMedia;
  const origInnerHeight = Object.getOwnPropertyDescriptor(win, "innerHeight");
  try {
    win.matchMedia = ((query: string) => ({
      matches: query === "(max-width: 767px)",
      media: query,
      onchange: null,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      addListener: () => undefined,
      removeListener: () => undefined,
      dispatchEvent: () => false,
    })) as unknown as Window["matchMedia"];
    Object.defineProperty(win, "innerHeight", { configurable: true, writable: true, value: 520 });

    const stubRect = (el: Element, top: number, bottom: number) => {
      el.getBoundingClientRect = () =>
        ({
          top,
          bottom,
          left: 0,
          right: 390,
          width: 390,
          height: bottom - top,
          x: 0,
          y: top,
          toJSON: () => ({}),
        }) as DOMRect;
    };

    const nav = doc.createElement("nav");
    nav.className = "pb-safe";
    stubRect(nav, 472, 520);
    doc.body.appendChild(nav);

    const dock = doc.createElement("div");
    dock.className = "pb-safe";
    stubRect(dock, 113.5, 472);
    doc.body.appendChild(dock);

    // Touch jump-to-newest overlay band: 36px button + 8px pb-2 = 44px flush above dock.
    const band = doc.createElement("div");
    band.setAttribute("data-composer-band", "");
    stubRect(band, 69.5, 113.5);
    doc.body.appendChild(band);

    showSetupToast("Long notification that needs height clamping under a 520px mobile keyboard.", undefined, 60_000);
    mount(<SetupToasts />);

    const toast = container.querySelector<HTMLElement>('[data-testid="setup-toast"]');
    assert.ok(toast, "toast is mounted");
    assert.match(toast.className, /\boverflow-y-auto\b/);
    assert.match(toast.className, /\[align-items:safe_center\]/);
    // clearance = ceil(520 - 69.5) = 451 -> basePx = 459 -> available = 520 - 459 - 8 = 53px.
    assert.equal(toast.style.maxHeight, "53px");
  } finally {
    win.matchMedia = origMatchMedia;
    if (origInnerHeight) Object.defineProperty(win, "innerHeight", origInnerHeight);
  }
});

test("JumpToNewestOverlay floats at bottom-right with pointer-events-none wrapper, pop surface, and touch hit target", () => {
  const pendingRef = { current: false };
  let jumps = 0;
  mount(
    <JumpToNewestOverlay
      shown
      unread={0}
      pendingRef={pendingRef}
      onJump={() => {
        jumps += 1;
      }}
    />,
  );

  const band = container.querySelector<HTMLElement>("[data-composer-band]");
  assert.ok(band, "outer wrapper carries data-composer-band");
  assert.match(band.className, /\bpointer-events-none\b/);
  assert.match(band.className, /\babsolute\b/);
  assert.match(band.className, /\bbottom-0\b/);
  assert.match(band.className, /\bpb-2\b/);
  assert.match(band.className, /\bpr-4\b/);
  assert.match(band.className, /\bmax-md:pr-2\b/);
  assert.doesNotMatch(band.className, /\bh-8\b|\bborder-t\b|\bbg-bg\b/);

  const btn = container.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]');
  assert.ok(btn, "accessible jump button rendered");
  assert.equal(btn.getAttribute("title"), "jump to the newest messages");
  assert.equal(btn.closest("[data-composer-band]"), band);
  assert.match(btn.className, /\bpointer-events-auto\b/);
  assert.match(btn.className, /\bbg-pop\b/);
  assert.match(btn.className, /\bborder-border-pop\b/);
  assert.match(btn.className, /\brounded-md\b/);
  assert.match(btn.className, /\bshadow-popover\b/);
  assert.match(btn.className, /\bh-7\b/);
  assert.match(btn.className, /\bmin-w-7\b/);
  assert.match(btn.className, /\bpointer-coarse:h-9\b/);
  assert.match(btn.className, /\bpointer-coarse:min-w-9\b/);
  assert.match(btn.className, /\btouch-none\b/);
  assert.equal(btn.style.touchAction, "none");
  assert.match(btn.className, /pointer-coarse:after:-inset-\[5px\]/);
  assert.doesNotMatch(btn.className, /\bpx-2\b/, "no extra horizontal padding when unread is 0");
  assert.equal(btn.textContent, "");

  // Secondary mouse button does not trigger jump.
  act(() => {
    propsOf(btn).onPointerDown?.({ pointerType: "mouse", button: 2, preventDefault() {} });
  });
  assert.equal(jumps, 0);

  // Primary mouse pointerdown triggers synchronously; follow-up mouse click (detail=1) does not double-fire.
  act(() => {
    propsOf(btn).onPointerDown?.({ pointerType: "mouse", button: 0, preventDefault() {}, currentTarget: btn });
  });
  assert.equal(jumps, 1);
  act(() => {
    propsOf(btn).onClick?.({ detail: 1 });
  });
  assert.equal(jumps, 1);

  // Touch drag (40px travel) does not trigger jump on pointerdown, pointerup, or follow-up click.
  act(() => {
    propsOf(btn).onPointerDown?.({ pointerType: "touch", button: 0, pointerId: 1, clientX: 350, clientY: 700, preventDefault() {}, currentTarget: btn });
  });
  assert.equal(jumps, 1, "touch pointerdown alone must not jump");
  act(() => {
    propsOf(btn).onPointerUp?.({ pointerType: "touch", pointerId: 1, clientX: 350, clientY: 660, preventDefault() {}, currentTarget: btn });
    propsOf(btn).onClick?.({ detail: 1 });
  });
  assert.equal(jumps, 1, "40px touch drag must not jump");

  // Touch pointercancel clears origin without jumping.
  act(() => {
    propsOf(btn).onPointerDown?.({ pointerType: "touch", button: 0, pointerId: 2, clientX: 350, clientY: 700, preventDefault() {}, currentTarget: btn });
    propsOf(btn).onPointerCancel?.({ pointerType: "touch", pointerId: 2 });
    propsOf(btn).onPointerUp?.({ pointerType: "touch", pointerId: 2, clientX: 350, clientY: 700, preventDefault() {}, currentTarget: btn });
  });
  assert.equal(jumps, 1, "pointercancel must not jump");

  // Touch in-place tap (<10px) jumps once on pointerup and intercepts follow-up click-through on underlying content.
  const underlying = doc.createElement("button");
  let underlyingClicks = 0;
  underlying.addEventListener("click", () => { underlyingClicks += 1; });
  doc.body.appendChild(underlying);
  act(() => {
    propsOf(btn).onPointerDown?.({ pointerType: "touch", button: 0, pointerId: 3, clientX: 350, clientY: 700, preventDefault() {}, currentTarget: btn });
  });
  assert.equal(jumps, 1);
  act(() => {
    propsOf(btn).onPointerUp?.({ pointerType: "touch", pointerId: 3, clientX: 353, clientY: 704, preventDefault() {}, currentTarget: btn });
  });
  assert.equal(jumps, 2, "touch tap within 10px jumps once on pointerup");
  underlying.dispatchEvent(new win.MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  assert.equal(underlyingClicks, 0, "follow-up click after touch tap must be intercepted");

  // Keyboard activation (detail=0) triggers jump.
  act(() => {
    propsOf(btn).onClick?.({ detail: 0 });
  });
  assert.equal(jumps, 3);
});

test("JumpToNewestOverlay expands horizontally for unread counts and caps at 99+", () => {
  mount(<JumpToNewestOverlay shown unread={7} pendingRef={{ current: false }} onJump={noop} />);
  let btn = container.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]')!;
  assert.match(btn.className, /\bpx-2\b/);
  assert.match(btn.className, /\bpointer-coarse:px-2\.5\b/);
  assert.equal(btn.textContent, "7");

  act(() => {
    activeRoot!.render(
      <I18nextProvider i18n={i18n}>
        <JumpToNewestOverlay shown unread={128} pendingRef={{ current: false }} onJump={noop} />
      </I18nextProvider>,
    );
  });
  btn = container.querySelector<HTMLButtonElement>('button[aria-label="jump to the newest messages"]')!;
  assert.equal(btn.textContent, "99+");
});

test("FirstUnreadOverlay floats at top-center across offer, jumping, and failed states without data-composer-band", () => {
  let jumped = 0;
  let cancelled = 0;

  // 1. Offer state
  mount(
    <FirstUnreadOverlay
      firstUnread={{
        view: { kind: "offer", target: { index: 12, count: 5 } },
        paging: null,
        jump: () => {
          jumped += 1;
        },
        cancel: () => {
          cancelled += 1;
        },
      }}
    />,
  );
  const overlay = container.querySelector<HTMLElement>("[data-first-unread-overlay]");
  assert.ok(overlay, "top overlay mounted");
  assert.equal(overlay.closest("[data-composer-band]"), null, "first-unread overlay is not part of bottom composer band");
  assert.match(overlay.className, /\bpointer-events-none\b/);
  assert.match(overlay.className, /\babsolute\b/);
  assert.match(overlay.className, /\btop-2\b/);
  assert.match(overlay.className, /\bjustify-center\b/);

  const offerBtn = overlay.querySelector<HTMLButtonElement>('button[aria-label="jump to the first unread message"]');
  assert.ok(offerBtn, "offer button preserves accessible name");
  assert.match(offerBtn.className, /\bpointer-events-auto\b/);
  assert.match(offerBtn.className, /\bshadow-popover\b/);
  assert.match(offerBtn.textContent ?? "", /5 unread/);
  act(() => {
    offerBtn.click();
  });
  assert.equal(jumped, 1);

  // 2. Jumping state
  act(() => {
    activeRoot!.render(
      <I18nextProvider i18n={i18n}>
        <FirstUnreadOverlay
          firstUnread={{
            view: { kind: "jumping", target: { index: 12, count: 5 } },
            paging: { loaded: 2, total: 4 },
            jump: noop,
            cancel: () => {
              cancelled += 1;
            },
          }}
        />
      </I18nextProvider>,
    );
  });
  const jumpingEl = container.querySelector<HTMLElement>('[data-first-unread="jumping"]');
  assert.ok(jumpingEl);
  assert.equal(jumpingEl.getAttribute("role"), "status");
  assert.match(jumpingEl.className, /\bpointer-events-auto\b/);
  assert.match(jumpingEl.className, /\bshadow-popover\b/);
  assert.match(jumpingEl.textContent ?? "", /2\/4/);
  const stopBtn = jumpingEl.querySelector<HTMLButtonElement>('button[aria-label="stop"]');
  assert.ok(stopBtn);
  act(() => {
    stopBtn.click();
  });
  assert.equal(cancelled, 1);

  // 3. Failed state
  act(() => {
    activeRoot!.render(
      <I18nextProvider i18n={i18n}>
        <FirstUnreadOverlay
          firstUnread={{
            view: { kind: "failed" },
            paging: null,
            jump: noop,
            cancel: noop,
          }}
        />
      </I18nextProvider>,
    );
  });
  const failedEl = container.querySelector<HTMLElement>('[data-first-unread="failed"]');
  assert.ok(failedEl);
  assert.equal(failedEl.getAttribute("role"), "status");
  assert.match(failedEl.className, /\bpointer-events-auto\b/);
  assert.match(failedEl.className, /\bshadow-popover\b/);

  // 4. Hidden state: completely unmounted
  act(() => {
    activeRoot!.render(
      <I18nextProvider i18n={i18n}>
        <FirstUnreadOverlay firstUnread={{ view: null, paging: null, jump: noop, cancel: noop }} />
      </I18nextProvider>,
    );
  });
  assert.equal(container.querySelector("[data-first-unread-overlay]"), null);
  assert.equal(container.querySelectorAll("button, [tabindex]").length, 0);
});

test("SetupToasts clamps maxHeight with overflow-y-auto above the 44px touch jump band on a compressed 520px viewport", () => {
  const origMatchMedia = win.matchMedia;
  const origInnerHeight = Object.getOwnPropertyDescriptor(win, "innerHeight");
  try {
    win.matchMedia = ((query: string) => ({
      matches: query === "(max-width: 767px)",
      media: query,
      onchange: null,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      addListener: () => undefined,
      removeListener: () => undefined,
      dispatchEvent: () => false,
    })) as unknown as Window["matchMedia"];
    Object.defineProperty(win, "innerHeight", { configurable: true, writable: true, value: 520 });

    const stubRect = (el: Element, top: number, bottom: number) => {
      el.getBoundingClientRect = () =>
        ({
          top,
          bottom,
          left: 0,
          right: 390,
          width: 390,
          height: bottom - top,
          x: 0,
          y: top,
          toJSON: () => ({}),
        }) as DOMRect;
    };

    const nav = doc.createElement("nav");
    nav.className = "pb-safe";
    stubRect(nav, 472, 520);
    doc.body.appendChild(nav);

    const dock = doc.createElement("div");
    dock.className = "pb-safe";
    stubRect(dock, 113.5, 472);
    doc.body.appendChild(dock);

    // Touch jump-to-newest overlay band: 36px button + 8px pb-2 = 44px flush above dock.
    const band = doc.createElement("div");
    band.setAttribute("data-composer-band", "");
    stubRect(band, 69.5, 113.5);
    doc.body.appendChild(band);

    showSetupToast("Long notification that needs height clamping under a 520px mobile keyboard.", undefined, 60_000);
    mount(<SetupToasts />);

    const toast = container.querySelector<HTMLElement>('[data-testid="setup-toast"]');
    assert.ok(toast, "toast is mounted");
    assert.match(toast.className, /\boverflow-y-auto\b/);
    assert.match(toast.className, /\[align-items:safe_center\]/);
    // clearance = ceil(520 - 69.5) = 451 -> basePx = 459 -> available = 520 - 459 - 8 = 53px.
    assert.equal(toast.style.maxHeight, "53px");
  } finally {
    win.matchMedia = origMatchMedia;
    if (origInnerHeight) Object.defineProperty(win, "innerHeight", origInnerHeight);
  }
});
