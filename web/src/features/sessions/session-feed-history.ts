import { OPENING_ITEMS } from "./feed-constants.js";
import { isSessionSource } from "./new-session-flow";
import type { FeedPoolDeps, FeedState, FeedView } from "./session-feed-pool.js";
import {
  appendHistoryPage,
  historyQueryFor,
  JUMP_WINDOW_AFTER,
  JUMP_WINDOW_BEFORE,
  prependHistoryPage,
  replaceWindowFromHistory,
  trimLiveWindow,
  trimWindowTail,
  WINDOW_PAGE_SIZE,
  windowHasMoreAfter,
  type TranscriptHistoryPage,
  type TranscriptWindow,
} from "./session-feed-state.js";

export const HISTORY_CANCELLED = Symbol("history_cancelled");
export const HISTORY_TIMEOUT = Symbol("history_timeout");
export const MAX_HISTORY_AUTO_RETRIES = 1;

export const HISTORY_ERROR_TIMEOUT = "loading history timed out";
export const HISTORY_ERROR_EMPTY = "empty history response";
export const HISTORY_ERROR_DRIFTED = "session changed while loading history";
export const HISTORY_ERROR_MISMATCH = "history page did not match the current window";
export const HISTORY_ERROR_CHANGED = "transcript_changed";

export interface HistorySliceResult {
  commitSlice: TranscriptHistoryPage;
  remainingBuffer: TranscriptHistoryPage | null;
}

export type HistoryApplyOutcome = "applied" | "done" | "drifted" | "mismatch";

export interface HistoryRequestHandle {
  controller: AbortController;
  aborted: Promise<never>;
  done(): void;
}

/**
 * Minimal surface `SessionFeed` exposes to the history pagination routines so
 * upward/downward paging and window jumps live outside `session-feed-pool.ts`.
 */
export interface FeedHistoryHost {
  readonly source: string;
  readonly id: string;
  readonly deps: Pick<FeedPoolDeps, "fetchHistory">;
  getView(): FeedView;
  patch(next: Partial<FeedView>): void;
  setData(fn: (prev: FeedState | null) => FeedState | null): void;
  updateWindow(state: FeedState, window: TranscriptWindow): FeedState;
  currentEpoch(): number;
  nextHistoryGeneration(): number;
  isCurrentHistory(epoch: number, gen: number): boolean;
  isLoadingEarlier(): boolean;
  setLoadingEarlier(loading: boolean): void;
  isLoadingLater(): boolean;
  setLoadingLater(loading: boolean): void;
  getEarlierBuffer(): TranscriptHistoryPage | null;
  setEarlierBuffer(buf: TranscriptHistoryPage | null): void;
  getLaterBuffer(): TranscriptHistoryPage | null;
  setLaterBuffer(buf: TranscriptHistoryPage | null): void;
  clearSavedScroll(): void;
  clearTailCatchup(): void;
  abortHistory(reason: unknown): void;
  beginHistoryRequest(): HistoryRequestHandle;
  requestFullResync(tailCatchup?: boolean): boolean;
}

/** Map a non-applied history merge outcome to its retryable user-facing error. */
export function historyRetryError(outcome: "drifted" | "mismatch"): string {
  return outcome === "drifted" ? HISTORY_ERROR_DRIFTED : HISTORY_ERROR_MISMATCH;
}

/** Slice up to `pageSize` items off the tail of a buffered earlier page. */
export function sliceEarlierBuffer(
  buf: TranscriptHistoryPage,
  pageSize = WINDOW_PAGE_SIZE,
): HistorySliceResult | null {
  if (buf.items.length === 0 || pageSize <= 0) return null;
  const take = Math.min(pageSize, buf.items.length);
  const cut = buf.items.length - take;
  const commitSlice: TranscriptHistoryPage = {
    sig: buf.sig,
    items: cut === 0 ? buf.items : buf.items.slice(cut),
    startIndex: buf.startIndex + cut,
    endIndex: buf.endIndex,
    totalItems: buf.totalItems,
    hasMoreBefore: cut > 0 ? true : buf.hasMoreBefore,
    startFp: cut === 0 ? buf.startFp : null,
  };
  const remainingBuffer: TranscriptHistoryPage | null =
    cut > 0
      ? {
          sig: buf.sig,
          items: buf.items.slice(0, cut),
          startIndex: buf.startIndex,
          endIndex: buf.startIndex + cut,
          totalItems: buf.totalItems,
          hasMoreBefore: buf.hasMoreBefore,
          startFp: buf.startFp,
        }
      : null;
  return { commitSlice, remainingBuffer };
}

