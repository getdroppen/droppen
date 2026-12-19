/*
 * Mobile (< 768px) bottom-edge positioning for floating notices (setup toasts
 * and cloud blob download progress) so they lift cleanly above whatever bottom
 * chrome is mounted (Composer, mobile bottom nav, setup action bar) and never
 * overlap each other when both are visible. Desktop (>= 768px) is untouched.
 *
 * Measures live heights via ResizeObserver + MutationObserver on the existing
 * bottom chrome elements, without coupling to or editing layout/composer files.
 */
import { useEffect, useLayoutEffect, useState, useSyncExternalStore, type RefObject } from "react";
import { useMediaQuery } from "usehooks-ts";

const MOBILE_QUERY = "(max-width: 767px)";
const FLOATING_GAP = 8;
const BOTTOM_CHROME_SELECTOR =
  "nav.pb-safe, .pb-safe, [data-composer-tray], [data-composer], [data-testid='composer-read-only'], [data-testid='action-bar']";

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

/** Measure visible bottom-docked chrome and return how many px from the bottom edge it occupies. */
function measureBottomChrome(): { clearance: number; elements: Element[] } {
  if (typeof document === "undefined" || typeof window === "undefined") {
    return { clearance: 0, elements: [] };
  }
  const vh = window.innerHeight;
  if (vh <= 0) return { clearance: 0, elements: [] };

  let clearance = 0;
  const elements: Element[] = [];
  for (const el of document.querySelectorAll(BOTTOM_CHROME_SELECTOR)) {
    if (el.closest("[role='dialog'], [data-bottom-sheet], [data-testid='setup-toast'], [data-testid='blob-transfers']")) {
      continue;
    }
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    if (getComputedStyle(el).visibility === "hidden") continue;
    // Ignore full-height scroll containers or elements outside the lower dock.
    if (r.top <= 48 || r.bottom > vh + 2 || r.height >= vh * 0.65) continue;
    elements.push(el);
    clearance = Math.max(clearance, Math.ceil(vh - r.top));
  }
  return { clearance, elements };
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

/**
 * Returns a CSS `bottom` value on mobile (`< 768px`) that clears Composer,
 * bottom nav, safe-area inset, and (when `stackAboveToast` is true) any
 * visible setup toast. Returns `null` on desktop so static classes apply.
 */
export function useMobileFloatingBottom(active: boolean, { stackAboveToast = false }: { stackAboveToast?: boolean } = {}): string | null {
  const mobile = useMediaQuery(MOBILE_QUERY, { defaultValue: false });
  const currentToastHeight = useSyncExternalStore(subscribeToastHeight, getToastHeight, () => 0);
  const [clearance, setClearance] = useState(0);

  const enabled = active && mobile;

  useLayoutEffect(() => {
    if (!enabled) {
      setClearance(0);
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
      const { clearance: next, elements } = measureBottomChrome();
      setClearance((prev) => (prev === next ? prev : next));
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

    return () => {
      if (raf !== 0) cancelAnimationFrame(raf);
      ro?.disconnect();
      mo?.disconnect();
      window.removeEventListener("resize", schedule);
    };
  }, [enabled]);

  // Reset stored clearance if viewport crosses from mobile to desktop.
  useEffect(() => {
    if (!enabled) setClearance(0);
  }, [enabled]);

  if (!enabled) return null;
  const base =
    clearance > 0
      ? `max(calc(12px + env(safe-area-inset-bottom, 0px)), ${clearance + FLOATING_GAP}px)`
      : "calc(12px + env(safe-area-inset-bottom, 0px))";
  if (stackAboveToast && currentToastHeight > 0) {
    return `calc(${base} + ${currentToastHeight + FLOATING_GAP}px)`;
  }
  return base;
}
