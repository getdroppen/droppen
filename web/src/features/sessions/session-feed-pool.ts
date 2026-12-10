import type { components } from "../../api/schema.js";
import {
  appendHistoryPage,
  applyStateFrame,
  applyTranscriptDelta,
  historyQueryFor,
  JUMP_WINDOW_AFTER,
  JUMP_WINDOW_BEFORE,
  LIVE_WINDOW_CAP,
  LIVE_WINDOW_SLACK,
  prependHistoryPage,
  replaceWindowFromHistory,
  resumeMarksOf,
  resumeQuery,
  resyncMessage,
  transcriptDeltaOf,
  transcriptWindowOf,
  trimLiveWindow,
  trimWindowTail,
  WINDOW_PAGE_SIZE,
  windowHasMoreAfter,
  type SessionStateFields,
  type TranscriptHistoryPage,
  type TranscriptWindow,
} from "./session-feed-state.js";
import { createDraftStore, thinkingOf, type DraftStore } from "./stream-draft.js";
import { isSessionSource } from "./new-session-flow";
import { OPENING_ITEMS } from "./feed-constants.js";
import { connLog } from "../../lib/connection-log.js";

/*
 * The session websockets, owned by the page rather than by the view that shows
 * one of them.
 *
 * A transcript view used to own its socket outright: mounting it opened one,
 * unmounting closed it, and the window it had been sent went with it. So every
 * switch between two sessions was a fresh connection — on a phone behind the
 * tunnel that is a TCP and a TLS handshake, a ticket round-trip and a whole
 * snapshot (a few hundred kilobytes of JSON, uncompressed on a websocket) —
 * and switching *back* paid all of it again for a session that had been on
 * screen a moment ago.
 *
 * Here a session's feed outlives its view, in two tiers:
 *
 * - the last few sessions read keep their socket open ([`FeedPoolLimits.idleSockets`],
 *   for [`FeedPoolLimits.idleMs`]): switching back costs nothing on the wire
 *   beyond the frames that would have arrived anyway, and the window is
 *   current the moment it is drawn;
 * - a longer tail keeps the window alone ([`FeedPoolLimits.cached`]): it is
 *   drawn at once on the way back, and the socket that reopens resumes from it
 *   (`?since=&fp=`) and is sent the few items it is missing instead of a page.
 *
 * Nothing about a feed that nobody is looking at reaches the reader: marking a
 * session read, the first-unread jump and the unread pill all belong to the
 * view (`use-seen.ts`, `first-unread-view.tsx`), which only exists while the
 * session is on screen. A pooled socket only keeps the window current. One
 * that drops while hidden is not reconnected — it resumes when it is next
 * shown — so a server restart is not a reconnect storm of sessions nobody has
 * open.
 */

type Detail = components["schemas"]["SessionDetail"];

/** Client-side session state fed over the websocket. */
export type FeedState = Omit<Detail, "itemsChanged" | "reset"> &
  Pick<TranscriptWindow, "prefixFp" | "startFp" | "hasMoreAfter"> & {
    /**
     * The state half is the machine's offline copy's, not the machine's own:
     * drawn from the copy before the machine has said anything
     * (`feed-from-copy.ts`), or served by the copy itself while the page is
     * on it (`lib/transport/offline.ts`). The session's own model, effort and
     * permission (`cliChoice`), its account and its context are not known, so
     * nothing is sent, and nothing that would say them is drawn
     * (`useMachineStateIn`), until they are. Gone with the machine's first
     * state, whichever way it comes ({@link foldState}, or a snapshot).
     */
    fromCopy?: true;
  };

/**
 * `prev` with a state folded in (a `state` frame, or a REST re-read), marked
 * as the copy's exactly when that state is: one the machine sent makes the
 * state the machine's own from here on, even when it says nothing the copy
 * did not.
 */
export function foldState(prev: FeedState, fields: Partial<SessionStateFields> & Pick<Partial<FeedState>, "fromCopy">): FeedState {
  const next = applyStateFrame(prev, fields);
  const copy = fields.fromCopy === true;
  if (copy === (next.fromCopy === true)) return next;
  if (copy) return { ...next, fromCopy: true };
  const { fromCopy: _fromCopy, ...live } = next;
  return live;
}

/**
 * Whether the socket behind this view is delivering.
 *
 * `gone` is reached only after several attaches in a row were answered with a
 * `closed` frame, because one of them means almost nothing: the server
 * broadcasts `Closed` to every feed when it restarts to update itself, so
 * treating the first one as "this session does not exist" blanked every open
 * session in every open tab whenever a new build shipped. `cached` is a window
 * drawn from the copy kept on this device ([`FeedPersist`]) that no frame has
 * confirmed yet.
 */
export type FeedConnection = "live" | "reconnecting" | "gone" | "cached";

/**
 * What a feed with no window yet is waiting for, which the view says under its
 * spinner (`session-opening.tsx`).
 *
 * - `connecting`: the socket, or the page's shared one, is not open yet.
 * - `loading`: the subscription is out and nothing has answered it. The
 *   device's server reads even a 127 MB transcript in under half a second, so
 *   nearly all of this wait is the snapshot travelling back, which no count
 *   describes: there are no numbers here, unless a server says how far its
 *   own read has got (a `progress` frame at stage `read`, in bytes).
 * - `copy`: the offline copy is fetching the session from the hub. `done` and
 *   `total` count its checkpoint pages, and are there only while a download
 *   runs.
 * - `retrying`: the server answered `closed`, and the feed is backing off
 *   before it asks again (see {@link CLOSED_FRAMES_BEFORE_GONE}).
 */
export type OpeningStage = "connecting" | "loading" | "copy" | "retrying";

export interface FeedOpening {
  stage: OpeningStage;
  done?: number;
  total?: number;
}

/** Everything a view renders from a feed; replaced, never mutated. */
export interface FeedView {
  data: FeedState | null;
  connection: FeedConnection;
  /** True while `data` is an unconfirmed cached copy waiting for its first live frame. */
  awaitingLive: boolean;
  isLoadingEarlier: boolean;
  /** Whether a newer history page is currently being fetched while scrolled above the tail. */
  isLoadingLater: boolean;
  /** Whether a socket resync has been requested and not yet answered. */
  isResyncing: boolean;
  historyError: string | null;
  laterHistoryError: string | null;
  /** What the feed is waiting for while `data` is `null`; always `null` once there is a window. */
  opening: FeedOpening | null;
}

/** Live ref or on-demand reader for an unpinned viewer's visible row index. */
export type AnchorSource = { readonly current: number | null } | (() => number | null);

/** Last scroll position saved by a view before unmounting, restored when switching back. */
export interface SavedScroll {
  scrollTop: number;
  stickToBottom: boolean;
  startIndex: number;
  endIndex: number;
  /** Total transcript item count when saved, so re-entry can detect new items even from a detached slice. */
  totalItems?: number;
  /** Visible row anchor captured before leaving so restore survives tail growth or head trims. */
  anchor?: {
    kind: "item" | "group";
    index: number;
    offsetTop: number;
  } | null;
}

/** Whether two openings say the same: a `progress` frame repeats itself with the same numbers. */
function sameOpening(a: FeedOpening | null, b: FeedOpening | null): boolean {
  if (a === b) return true;
  return a !== null && b !== null && a.stage === b.stage && a.done === b.done && a.total === b.total;
}

/**
 * A `progress` frame as what the feed is waiting for, or `null` for a stage
 * this page does not know, which is left unsaid. The numbers come as a pair
 * or not at all: a count with no total is nothing a bar can be drawn from.
 */
export function progressOf(m: Record<string, unknown>): FeedOpening | null {
  const stage = m.stage === "copy" ? "copy" : m.stage === "read" ? "loading" : null;
  if (!stage) return null;
  const { done, total } = m;
  if (Number.isInteger(done) && Number.isInteger(total) && (total as number) > 0 && (done as number) >= 0) {
    return { stage, done: Math.min(done as number, total as number), total: total as number };
  }
  return { stage };
}

/**
 * How many `closed` frames in a row before the session is called missing.
 *
 * A self-update takes one restart, so a handful of attempts at the backoff
 * below spans well past it. An archived or deleted session answers `closed`
 * every time and reaches the verdict in under half a minute.
 */
export const CLOSED_FRAMES_BEFORE_GONE = 5;

/** The smallest slice of a browser `WebSocket` the feed uses. */
export interface FeedSocket {
  readonly readyState: number;
  send(data: string): void;
  close(): void;
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: ((event: unknown) => void) | null;
}

/** `WebSocket.OPEN`, spelled out so this module runs where there is no `WebSocket`. */
const SOCKET_OPEN = 1;

