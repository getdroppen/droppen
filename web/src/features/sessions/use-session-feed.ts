/*
 * The detail view's session feed: the per-machine pool of feeds, and the hook
 * a view reads its window, drafts and connection from.
 */
import { useCallback, useEffect, useMemo, useRef, useSyncExternalStore, type RefObject } from "react";
import type { components } from "@/api/schema";
import type { TranscriptHistoryPage } from "@/features/sessions/session-feed-state";
import { createSessionFeedPool, type AnchorSource, type FeedConnection, type FeedOpening, type FeedState, type FeedView, type SavedScroll } from "@/features/sessions/session-feed-pool";
import { isSessionSource } from "@/features/sessions/new-session-flow";
import { registerSessionPrefetcher } from "@/features/sessions/session-prefetch";
import type { DraftStore } from "@/features/sessions/stream-draft";
import { feedHubFor } from "@/app/global-feed";
import { usePaneTreeVisible, usePaneVisible } from "@/lib/pane-visibility";
import { devicePersistFor } from "@/features/sessions/feed-persist";
import { useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { apiFor, isOpen, perMachine, transportFor } from "@/lib/machines/registry";
import { noteWsFailure } from "@/lib/ws-url";

export type Source = components["schemas"]["Source"];

interface SessionFeedResult {
  data: FeedState | null;
  /**
   * The count of the think in flight, which the transcript cannot say — see
   * `stream-draft.ts`. A store rather than a value, and beside `data` rather
   * than in it: nothing that reads the window (the rows memo, the unread
   * cursor, the search, the first-unread jump) has any business with it, and
   * a draft frame — a dozen a second during a long think — must not re-render
   * the view this hook serves. Only the activity bar's words subscribe to it;
   * the transcript draws nothing of it. The same object for the life of the
   * feed.
   */
  drafts: DraftStore;
  isError: boolean;
  /** Live, retrying, or the server has kept saying the session is not there. */
  connection: FeedConnection;
  /** True while `data` is an unconfirmed cached copy awaiting its first live frame. */
  awaitingLive: boolean;
  /**
   * Whether `data`'s state is the session's as it is now ([`FeedView.stateLive`]),
   * and this view is drawing it: never while the view is hidden, its frames held.
   */
  stateLive: boolean;
  /**
   * What the feed waits for while there is nothing to show (`data` is
   * `null`): connecting, the server's answer, the offline copy's download
   * from the hub, or another try at a session the server said `closed` to.
   * `null` once there is a window. Said under the spinner (`SessionOpening`).
   */
  opening: FeedOpening | null;
  /** One page before the window, or with `from` everything back to that index ([`SessionFeed.loadEarlier`]). `null` when already loading, resyncing, or blocked on `historyError` for automatic triggers. */
  loadEarlier: (from?: number, opts?: { auto?: boolean }) => Promise<void> | null;
  /** One page after a tail-trimmed window ([`SessionFeed.loadLater`]). `null` when already loading, resyncing, or blocked on `laterHistoryError` for automatic triggers. */
  loadLater: (opts?: { auto?: boolean }) => Promise<void> | null;
  /** Replace the window around an out-of-window item index ([`SessionFeed.jumpToWindow`]). */
  jumpToWindow: (target: number) => Promise<void> | null;
  /** Jump directly back to the newest live tail when `hasMoreAfter` is true. */
  jumpToTail: () => Promise<void> | null;
  /** Abort any in-flight `loadEarlier` request. */
  cancelLoadEarlier: () => void;
  /** Synchronous check for whether the feed store is currently loading or resyncing (ahead of render). */
  isHistoryBusy: () => boolean;
  isLoadingEarlier: boolean;
  isLoadingLater: boolean;
  /** Whether a socket resync has been requested and not yet answered. */
  isResyncing: boolean;
  historyError: string | null;
  laterHistoryError: string | null;
  /** Save and read the last scroll state for instant session-switch restoration. */
  saveScroll: (saved: SavedScroll | null) => void;
  getSavedScroll: () => SavedScroll | null;
  /** Re-attach the socket, which re-snapshots state the server just rewrote. */
  refresh: () => void;
  /**
   * Re-read the state fields alone, leaving the transcript window untouched.
   *
   * The socket already pushes state, but on a two-second tick, and there are
   * actions — removing a queued message, steering one — whose whole point is
   * that the list changes when you click. Two seconds of a chip sitting there
   * unchanged reads as a click that did nothing. [`refresh`] would also work
   * and costs far too much: it re-attaches the socket, which replaces the
   * window and throws away every earlier page the user scrolled back to load.
   */
  refreshState: (opts?: { doubt?: boolean }) => void;
}

/**
 * A machine's session feeds; see `session-feed-pool.ts` for why a feed
 * outlives the view showing it. One set per machine, kept at module level,
 * because every view of a session — a split pane beside the main one, the chat
 * presentation — should be looking at the same window. Closing the machine
 * stops them all (`closeMachine`), sockets and timers with them.
 */
const sessionFeedsFor = perMachine((machine: MachineKey) =>
  createSessionFeedPool({
    // The last few windows read, kept on the device for the next cold start;
    // in cloud mode, read from the machine's offline copy.
    persist: devicePersistFor(machine),
    // On the machine's one socket where its server can carry it there, which
    // saves every session switch a connection of its own; see `app/feed-hub.ts`.
    openFeed: (target) => feedHubFor(machine).open(target),
    // A socket of the feed's own, through the machine's transport
    // (`lib/machines`) as it is at each attempt.
    socketUrl: (path) => transportFor(machine).socketUrl(path),
    openSocket: (url) => transportFor(machine).openSocket(url),
    // Cloud mode's switch between the machine and its copy closes the feeds'
    // sockets; they go back through the new side at once.
    onSwitch: (fn) => transportFor(machine).onChange?.(fn) ?? (() => undefined),
    noteFailure: (streak) => noteWsFailure(streak, machine),
    async fetchHistory(source, id, query, signal) {
      const res = await apiFor(machine).GET("/api/sessions/{source}/{id}/history", {
        params: { path: { source: source as Source, id }, query },
        signal,
      });
      if (res.error) return { status: res.response.status, error: res.error.error };
      return { status: res.response.status, page: res.data as TranscriptHistoryPage | undefined };
    },
    async fetchState(source, id, held, signal) {
      const res = await apiFor(machine).GET("/api/sessions/{source}/{id}", {
        params: { path: { source: source as Source, id }, query: held },
        signal,
      });
      return res.error || !res.data ? null : res.data;
    },
  }),
  (pool) => pool.dispose(),
);

/**
 * Warm a session feed ahead of a switch (pointerdown / hover intent).
 * Safe to call repeatedly: no-op if the machine is closed, the feed is already
 * warm, or its socket is already open.
 */
export function prefetchSessionFeed(machine: MachineKey, source: string, id: string): void {
  if (!isOpen(machine) || !isSessionSource(source)) return;
  sessionFeedsFor(machine).prefetch(source, id);
}

registerSessionPrefetcher(prefetchSessionFeed);

/**
 * @param pinnedRef Whether the view is following the live tail. Read, never
 *   written, and read only at the moment a delta lands — it is the permission
 *   to trim the window's oldest items ([`trimLiveWindow`]). A ref rather than a
 *   value because the pin is owned by the scroll handler in the component
 *   below, changes on a wheel event rather than on a render, and must not put
 *   this hook's socket through a re-subscribe every time the reader moves.
 */
export function useSessionFeed(
  source: string,
  id: string,
  pinnedRef: RefObject<boolean>,
  anchorSource?: AnchorSource,
): SessionFeedResult {
  const sessionFeeds = sessionFeedsFor(useMachine());
  const visible = usePaneVisible();
  const treeVisible = usePaneTreeVisible();
  // Looked up during the render so that a session read a moment ago is drawn
  // from its kept window on the very first frame, with no spinner between.
  const feed = useMemo(() => sessionFeeds.feed(source, id), [sessionFeeds, source, id]);
  /** Latest pane-tree visibility (ignoring browser tab backgrounding): written on render, read by `acquire` on mount/feed change. */
  const treeVisibleRef = useRef(treeVisible);
  treeVisibleRef.current = treeVisible;
  useEffect(
    () => sessionFeeds.acquire(feed, pinnedRef, anchorSource, { visible: treeVisibleRef.current }),
    [sessionFeeds, feed, pinnedRef, anchorSource],
  );
  useEffect(() => {
    feed.setViewerVisible(pinnedRef, treeVisible);
  }, [feed, pinnedRef, treeVisible]);
  // While hidden (keep-alive screen behind another route, or backgrounded tab),
  // the socket stays attached so the feed keeps accumulating deltas/state in
  // memory, while React renders for this view are paused until `visible` flips
  // back to `true`, catching up in a single commit.
  const feedRef = useRef(feed);
  const snapshotRef = useRef<FeedView>(feed.getView());
  const subscribe = useCallback(
    (onChange: () => void) => (visible ? feed.subscribe(onChange) : () => undefined),
    [feed, visible],
  );
  const getSnapshot = useCallback(() => {
    if (feedRef.current !== feed) {
      feedRef.current = feed;
      snapshotRef.current = feed.getView();
    } else if (visible) {
      snapshotRef.current = feed.getView();
    }
    return snapshotRef.current;
  }, [feed, visible]);
  const {
    data,
    connection,
    awaitingLive,
    stateLive,
    isLoadingEarlier,
    isLoadingLater,
    isResyncing,
    historyError,
    laterHistoryError,
    opening,
  } = useSyncExternalStore(
    subscribe,
    getSnapshot,
    feed.getView,
  );
  const loadEarlier = useCallback(
    (from?: number, opts?: { auto?: boolean }): Promise<void> | null => {
      const view = feed.getView();
      if (view.isLoadingEarlier || view.isLoadingLater || view.isResyncing) return null;
      if (opts?.auto && view.historyError !== null) return null;
      return feed.loadEarlier(from);
    },
    [feed],
  );
  const loadLater = useCallback(
    (opts?: { auto?: boolean }): Promise<void> | null => {
      const view = feed.getView();
      if (view.isLoadingEarlier || view.isLoadingLater || view.isResyncing) return null;
      if (opts?.auto && view.laterHistoryError !== null) return null;
      return feed.loadLater();
    },
    [feed],
  );
  const jumpToWindow = useCallback(
    (target: number): Promise<void> | null => {
      const view = feed.getView();
      if (view.isResyncing) return null;
      return feed.jumpToWindow(target);
    },
    [feed],
  );
  const jumpToTail = useCallback((): Promise<void> | null => feed.jumpToTail(), [feed]);
  const cancelLoadEarlier = useCallback(() => feed.cancelLoadEarlier(), [feed]);
  const isHistoryBusy = useCallback(() => {
    const view = feed.getView();
    return view.isLoadingEarlier || view.isLoadingLater || view.isResyncing;
  }, [feed]);
  const saveScroll = useCallback((saved: SavedScroll | null) => feed.saveScroll(saved), [feed]);
  const getSavedScroll = useCallback(() => feed.getSavedScroll(), [feed]);
  const refresh = useCallback(() => feed.reattach(), [feed]);
  // `doubt`: the state on screen is not taken as current until it is read again (`doubtState`).
  const refreshState = useCallback((opts?: { doubt?: boolean }) => (opts?.doubt ? feed.doubtState() : feed.refreshState()), [feed]);
  return {
    data,
    drafts: feed.drafts,
    // Only a verdict when there is nothing to show it over: a session that went
    // missing while its transcript is on screen keeps the transcript, and says
    // so in a banner instead of replacing the page with "session not found".
    isError: connection === "gone" && data === null,
    connection,
    awaitingLive,
    // A hidden view's frames are held: what it last drew is no current state.
    stateLive: visible && stateLive,
    opening,
    loadEarlier,
    loadLater,
    jumpToWindow,
    jumpToTail,
    cancelLoadEarlier,
    isHistoryBusy,
    isLoadingEarlier,
    isLoadingLater,
    isResyncing,
    historyError,
    laterHistoryError,
    saveScroll,
    getSavedScroll,
    refresh,
    refreshState,
  };
}