/** Split an oversized fetched earlier page into one commit slice and a buffered prefix. */
export function splitEarlierPage(
  page: TranscriptHistoryPage,
  before: number,
  targetSig: string,
  pageSize = WINDOW_PAGE_SIZE,
): HistorySliceResult {
  if (page.items.length > pageSize && page.endIndex === before) {
    const cut = page.items.length - pageSize;
    return {
      commitSlice: {
        sig: targetSig,
        items: page.items.slice(cut),
        startIndex: page.startIndex + cut,
        endIndex: page.endIndex,
        totalItems: page.totalItems,
        hasMoreBefore: true,
        startFp: null,
      },
      remainingBuffer: {
        sig: targetSig,
        items: page.items.slice(0, cut),
        startIndex: page.startIndex,
        endIndex: page.startIndex + cut,
        totalItems: page.totalItems,
        hasMoreBefore: page.hasMoreBefore,
        startFp: page.startFp,
      },
    };
  }
  return {
    commitSlice: targetSig === page.sig ? page : { ...page, sig: targetSig },
    remainingBuffer: null,
  };
}

/**
 * Slice up to `pageSize` items starting at `after` from a later history page or
 * buffer, returning `null` if the page is malformed or does not extend past `after`.
 */
export function sliceLaterPage(
  page: TranscriptHistoryPage,
  after: number,
  pageSize = WINDOW_PAGE_SIZE,
): HistorySliceResult | null {
  if (
    !Number.isInteger(page.startIndex) ||
    !Number.isInteger(page.endIndex) ||
    !Number.isInteger(page.totalItems) ||
    page.startIndex < 0 ||
    page.endIndex < page.startIndex ||
    page.totalItems < page.endIndex ||
    page.items.length !== page.endIndex - page.startIndex ||
    page.startIndex > after ||
    page.endIndex <= after ||
    pageSize <= 0
  ) {
    return null;
  }
  const offset = after - page.startIndex;
  const available = page.items.length - offset;
  const take = Math.min(pageSize, available);
  if (take <= 0) return null;
  const commitSlice: TranscriptHistoryPage = {
    sig: page.sig,
    items: page.items.slice(offset, offset + take),
    startIndex: after,
    endIndex: after + take,
    totalItems: page.totalItems,
    hasMoreBefore: after > 0,
  };
  const remainingBuffer: TranscriptHistoryPage | null =
    offset + take < page.items.length
      ? {
          sig: page.sig,
          items: page.items.slice(offset + take),
          startIndex: after + take,
          endIndex: page.endIndex,
          totalItems: page.totalItems,
          hasMoreBefore: true,
        }
      : null;
  return { commitSlice, remainingBuffer };
}

/**
 * Page in items before the window: 100 items at a time on normal upward
 * scrolling (buffering the remainder of a 200-item server page in memory and
 * trimming the tail past 800 back to 600), or — with `from` — reaching back
 * to `from` in one request (`historyQueryFor`).
 */