/** What a feed asks the page's shared socket for; see `app/feed-hub.ts`. */
export interface FeedOpen {
  source: string;
  id: string;
  since?: number;
  fp?: string | null;
  limit?: number;
}

/**
 * How many items a feed's opening snapshot asks for on the shared socket.
 *
 * A screen of transcript is a fraction of a page — tool steps fold into one
 * line each — and on a weak link every item past what is drawn is part of the
 * wait. Earlier ones are a `history` page away, which scrolling up or a search
 * fetches anyway.
 */
export { OPENING_ITEMS };

/** How long a feed waits for its device copy before connecting without it. */
export const HYDRATE_WAIT_MS = 300;

/** How long a prefetched (unviewed) feed socket stays open if never opened. */
export const PREFETCH_IDLE_MS = 15_000;

/** How many of a window's newest items are kept on the device. */
export const PERSIST_ITEMS = 60;

/**
 * A copy of the last few windows kept on the device, so that a cold start — a
 * reload, the installed app opened again — draws the transcript before the
 * network has said anything, and resumes it from there. In cloud mode it is
 * the machine's offline copy instead, read and never written
 * (`feed-persist.ts`).
 */
export interface FeedPersist {
  load(key: string): Promise<FeedState | null>;
  /**
   * The copy when it is already in memory, so that the feed's very first frame
   * draws it rather than a spinner; `null` sends the feed to {@link load}. A
   * copy only ever read from storage has none.
   */
  peek?(key: string): FeedState | null;
  /**
   * Fast synchronous hint for whether `key` might exist in storage. Returning
   * `false` guarantees no persisted copy exists, letting a cold session connect
   * immediately without waiting on an IndexedDB miss. Returning `true` or
   * `null` (unknown, e.g. index not yet read) falls back to {@link load}.
   */
  has?(key: string): boolean | null;
  save(key: string, data: FeedState): void;
}

/**
 * The part of a window worth keeping on the device: its newest
 * {@link PERSIST_ITEMS} items. Cutting the front leaves the resume marker —
 * `endIndex` and `prefixFp` — exactly as it was, so the copy resumes like the
 * window it came from; only `startFp` goes unknown, which "load earlier"
 * already handles by proving the page against the resume marker instead.
 */
export function persistable(data: FeedState, keep: number = PERSIST_ITEMS): FeedState {
  if (data.items.length <= keep) return data;
  const cut = data.items.length - keep;
  const startIndex = data.startIndex + cut;
  return {
    ...data,
    items: data.items.slice(cut),
    startIndex,
    omittedItems: startIndex,
    hasMoreBefore: startIndex > 0,
    startFp: null,
  };
}

/** What the feeds need from the page: sockets, and the two REST reads. */
export interface FeedPoolDeps {
  /** The device copy, where the page keeps one. */
  persist?: FeedPersist;
  /**
   * A channel on the page's shared socket, or `null` to open a socket of the
   * feed's own (no shared socket, or a server too old to carry feeds on it).
   * The frames a channel delivers may already be parsed.
   */
  openFeed?(target: FeedOpen): FeedSocket | null;
  /** The URL to open `path` with (minting a ticket where a login is required). */
  socketUrl(path: string): Promise<string>;
  openSocket(url: string): FeedSocket;
  /** A failed attempt, with the streak it ends; see `noteWsFailure`. */
  noteFailure(streak: number): void;
  /** `GET …/history`: the page, or the status that refused it. */
  fetchHistory(
    source: string,
    id: string,
    query: ReturnType<typeof historyQueryFor>,
    signal?: AbortSignal,
  ): Promise<{ page?: TranscriptHistoryPage; status: number; error?: string }>;
  /** `GET /api/sessions/{source}/{id}` with `after`/`sig`, for its state fields. */
  fetchState(source: string, id: string, held: { after: number; sig: string }): Promise<Partial<FeedState> | null>;
  /**
   * Hear when where the machine is reached changes under the feeds (cloud
   * mode: the machine and its offline copy, `Transport.onChange`). The switch
   * closes every socket the other side opened, which is no failure of theirs.
   */
  onSwitch?(fn: () => void): () => void;
  now?: () => number;
}

export interface FeedPoolLimits {
  /** Sessions whose window is kept for an instant switch back. */
  cached: number;
  /** Of those, how many nobody is looking at may keep their socket open. */
  idleSockets: number;
  /** How long such a socket stays open with nobody looking. */
  idleMs: number;
}

/** How long a history fetch may run before it is aborted as timed out. */
export const DEFAULT_HISTORY_TIMEOUT_MS = 30_000;

/** How long a socket resync waits for a server frame before failing. */
export const DEFAULT_RESYNC_TIMEOUT_MS = 10_000;

export interface SessionFeedPoolOptions extends Partial<FeedPoolLimits> {
  /** Timeout for `fetchHistory`, in ms (default 30_000). */
  historyTimeoutMs?: number;
  /** Timeout for an in-flight socket resync, in ms (default 10_000). */
  resyncTimeoutMs?: number;
}

type SessionFeedOptions = Pick<SessionFeedPoolOptions, "historyTimeoutMs" | "resyncTimeoutMs">;

const HISTORY_CANCELLED = Symbol("history_cancelled");
const HISTORY_TIMEOUT = Symbol("history_timeout");

/**
 * Four sockets is the page plus the three sessions most likely to be switched
 * back to, and on a weak link an idle feed costs a ping every thirty seconds
 * and the frames of sessions that are actually moving — the same frames the
 * reader would be sent on arrival anyway. Five minutes covers going to look
 * something up in another session and coming back.
 */
export const DEFAULT_FEED_LIMITS: FeedPoolLimits = { cached: 8, idleSockets: 3, idleMs: 5 * 60_000 };

export function updateFeedWindow(state: FeedState, window: TranscriptWindow): FeedState {
  if (window === state) return state;
  return { ...state, ...window, omittedItems: window.startIndex };
}

/** A `snapshot` frame as the state it opens a window with, or `null` for one without a signature. */
export function snapshotOf(m: Record<string, unknown> & Partial<FeedState>): FeedState | null {
  if (typeof m.sig !== "string") return null;
  const items = m.items ?? [];
  const startIndex =
    m.startIndex ?? m.omittedItems ?? Math.max(0, (m.totalItems ?? items.length) - items.length);
  const endIndex = m.endIndex ?? startIndex + items.length;
  const resolvedTotal = m.totalItems ?? endIndex;
  return {
    sig: m.sig,
    summary: m.summary!,
    injection: m.injection ?? null,
    canSend: m.canSend ?? false,
    sendBlockReason: m.sendBlockReason ?? null,
    cliChoice: m.cliChoice ?? null,
    contextTokens: m.contextTokens ?? null,
    // A snapshot from a server that predates the field leaves the ring
    // measured against the ordinary window rather than dividing by zero.
    contextWindow: m.contextWindow ?? 200_000,
    claudeRoot: m.claudeRoot ?? null,
    account: m.account ?? null,
    rotation: m.rotation ?? null,
    receipts: m.receipts ?? [],
    // Empty from a server that predates questions: every card then
    // draws the call read-only, which is all such a server could take.
    questions: m.questions ?? [],
    permissions: m.permissions ?? [],
    notices: m.notices ?? [],
    items,
    startIndex,
    endIndex,
    totalItems: resolvedTotal,
    hasMoreBefore: m.hasMoreBefore ?? startIndex > 0,
    hasMoreAfter: endIndex < resolvedTotal,
    omittedItems: startIndex,
    ...resumeMarksOf(m),
    // One the offline copy served (`lib/transport/offline.ts`) says so.
    ...(m.fromCopy === true ? { fromCopy: true as const } : {}),
  };
}

/** One socket's worth of bookkeeping: everything that starts over with a new attach. */
interface Run {
  stopped: boolean;
  ws: FeedSocket | null;
  retry: number;
  // Counted apart from `retry` and never reset by a socket that merely opened:
  // a server that answers every attach with `closed` opens the socket every
  // time, so only a snapshot proves the session is really there.
  closedFrames: number;
  lastWasClosedFrame: boolean;
  // Whether the server has said `closed` to this session since its last
  // window, which makes every attempt until the next one a retry. A refusal
  // for want of room on the shared socket is not one: the feed goes on at
  // once, over a socket of its own.
  retrying: boolean;
  timer: ReturnType<typeof setTimeout> | undefined;
  // One resync in flight per socket: every delta that misses while it is out
  // is covered by its answer, which is cut from the server's latest read.
  resyncPending: boolean;
  /** True when the pending resync was triggered by a 409 and needs a full `reset`/`snapshot`, not a tail `delta`. */
  resyncNeedsReset: boolean;
  /** The server refused the subscription outright; it is not asked again. */
  refused: boolean;
}

