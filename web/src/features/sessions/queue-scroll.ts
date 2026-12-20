import { type RefObject, useEffect, useState } from "react";

/**
 * Shared height cap and scroll container classes for queued-message strips
 * above the composer (`ServerQueueList` and `OutboxList`).
 *
 * Caps height at `min(12rem, 20cqh)` against the nearest size query container
 * — the session view root `.session-pane-container` (the `session-pane` name
 * is only for `@container session-pane` queries; `cqh` always resolves to the
 * nearest size container and falls back to `svh` outside one): ~5–6 rows on
 * desktop/mobile, ~3.5 rows on 600px short viewports, and ~2 rows in a 50/50
 * vertical split (~413px pane) so the transcript always retains readable height
 * while 1–3 items stay naturally compact with zero wasted space.
 *
 * Overflow and overscroll containment live solely in `@utility queue-scroll`
 * (`web/src/index.css`). `scroll-pt-7` keeps keyboard focus and programmatic
 * scroll targets clear of the single-line sticky header.
 */
export const QUEUE_LIST_SCROLLER_CLASS = "queue-scroll max-h-[min(12rem,20cqh)] scroll-pt-7";

/** Sticky single-line header row for a queued-message list; border toggles on scroll without layout shift. */
export const QUEUE_LIST_HEADER_CLASS = "sticky top-0 z-10 border-b bg-panel px-3 py-1 font-mono text-2xs text-faint";

/** Bottom fade cue shown only while more rows lie below the scroll fold (leaves the 6px scrollbar crisp). */
export const QUEUE_LIST_FADE_CLASS =
  "pointer-events-none absolute right-1.5 bottom-0 left-0 z-10 h-6 bg-linear-to-t from-panel via-panel/80 to-transparent";

export interface VerticalScrollCue {
  /** True once scrolled past the top edge (shows a hairline divider under the sticky header). */
  top: boolean;
  /** True while more content sits below the visible bottom edge (shows the bottom edge fade). */
  bottom: boolean;
}

const NO_CUE: VerticalScrollCue = { top: false, bottom: false };

/**
 * Track whether a vertical scroll container has scrolled away from the top
 * edge or still has overflowing rows below the fold.
 *
 * Observes the container itself, every direct child element (`ResizeObserver`),
 * and DOM/text mutations (`MutationObserver`) so row height changes inside a
 * capped container (such as parked-head reasons, restarting copy, or wrapped
 * badges) refresh the cues immediately without needing a manual scroll.
 */
export function useVerticalScrollCue(ref: RefObject<HTMLDivElement | null>, active: boolean): VerticalScrollCue {
  const [cue, setCue] = useState<VerticalScrollCue>(NO_CUE);

  useEffect(() => {
    const el = ref.current;
    if (!active || !el) {
      setCue((prev) => (prev.top || prev.bottom ? NO_CUE : prev));
      return;
    }

    const update = () => {
      const top = el.scrollTop > 1;
      const bottom = el.scrollHeight - el.clientHeight - el.scrollTop > 1;
      setCue((prev) => (prev.top === top && prev.bottom === bottom ? prev : { top, bottom }));
    };

    const observed = new Set<Element>();
    const resizeObserver = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(update);

    const syncObservedChildren = () => {
      if (!resizeObserver) return;
      const current = new Set<Element>(Array.from(el.children));
      for (const node of observed) {
        if (!current.has(node)) {
          resizeObserver.unobserve(node);
          observed.delete(node);
        }
      }
      for (const child of current) {
        if (!observed.has(child)) {
          resizeObserver.observe(child);
          observed.add(child);
        }
      }
    };

    resizeObserver?.observe(el);
    syncObservedChildren();
    update();

    el.addEventListener("scroll", update, { passive: true });
    const mutationObserver =
      typeof MutationObserver === "undefined"
        ? null
        : new MutationObserver(() => {
            syncObservedChildren();
            update();
          });
    mutationObserver?.observe(el, { childList: true, subtree: true, characterData: true });

    return () => {
      el.removeEventListener("scroll", update);
      mutationObserver?.disconnect();
      resizeObserver?.disconnect();
    };
  }, [ref, active]);

  return cue;
}