export async function loadEarlierHistory(host: FeedHistoryHost, from?: number): Promise<void> {
  const initial = host.getView().data;
  if (
    !initial?.hasMoreBefore ||
    initial.startIndex <= 0 ||
    host.isLoadingEarlier() ||
    host.isLoadingLater() ||
    host.getView().isResyncing ||
    !isSessionSource(host.source)
  ) {
    return;
  }
  const epoch = host.currentEpoch();
  const gen = host.nextHistoryGeneration();
  host.setLoadingEarlier(true);
  host.patch({ isLoadingEarlier: true, historyError: null });

  let activeController: AbortController | null = null;
  try {
    // Serve the buffered half of a prior 200-item server page in 100-item
    // commits with zero extra network requests.
    const initialBuf = host.getEarlierBuffer();
    if (
      from === undefined &&
      initialBuf &&
      initialBuf.endIndex === initial.startIndex &&
      initialBuf.items.length > 0
    ) {
      const before = initial.startIndex;
      await Promise.resolve();
      if (!host.isCurrentHistory(epoch, gen)) return;
      const buf = host.getEarlierBuffer();
      if (buf && buf.endIndex === before && buf.items.length > 0) {
        const sliced = sliceEarlierBuffer(buf);
        if (sliced) {
          let applied = false;
          host.setData((prev) => {
            if (!prev || prev.startIndex !== before) return prev;
            const merged = prependHistoryPage(prev, { ...sliced.commitSlice, sig: prev.sig });
            if (merged === prev || merged.startIndex >= prev.startIndex) return prev;
            applied = true;
            host.setEarlierBuffer(sliced.remainingBuffer);
            const next = trimWindowTail(merged);
            if (next.endIndex < merged.endIndex) host.setLaterBuffer(null);
            return host.updateWindow(prev, next);
          });
          if (applied) return;
        }
        // Buffer no longer matches the window cursor; drop it and fetch fresh below.
        host.setEarlierBuffer(null);
      }
    }

    for (let attempt = 0; attempt <= MAX_HISTORY_AUTO_RETRIES; attempt++) {
      const data = host.getView().data;
      const before = data?.startIndex ?? 0;
      if (!data?.hasMoreBefore || before <= 0 || host.getView().isResyncing) return;

      const requestedSig = data.sig;
      const requestedStartFp = data.startFp ?? null;
      const req = host.beginHistoryRequest();
      const { controller, aborted } = req;
      activeController = controller;

      let retryReason: string | null = null;
      try {
        // The query proves which prefix the page has to hang off, so the server
        // can serve it however much the session has grown since.
        const query = historyQueryFor(
          {
            startIndex: before,
            endIndex: data.endIndex,
            startFp: requestedStartFp,
            prefixFp: data.prefixFp,
          },
          from,
        );
        const res = await Promise.race([
          host.deps.fetchHistory(host.source, host.id, query, controller.signal),
          aborted,
        ]);
        if (!host.isCurrentHistory(epoch, gen)) return;
        if (controller.signal.aborted) {
          if (controller.signal.reason === HISTORY_TIMEOUT) {
            host.patch({ historyError: HISTORY_ERROR_TIMEOUT });
          }
          return;
        }
        if (res.status === 409) {
          // The items before this window are not the ones it was cut from any
          // more, so it cannot be extended, only replaced.
          if (host.requestFullResync(false)) return;
          throw new Error(res.error ?? HISTORY_ERROR_CHANGED);
        }
        if (!res.page) {
          throw new Error(res.error ?? HISTORY_ERROR_EMPTY);
        }
        const page = res.page;
        // Offline copies verify `fp` on the request (returning 409 on mismatch)
        // even though they omit per-page `startFp`; a concurrent `offline:<seq>`
        // tail advance on the same copy still shares the verified prefix.
        const offlineProven =
          Boolean(query.fp) &&
          requestedSig.startsWith("offline:") &&
          page.sig.startsWith("offline:");
        const prefixProven = Boolean(page.startFp) || offlineProven;

        if (!prefixProven && page.sig !== requestedSig) {
          throw new Error(HISTORY_ERROR_DRIFTED);
        }
        if (page.items.length === 0) {
          retryReason = HISTORY_ERROR_EMPTY;
        } else {
          let outcome: HistoryApplyOutcome = "applied";
          host.setData((prev) => {
            if (!prev || !prev.hasMoreBefore || prev.startIndex <= 0) {
              outcome = "done";
              return prev;
            }
            const prevPrefixProven =
              Boolean(page.startFp) || (offlineProven && prev.sig.startsWith("offline:"));
            // Whatever the socket did meanwhile, the page still fits a window
            // that starts where it did on the same fingerprint.
            if (
              prev.startIndex !== before ||
              prev.startFp !== requestedStartFp ||
              (!prevPrefixProven && prev.sig !== requestedSig)
            ) {
              outcome = "drifted";
              return prev;
            }
            const targetSig = prevPrefixProven ? prev.sig : page.sig;
            const { commitSlice, remainingBuffer } =
              from === undefined
                ? splitEarlierPage(page, before, targetSig)
                : { commitSlice: prevPrefixProven ? { ...page, sig: prev.sig } : page, remainingBuffer: null };
            const merged = prependHistoryPage(prev, commitSlice);
            if (merged === prev || merged.startIndex >= prev.startIndex) {
              outcome = "mismatch";
              return prev;
            }
            host.setEarlierBuffer(remainingBuffer);
            // Only trim the tail during normal upward scrolling (`from === undefined`),
            // preserving full contiguous reach for legacy `loadEarlier(from)` callers.
            const next = from === undefined ? trimWindowTail(merged) : merged;
            if (next.endIndex < merged.endIndex) host.setLaterBuffer(null);
            return host.updateWindow(prev, next);
          });
          if (outcome === "applied" || outcome === "done") return;
          retryReason = historyRetryError(outcome);
        }
      } finally {
        req.done();
      }

      host.setEarlierBuffer(null);
      if (attempt >= MAX_HISTORY_AUTO_RETRIES) {
        throw new Error(retryReason);
      }
    }
  } catch (err) {
    if (!host.isCurrentHistory(epoch, gen)) return;
    if (activeController?.signal.aborted) {
      if (activeController.signal.reason === HISTORY_TIMEOUT) {
        host.patch({ historyError: HISTORY_ERROR_TIMEOUT });
      }
      return;
    }
    host.patch({ historyError: err instanceof Error ? err.message : String(err) });
  } finally {
    if (host.isCurrentHistory(epoch, gen)) {
      host.setLoadingEarlier(false);
      host.patch({ isLoadingEarlier: false });
    }
  }
}