/** Whether a view following the tail may let the window be trimmed. */
export interface PinSource {
  readonly current: boolean | null;
}

/** One session's feed: its window, its draft, and the socket keeping them current. */
export class SessionFeed {
  readonly key: string;
  readonly drafts: DraftStore = createDraftStore();
  private view: FeedView = {
    data: null,
    connection: "live",
    awaitingLive: false,
    isLoadingEarlier: false,
    isLoadingLater: false,
    isResyncing: false,
    historyError: null,
    laterHistoryError: null,
    opening: null,
  };
  private readonly listeners = new Set<() => void>();
  private readonly viewers = new Set<PinSource>();
  private readonly anchorSources = new Map<PinSource, AnchorSource>();
  private readonly historyTimeoutMs: number;
  private readonly resyncTimeoutMs: number;
  private run: Run | null = null;
  /** Bumped whenever the window is thrown away, so a late page cannot land on its successor. */
  private epoch = 0;
  private idleTimer: ReturnType<typeof setTimeout> | undefined;
  private resyncTimer: ReturnType<typeof setTimeout> | undefined;
  /** Leftover older items from a 200-item server history page, committed in 100-item client steps. */
  private earlierBuffer: TranscriptHistoryPage | null = null;
  /** Leftover newer items from a 200-item server forward history page, committed in 100-item client steps. */
  private laterBuffer: TranscriptHistoryPage | null = null;
  /** True when a resync was requested after catching up to the live tail so `reset` splices cleanly. */
  private tailCatchupResync = false;
  /** Last scroll position saved when a view unmounted, so switching sessions restores it. */
  private savedScroll: SavedScroll | null = null;

  /** The shared socket refused this feed for want of room: use a socket of its own. */
  private ownSocket = false;

  /** The device copy being read, which the first attach waits for. */
  private hydrating: Promise<void> | null = null;
  private saveTimer: ReturnType<typeof setTimeout> | undefined;

  constructor(
    readonly source: string,
    readonly id: string,
    private readonly deps: FeedPoolDeps,
    options?: SessionFeedOptions,
  ) {
    this.key = `${source}/${id}`;
    this.historyTimeoutMs = options?.historyTimeoutMs ?? DEFAULT_HISTORY_TIMEOUT_MS;
    this.resyncTimeoutMs = options?.resyncTimeoutMs ?? DEFAULT_RESYNC_TIMEOUT_MS;
    const persist = deps.persist;
    const held = persist?.peek?.(this.key) ?? null;
    if (held) {
      // In memory already: the view's first frame is the transcript, and the
      // first attach resumes from it without waiting for anything.
      this.view = { ...this.view, data: held, connection: "cached", awaitingLive: true };
    } else if (persist && persist.has?.(this.key) !== false) {
      // Bounded: the copy is worth a moment's wait, never a transcript that
      // does not connect because the device's storage stopped answering. A
      // copy that turns up later is not used — by then the socket is asking
      // for a window of its own.
      this.hydrating = new Promise<void>((resolve) => {
        let done = false;
        const finish = (data: FeedState | null) => {
          if (done) return;
          done = true;
          clearTimeout(timer);
          this.hydrating = null;
          if (data && !this.view.data) this.patch({ data, connection: "cached", awaitingLive: true });
          resolve();
        };
        const timer = setTimeout(() => finish(null), HYDRATE_WAIT_MS);
        persist.load(this.key).then(finish, () => finish(null));
      });
    }
  }

  // ------------------------------------------------------------ the store

  readonly subscribe = (onChange: () => void): (() => void) => {
    this.listeners.add(onChange);
    return () => {
      this.listeners.delete(onChange);
    };
  };

  readonly getView = (): FeedView => this.view;

  private patch(next: Partial<FeedView>): void {
    const merged = { ...this.view, ...next };
    // A window ends every wait, so a feed that has one never wakes its view to
    // say what it is waiting for: a pooled socket that reconnects under a
    // transcript on screen is no opening.
    if (merged.data) merged.opening = null;
    // The same numbers said again are the same object, and no news.
    if (sameOpening(merged.opening, this.view.opening)) merged.opening = this.view.opening;
    if (
      merged.data === this.view.data &&
      merged.connection === this.view.connection &&
      merged.awaitingLive === this.view.awaitingLive &&
      merged.isLoadingEarlier === this.view.isLoadingEarlier &&
      merged.isLoadingLater === this.view.isLoadingLater &&
      merged.isResyncing === this.view.isResyncing &&
      merged.historyError === this.view.historyError &&
      merged.laterHistoryError === this.view.laterHistoryError &&
      merged.opening === this.view.opening
    ) {
      return;
    }
    const dataChanged = merged.data !== this.view.data;
    const prevData = this.view.data;
    const persistWorthy =
      dataChanged &&
      (prevData === null ||
        merged.data === null ||
        merged.data.items !== prevData.items ||
        merged.data.endIndex !== prevData.endIndex ||
        merged.data.sig !== prevData.sig ||
        merged.data.summary.title !== prevData.summary.title ||
        merged.data.summary.updatedAt !== prevData.summary.updatedAt);
    this.view = merged;
    // Only a window somebody is reading: a pooled feed in the background moves
    // too, and saving it would push out of the kept few a session that was
    // actually read. Its copy is the one it had when it was last shown.
    if (persistWorthy && this.viewers.size > 0) this.schedulePersist();
    for (const listener of [...this.listeners]) listener();
  }

  /** Keep the device copy a couple of seconds behind the window, never more often. */
  private schedulePersist(): void {
    if (!this.deps.persist || this.saveTimer !== undefined) return;
    this.saveTimer = setTimeout(() => this.persistNow(), 2000);
  }

  private persistNow(): void {
    clearTimeout(this.saveTimer);
    this.saveTimer = undefined;
    const data = this.view.data;
    // The copy itself, read back, is not news; nor is a window torn down or
    // detached from the live tail (reading older history must not overwrite
    // the device's cold-start tail copy).
    if (data && !this.view.awaitingLive && !windowHasMoreAfter(data)) {
      this.deps.persist?.save(this.key, persistable(data));
    }
  }

  /** Record the scroll position of a view before switching away. */
  saveScroll(scroll: SavedScroll | null): void {
    this.savedScroll = scroll;
  }

  /** Read the saved scroll position when returning to a cached feed. */
  getSavedScroll(): SavedScroll | null {
    return this.savedScroll;
  }

  /** `setState`'s updater form, over the window. The updater runs exactly once. */
  private setData(update: (prev: FeedState | null) => FeedState | null): void {
    this.patch({ data: update(this.view.data) });
  }

  /** Whether anybody is showing this feed. */
  get watched(): boolean {
    return this.viewers.size > 0;
  }

  /** Whether a socket is open or being opened for it. */
  get running(): boolean {
    return this.run !== null;
  }

  /**
   * Whether a delta may trim the window's oldest items: every view showing it
   * is following the tail and none is waiting on an earlier page. With nobody
   * showing it, yes — the next view starts at the bottom.
   */
  private mayTrim(): boolean {
    if (this.view.isLoadingEarlier || this.view.isLoadingLater) return false;
    for (const viewer of this.viewers) if (viewer.current === false) return false;
    return true;
  }

  /**
   * Lowest visible row index among unpinned viewers (or `null` when unknown),
   * queried on demand ONLY right before a >800 trim so normal scrolling pays
   * zero layout reads.
   */
  private readingAnchorIndex(): number | null {
    let lowest: number | null = null;
    for (const viewer of this.viewers) {
      if (viewer.current !== false) continue;
      const src = this.anchorSources.get(viewer);
      const idx = typeof src === "function" ? src() : (src?.current ?? null);
      if (idx === null) return null;
      if (lowest === null || idx < lowest) lowest = idx;
    }
    return lowest;
  }

  // ------------------------------------------------------------ lifecycle

  /** A view starts showing this feed; `pinned` is its follow-the-tail flag. */
  attach(pinned: PinSource, anchorSource?: AnchorSource): void {
    this.viewers.add(pinned);
    if (anchorSource) this.anchorSources.set(pinned, anchorSource);
    clearTimeout(this.idleTimer);
    this.idleTimer = undefined;
    this.start();
  }

  /**
   * Warm the socket ahead of an imminent switch (pointerdown/hover intent),
   * without registering a viewer. If nobody opens it within `idleMs`, the
   * socket closes on its own while keeping any fetched window cached.
   */
  prefetch(idleMs: number): void {
    if (this.viewers.size > 0 || this.run !== null) return;
    if (this.view.data !== null && !this.view.awaitingLive) return;
    this.start();
    clearTimeout(this.idleTimer);
    this.idleTimer = setTimeout(() => this.stop(), idleMs);
  }

