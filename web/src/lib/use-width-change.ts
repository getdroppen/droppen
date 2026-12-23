import { useEffect, useRef, type RefObject } from "react";

/**
 * Calls `changed` when the element in `ref` has become wider or narrower: for
 * what was measured for the width it had. Its height is not looked at, so
 * `changed` may set that; nor is it called while the element is hidden, only
 * once it is seen again. `there` says whether the element is rendered at all,
 * when it is not always.
 */
export function useWidthChange(ref: RefObject<HTMLElement | null>, changed: () => void, there = true): void {
  const latest = useRef(changed);
  latest.current = changed;
  useEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    // With its borders and scrollbar: one that comes or goes as `changed` sets the height is no change.
    let width = el.offsetWidth;
    const observer = new ResizeObserver(() => {
      if (el.offsetWidth === width) return;
      width = el.offsetWidth;
      if (width > 0) latest.current();
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [ref, there]);
}