/**
 * Page in newer items below a tail-trimmed window (`hasMoreAfter`), 100 items
 * at a time, trimming the head past 800 back to 600. Once the window reaches
 * `totalItems`, triggers a tail resync so live streaming resumes seamlessly.
 */
export async function loadLaterHistory(host: FeedHistoryHost): Promise<void> {
  const initial = host.getView().data;
  if (
    !initial ||
    !windowHasMoreAfter(initial) ||
    host.isLoadingLater() ||
    host.isLoadingEarlier() ||
    host.getView().isResyncing ||
    !isSessionSource(host.source)
  ) {
    return;
  }
  const epoch = host.currentEpoch();
  const gen = host.nextHistoryGeneration();
  host.setLoadingLater(true);
  host.patch({ isLoadingLater: true, laterHistoryError: null });

  let activeController: AbortController | null = null;
  let updated: FeedState | null = null;
  try {
    const initialBuf = host.getLaterBuffer();
    if (
      initialBuf &&
      initialBuf.startIndex <= initial.endIndex &&
      initialBuf.endIndex > initial.endIndex &&
      initialBuf.items.length > 0
    ) {
      const after = initial.endIndex;
      await Promise.resolve();
      if (!host.isCurrentHistory(epoch, gen)) return;
      const buf = host.getLaterBuffer();
      if (buf && buf.startIndex <= after && buf.endIndex > after && buf.items.length > 0) {
        const sliced = sliceLaterPage(buf, after);
        if (sliced) {
          let applied = false;
          host.setData((prev) => {
            if (!prev || !windowHasMoreAfter(prev) || prev.endIndex !== after) return prev;
            const merged = appendHistoryPage(prev, sliced.commitSlice);
            if (merged === prev || merged.endIndex <= prev.endIndex) return prev;
            applied = true;
            host.setLaterBuffer(sliced.remainingBuffer);
            const trimmed = trimLiveWindow(merged);
            if (trimmed.startIndex > merged.startIndex) host.setEarlierBuffer(null);
            updated = host.updateWindow(prev, trimmed);
            return updated;
          });
          if (applied) return;
        }
        // Buffer no longer matches the window cursor; drop it and fetch fresh below.
        host.setLaterBuffer(null);
      }
    }

    for (let attempt = 0; attempt <= MAX_HISTORY_AUTO_RETRIES; attempt++) {
      const data = host.getView().data;
      if (!data || !windowHasMoreAfter(data) || host.getView().isResyncing) return;

      const after = data.endIndex;
      const req = host.beginHistoryRequest();
      const { controller, aborted } = req;
      activeController = controller;

      let retryReason: string | null = null;
      try {
        const wantBefore = Math.min(data.totalItems, after + WINDOW_PAGE_SIZE * 2);
        const res = await Promise.race([
          host.deps.fetchHistory(host.source, host.id, { before: wantBefore, from: after }, controller.signal),
          aborted,
        ]);
        if (!host.isCurrentHistory(epoch, gen)) return;
        if (controller.signal.aborted) {
          if (controller.signal.reason === HISTORY_TIMEOUT) {
            host.patch({ laterHistoryError: HISTORY_ERROR_TIMEOUT });
          }
          return;
        }
        if (res.status === 409) {
          if (host.requestFullResync(false)) return;
          throw new Error(res.error ?? HISTORY_ERROR_CHANGED);
        }
        if (!res.page) {
          throw new Error(res.error ?? HISTORY_ERROR_EMPTY);
        }
        const page = res.page;
        if (page.items.length === 0) {
          const current = host.getView().data;
          if (!current || !windowHasMoreAfter(current)) return;
          retryReason = HISTORY_ERROR_EMPTY;
        } else {
          let outcome: HistoryApplyOutcome = "applied";
          host.setData((prev) => {
            if (!prev || !windowHasMoreAfter(prev)) {
              outcome = "done";
              return prev;
            }
            if (prev.endIndex !== after) {
              outcome = "drifted";
              return prev;
            }
            const sliced = sliceLaterPage(page, after);
            if (!sliced) {
              outcome = "mismatch";
              return prev;
            }
            const merged = appendHistoryPage(prev, sliced.commitSlice);
            if (merged === prev || merged.endIndex <= prev.endIndex) {
              outcome = "mismatch";
              return prev;
            }
            host.setLaterBuffer(sliced.remainingBuffer);
            const trimmed = trimLiveWindow(merged);
            if (trimmed.startIndex > merged.startIndex) host.setEarlierBuffer(null);
            updated = host.updateWindow(prev, trimmed);
            return updated;
          });
          if (outcome === "applied" || outcome === "done") return;
          retryReason = historyRetryError(outcome);
        }
      } finally {
        req.done();
      }

      host.setLaterBuffer(null);
      if (attempt >= MAX_HISTORY_AUTO_RETRIES) {
        throw new Error(retryReason);
      }
    }
  } catch (err) {
    if (!host.isCurrentHistory(epoch, gen)) return;
    if (activeController?.signal.aborted) {
      if (activeController.signal.reason === HISTORY_TIMEOUT) {
        host.patch({ laterHistoryError: HISTORY_ERROR_TIMEOUT });
      }
      return;
    }
    host.patch({ laterHistoryError: err instanceof Error ? err.message : String(err) });
  } finally {
    if (host.isCurrentHistory(epoch, gen)) {
      host.setLoadingLater(false);
      host.patch({ isLoadingLater: false });
      if (updated && !windowHasMoreAfter(updated)) {
        host.setLaterBuffer(null);
        host.requestFullResync(true);
      }
    }
  }
}