  /** That view stops; `idleMs` later the socket follows, if nobody came back. */
  detach(pinned: PinSource, idleMs: number): void {
    this.viewers.delete(pinned);
    this.anchorSources.delete(pinned);
    if (this.viewers.size > 0) return;
    // The window as the reader left it, rather than a save that would now be
    // skipped because nobody is reading.
    if (this.saveTimer !== undefined) this.persistNow();
    clearTimeout(this.idleTimer);
    this.idleTimer = setTimeout(() => this.stop(), idleMs);
  }

  /** Close the socket and keep the window, which the next attach resumes from. */
  stop(): void {
    clearTimeout(this.idleTimer);
    this.idleTimer = undefined;
    clearTimeout(this.saveTimer);
    this.saveTimer = undefined;
    clearTimeout(this.resyncTimer);
    this.resyncTimer = undefined;
    this.abortHistory(HISTORY_CANCELLED);
    this.earlierBuffer = null;
    this.laterBuffer = null;
    this.tailCatchupResync = false;
    const run = this.run;
    if (!run) {
      if (this.loadingEarlier || this.loadingLater || this.view.isResyncing) {
        this.historyGeneration++;
        this.loadingEarlier = false;
        this.loadingLater = false;
        this.patch({ isLoadingEarlier: false, isLoadingLater: false, isResyncing: false });
      }
      return;
    }
    run.stopped = true;
    run.resyncPending = false;
    run.resyncNeedsReset = false;
    clearTimeout(run.timer);
    this.run = null;
    run.ws?.close();
    // Whatever was in flight is the next attach's to say; a count left over
    // from before would otherwise flash on the way back.
    this.drafts.clear();
    // Invalidate any in-flight `loadEarlier` / `refreshState` from this run so
    // it cannot mutate state or clear `loadingEarlier` for a subsequent attach.
    this.epoch++;
    this.historyGeneration++;
    this.loadingEarlier = false;
    this.loadingLater = false;
    // Nothing is being waited for with no socket; the next attach says what it waits on.
    this.patch({ isLoadingEarlier: false, isLoadingLater: false, isResyncing: false, opening: null });
  }

  /**
   * Re-attach from nothing: adoption rewrites which file this session *is*,
   * and the watcher behind the old socket has no reason to notice. Throws the
   * window away, earlier pages and all, which is why it is not how a view
   * comes back to a feed.
   */
  reattach(): void {
    this.stop();
    this.epoch++;
    this.historyGeneration++;
    this.savedScroll = null;
    this.drafts.clear();
    this.patch({
      data: null, connection: "live", awaitingLive: false,
      historyError: null,
      laterHistoryError: null,
      isLoadingEarlier: false,
      isLoadingLater: false,
      isResyncing: false,
    });
    if (this.viewers.size > 0) this.start();
  }

  private start(): void {
    if (this.run) return;
    const run: Run = {
      stopped: false,
      ws: null,
      retry: 0,
      closedFrames: 0,
      lastWasClosedFrame: false,
      retrying: false,
      timer: undefined,
      resyncPending: false,
      resyncNeedsReset: false,
      refused: false,
    };
    this.run = run;
    this.drafts.clear();
    // A window read back from the device stays marked as such until a frame
    // has confirmed or replaced it.
    this.patch({ connection: this.view.awaitingLive ? "cached" : "live", historyError: null });
    this.connect(run);
  }

  private connect(run: Run): void {
    if (run.stopped) return;
    // Each attempt starts by connecting, except once the server has answered
    // `closed`: every attempt until a window arrives is then one more try at
    // a session it would not open, and is said as such.
    this.patch({ opening: { stage: run.retrying ? "retrying" : "connecting" } });
    // The device copy is what lets this attach resume rather than re-download
    // a page, so a read still in flight is worth the few milliseconds' wait.
    if (this.hydrating) {
      void this.hydrating.then(() => {
        if (!run.stopped && this.run === run) this.connect(run);
      });
      return;
    }
    const held = this.view.data;
    const channel = this.ownSocket ? null : this.deps.openFeed?.({
      source: this.source,
      id: this.id,
      since: held?.endIndex,
      fp: held?.prefixFp ?? null,
      limit: OPENING_ITEMS,
    });
    if (channel) {
      this.attachSocket(run, channel);
      return;
    }
    // On a server that requires a login the URL needs a freshly minted
    // one-shot ticket, so the socket opens a round-trip later — by which time
    // this run may have been stopped. A client that holds a window says so,
    // and is resumed with what it is missing instead of being re-sent a
    // snapshot that would replace its earlier pages.
    const path = `/api/sessions/${this.source}/${this.id}/ws${resumeQuery(this.view.data)}`;
    this.deps.socketUrl(path).then(
      (url) => this.open(run, url),
      () => {
        // No ticket, no socket: back off like a refused connection.
        if (run.stopped) return;
        run.retry += 1;
        this.deps.noteFailure(run.retry);
        this.retryIn(run, Math.min(500 * 2 ** (run.retry - 1), 8000));
      },
    );
  }

  /** Go back for the session in `ms`: the one reconnect a run waits for at a time. */
  private retryIn(run: Run, ms: number): void {
    run.timer = setTimeout(() => {
      run.timer = undefined;
      this.connect(run);
    }, ms);
  }

  /**
   * Where the machine is reached changed under this feed (cloud mode: the
   * machine and its offline copy), and the switch closed its socket. That was
   * no failure, and whatever the old side said says nothing of the new one, so
   * a reconnect it is waiting out a backoff for goes now.
   */
  retryNow(): void {
    const run = this.run;
    if (!run || run.stopped || run.timer === undefined) return;
    clearTimeout(run.timer);
    run.timer = undefined;
    run.retry = 0;
    this.connect(run);
  }

  private clearResync(run: Run | null = this.run): void {
    clearTimeout(this.resyncTimer);
    this.resyncTimer = undefined;
    if (run) {
      run.resyncPending = false;
      run.resyncNeedsReset = false;
    }
    if (this.view.isResyncing) this.patch({ isResyncing: false });
  }

  private requestResync(run: Run, held: TranscriptWindow | null): boolean {
    if (run.stopped || this.run !== run) return false;
    const needsReset = held === null;
    if (run.resyncPending && (!needsReset || run.resyncNeedsReset)) return true;
    const ws = run.ws;
    if (!ws || ws.readyState !== SOCKET_OPEN) return false;
    run.resyncPending = true;
    if (needsReset) run.resyncNeedsReset = true;
    this.patch({ isResyncing: true });
    clearTimeout(this.resyncTimer);
    this.resyncTimer = setTimeout(() => {
      this.resyncTimer = undefined;
      if (run.stopped || this.run !== run || !run.resyncPending) return;
      run.resyncPending = false;
      run.resyncNeedsReset = false;
      this.patch({ isResyncing: false, ...(this.view.connection === "live" ? { awaitingLive: false } : {}), historyError: "session resync timed out" });
    }, this.resyncTimeoutMs);
    ws.send(resyncMessage(held));
    return true;
  }

  private open(run: Run, url: string): void {
    if (run.stopped) return;
    this.attachSocket(run, this.deps.openSocket(url));
  }

