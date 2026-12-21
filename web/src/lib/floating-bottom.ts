/*
 * Bottom-edge positioning for floating notices (setup toasts and cloud blob
 * download progress) so they lift cleanly above the bottom dock (mobile bottom
 * nav, ActivityBar, PendingPermissions, ServerQueue, OutboxList, ComposerBox,
 * setup action bar) and any active soft keyboard (`visualViewport`), stay
 * within the visible viewport, and never overlap each other when both are
 * visible.
 *
 * On mobile (< 768px), notices always apply safe-area positioning and lift
 * above all bottom-docked chrome. On desktop (>= 768px), notices lift above
 * bottom-docked composers (using the tallest bottom-docked composer across
 * split panes), stack downloads above a visible toast, and leave pages without
 * a bottom-docked composer (Settings, Devices, etc.) at their static positions.
 *
 * Measures live heights via ResizeObserver + MutationObserver + visualViewport
 * on existing DOM elements, without modifying layout or composer files.
 */
import { useLayoutEffect, useState, useSyncExternalStore, type RefObject } from "react";
import { useMediaQuery } from "usehooks-ts";

const MOBILE_QUERY = "(max-width: 767px)";
const FLOATING_GAP = 8;
const VIEWPORT_TOP_MARGIN = 8;
const DEFAULT_BOTTOM_GAP = 12;
/**
 * Maximum distance from the viewport bottom for a desktop composer dock to
 * count as bottom-docked. Bottom-edge panes sit 0–8px above the viewport
 * bottom (`md:m-2`); mid-page composers (new-session, upper vertical split
 * panes) sit much higher and stay clear of bottom notices.
 */
const DESKTOP_BOTTOM_DOCK_THRESHOLD = 64;
/**
 * Maximum vertical gap (px) between a transcript jump control strip
 * (`[data-composer-band]`) and the top edge of a measured bottom dock for it
 * to extend bottom clearance.
 */
const BAND_ADJACENCY_TOLERANCE = 2;

/**
 * Matches the full bottom dock wrappers (`div.pb-safe` in composer / new-session
 * / chat-home, `nav.pb-safe` in root-layout) plus fallback selectors for
 * individual bottom bars (`ActivityBar`, `PendingPermissions`, `ComposerBox`,
 * `ActionBar`) if rendered outside `.pb-safe`.
 */
export const BOTTOM_CHROME_SELECTOR =
  "nav.pb-safe, .pb-safe, [data-activity-bar], [data-permissions-dock], [data-composer-tray], [data-composer], [data-testid='composer-read-only'], [data-testid='action-bar']";

/**
 * Composer-specific bottom dock markers measured on desktop (>= 768px),
 * excluding the vertical left rail (`nav.pb-safe`) and non-composer footers.
 */
export const DESKTOP_COMPOSER_SELECTOR =
  "[data-activity-bar], [data-permissions-dock], [data-composer-tray], [data-composer], [data-testid='composer-read-only']";

/**
 * Control strip sitting flush above the composer ("jump to newest" / "jump to
 * first unread"), counted whenever its bottom edge touches a measured bottom
 * dock.
 */
export const COMPOSER_BAND_SELECTOR = "[data-composer-band]";

const DESKTOP_CANDIDATE_SELECTOR = `.pb-safe, ${DESKTOP_COMPOSER_SELECTOR}`;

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

/**
 * Measure visible bottom-docked chrome and active visualViewport inset.
 * On mobile (`mobile: true`), measures all bottom chrome including the mobile
 * bottom nav and soft keyboard inset. On desktop (`mobile: false`), measures
 * only bottom-docked composer chrome so non-composer pages keep their static
 * notice positions.
 */
