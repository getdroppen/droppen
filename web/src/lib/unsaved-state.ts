import { useEffect, useLayoutEffect, useRef } from "react";

/**
 * Unified registry of unsaved in-memory state across the page.
 *
 * When navigating to a top-level lazy view whose chunk has been replaced by a
 * newer deployment, the app only auto-navigates to load the new build when this
 * registry reports no active unsaved state. Whenever any source is active — or
 * cannot be ruled out — the app keeps the current page intact and shows an
 * update card so the user chooses when to reload.
 */
export type UnsavedStateKind =
  | "split-panes"
  | "session-draft"
  | "session-draft-flush"
  | "new-session-draft"
  | "chat-home-draft"
  | "api-chat-draft"
  | "question-draft"
  | "voice-recording"
  | "voice-transcribing"
  | "upload"
  | "streaming-reply"
  | "app-frame"
  | "screen-frame"
  | "screen-layout-unsaved"
  | "settings-form"
  | "unknown";

interface RegistryEntry {
  readonly id: number;
  readonly kind: UnsavedStateKind;
  readonly isActive?: () => boolean;
}

interface RecentDirtyUnmount {
  readonly kind: UnsavedStateKind;
  readonly until: number;
}

/**
 * Grace window for a component that unmounted while still holding unsaved state
 * (for example, navigating directly from a view with a draft to a stale route
 * whose lazy chunk fails a few milliseconds after the previous route unmounts).
 */
export const RECENT_DIRTY_UNMOUNT_MS = 3_000;

const entries = new Map<number, RegistryEntry>();
const recentUnmounts: RecentDirtyUnmount[] = [];
let nextEntryId = 1;

const useIsomorphicLayoutEffect = typeof document !== "undefined" ? useLayoutEffect : useEffect;

/**
 * Register an unsaved-state source and return an idempotent unregister handle.
 *
 * When `isActive` is omitted, the registration itself represents active unsaved
 * state until unregistered. When `isActive` is provided, throwing or returning
 * a non-boolean is treated conservatively as active unsaved state.
 */
export function registerUnsavedState(kind: UnsavedStateKind, isActive?: () => boolean): () => void {
  const id = nextEntryId++;
  entries.set(id, { id, kind, isActive });
  return () => {
    entries.delete(id);
  };
}

/** Record that a component unmounted while still holding active unsaved state. */
export function noteDirtyUnmount(kind: UnsavedStateKind, now: number = Date.now()): void {
  pruneRecentUnmounts(now);
  recentUnmounts.push({ kind, until: now + RECENT_DIRTY_UNMOUNT_MS });
}

function pruneRecentUnmounts(now: number): void {
  for (let i = recentUnmounts.length - 1; i >= 0; i--) {
    if (recentUnmounts[i]!.until <= now) recentUnmounts.splice(i, 1);
  }
}

/** Clear recent dirty-unmount latches (called once a route view finishes loading). */
export function clearRecentDirtyUnmounts(): void {
  recentUnmounts.length = 0;
}

/**
 * React hook for components to register and unregister unsaved state.
 *
 * Clearing `active` while mounted unregisters immediately with no grace latch.
 * Unmounting while `active` is still `true` records a short latch so a stale
 * chunk failure triggered by that navigation still shows the update card.
 */
export function useUnsavedState(kind: UnsavedStateKind, active: boolean): void {
  const activeRef = useRef(active);
  activeRef.current = active;
  const kindRef = useRef(kind);
  kindRef.current = kind;

  useIsomorphicLayoutEffect(() => {
    if (!active) return;
    return registerUnsavedState(kind);
  }, [kind, active]);

  useIsomorphicLayoutEffect(() => {
    return () => {
      if (activeRef.current) noteDirtyUnmount(kindRef.current);
    };
  }, []);
}

function collectDomFallbackReasons(reasons: Set<string>): void {
  if (typeof document === "undefined") return;
  try {
    for (const el of document.querySelectorAll("textarea")) {
      if (el.disabled || el.readOnly) continue;
      if (el.value.trim().length > 0) {
        reasons.add("dom-textarea-draft");
        break;
      }
    }
    if (document.querySelector("iframe") !== null) {
      reasons.add("dom-iframe");
    }
    if (document.querySelector('[data-unsaved="true"], [data-voice-recording="true"], [data-voice-transcribing="true"]') !== null) {
      reasons.add("dom-marked-unsaved");
    }
  } catch {
    // Indeterminate DOM state is treated conservatively as unsaved.
    reasons.add("unknown");
  }
}

/**
 * Return all active unsaved-state reasons currently protecting the page from
 * automatic navigation on stale lazy chunks.
 */
export function getUnsavedStateReasons(options?: { includeRecentUnmount?: boolean; now?: number }): string[] {
  const reasons = new Set<string>();

  for (const entry of entries.values()) {
    if (!entry.isActive) {
      reasons.add(entry.kind);
      continue;
    }
    try {
      const active = entry.isActive();
      if (active !== false) reasons.add(typeof active === "boolean" ? entry.kind : "unknown");
    } catch {
      reasons.add("unknown");
    }
  }

  if (options?.includeRecentUnmount) {
    const now = options.now ?? Date.now();
    pruneRecentUnmounts(now);
    for (const item of recentUnmounts) reasons.add(item.kind);
  }

  collectDomFallbackReasons(reasons);
  return [...reasons];
}

/** True when any registered source or conservative DOM check reports unsaved state. */
export function hasUnsavedState(options?: { includeRecentUnmount?: boolean; now?: number }): boolean {
  return getUnsavedStateReasons(options).length > 0;
}

/** Reset module-level registry state between unit tests. */
export function resetUnsavedStateForTests(): void {
  entries.clear();
  recentUnmounts.length = 0;
}
