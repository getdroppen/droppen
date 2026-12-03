/*
 * Lightweight intent-prefetch bridge for session links.
 *
 * Kept free of `session-feed-pool.ts` so boot-chunk callers (`MachineLink`)
 * do not pull the feed pool into the initial bundle. Once `use-session-feed`
 * loads (prefetched on first paint), it registers its synchronous prefetcher
 * here; until then, intent prefetch loads that chunk and warms the feed.
 */
import type { MachineKey } from "@/lib/machines/key";

type SessionPrefetcher = (machine: MachineKey, source: string, id: string) => void;

let prefetcher: SessionPrefetcher | null = null;

export function registerSessionPrefetcher(fn: SessionPrefetcher): void {
  prefetcher = fn;
}

export function prefetchSession(machine: MachineKey, source: string, id: string): void {
  if (prefetcher) {
    prefetcher(machine, source, id);
    return;
  }
  void import("./use-session-feed")
    .then((m) => m.prefetchSessionFeed(machine, source, id))
    .catch(() => undefined);
}
