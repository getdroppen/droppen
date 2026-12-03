import { useCallback, useState, useSyncExternalStore } from "react";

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
  if (clock.timer === null) {
    // If an entry survived an aborted render and went stale before commit,
    // refresh once on start so the newly mounted consumer never reads old time.
    const fresh = Date.now();
    if (fresh - clock.now >= Math.min(intervalMs, 1000)) {
      clock.now = fresh;
      onChange();
    }
    clock.timer = setInterval(() => {
      clock.now = Date.now();
      for (const listener of clock.listeners) listener();
    }, intervalMs);
  }
  return () => {
    clock.listeners.delete(onChange);
    if (clock.listeners.size === 0) {
      if (clock.timer !== null) {
        clearInterval(clock.timer);
        clock.timer = null;
      }
      clocks.delete(intervalMs);
    }
  };
}

function snapshotClock(intervalMs: number): number {
  if (!Number.isFinite(intervalMs) || intervalMs <= 0) return Date.now();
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
 * Returns the millisecond instant to measure against, which is also what makes
 * a component using it testable — pass the value down rather than calling
 * `Date.now()` inside the formatter.
 *
 * `active` exists so the one-second tick under a running turn stops the moment
 * the turn does, instead of re-rendering an idle transcript forever.
 */
export function useTicker(intervalMs: number, active = true): number {
  const [mountNow] = useState(() => Date.now());
  const subscribe = useCallback(
    (onChange: () => void) => (active ? subscribeClock(intervalMs, onChange) : noopUnsub),
    [intervalMs, active],
  );
  const getSnapshot = useCallback(
    () => (active ? snapshotClock(intervalMs) : mountNow),
    [intervalMs, active, mountNow],
  );
  const getServerSnapshot = useCallback(() => mountNow, [mountNow]);
  return useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
}