/**
 * Jump directly to an out-of-window target by replacing the window with a
 * centered slice `[max(0, target - 200), min(totalItems, target + 400)]`
 * (at most 600 items). Falls back to a single 200-item page around `target`
 * against older servers that ignore `from`.
 */
export async function jumpToHistoryWindow(host: FeedHistoryHost, target: number): Promise<void> {
  const data = host.getView().data;
  if (!data || host.getView().isResyncing || !isSessionSource(host.source)) return;
  if (target >= data.startIndex && target < data.endIndex) return;
  host.abortHistory(HISTORY_CANCELLED);
  host.setEarlierBuffer(null);
  host.setLaterBuffer(null);
  host.clearSavedScroll();
  const epoch = host.currentEpoch();
  const gen = host.nextHistoryGeneration();
  const req = host.beginHistoryRequest();
  const { controller, aborted } = req;
  host.setLoadingEarlier(true);
  host.setLoadingLater(false);
  host.patch({ isLoadingEarlier: true, isLoadingLater: false, historyError: null, laterHistoryError: null });
  let updated: FeedState | null = null;
  try {
    const total = Math.max(data.totalItems, target + 1);
    const wantFrom = Math.max(0, target - JUMP_WINDOW_BEFORE);
    const wantBefore = Math.min(total, target + JUMP_WINDOW_AFTER);
    let res = await Promise.race([
      host.deps.fetchHistory(host.source, host.id, { before: wantBefore, from: wantFrom }, controller.signal),
      aborted,
    ]);
    if (!host.isCurrentHistory(epoch, gen)) return;
    if (controller.signal.aborted) {
      if (controller.signal.reason === HISTORY_TIMEOUT) host.patch({ historyError: HISTORY_ERROR_TIMEOUT });
      return;
    }
    // Compatibility fallback for older servers that ignore `from` and return
    // a fixed 200-item page ending at `before`: request centered on `target`.
    if (res.page && (target < res.page.startIndex || target >= res.page.endIndex)) {
      const fallbackBefore = Math.min(total, target + WINDOW_PAGE_SIZE);
      res = await Promise.race([
        host.deps.fetchHistory(host.source, host.id, { before: fallbackBefore }, controller.signal),
        aborted,
      ]);
      if (!host.isCurrentHistory(epoch, gen)) return;
    }
    if (!res.page) {
      throw new Error(res.error ?? HISTORY_ERROR_EMPTY);
    }
    const page = res.page;
    host.setData((prev) => {
      if (!prev) return prev;
      updated = host.updateWindow(prev, trimLiveWindow(replaceWindowFromHistory(prev, page)));
      return updated;
    });
  } catch (err) {
    if (!host.isCurrentHistory(epoch, gen)) return;
    if (controller.signal.aborted) {
      if (controller.signal.reason === HISTORY_TIMEOUT) host.patch({ historyError: HISTORY_ERROR_TIMEOUT });
      return;
    }
    host.patch({ historyError: err instanceof Error ? err.message : String(err) });
  } finally {
    req.done();
    if (host.isCurrentHistory(epoch, gen)) {
      host.setLoadingEarlier(false);
      host.patch({ isLoadingEarlier: false });
      if (updated && !windowHasMoreAfter(updated)) {
        host.requestFullResync(true);
      }
    }
  }
}

