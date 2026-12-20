/*
 * Mobile (< 768px) bottom-edge positioning for floating notices (setup toasts
 * and cloud blob download progress) so they lift cleanly above the entire
 * bottom dock (mobile bottom nav, ActivityBar, PendingPermissions, ServerQueue,
 * OutboxList, ComposerBox, setup action bar) and any active soft keyboard
 * (`visualViewport`), stay within the visible viewport, and never overlap each
 * other when both are visible. Desktop (>= 768px) is completely untouched.
 *
 * Measures live heights via ResizeObserver + MutationObserver + visualViewport
 * on existing DOM elements, without modifying layout or composer files.
 */
import { useEffect, useLayoutEffect, useState, useSyncExternalStore, type RefObject } from "react";
import { useMediaQuery } from "usehooks-ts";

const MOBILE_QUERY = "(max-width: 767px)";
const FLOATING_GAP = 8;
const VIEWPORT_TOP_MARGIN = 8;
const DEFAULT_BOTTOM_GAP = 12;

/**
 * Matches the full bottom dock wrappers (`div.pb-safe` in composer / new-session
 * / chat-home, `nav.pb-safe` in root-layout) plus fallback selectors for
 * individual bottom bars (`ActivityBar`, `PendingPermissions`, `ComposerBox`,
 * `ActionBar`) if rendered outside `.pb-safe`.
 */
export const BOTTOM_CHROME_SELECTOR =
  "nav.pb-safe, .pb-safe, [data-activity-bar], [data-permissions-dock], [data-composer-tray], [data-composer], [data-testid='composer-read-only'], [data-testid='action-bar']";

let toastHeight = 0;
const toastListeners = new Set<() => void>();

function setToastHeight(next: number): void {
  const rounded = Math.max(0, Math.ceil(next));
  if (rounded === toastHeight) return;
  toastHeight = rounded;
  for (const listener of toastListeners) listener();
}

function subscribeToastHeight(listener: () => void): () => void {
  toastListeners.add(listener);
  return () => {
    toastListeners.delete(listener);
  };
}

function getToastHeight(): number {
  return toastHeight;
}

interface ViewportMeasurement {
  clearance: number;
  visibleTop: number;
  viewportHeight: number;
  elements: Element[];
}

/** Measure visible bottom-docked chrome and active visualViewport inset. */
function measureBottomChrome(): ViewportMeasurement {
  if (typeof document === "undefined" || typeof window === "undefined") {
    return { clearance: 0, visibleTop: 0, viewportHeight: 0, elements: [] };
  }
  const vh = window.innerHeight;
  if (vh <= 0) return { clearance: 0, visibleTop: 0, viewportHeight: 0, elements: [] };

  const vv = window.visualViewport;
  const visibleTop = vv ? Math.max(0, Math.ceil(vv.offsetTop)) : 0;
  const keyboardInset = vv ? Math.max(0, Math.ceil(vh - (vv.offsetTop + vv.height))) : 0;

  let clearance = keyboardInset;
  const elements: Element[] = [];
  for (const el of document.querySelectorAll(BOTTOM_CHROME_SELECTOR)) {
    if (el.closest("[role='dialog'], [data-bottom-sheet], [data-testid='setup-toast'], [data-testid='blob-transfers']")) {
      continue;
    }
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    if (getComputedStyle(el).visibility === "hidden") continue;
    // Skip full-viewport wrappers; allow tall bottom docks (activity bar + queue + multiline composer).
    if (r.top <= visibleTop + 24 || r.bottom > vh + 2 || r.height >= vh - 48) continue;
    elements.push(el);
    clearance = Math.max(clearance, Math.ceil(vh - r.top));
  }
  return { clearance, visibleTop, viewportHeight: vh, elements };
}

/**
 * Report the live height of the visible setup toast so download progress can
 * stack cleanly above it on mobile without overlapping.
 */
export function useObserveFloatingToast(ref: RefObject<HTMLElement | null>, active: boolean): void {
  useLayoutEffect(() => {
    if (!active) {
      setToastHeight(0);
      return;
    }
    const el = ref.current;
    if (!el) {
      setToastHeight(0);
      return;
    }
    const read = () => setToastHeight(el.getBoundingClientRect().height);
    read();
    if (typeof ResizeObserver === "undefined") {
      return () => setToastHeight(0);
    }
    const ro = new ResizeObserver(read);
    ro.observe(el);
    return () => {
      ro.disconnect();
      setToastHeight(0);
    };
  }, [ref, active]);
}

export interface MobileFloatingStyle {
  bottom: string;
  maxHeight?: string;
  availablePx?: number;
}

/**
 * Pure calculation for mobile (`< 768px`) floating notice positioning.
 * Returns `null` when desktop (`mobile === false`) so static classes stay intact.
 */