  private attachSocket(run: Run, ws: FeedSocket): void {
    run.ws = ws;
    ws.onopen = () => {
      run.retry = 0;
      clearTimeout(this.resyncTimer);
      this.resyncTimer = undefined;
      run.resyncPending = false;
      run.resyncNeedsReset = false;
      // The subscription goes out with the open: what is left is its answer.
      if (!run.stopped) this.patch({ isResyncing: false, opening: { stage: run.retrying ? "retrying" : "loading" } });
    };
    // A shared-socket channel can be open by the time it is handed over; an
    // open this feed never hears of is a retry streak it never resets.
    if (ws.readyState === SOCKET_OPEN) ws.onopen({});
    // The connection log hears how this attach was answered — resumed with a
    // delta, or re-sent as a snapshot (or reset) — once, and how big that was;
    // never which session.
    const attachedAt = performance.now();
    const held = this.view.data !== null;
    let answered = false;
    ws.onmessage = (e) => {
      if (run.stopped) return;
      let m: Record<string, unknown> & Partial<FeedState>;
      try {
        m = typeof e.data === "string" ? JSON.parse(e.data) : (e.data as typeof m);
      } catch {
        return;
      }
      if (typeof m !== "object" || m === null) return;
      if (!answered && (m.type === "snapshot" || m.type === "delta" || m.type === "reset")) {
        answered = true;
        connLog.emit("reconnect.replay", {
          feedResume: m.type,
          held,
          resumeBytes: typeof e.data === "string" ? e.data.length : null,
          ms: performance.now() - attachedAt,
          retry: run.retry,
        });
      }
      this.frame(run, m);
    };
    ws.onclose = () => {
      if (run.stopped || run.ws !== ws) return;
      this.clearResync(run);
      // A think may have ended while nobody was listening; the next attach
      // opens with the count as it is then, if there is one.
      this.drafts.clear();
      // The server refused this subscription for good (see the `closed`
      // frame below): going back for it would only be refused again.
      if (run.refused) {
        this.stop();
        return;
      }
      // Nobody is looking: keep the window, let the socket go, and resume
      // when somebody does. Reconnecting hidden feeds is how a server restart
      // turns into a burst of sockets for sessions nobody has open.
      if (this.viewers.size === 0) {
        this.stop();
        return;
      }
      // Two backoffs, because the two causes are different. An ordinary drop
      // is a socket problem and is usually over immediately; a `closed` frame
      // means the server is deliberately refusing this feed, and hammering it
      // through a restart helps nobody — so that one backs off further, to
      // half a minute.
      let delay: number;
      if (run.lastWasClosedFrame) {
        delay = Math.min(1000 * 2 ** (run.closedFrames - 1), 30_000);
      } else {
        run.retry += 1;
        // A run of attaches that never open can also be the token having
        // expired under us; this is what notices that.
        this.deps.noteFailure(run.retry);
        delay = Math.min(500 * 2 ** (run.retry - 1), 8000);
      }
      run.lastWasClosedFrame = false;
      this.retryIn(run, delay);
    };
  }

  /** One frame off the socket. */
  private frame(run: Run, m: Record<string, unknown> & Partial<FeedState>): void {
    if (m.type === "snapshot") {
      const rawSnapshot = snapshotOf(m);
      if (!rawSnapshot) return;
      const snapshot = updateFeedWindow(rawSnapshot, trimLiveWindow(rawSnapshot));
      // A reconnect snapshot has no verifiable lineage for pages loaded
      // before its tail, so replace the window instead of mixing versions.
      // (A reconnect the server could resume is answered with a delta.)
      clearTimeout(this.resyncTimer);
      this.resyncTimer = undefined;
      run.resyncPending = false;
      run.resyncNeedsReset = false;
      this.earlierBuffer = null;
      this.laterBuffer = null;
      this.tailCatchupResync = false;
      // The session answered, so whatever the last few frames said is spent.
      run.closedFrames = 0;
      run.retrying = false;
      // A window, so nothing is waited for any more (`patch` clears `opening`).
      this.patch({ data: snapshot, historyError: null, laterHistoryError: null, connection: "live", awaitingLive: false, isResyncing: false });
    } else if (m.type === "reset") {
      clearTimeout(this.resyncTimer);
      this.resyncTimer = undefined;
      run.resyncPending = false;
      run.resyncNeedsReset = false;
      const window = transcriptWindowOf(m);
      const prev = this.view.data;
      const catchup = this.tailCatchupResync;
      this.tailCatchupResync = false;
      this.earlierBuffer = null;
      this.laterBuffer = null;
      let nextData = prev;
      if (prev && window) {
        if (catchup && window.startIndex >= prev.startIndex && window.startIndex <= prev.endIndex) {
          // Splice the fresh tail (and its `prefixFp`) onto the caught-up window
          // so scroll position above the tail stays undisturbed.
          const keep = window.startIndex - prev.startIndex;
          const totalItems = Math.max(prev.totalItems, window.totalItems);
          const spliced: TranscriptWindow = {
            sig: window.sig || prev.sig,
            items: [...prev.items.slice(0, keep), ...window.items],
            startIndex: prev.startIndex,
            endIndex: window.endIndex,
            totalItems,
            hasMoreBefore: prev.hasMoreBefore,
            hasMoreAfter: window.endIndex < totalItems,
            prefixFp: window.prefixFp,
            startFp: prev.startFp,
          };
          if (!this.mayTrim() && spliced.items.length > LIVE_WINDOW_CAP + LIVE_WINDOW_SLACK) {
            // Capture the current visible anchor synchronously before head-trim commits.
            this.readingAnchorIndex();
          }
          nextData = updateFeedWindow(prev, trimLiveWindow(spliced));
        } else {
          this.savedScroll = null;
          nextData = updateFeedWindow(prev, trimLiveWindow(window));
        }
      }
      this.patch({ data: nextData, historyError: null, laterHistoryError: null, connection: "live", awaitingLive: false, isResyncing: false });
    } else if (m.type === "delta") {
      const delta = transcriptDeltaOf(m);
      // A resumed attach opens with a delta rather than a snapshot, and is
      // just as much proof that the session is there.
      run.closedFrames = 0;
      run.retrying = false;
      const prev = this.view.data;
      if (!prev) {
        this.patch({ connection: "live", awaitingLive: false, opening: null });
        return;
      }
      // When reading older history with the tail trimmed away (`hasMoreAfter`),
      // live deltas past `endIndex` only advance `totalItems` so unread counts
      // and the jump-to-newest button stay current without yanking the view.
      if (windowHasMoreAfter(prev) && delta.fromIndex > prev.endIndex) {
        const nextTotal = Math.max(prev.totalItems, delta.totalItems);
        const nextSig = delta.sig || prev.sig;
        // If the underlying transcript was rewritten while detached from the
        // tail, drop any buffered history pages so subsequent paging re-fetches.
        if (delta.sig && delta.sig !== prev.sig) {
          this.earlierBuffer = null;
          this.laterBuffer = null;
        }
        const nextData =
          nextTotal === prev.totalItems && nextSig === prev.sig
            ? prev
            : updateFeedWindow(prev, { ...prev, sig: nextSig, totalItems: nextTotal, hasMoreAfter: true });
        this.patch({ connection: "live", awaitingLive: false, opening: null, data: nextData });
        return;
      }
      const grown = applyTranscriptDelta(prev, delta);
      if (!grown) {
        this.patch({ connection: "live", opening: null });
        // Never dropped silently: a window that stops matching the
        // session is worse than a moment of waiting. The answer is a
        // delta that fits, or a reset.
        queueMicrotask(() => this.requestResync(run, prev));
        return;
      }
      if (!run.resyncNeedsReset) {
        clearTimeout(this.resyncTimer);
        this.resyncTimer = undefined;
        run.resyncPending = false;
      }
      if (delta.fromIndex < prev.startIndex) {
        this.earlierBuffer = null;
        this.laterBuffer = null;
      }
      // Keep the mounted window bounded at 600/800 even when an unpinned reader
      // stays parked while live deltas keep arriving:
      // - Pinned (or no viewers): trim head (`trimLiveWindow`), staying on tail.
      // - Unpinned & no history fetch in flight, grown past 800:
      //   * If the reader is viewing inside the newest 200 items, trim head
      //     (view anchor-compensates so visible rows stay put).
      //   * Otherwise trim tail (`trimWindowTail`), detaching cleanly without
      //     disturbing the reader; further deltas only advance `totalItems`.
      let window = grown;
      if (this.mayTrim()) {
        window = trimLiveWindow(grown);
        if (window.startIndex > grown.startIndex) this.earlierBuffer = null;
      } else if (
        !this.loadingEarlier &&
        !this.loadingLater &&
        grown.items.length > LIVE_WINDOW_CAP + LIVE_WINDOW_SLACK
      ) {
        const anchor = this.readingAnchorIndex();
        // `trimLiveWindow(grown)` keeps `[grown.endIndex - LIVE_WINDOW_CAP, grown.endIndex)`.
        // Only trim head when every unpinned reader's visible row falls inside that
        // surviving suffix; otherwise detach from the tail so the reader's row stays mounted.
        if (anchor !== null && anchor >= grown.endIndex - LIVE_WINDOW_CAP) {
          window = trimLiveWindow(grown);
          if (window.startIndex > grown.startIndex) this.earlierBuffer = null;
        } else {
          window = trimWindowTail(grown);
          if (window.endIndex < grown.endIndex) this.laterBuffer = null;
        }
      }
      this.patch({
        connection: "live",
        awaitingLive: false,
        opening: null,
        ...(run.resyncNeedsReset ? {} : { isResyncing: false }),
        data: updateFeedWindow(prev, window),
      });
    } else if (m.type === "state") {
      // Every merge rule, and the reason a frame that says nothing new has
      // to come back out by identity, is in [`applyStateFrame`] — except
      // whose state it is, the machine's or its offline copy's
      // ([`foldState`]).
      this.setData((prev) => (prev ? foldState(prev, m) : prev));
    } else if (m.type === "draft") {
      // Its own store, never the window's state, and only the count of a
      // think in flight out of it (`stream-draft.ts`): nothing in a draft
      // waits on the transcript, so it goes in the moment it arrives.
      this.drafts.receive(thinkingOf(m));
    } else if (m.type === "progress") {
      // How far the far end has got with the window this feed waits for: the
      // offline copy fetching it from the hub (`copy`, in checkpoint pages),
      // or a server's read of the transcript (`read`, in bytes). Repeated as
      // the numbers move, a few times a second at most. A server or a copy
      // from before these frames sends none, and the stage the feed set
      // itself stands; a stage this page does not know changes nothing.
      const opening = progressOf(m);
      if (opening) this.patch({ opening });
    } else if (m.type === "closed") {
      // NOT a terminal state. The server broadcasts this to every feed when
      // it restarts to install its own update, so treating it as "the
      // session is gone" took down every open transcript in every open tab
      // on each release, and only a manual reload brought them back. Keep
      // what is loaded, say the connection dropped, and go back for it.
      run.closedFrames++;
      run.lastWasClosedFrame = true;
      // The shared socket says why when it is the request itself it refused:
      // one it cannot read (`invalid`, or a subscription number used twice,
      // `reused`) is a verdict, and one past its limit (`limit`) goes on, on a
      // socket of the feed's own.
      const reason = typeof m.reason === "string" ? m.reason : null;
      if (reason === "invalid" || reason === "reused") {
        run.refused = true;
        run.closedFrames = CLOSED_FRAMES_BEFORE_GONE;
      } else if (reason === "limit") {
        this.ownSocket = true;
      }
      if (reason !== "limit") run.retrying = true;
      // With nothing on screen this is the wait the reader sits through
      // before "session not found" (a backoff of 1 + 2 + 4 + 8 s), so it is
      // said; the connection's own retries are the cloud bar's to say.
      const gone = run.closedFrames >= CLOSED_FRAMES_BEFORE_GONE;
      this.patch({
        connection: gone ? "gone" : "reconnecting",
        opening: gone ? null : { stage: run.retrying ? "retrying" : "connecting" },
      });
      run.ws?.close();
    }
  }