/**
 * Jump straight back to the newest live tail when the window is detached
 * (`hasMoreAfter === true`). Uses socket resync when live, or REST fallback
 * when disconnected.
 */
export async function jumpToHistoryTail(host: FeedHistoryHost): Promise<void> {
  const data = host.getView().data;
  if (!data || !windowHasMoreAfter(data) || !isSessionSource(host.source)) return;
  host.abortHistory(HISTORY_CANCELLED);
  host.setEarlierBuffer(null);
  host.setLaterBuffer(null);
  host.clearTailCatchup();
  host.clearSavedScroll();
  const gen = host.nextHistoryGeneration();
  host.setLoadingEarlier(false);
  host.setLoadingLater(false);
  host.patch({ isLoadingEarlier: false, isLoadingLater: false, historyError: null, laterHistoryError: null });
  if (host.requestFullResync(false)) return;
  const epoch = host.currentEpoch();
  try {
    const from = Math.max(0, data.totalItems - OPENING_ITEMS);
    const res = await host.deps.fetchHistory(host.source, host.id, { before: data.totalItems, from });
    if (!host.isCurrentHistory(epoch, gen) || !res.page) return;
    host.setData((prev) =>
      prev ? host.updateWindow(prev, trimLiveWindow(replaceWindowFromHistory(prev, res.page!))) : prev,
    );
  } catch (error) {
    // Offline / error: leave the current window intact.
    if (!(error instanceof DOMException && error.name === "AbortError")) {
      console.warn("session feed history refresh failed", error);
    }
  }
}