export function measureBottomChrome({ mobile = true }: { mobile?: boolean } = {}): ViewportMeasurement {
  if (typeof document === "undefined" || typeof window === "undefined") {
    return { clearance: 0, visibleTop: 0, viewportHeight: 0, elements: [] };
  }
  const vh = window.innerHeight;
  if (vh <= 0) return { clearance: 0, visibleTop: 0, viewportHeight: 0, elements: [] };

  const vv = window.visualViewport;
  const visibleTop = vv ? Math.max(0, Math.ceil(vv.offsetTop)) : 0;
  const keyboardInset = vv ? Math.max(0, Math.ceil(vh - (vv.offsetTop + vv.height))) : 0;

  let clearance = mobile ? keyboardInset : 0;
  const elements: Element[] = [];
  const dockRects: DOMRect[] = [];
  const selector = mobile ? BOTTOM_CHROME_SELECTOR : DESKTOP_CANDIDATE_SELECTOR;
  for (const el of document.querySelectorAll(selector)) {
    if (el.closest("[role='dialog'], [data-bottom-sheet], [data-testid='setup-toast'], [data-testid='blob-transfers']")) {
      continue;
    }
    if (!mobile) {
      // On desktop, `nav.pb-safe` is the vertical left rail, not bottom chrome.
      if (el.tagName === "NAV") continue;
      if (!el.matches(DESKTOP_COMPOSER_SELECTOR) && !el.querySelector(DESKTOP_COMPOSER_SELECTOR)) {
        continue;
      }
    }
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    if (getComputedStyle(el).visibility === "hidden") continue;
    // Skip full-viewport wrappers; allow tall bottom docks (activity bar + queue + multiline composer).
    if (r.top <= visibleTop + 24 || r.bottom > vh + 2 || r.height >= vh - 48) continue;
    // On desktop, ignore mid-page composers (new-session, upper split panes).
    if (!mobile && vh - r.bottom > DESKTOP_BOTTOM_DOCK_THRESHOLD) continue;
    elements.push(el);
    dockRects.push(r);
    clearance = Math.max(clearance, Math.ceil(vh - r.top));
  }
  // Include any jump/unread control strip sitting flush above a measured bottom dock.
  if (dockRects.length > 0) {
    for (const band of document.querySelectorAll(COMPOSER_BAND_SELECTOR)) {
      if (band.closest("[role='dialog'], [data-bottom-sheet], [data-testid='setup-toast'], [data-testid='blob-transfers']")) {
        continue;
      }
      const r = band.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) continue;
      if (getComputedStyle(band).visibility === "hidden") continue;
      if (r.top <= visibleTop + 24 || r.bottom > vh + 2 || r.height >= vh - 48) continue;
      const touchesDock = dockRects.some(
        (dock) => Math.abs(r.bottom - dock.top) <= BAND_ADJACENCY_TOLERANCE && r.left < dock.right && r.right > dock.left,
      );
      if (!touchesDock) continue;
      elements.push(band);
      clearance = Math.max(clearance, Math.ceil(vh - r.top));
    }
  }
  if (!mobile && elements.length > 0) {
    clearance = Math.max(clearance, keyboardInset);
  }
  return { clearance, visibleTop, viewportHeight: vh, elements };
}

/**
 * Report the live height of the visible setup toast so download progress can
 * stack cleanly above it without overlapping.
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

export interface FloatingBottomStyle {
  bottom: string;
  maxHeight?: string;
  availablePx?: number;
}

/**
 * Pure calculation for floating notice positioning.
 * Returns `null` when inactive, or on desktop (`mobile === false`) when no
 * bottom-docked composer is present (`clearance <= 0`) so static classes stay
 * intact on non-composer pages.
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
}): FloatingBottomStyle | null {
  if (!active) return null;
  if (!mobile && clearance <= 0) return null;

  const basePx = clearance > 0 ? clearance + FLOATING_GAP : DEFAULT_BOTTOM_GAP;
  const base =
    clearance > 0
      ? `max(calc(${DEFAULT_BOTTOM_GAP}px + env(safe-area-inset-bottom, 0px)), ${basePx}px)`
      : `calc(${DEFAULT_BOTTOM_GAP}px + env(safe-area-inset-bottom, 0px))`;

  const stackOffset = stackAboveToast && currentToastHeight > 0 ? currentToastHeight + FLOATING_GAP : 0;
  const maxBottomPx = viewportHeight > 0 ? Math.max(0, viewportHeight - visibleTop) : null;
  const clampedBottomPx = maxBottomPx !== null ? Math.min(basePx + stackOffset, maxBottomPx) : basePx + stackOffset;
  const effectiveStackOffset = Math.max(0, clampedBottomPx - basePx);
  const bottom =
    maxBottomPx !== null && basePx > maxBottomPx
      ? `${maxBottomPx}px`
      : effectiveStackOffset > 0
        ? `calc(${base} + ${effectiveStackOffset}px)`
        : base;

  const available =
    viewportHeight > 0
      ? Math.max(0, viewportHeight - visibleTop - clampedBottomPx - VIEWPORT_TOP_MARGIN)
      : null;

  return available !== null ? { bottom, maxHeight: `${available}px`, availablePx: available } : { bottom };
}

/**
 * Returns inline positioning (`bottom`, plus `maxHeight` when clamped inside
 * the visible viewport) so floating notices clear the bottom dock (mobile nav,
 * composer, soft keyboard, safe-area inset) and (when `stackAboveToast` is
 * true) any visible setup toast.
 *
 * Returns `null` when inactive, or on desktop (`>= 768px`) pages without a
 * bottom-docked composer so static desktop classes stay active.
 */
export function useFloatingBottom(
  active: boolean,
  { stackAboveToast = false }: { stackAboveToast?: boolean } = {},
): FloatingBottomStyle | null {
  const mobile = useMediaQuery(MOBILE_QUERY, { defaultValue: false });
  const currentToastHeight = useSyncExternalStore(subscribeToastHeight, getToastHeight, () => 0);
  const [metrics, setMetrics] = useState<{ clearance: number; visibleTop: number; viewportHeight: number }>({
    clearance: 0,
    visibleTop: 0,
    viewportHeight: 0,
  });

  useLayoutEffect(() => {
    if (!active) {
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
      const { clearance, visibleTop, viewportHeight, elements } = measureBottomChrome({ mobile });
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
  }, [active, mobile]);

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