  // ------------------------------------------------------------ the REST half

  private loadingEarlier = false;
  private loadingLater = false;
  private historyAbort: AbortController | null = null;
  private historyGeneration = 0;

  private abortHistory(reason: unknown): void {
    const controller = this.historyAbort;
    if (!controller) return;
    this.historyAbort = null;
    controller.abort(reason);
  }

  /** Abort any in-flight history request without recording an error. */
  cancelLoadEarlier(): void {
    if (!this.loadingEarlier && !this.loadingLater && !this.historyAbort) return;
    this.historyGeneration++;
    this.abortHistory(HISTORY_CANCELLED);
    this.loadingEarlier = false;
    this.loadingLater = false;
    this.patch({ isLoadingEarlier: false, isLoadingLater: false });
  }

  /**
   * Page in the items before the window: 100 items at a time on normal upward
   * scrolling (buffering the remainder of a 200-item server page in memory and
   * trimming the tail past 800 back to 600), or — with `from` — reaching back
   * to `from` in one request (`historyQueryFor`).
   */
  async loadEarlier(from?: number): Promise<void> {
    const initial = this.view.data;
    if (
      !initial?.hasMoreBefore ||
      initial.startIndex <= 0 ||
      this.loadingEarlier ||
      this.loadingLater ||
      this.view.isResyncing ||
      !isSessionSource(this.source)
    ) {
      return;
    }
    const epoch = this.epoch;
    const gen = ++this.historyGeneration;
    this.loadingEarlier = true;
    this.patch({ isLoadingEarlier: true, historyError: null });

    let activeController: AbortController | null = null;
    try {
      // Serve the buffered half of a prior 200-item server page in 100-item
      // commits with zero extra network requests.
      if (
        from === undefined &&
        this.earlierBuffer &&
        this.earlierBuffer.endIndex === initial.startIndex &&
        this.earlierBuffer.items.length > 0
      ) {
        const before = initial.startIndex;
        await Promise.resolve();
        if (this.epoch !== epoch || this.historyGeneration !== gen) return;
        const buf = this.earlierBuffer;
        if (buf && buf.endIndex === before && buf.items.length > 0) {
          const take = Math.min(WINDOW_PAGE_SIZE, buf.items.length);
          const cut = buf.items.length - take;
          const slice: TranscriptHistoryPage = {
            sig: buf.sig,
            items: cut === 0 ? buf.items : buf.items.slice(cut),
            startIndex: buf.startIndex + cut,
            endIndex: buf.endIndex,
            totalItems: buf.totalItems,
            hasMoreBefore: cut > 0 ? true : buf.hasMoreBefore,
            startFp: cut === 0 ? buf.startFp : null,
          };
          const remainingBuffer =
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
          let applied = false;
          this.setData((prev) => {
            if (!prev || prev.startIndex !== before) return prev;
            const merged = prependHistoryPage(prev, { ...slice, sig: prev.sig });
            if (merged === prev || merged.startIndex >= prev.startIndex) return prev;
            applied = true;
            this.earlierBuffer = remainingBuffer;
            const next = trimWindowTail(merged);
            if (next.endIndex < merged.endIndex) this.laterBuffer = null;
            return updateFeedWindow(prev, next);
          });
          if (applied) return;
          // Buffer no longer matches the window cursor; drop it and fetch fresh below.
          this.earlierBuffer = null;
        }
      }

      const MAX_AUTO_RETRIES = 1;
      for (let attempt = 0; attempt <= MAX_AUTO_RETRIES; attempt++) {
        const data = this.view.data;
        const before = data?.startIndex ?? 0;
        if (!data?.hasMoreBefore || before <= 0 || this.view.isResyncing) return;

        const requestedSig = data.sig;
        const requestedStartFp = data.startFp ?? null;
        const req = this.beginHistoryRequest();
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
            this.deps.fetchHistory(this.source, this.id, query, controller.signal),
            aborted,
          ]);
          if (this.epoch !== epoch || this.historyGeneration !== gen) return;
          if (controller.signal.aborted) {
            if (controller.signal.reason === HISTORY_TIMEOUT) {
              this.patch({ historyError: "loading history timed out" });
            }
            return;
          }
          if (!res.page) {
            // The items before this window are not the ones it was cut from any
            // more, so it cannot be extended, only replaced.
            if (res.status === 409) {
              if (this.run && this.requestResync(this.run, null)) return;
              throw new Error(res.error ?? "transcript_changed");
            }
            throw new Error(res.error ?? "empty history response");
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
            throw new Error("session changed while loading history");
          }
          if (page.items.length === 0) {
            retryReason = "empty history response";
          } else {
            let outcome: "applied" | "done" | "drifted" | "mismatch" = "applied";
            this.setData((prev) => {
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
              let commitPage: TranscriptHistoryPage = prevPrefixProven ? { ...page, sig: prev.sig } : page;
              let nextBuffer: TranscriptHistoryPage | null = null;
              if (from === undefined && page.items.length > WINDOW_PAGE_SIZE && page.endIndex === before) {
                const cut = page.items.length - WINDOW_PAGE_SIZE;
                nextBuffer = {
                  sig: prevPrefixProven ? prev.sig : page.sig,
                  items: page.items.slice(0, cut),
                  startIndex: page.startIndex,
                  endIndex: page.startIndex + cut,
                  totalItems: page.totalItems,
                  hasMoreBefore: page.hasMoreBefore,
                  startFp: page.startFp,
                };
                commitPage = {
                  sig: prev.sig,
                  items: page.items.slice(cut),
                  startIndex: page.startIndex + cut,
                  endIndex: page.endIndex,
                  totalItems: page.totalItems,
                  hasMoreBefore: true,
                  startFp: null,
                };
              }
              const merged = prependHistoryPage(prev, commitPage);
              if (merged === prev || merged.startIndex >= prev.startIndex) {
                outcome = "mismatch";
                return prev;
              }
              this.earlierBuffer = nextBuffer;
              // Only trim the tail during normal upward scrolling (`from === undefined`),
              // preserving full contiguous reach for legacy `loadEarlier(from)` callers.
              const next = from === undefined ? trimWindowTail(merged) : merged;
              if (next.endIndex < merged.endIndex) this.laterBuffer = null;
              return updateFeedWindow(prev, next);
            });
            if (outcome === "applied" || outcome === "done") return;
            retryReason =
              outcome === "drifted"
                ? "session changed while loading history"
                : "history page did not match the current window";
          }
        } finally {
          req.done();
        }

