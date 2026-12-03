import { useCallback, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { usePaneVisible } from "@/app/pane-visibility";

interface SharedClock {
  listeners: Set<() => void>;
  now: number;
  timer: ReturnType<typeof setInterval> | null;
}

/**
 * One interval per cadence, shared across every mounted consumer (sidebar
 * timestamps, activity chips, turn stopwatches), following the same single-clock
 * pattern as `LiveDot`: dozens of visible rows share one timer and repaint in
 * lockstep, and when the last subscriber unmounts the interval and entry are
 * removed so idle pages keep zero timers.
 */
const clocks = new Map<number, SharedClock>();
const noopUnsub = () => {};
let visibilityBound = false;

function handleVisibilityChange() {
  if (typeof document === "undefined" || document.visibilityState !== "visible") return;
  const fresh = Date.now();
  for (const [intervalMs, clock] of clocks) {
    if (fresh - clock.now >= intervalMs) {
      clock.now = fresh;
      for (const listener of clock.listeners) listener();
    }
  }
}

function syncVisibilityListener() {
  if (typeof document === "undefined") return;
  if (clocks.size > 0 && !visibilityBound) {
    document.addEventListener("visibilitychange", handleVisibilityChange);
    visibilityBound = true;
  } else if (clocks.size === 0 && visibilityBound) {
    document.removeEventListener("visibilitychange", handleVisibilityChange);
    visibilityBound = false;
  }
}

function getOrCreateClock(intervalMs: number): SharedClock {
  let clock = clocks.get(intervalMs);
  if (!clock) {
    clock = { listeners: new Set(), now: Date.now(), timer: null };
    clocks.set(intervalMs, clock);
  }
  return clock;
}

function subscribeClock(intervalMs: number, onChange: () => void): () => void {
  if (!Number.isFinite(intervalMs) || intervalMs <= 0) return noopUnsub;
  const clock = getOrCreateClock(intervalMs);
  clock.listeners.add(onChange);
  syncVisibilityListener();
  const fresh = Date.now();
  if (clock.timer === null) {
    // If an entry survived an aborted render and went stale before commit,
    // refresh once on start so the newly mounted consumer never reads old time.
    if (fresh - clock.now >= Math.min(intervalMs, 1000)) {
      clock.now = fresh;
      onChange();
    }
    clock.timer = setInterval(() => {
      clock.now = Date.now();
      for (const listener of clock.listeners) listener();
    }, intervalMs);
  } else if (fresh - clock.now >= intervalMs) {
    // A throttled background timer fell behind by at least one interval: catch
    // every consumer up immediately when a new subscriber joins.
    clock.now = fresh;
    for (const listener of clock.listeners) listener();
  }
  return () => {
    clock.listeners.delete(onChange);
    if (clock.listeners.size === 0) {
      if (clock.timer !== null) {
        clearInterval(clock.timer);
        clock.timer = null;
      }
      clocks.delete(intervalMs);
      syncVisibilityListener();
    }
  };
}

function snapshotClock(intervalMs: number): number {
  return getOrCreateClock(intervalMs).now;
}

/**
 * A shared clock for text that is relative to *now* rather than to the data.
 *
 * "3s ago" and "17m" are computed from `Date.now()`, so they are wrong the
 * moment they are painted and stay wrong until something unrelated re-renders
 * them. The sidebar's relative column was the visible form of this: it only
 * recomputed when the feed pushed, so a quiet instance showed a wall of `2m`
 * an hour after the fact.
 *
 * Consumers sharing an `intervalMs` read the same lockstep timestamp (at most
 * one interval old on mid-cycle mount, and refreshed immediately when a stale
 * tab returns to the foreground). When `active` turns `false`, the hook freezes
 * on the last observed tick rather than reverting to mount time.
 *
 * Returns the millisecond instant to measure against, which is also what makes
 * a component using it testable — pass the value down rather than calling
 * `Date.now()` inside the formatter.
 *
 * Hidden keep-alive screens and background browser tabs pause subscriptions
 * automatically via {@link usePaneVisible} and snap to fresh time when visible
 * again.
 */
export function useTicker(intervalMs: number, active = true): number {
  const visible = usePaneVisible();
  const [mountNow] = useState(() => Date.now());
  const lastNowRef = useRef(mountNow);
  const valid = active && visible && Number.isFinite(intervalMs) && intervalMs > 0;
  const subscribe = useCallback(
    (onChange: () => void) => (valid ? subscribeClock(intervalMs, onChange) : noopUnsub),
    [intervalMs, valid],
  );
  const getSnapshot = useCallback(
    () => (valid ? snapshotClock(intervalMs) : lastNowRef.current),
    [intervalMs, valid],
  );
  const getServerSnapshot = useCallback(() => mountNow, [mountNow]);
  const now = useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
  useLayoutEffect(() => {
    if (valid) lastNowRef.current = now;
  }, [valid, now]);
  return now;
}