export function computeFloatingBottomStyle({
  mobile,
  active,
  clearance,
  visibleTop,
  viewportHeight,
  toastHeight: currentToastHeight,
  stackAboveToast = false,
}: {
  mobile: boolean;
  active: boolean;
  clearance: number;
  visibleTop: number;
  viewportHeight: number;
  toastHeight: number;
  stackAboveToast?: boolean;
}): MobileFloatingStyle | null {
  if (!mobile || !active) return null;

  const basePx = clearance > 0 ? clearance + FLOATING_GAP : DEFAULT_BOTTOM_GAP;
  const base =
    clearance > 0
      ? `max(calc(${DEFAULT_BOTTOM_GAP}px + env(safe-area-inset-bottom, 0px)), ${basePx}px)`
      : `calc(${DEFAULT_BOTTOM_GAP}px + env(safe-area-inset-bottom, 0px))`;

  const stackOffset = stackAboveToast && currentToastHeight > 0 ? currentToastHeight + FLOATING_GAP : 0;
  const bottom = stackOffset > 0 ? `calc(${base} + ${stackOffset}px)` : base;

  const available =
    viewportHeight > 0
      ? Math.max(48, viewportHeight - visibleTop - basePx - stackOffset - VIEWPORT_TOP_MARGIN)
      : null;

  return available !== null ? { bottom, maxHeight: `${available}px`, availablePx: available } : { bottom };
}

/**
 * Returns inline positioning (`bottom`, plus `maxHeight` when clamped inside
 * the visible viewport) on mobile (`< 768px`) so floating notices clear the
 * entire bottom dock, soft keyboard, safe-area inset, and (when
 * `stackAboveToast` is true) any visible setup toast.
 *
 * Returns `null` on desktop (`>= 768px`) so static desktop classes stay active
 * with zero observers attached.
 */
export function useMobileFloatingBottom(
  active: boolean,
  { stackAboveToast = false }: { stackAboveToast?: boolean } = {},
): MobileFloatingStyle | null {
  const mobile = useMediaQuery(MOBILE_QUERY, { defaultValue: false });
  const currentToastHeight = useSyncExternalStore(subscribeToastHeight, getToastHeight, () => 0);
  const [metrics, setMetrics] = useState<{ clearance: number; visibleTop: number; viewportHeight: number }>({
    clearance: 0,
    visibleTop: 0,
    viewportHeight: 0,
  });

  const enabled = active && mobile;

  useLayoutEffect(() => {
    if (!enabled) {
      setMetrics({ clearance: 0, visibleTop: 0, viewportHeight: 0 });
      return;
    }
    let raf = 0;
    const observed = new Set<Element>();
    const ro =
      typeof ResizeObserver !== "undefined"
        ? new ResizeObserver(() => {
            schedule();
          })
        : null;

    const sync = () => {
      raf = 0;
      const { clearance, visibleTop, viewportHeight, elements } = measureBottomChrome();
      setMetrics((prev) =>
        prev.clearance === clearance && prev.visibleTop === visibleTop && prev.viewportHeight === viewportHeight
          ? prev
          : { clearance, visibleTop, viewportHeight },
      );
      if (ro) {
        for (const el of elements) {
          if (!observed.has(el)) {
            ro.observe(el);
            observed.add(el);
          }
        }
        for (const el of observed) {
          if (!elements.includes(el)) {
            ro.unobserve(el);
            observed.delete(el);
          }
        }
      }
    };

    const schedule = () => {
      if (raf !== 0) return;
      raf = requestAnimationFrame(sync);
    };

    sync();

    const mo =
      typeof MutationObserver !== "undefined" && document.body
        ? new MutationObserver(schedule)
        : null;
    mo?.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["class", "style", "hidden"],
    });
    window.addEventListener("resize", schedule);
    const vv = window.visualViewport;
    vv?.addEventListener("resize", schedule);
    vv?.addEventListener("scroll", schedule);

    return () => {
      if (raf !== 0) cancelAnimationFrame(raf);
      ro?.disconnect();
      mo?.disconnect();
      window.removeEventListener("resize", schedule);
      vv?.removeEventListener("resize", schedule);
      vv?.removeEventListener("scroll", schedule);
    };
  }, [enabled]);

  useEffect(() => {
    if (!enabled) setMetrics({ clearance: 0, visibleTop: 0, viewportHeight: 0 });
  }, [enabled]);

  return computeFloatingBottomStyle({
    mobile,
    active,
    clearance: metrics.clearance,
    visibleTop: metrics.visibleTop,
    viewportHeight: metrics.viewportHeight,
    toastHeight: currentToastHeight,
    stackAboveToast,
  });
}