        this.earlierBuffer = null;
        if (attempt >= MAX_AUTO_RETRIES) {
          throw new Error(retryReason);
        }
      }
    } catch (err) {
      if (this.epoch !== epoch || this.historyGeneration !== gen) return;
      if (activeController?.signal.aborted) {
        if (activeController.signal.reason === HISTORY_TIMEOUT) {
          this.patch({ historyError: "loading history timed out" });
        }
        return;
      }
      this.patch({ historyError: err instanceof Error ? err.message : String(err) });
    } finally {
      if (this.epoch === epoch && this.historyGeneration === gen) {
        this.loadingEarlier = false;
        this.patch({ isLoadingEarlier: false });
      }
    }
  }

  /** Create a timed `AbortController` registered as `this.historyAbort` with a raceable abort promise. */
  private beginHistoryRequest(): { controller: AbortController; aborted: Promise<never>; done(): void } {
    const controller = new AbortController();
    this.historyAbort = controller;
    const timer = setTimeout(() => {
      if (this.historyAbort === controller) {
        this.historyAbort = null;
        controller.abort(HISTORY_TIMEOUT);
      }
    }, this.historyTimeoutMs);
    const aborted = new Promise<never>((_, reject) => {
      const onAbort = () => reject(controller.signal.reason);
      if (controller.signal.aborted) onAbort();
      else controller.signal.addEventListener("abort", onAbort, { once: true });
    });
    // Avoid an unhandled rejection if the request settles before abort fires.
    aborted.catch(() => undefined);
    return {
      controller,
      aborted,
      done: () => {
        clearTimeout(timer);
        if (this.historyAbort === controller) this.historyAbort = null;
      },
    };
  }

  /**
   * Page in newer items below a tail-trimmed window (`hasMoreAfter`), 100 items
   * at a time, trimming the head past 800 back to 600. Once the window reaches
   * `totalItems`, triggers a tail resync so live streaming resumes seamlessly.
   */
  async loadLater(): Promise<void> {
    const data = this.view.data;
    if (
      !data ||
      !windowHasMoreAfter(data) ||
      this.loadingLater ||
      this.loadingEarlier ||
      this.view.isResyncing ||
      !isSessionSource(this.source)
    ) {
      return;
    }
    const after = data.endIndex;
    const epoch = this.epoch;
    const gen = ++this.historyGeneration;

    const finishCatchup = (next: FeedState | null) => {
      if (next && !windowHasMoreAfter(next) && this.run) {
        this.laterBuffer = null;
        this.tailCatchupResync = true;
        this.requestResync(this.run, null);
      }
    };

    if (
      this.laterBuffer &&
      this.laterBuffer.startIndex <= after &&
      this.laterBuffer.endIndex > after
    ) {
      this.loadingLater = true;
      this.patch({ isLoadingLater: true, laterHistoryError: null });
      await Promise.resolve();
      if (this.epoch !== epoch || this.historyGeneration !== gen) return;
      const buf = this.laterBuffer;
      let updated: FeedState | null = null;
      if (buf && buf.startIndex <= after && buf.endIndex > after) {
        const offset = after - buf.startIndex;
        const available = buf.items.length - offset;
        const take = Math.min(WINDOW_PAGE_SIZE, available);
        const slice: TranscriptHistoryPage = {
          sig: buf.sig,
          items: buf.items.slice(offset, offset + take),
          startIndex: after,
          endIndex: after + take,
          totalItems: buf.totalItems,
          hasMoreBefore: after > 0,
        };
        this.laterBuffer =
          offset + take < buf.items.length
            ? {
                sig: buf.sig,
                items: buf.items.slice(offset + take),
                startIndex: after + take,
                endIndex: buf.endIndex,
                totalItems: buf.totalItems,
                hasMoreBefore: true,
              }
            : null;
        this.setData((prev) => {
          if (!prev || prev.endIndex !== after) return prev;
          const merged = appendHistoryPage(prev, slice);
          const trimmed = trimLiveWindow(merged);
          if (trimmed.startIndex > merged.startIndex) this.earlierBuffer = null;
          updated = updateFeedWindow(prev, trimmed);
          return updated;
        });
      }
      if (this.epoch === epoch && this.historyGeneration === gen) {
        this.loadingLater = false;
        this.patch({ isLoadingLater: false });
        finishCatchup(updated);
      }
      return;
    }

    const req = this.beginHistoryRequest();
    const { controller, aborted } = req;
    this.loadingLater = true;
    this.patch({ isLoadingLater: true, laterHistoryError: null });
    let updated: FeedState | null = null;
    try {
      const wantBefore = Math.min(data.totalItems, after + WINDOW_PAGE_SIZE * 2);
      const res = await Promise.race([
        this.deps.fetchHistory(this.source, this.id, { before: wantBefore, from: after }, controller.signal),
        aborted,
      ]);
      if (this.epoch !== epoch || this.historyGeneration !== gen) return;
      if (controller.signal.aborted) {
        if (controller.signal.reason === HISTORY_TIMEOUT) {
          this.patch({ laterHistoryError: "loading history timed out" });
        }
        return;
      }
      if (!res.page) {
        throw new Error(res.error ?? "empty history response");
      }
      const page = res.page;
      this.setData((prev) => {
        if (!prev || prev.endIndex !== after) return prev;
        if (page.startIndex > after || page.endIndex <= after) return prev;
        const offset = after - page.startIndex;
        const available = page.items.length - offset;
        const take = Math.min(WINDOW_PAGE_SIZE, available);
        const commitSlice: TranscriptHistoryPage = {
          sig: page.sig,
          items: page.items.slice(offset, offset + take),
          startIndex: after,
          endIndex: after + take,
          totalItems: page.totalItems,
          hasMoreBefore: after > 0,
        };
        this.laterBuffer =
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
        const merged = appendHistoryPage(prev, commitSlice);
        const trimmed = trimLiveWindow(merged);
        if (trimmed.startIndex > merged.startIndex) this.earlierBuffer = null;
        updated = updateFeedWindow(prev, trimmed);
        return updated;
      });
    } catch (err) {
      if (this.epoch !== epoch || this.historyGeneration !== gen) return;
      if (controller.signal.aborted) {
        if (controller.signal.reason === HISTORY_TIMEOUT) {
          this.patch({ laterHistoryError: "loading history timed out" });
        }
        return;
      }
      this.patch({ laterHistoryError: err instanceof Error ? err.message : String(err) });
    } finally {
      req.done();
      if (this.epoch === epoch && this.historyGeneration === gen) {
        this.loadingLater = false;
        this.patch({ isLoadingLater: false });
        finishCatchup(updated);
      }
    }
  }

  /**
   * Jump directly to an out-of-window target by replacing the window with a
   * centered slice `[max(0, target - 200), min(totalItems, target + 400)]`
   * (at most 600 items). Falls back to a single 200-item page around `target`
   * against older servers that ignore `from`.
   */
  async jumpToWindow(target: number): Promise<void> {
    const data = this.view.data;
    if (!data || this.view.isResyncing || !isSessionSource(this.source)) return;
    if (target >= data.startIndex && target < data.endIndex) return;
    this.abortHistory(HISTORY_CANCELLED);
    this.earlierBuffer = null;
    this.laterBuffer = null;
    this.savedScroll = null;
    const epoch = this.epoch;
    const gen = ++this.historyGeneration;
    const req = this.beginHistoryRequest();
    const { controller, aborted } = req;
    this.loadingEarlier = true;
    this.loadingLater = false;
    this.patch({ isLoadingEarlier: true, isLoadingLater: false, historyError: null, laterHistoryError: null });
    let updated: FeedState | null = null;
    try {
      const total = Math.max(data.totalItems, target + 1);
      const wantFrom = Math.max(0, target - JUMP_WINDOW_BEFORE);
      const wantBefore = Math.min(total, target + JUMP_WINDOW_AFTER);
      let res = await Promise.race([
        this.deps.fetchHistory(this.source, this.id, { before: wantBefore, from: wantFrom }, controller.signal),
        aborted,
      ]);
      if (this.epoch !== epoch || this.historyGeneration !== gen) return;
      if (controller.signal.aborted) {
        if (controller.signal.reason === HISTORY_TIMEOUT) this.patch({ historyError: "loading history timed out" });
        return;
      }
      // Compatibility fallback for older servers that ignore `from` and return
      // a fixed 200-item page ending at `before`: request centered on `target`.
      if (res.page && (target < res.page.startIndex || target >= res.page.endIndex)) {
        const fallbackBefore = Math.min(total, target + WINDOW_PAGE_SIZE);
        res = await Promise.race([
          this.deps.fetchHistory(this.source, this.id, { before: fallbackBefore }, controller.signal),
          aborted,
        ]);
        if (this.epoch !== epoch || this.historyGeneration !== gen) return;
      }
      if (!res.page) {
        throw new Error(res.error ?? "empty history response");
      }
      const page = res.page;
      this.setData((prev) => {
        if (!prev) return prev;
        updated = updateFeedWindow(prev, trimLiveWindow(replaceWindowFromHistory(prev, page)));
        return updated;
      });
    } catch (err) {
      if (this.epoch !== epoch || this.historyGeneration !== gen) return;
      if (controller.signal.aborted) {
        if (controller.signal.reason === HISTORY_TIMEOUT) this.patch({ historyError: "loading history timed out" });
        return;
      }
      this.patch({ historyError: err instanceof Error ? err.message : String(err) });
    } finally {
      req.done();
      if (this.epoch === epoch && this.historyGeneration === gen) {
        this.loadingEarlier = false;
        this.patch({ isLoadingEarlier: false });
        if (updated && !windowHasMoreAfter(updated) && this.run) {
          this.tailCatchupResync = true;
          this.requestResync(this.run, null);
        }
      }
    }
  }

  /**
   * Jump straight back to the newest live tail when the window is detached
   * (`hasMoreAfter === true`). Uses socket resync when live, or REST fallback
   * when disconnected.
   */
  async jumpToTail(): Promise<void> {
    const data = this.view.data;
    if (!data || !windowHasMoreAfter(data) || !isSessionSource(this.source)) return;
    this.abortHistory(HISTORY_CANCELLED);
    this.earlierBuffer = null;
    this.laterBuffer = null;
    this.tailCatchupResync = false;
    this.savedScroll = null;
    this.historyGeneration++;
    this.loadingEarlier = false;
    this.loadingLater = false;
    this.patch({ isLoadingEarlier: false, isLoadingLater: false, historyError: null, laterHistoryError: null });
    if (this.run && this.requestResync(this.run, null)) return;
    const epoch = this.epoch;
    const gen = this.historyGeneration;
    try {
      const from = Math.max(0, data.totalItems - OPENING_ITEMS);
      const res = await this.deps.fetchHistory(this.source, this.id, { before: data.totalItems, from });
      if (this.epoch !== epoch || this.historyGeneration !== gen || !res.page) return;
      this.setData((prev) => (prev ? updateFeedWindow(prev, trimLiveWindow(replaceWindowFromHistory(prev, res.page!))) : prev));
    } catch (error) {
      // Offline / error: leave the current window intact.
      if (!(error instanceof DOMException && error.name === "AbortError")) {
        console.warn("session feed history refresh failed", error);
      }
    }
  }

  /**
   * Re-read the state fields alone, leaving the transcript window untouched.
   *
   * Passing the window already held is what makes the re-read cheap: the
   * server answers `after`/`sig` with no transcript delta at all, so this
   * costs a state read and nothing else.
   */
  refreshState(): void {
    if (!isSessionSource(this.source)) return;
    const epoch = this.epoch;
    const held = { after: this.view.data?.totalItems ?? 0, sig: this.view.data?.sig ?? "" };
    void this.deps.fetchState(this.source, this.id, held).then(
      (fresh) => {
        if (this.epoch !== epoch || !fresh) return;
        // State only. The response can carry a transcript delta and merging it
        // here would be a second, unsynchronised writer into the window the
        // socket owns — the socket's own delta is still coming, and it is the
        // one with a signature chain behind it. [`applyStateFrame`] reads the
        // state fields off `fresh` and is blind to the rest of it, which is
        // what makes it the right merge for both writers.
        this.setData((prev) => (prev ? foldState(prev, fresh) : prev));
      },
      () => undefined,
    );
  }
}

