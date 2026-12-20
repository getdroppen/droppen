import { type RefObject, useEffect, useState } from "react";

/**
 * Shared height cap and scroll container classes for queued-message strips
 * above the composer (`ServerQueueList` and `OutboxList`).
 *
 * Caps height at `min(12rem, 25dvh)` (~5–6 rows on desktop/mobile and ~4 rows
 * on 600px short viewports) so a deep backlog never crushes the transcript
 * above, while 1–3 items stay naturally compact with zero wasted space.
 * `scroll-pt-7` keeps keyboard focus and programmatic scroll targets clear of
 * the sticky header row.
 */
export const QUEUE_LIST_SCROLLER_CLASS =
  "queue-scroll max-h-[min(12rem,25dvh)] overflow-x-hidden overflow-y-auto overscroll-contain scroll-pt-7";

/** Sticky header row for a queued-message list; border toggles on scroll without layout shift. */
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
 */
export function useVerticalScrollCue(ref: RefObject<HTMLDivElement | null>, contentKey: string): VerticalScrollCue {
  const [cue, setCue] = useState<VerticalScrollCue>(NO_CUE);

  useEffect(() => {
    const el = ref.current;
    if (!el) {
      setCue((prev) => (prev.top || prev.bottom ? NO_CUE : prev));
      return;
    }
    const update = () => {
      const top = el.scrollTop > 1;
      const bottom = el.scrollHeight - el.clientHeight - el.scrollTop > 1;
      setCue((prev) => (prev.top === top && prev.bottom === bottom ? prev : { top, bottom }));
    };
    update();
    el.addEventListener("scroll", update, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(update);
    observer?.observe(el);
    return () => {
      el.removeEventListener("scroll", update);
      observer?.disconnect();
    };
  }, [ref, contentKey]);

  return cue;
}