/** Every session feed the page holds, most recently shown last. */
export interface SessionFeedPool {
  /** The feed for a session, created on first ask. Showing it is [`acquire`]'s job. */
  feed(source: string, id: string): SessionFeed;
  /** A view starts showing `feed`; the call returned is the view going away. */
  acquire(feed: SessionFeed, pinned: PinSource, anchorSource?: AnchorSource): () => void;
  /** Warm a session feed ahead of a switch using one dedicated slot outside the viewed LRU; disabled when `idleSockets <= 0`. */
  prefetch(source: string, id: string, idleMs?: number): void;
  /** The feeds held, oldest first; for tests and diagnostics. */
  held(): SessionFeed[];
  /**
   * Stop every feed and let go of it: the machine went (closed on the page,
   * dropped from the account). Their sockets close, and no backoff or idle
   * timer of theirs runs after this.
   */
  dispose(): void;
}

export function createSessionFeedPool(
  deps: FeedPoolDeps,
  options: SessionFeedPoolOptions = DEFAULT_FEED_LIMITS,
): SessionFeedPool {
  const limits: FeedPoolLimits = {
    cached: options.cached ?? DEFAULT_FEED_LIMITS.cached,
    idleSockets: options.idleSockets ?? DEFAULT_FEED_LIMITS.idleSockets,
    idleMs: options.idleMs ?? DEFAULT_FEED_LIMITS.idleMs,
  };
  const feedOptions: SessionFeedOptions = {
    historyTimeoutMs: options.historyTimeoutMs,
    resyncTimeoutMs: options.resyncTimeoutMs,
  };
  const feeds = new Map<string, SessionFeed>();
  /**
   * Dedicated single speculative-prefetch slot kept outside the viewed-session
   * LRU (`feeds`) so sweeping/hovering across sidebar rows never evicts
   * recently viewed session windows or their idle subscriptions.
   */
  let prefetchedFeed: SessionFeed | null = null;

  /** Hold the newest few windows, and the newest few idle sockets among them. */
  const enforce = () => {
    let sockets = 0;
    let windows = 0;
    for (const feed of [...feeds.values()].reverse()) {
      if (feed.watched) continue;
      if (feed.running && ++sockets > limits.idleSockets) feed.stop();
      if (++windows > limits.cached) {
        feed.stop();
        feeds.delete(feed.key);
      }
    }
  };

  // A switch closes the sockets as it happens and they say so a moment later
  // (`lib/transport/switching.ts`): by the next task every feed it left on
  // screen is waiting out a backoff, which it goes back from at once.
  const offSwitch = deps.onSwitch?.(() => {
    setTimeout(() => {
      for (const feed of feeds.values()) feed.retryNow();
      prefetchedFeed?.retryNow();
    }, 0);
  });

  return {
    feed(source, id) {
      const key = `${source}/${id}`;
      let feed = feeds.get(key);
      if (!feed && prefetchedFeed?.key === key) {
        // Promote the warmed speculative feed into the viewed LRU on open.
        feed = prefetchedFeed;
        prefetchedFeed = null;
        feeds.set(key, feed);
      }
      if (!feed) {
        // Not trimmed here: this runs during a render, and stopping another
        // feed would wake its subscribers mid-render. The next release does it.
        feed = new SessionFeed(source, id, deps, feedOptions);
        feeds.set(key, feed);
      }
      return feed;
    },
    acquire(feed, pinned, anchorSource) {
      // Most recently shown last. A feed evicted between the render that
      // looked it up and the view that shows it is simply taken back.
      if (prefetchedFeed === feed) prefetchedFeed = null;
      const other = feeds.get(feed.key);
      if (other && other !== feed) other.stop();
      feeds.delete(feed.key);
      feeds.set(feed.key, feed);
      feed.attach(pinned, anchorSource);
      let done = false;
      return () => {
        if (done) return;
        done = true;
        feed.detach(pinned, limits.idleMs);
        enforce();
      };
    },
    prefetch(source, id, idleMs = PREFETCH_IDLE_MS) {
      if (limits.idleSockets <= 0) return;
      const key = `${source}/${id}`;
      // Already in the viewed LRU: leave its position and idle sockets untouched.
      if (feeds.has(key)) return;
      if (prefetchedFeed?.key === key) {
        if (!prefetchedFeed.watched && !prefetchedFeed.running) {
          const view = prefetchedFeed.getView();
          if (view.data === null || view.awaitingLive) {
            prefetchedFeed.prefetch(Math.min(idleMs, limits.idleMs));
          }
        }
        return;
      }
      if (prefetchedFeed) {
        prefetchedFeed.stop();
        prefetchedFeed = null;
      }
      prefetchedFeed = new SessionFeed(source, id, deps, feedOptions);
      prefetchedFeed.prefetch(Math.min(idleMs, limits.idleMs));
    },
    held: () => [...feeds.values()],
    dispose() {
      offSwitch?.();
      prefetchedFeed?.stop();
      prefetchedFeed = null;
      for (const feed of feeds.values()) feed.stop();
      feeds.clear();
    },
  };
}
