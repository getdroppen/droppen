import { useMutation } from "@tanstack/react-query";
import { AcpAgentChip, SourceIcon } from "@/components/source-icon";
import { useParams } from "@tanstack/react-router";
import {
  ArrowDownIcon,
  RobotIcon,
  CaretLeftIcon,
  GitBranchIcon,
  CircleNotchIcon,
  XIcon,
} from "@phosphor-icons/react";
import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { ApiError, errorText } from "@/api/errors";
import { LiveDot } from "@/components/live-dot";
import { requestConfirm } from "@/components/confirm-dialog";
import { DiagramRendering, drawsDiagrams, MathRendering } from "@/components/markdown";
import { Badge } from "@/components/ui/badge";
import { SessionHeader } from "@/features/sessions/session-header";
import { cloudParts } from "@/app/cloud-parts";
import { SessionActionsMenu } from "@/features/sessions/session-actions-menu";
import { useMachineStateIn, useShowingCopy } from "@/features/machines/copy-mode";
import { ModelDriftBadge } from "@/features/sessions/composer-controls";
import {
  scrollTopAfterPrepend,
  windowHasMoreAfter as windowHasMoreAfterOf,
} from "@/features/sessions/session-feed-state";
import { formatSessionNotice } from "@/features/sessions/session-notices";
import type { FeedConnection, FeedState, SavedScroll } from "@/features/sessions/session-feed-pool";
import {
  JUMP_GRACE_MS,
  NO_UNREAD,
  REPIN_GAP_PX,
  anchorScrollDelta,
  bindTranscriptScrollInput,
  bottomGap,
  captureViewportAnchor,
  clampScrollToBottomIfDrifted,
  compensateUnpinnedHeadShift,
  createBottomClampGuard,
  handleJumpClick,
  handleJumpPointerDown,
  isDeliberateHistoryBrowse,
  lastContentBottom,
  pinAfterScroll,
  pinOnSettle,
  rowStartAtTop,
  scrollToBottom,
  shouldRestoreSavedScroll,
  shouldTopUpHistory,
  showJumpToBottom,
  trackUnread,
  unreadLabel,
  type BottomClampGuard,
  type ScrollBox,
  type UnreadCursor,
  type ViewportAnchor,
} from "@/features/sessions/transcript-scroll";
import { IS_MAC } from "@/features/sessions/new-session-open";
import {
  activityBanner,
  backgroundPanel,
  liveSubtasks,
  residentAbsenceIsFinal,
  residentOf,
  runningTaskIds,
  type LiveSubtask,
} from "@/features/sessions/session-activity";
import { BackgroundTaskPanel } from "@/features/sessions/background-panel";
import { questionsByToolUse } from "@/features/sessions/session-questions";
import { usePendingDeliveries } from "@/features/sessions/delivery-preview-view";
import { SessionAccountBadge } from "@/features/sessions/session-account-badge";
import type { OpenSession } from "@/features/sessions/continue-on-account";
import { StatusBadge } from "@/features/sessions/sessions-layout";
import { RenameSessionDialog } from "@/features/sessions/rename-dialog";
import {
  SearchButton,
  SessionSearchBar,
  useFindShortcut,
  useSessionSearch,
} from "@/features/sessions/session-search-view";
import { SessionPinButton } from "@/features/sessions/session-pin";
import { emitSessionNotice, formatArchiveCleanup } from "@/features/sessions/sessions-layout";
import { useReportSeen } from "@/features/sessions/use-seen";
import { FirstUnreadButton, useFirstUnread } from "@/features/sessions/first-unread-view";
import { InputListButton, InputRail, useInputRail } from "@/features/sessions/input-rail";
import { PaneUnreadPill, usePaneSeat } from "@/app/pane-seat";
import { usePaneVisible } from "@/lib/pane-visibility";
import {
  bubbleRuns,
  chunkItems,
  externalResultsForGroup,
  firstTimestamp,
  pairToolResults,
  runningStepGroup,
  sameExternalResults,
  samePairing,
  type Chunk,
} from "@/features/sessions/transcript-groups";
import { useFeedSessionTitle } from "@/app/global-feed";
import { MachineLink, useMachineNavigate } from "@/app/machine-route";
import { cn } from "@/lib/cn";
import { useApi, useEnsureLive, useInfoOf, useMachine, useSessionRef, useViewSession } from "@/lib/machines/context";
import { DeviceChip } from "@/features/machines/device-picker";
import { sessionKey } from "@/lib/machines/key";
import { useArchiveSession, usePrefs } from "@/lib/machines/queries";
import { viewHeld } from "@/lib/view-hold";
import { Composer } from "@/features/sessions/composer";
import { AgentNameChip, SessionMetaChip, sessionMetaFacts } from "@/features/sessions/session-meta";
import { SessionOpening } from "@/features/sessions/session-opening";
import { type Source, useSessionFeed } from "@/features/sessions/use-session-feed";
import { BubbleRun, PeerBubble } from "@/features/sessions/bubble-run";
import { useOpenSessionNav } from "@/features/sessions/open-session-nav";
import {
  LiveContext,
  OpenSessionContext,
  PairingContext,
  type QuestionIndex,
  QuestionsContext,
  RunningTasksContext,
  type SubagentCtx,
  type TranscriptItem,
  type TranscriptStyle,
} from "@/features/sessions/transcript-context";
import { ItemBlock, StepGroup } from "@/features/sessions/transcript-rows";

export function SessionDetail() {
  // The home's `/sessions/$source/$id` or another machine's (`/m/$machine/…`): the same page.
  const { source, id } = useParams({ strict: false }) as { source: string; id: string };
  const navigate = useMachineNavigate();
  const machine = useMachine();
  return (
    <SessionDetailInner
      key={sessionKey({ machine, source, id })}
      source={source}
      id={id}
      onArchived={(cleanup) => {
        if (cleanup) emitSessionNotice(cleanup, "warn");
        void navigate({ to: "/sessions" });
      }}
      onOpenSession={(next, nextId) => void navigate({ to: "/sessions/$source/$id", params: { source: next, id: nextId } })}
    />
  );
}

/**
 * The way back from a subagent's thread to the session that delegated it
 * (`summary.parentId`): its title as the feed has it, or its id while the feed
 * does not carry it — the parent of a nested subagent is itself not listed.
 */
function ParentSessionLink({ source, id }: { source: Source; id: string }) {
  const { t } = useTranslation();
  const machine = useMachine();
  const ref = useMemo(() => ({ machine, source, id }), [machine, source, id]);
  const title = useFeedSessionTitle(ref) ?? id.slice(0, 8);
  return (
    <span data-parent-session={id} className="flex min-w-0 shrink items-center gap-1">
      <RobotIcon aria-hidden="true" className="size-3 shrink-0" />
      <span className="shrink-0">{t("subagent of")}</span>
      <MachineLink to="/sessions/$source/$id" params={{ source, id }} className="min-w-0 truncate text-fg hover:underline" title={title}>
        {title}
      </MachineLink>
    </span>
  );
}

/**
 * Separator for the running-task key below.
 *
 * A `tool_use` id is `toolu_` and base62, so any punctuation would do; a
 * character that cannot occur in one at all is the version that stays correct
 * if claude ever changes the shape.
 */
const TASK_ID_SEP = "\u0000";

/** The empty list handed out when a departed process took its children with it. */
const NO_SUBTASKS: LiveSubtask[] = [];

/**
 * How long after a session opens its landings are still lined up on a row's
 * start. Long enough for the first screenful's images and fonts to settle, and
 * it ends at the first scroll of the reader's own either way.
 */
const LANDING_MS = 1200;

/** The three numbers the scroll decisions are made from, off a live element. */
function boxOf(el: HTMLElement): ScrollBox {
  return { scrollTop: el.scrollTop, scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
}

/**
 * What the transcript's row list is rebuilt for.
 *
 * The dependency array of the `rows` memo below, as a value rather than as a
 * literal, because this is the half of that memo which can be wrong: a memo
 * over a list of elements is only worth having if the things it is keyed on
 * hold still between frames, and an input the builder reads but this does not
 * list is a stale row on screen. Written out here so `web/test` can hold both
 * ends of a `state` frame against it and assert that every entry is the same
 * object afterwards — there is no DOM renderer in this project, so a
 * component's *second* render is not otherwise observable from a test.
 *
 * Everything listed is something a frame changes and nothing is something a
 * render creates. `chunks` and `pairing` are memoized on the same `data?.items`
 * array this reads (with `chunks` also keyed on `live`), and `subagentSession`
 * on the route.
 *
 * What is *not* listed matters as much. `canSend` and `sendBlockReason` used to
 * be, for a question card that answered through the composer; they flip at the
 * start and end of every turn, and each flip rebuilt every row in the window.
 * A question card now answers into the turn itself and finds its record
 * through [`QuestionsContext`], which reaches the one card it concerns without
 * touching this memo at all.
 */
export function transcriptRowDeps(
  chunks: Chunk[],
  transcriptStyle: TranscriptStyle,
  data: Pick<FeedState, "items" | "startIndex"> | null,
  subagentSession: SubagentCtx | undefined,
  live: boolean,
): readonly unknown[] {
  return [chunks, transcriptStyle, data?.items, data?.startIndex, subagentSession, live];
}

function sameChunks(
  a: readonly Chunk[],
  aStart: number,
  b: readonly Chunk[],
  bStart: number,
): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!;
    const y = b[i]!;
    if (x.kind !== y.kind || aStart + x.index !== bStart + y.index) return false;
    if (x.kind === "item" && y.kind === "item") {
      if (x.item !== y.item) return false;
    } else if (x.kind === "group" && y.kind === "group") {
      if (x.items.length !== y.items.length) return false;
      for (let j = 0; j < x.items.length; j++) if (x.items[j] !== y.items[j]) return false;
    }
  }
  return true;
}

function sameExternalByIndex(
  a: ReadonlyMap<number, ReadonlyMap<string, TranscriptItem>> | undefined,
  b: ReadonlyMap<number, ReadonlyMap<string, TranscriptItem>> | undefined,
): boolean {
  if (a === b) return true;
  if (!a || !b || a.size !== b.size) return false;
  for (const [idx, map] of a) if (!sameExternalResults(map, b.get(idx))) return false;
  return true;
}

/**
 * Single row/group renderer shared by flat and bubble layouts so `data-ti`,
 * `<StepGroup>`, and `<ItemBlock>` stay identical across both views.
 */
function renderTranscriptChunk(
  chunk: Chunk,
  {
    startIndex,
    live,
    streaming,
    externalResults,
    subagentSession,
  }: {
    startIndex: number;
    live: boolean;
    streaming: boolean;
    externalResults: ReadonlyMap<string, TranscriptItem> | undefined;
    subagentSession: SubagentCtx | undefined;
  },
) {
  return chunk.kind === "group" ? (
    <StepGroup
      key={`group:${startIndex + chunk.index}`}
      items={chunk.items}
      base={startIndex + chunk.index}
      live={live}
      externalResults={externalResults}
    />
  ) : (
    <div key={`item:${startIndex + chunk.index}`} data-ti={startIndex + chunk.index}>
      <ItemBlock item={chunk.item} subagentSession={subagentSession} streaming={streaming} />
    </div>
  );
}

/**
 * Memoizes a bubble run by absolute chunk index (`startIndex + chunk.index`)
 * and chunk item identity so finished turns skip reconciling `<BubbleRun>` /
 * `<MessageHead>` / `formatTime` on streaming deltas, history prepends, and
 * head trims, while context updates (`PairingContext`, `QuestionsContext`,
 * `LiveContext`) still reach any `<ItemBlock>` inside.
 */
const TranscriptBubble = memo(function TranscriptBubble({
  role,
  model,
  chunks,
  startIndex,
  runningAbsIndex,
  streamingAbsIndex,
  subagentSession,
  externalByAbsIndex,
}: {
  role: "assistant" | "user" | "peer";
  model: string | null;
  chunks: Chunk[];
  startIndex: number;
  runningAbsIndex: number;
  streamingAbsIndex: number;
  subagentSession: SubagentCtx | undefined;
  externalByAbsIndex: ReadonlyMap<number, ReadonlyMap<string, TranscriptItem>> | undefined;
}) {
  const body = chunks.map((chunk) => {
    const absIndex = startIndex + chunk.index;
    return renderTranscriptChunk(chunk, {
      startIndex,
      live: absIndex === runningAbsIndex,
      streaming: absIndex === streamingAbsIndex,
      externalResults: chunk.kind === "group" ? externalByAbsIndex?.get(absIndex) : undefined,
      subagentSession,
    });
  });
  if (role === "peer") return <PeerBubble>{body}</PeerBubble>;
  return (
    <BubbleRun role={role} model={model} timestamp={firstTimestamp(chunks)}>
      {body}
    </BubbleRun>
  );
}, (prev, next) =>
  prev.role === next.role &&
  prev.model === next.model &&
  prev.runningAbsIndex === next.runningAbsIndex &&
  prev.streamingAbsIndex === next.streamingAbsIndex &&
  prev.subagentSession === next.subagentSession &&
  sameChunks(prev.chunks, prev.startIndex, next.chunks, next.startIndex) &&
  sameExternalByIndex(prev.externalByAbsIndex, next.externalByAbsIndex),
);

export function SessionDetailInner({
  source,
  id,
  chat = false,
  onArchived,
  paneActions,
  onOpenSession,
}: {
  source: string;
  id: string;
  /** Instant-chat presentation: back goes to /chat, cwd and permission hidden. */
  chat?: boolean;
  /** Called after a successful archive; omitting it hides the archive action. */
  onArchived?: (cleanupNotice?: string | null) => void;
  /** Split-pane controls share the title row, including during loading/errors. */
  paneActions?: ReactNode;
  /**
   * Show another session in this one's place — where a session stuck on the
   * local login continues on an account. Omitting it hides that action.
   */
  onOpenSession?: OpenSession;
}) {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const session = useSessionRef(source, id);
  const paneVisible = usePaneVisible();
  const paneVisibleRef = useRef(paneVisible);
  paneVisibleRef.current = paneVisible;
  // How a row's link to another session opens it: in this pane's place when
  // the view shows sessions in its own place, else on its page.
  const openSessionNav = useOpenSessionNav(onOpenSession);
  const CopyWindowNotice = cloudParts()?.CopyWindowNotice;
  const info = useInfoOf(machine);
  // Another device's session in the local app, from its copy (S1-7): read-only here.
  const readOnly = info.readOnly === true;
  // A transcript open is the machine itself in use: live, not only its copy.
  useEnsureLive();
  // And this session looked at: shown from the copy, its copy comes first.
  useViewSession(machine, source, id);
  const scrollRef = useRef<HTMLDivElement>(null);
  // Watches the scroller and row container so viewport or row height changes
  // (including the sibling `BackgroundTaskPanel` resizing) keep a pinned view at the bottom.
  const rowsRef = useRef<HTMLDivElement>(null);
  const topUpIfShortRef = useRef<((box: ScrollBox) => void) | null>(null);
  const lastScrollHeightRef = useRef(0);
  const clampGuardRef = useRef<BottomClampGuard | null>(null);
  clampGuardRef.current ??= createBottomClampGuard();
  const cancelBottomClamp = useCallback(() => clampGuardRef.current?.cancel(), []);
  const prependAnchor = useRef<ViewportAnchor | null>(null);
  const appendAnchor = useRef<ViewportAnchor | null>(null);
  // Most recent visible row in an unpinned viewport, captured lazily (on demand
  // right before a >800 trim or after scrolling settles) so active scroll frames
  // perform zero DOM layout scans.
  const lastVisibleAnchor = useRef<ViewportAnchor | null>(null);
  const scrollAnchorTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Stick to the newest messages until the user scrolls up to read history.
  const stickToBottom = useRef(true);
  // True when the session opened intending to land at the newest messages and
  // the user has not deliberately browsed up into history (or jumped/searched).
  // Keeps a stale cached-copy wait from stranding the view above newly synced
  // live messages if a minor touch jitter or bounce unpinned it transiently.
  const openedForLatestRef = useRef(true);
  // Set when clicking jump-to-bottom from a detached window (`hasMoreAfter`) so
  // the view re-pins as soon as the live tail arrives.
  const pendingJumpToTail = useRef(false);
  // Pending scroll state to restore once the target session's window mounts.
  const pendingRestore = useRef<SavedScroll | null>(null);
  // Committed session & window bounds (updated ONLY inside `useLayoutEffect`,
  // never during render, so a session-switch cleanup always sees the departing
  // session's committed bounds even when the component instance is reused).
  const committedRef = useRef<{
    source: string;
    id: string;
    hasFeed: boolean;
    startIndex: number;
    endIndex: number;
    totalItems: number;
    connection: FeedConnection;
    awaitingLive: boolean;
  }>({
    source,
    id,
    hasFeed: false,
    startIndex: 0,
    endIndex: 0,
    totalItems: 0,
    connection: "live",
    awaitingLive: false,
  });
  const windowBoundsRef = useRef({ startIndex: 0, endIndex: 0 });
  // Where the last scroll event left the view. `pinAfterScroll` compares
  // against it to tell a user scrolling up from the bottom growing downwards.
  const lastScrollTop = useRef(0);
  const unreadCursor = useRef<UnreadCursor>(NO_UNREAD);
  // Which window the automatic top-up below has already been fired for, so a
  // page the reducer refuses cannot be asked for again on the next render.
  // See [`shouldTopUpHistory`], which owns the reasoning.
  const autoLoadedFrom = useRef(-1);
  // Whether a page of history was loading as of the last layout pass, so the
  // pass where it stops can settle the pin.
  const loadingWas = useRef(false);
  const loadingLaterWas = useRef(false);
  const resyncWas = useRef(false);
  // Mirrors of the two refs above for rendering the floating button. Kept as
  // refs *and* state so a socket frame that changes neither costs no render.
  const jumpShownRef = useRef(false);
  const [jumpShown, setJumpShown] = useState(false);
  const [unread, setUnread] = useState(0);
  // Until this moment, a landing is lined up on a row's start rather than left
  // wherever the height put it. A reader's own scroll ends it early.
  const landingUntil = useRef(0);
  const jumpGraceUntil = useRef(0);
  const jumpPointerPendingRef = useRef(false);
  // Client-only SPA (no SSR hydration): initialize from the live media query on
  // frame 1 so touch devices never flash a keyboard-shortcut hint before effect.
  const isCoarsePointer = useMediaQuery("(pointer: coarse)", { defaultValue: false, initializeWithValue: true });
  const latestSessionPropsRef = useRef({ source, id });
  latestSessionPropsRef.current = { source, id };

  // Called by the feed pool ONLY right before an unpinned >800 trim (delta or
  // tail-catchup reset splice): captures the current visible anchor in O(log N)
  // so both the head-vs-tail decision and post-commit scroll compensation use
  // the exact current viewport without scanning during normal scroll events.
  const readAnchorIndex = useCallback((): number | null => {
    const el = scrollRef.current;
    if (!el || !paneVisibleRef.current || el.clientHeight === 0) return null;
    const vis = captureViewportAnchor(el, rowsRef.current, "top", windowBoundsRef.current);
    lastVisibleAnchor.current = vis.hasLayout ? vis : null;
    return vis.hasLayout ? vis.index : null;
  }, []);

  const {
    data,
    drafts,
    isError,
    connection,
    awaitingLive,
    stateLive,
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
    refreshState,
  } = useSessionFeed(source, id, stickToBottom, readAnchorIndex);
  const windowHasMoreAfter = data ? windowHasMoreAfterOf(data) : false;
  const windowHasMoreAfterRef = useRef(windowHasMoreAfter);
  windowHasMoreAfterRef.current = windowHasMoreAfter;
  const isResyncingRef = useRef(isResyncing);
  isResyncingRef.current = isResyncing;
  const windowTotalRef = useRef(data?.totalItems ?? data?.endIndex ?? 0);
  windowTotalRef.current = data?.totalItems ?? data?.endIndex ?? 0;
  // Whether the machine's own state is in, the test the composer's row reads
  // too (`useMachineStateIn`): until it is, the account the session runs on,
  // its last rotation and the model it last ran are not known. The badges
  // that say them stay out, rather than read "no account" over a session
  // bound to one.
  const stateIn = useMachineStateIn(data);
  // Messages this tab sent that the transcript has not shown yet.
  const pendingSends = usePendingDeliveries(sessionKey(session));
  const isPending = !data && !isError;
  // The global feed carries the override-applied title, so the header updates
  // reactively after a rename without re-fetching the per-session summary.
  //
  // One string, through a selector, rather than the whole session array. This
  // component is the reason the feed is an external store at all: every mounted
  // transcript used to re-render on every `sessions:delta` from any session on
  // the machine — panes on screens the user had switched away from, sessions
  // idle for hours — because a changed context value re-renders every consumer
  // whatever `memo` says. Selecting a string means the delta wakes this hook,
  // compares two equal strings, and stops there.
  const feedTitle = useFeedSessionTitle(session);
  // Read means *being read*: the pane has the reader's focus (always true
  // outside a split) and the transcript is at its newest message. Scrolled up
  // into history, or in a pane beside the one being typed in, new answers stay
  // unread — and the pane's frame says so — until the reader gets to them.
  const seat = usePaneSeat();
  const [atBottom, setAtBottom] = useState(true);
  const atBottomRef = useRef(true);
  useEffect(() => {
    seat?.reportAtBottom(atBottom);
  }, [seat, atBottom]);
  // A failed archive used to raise `window.alert`, which is a modal the user has
  // to dismiss before they can even read the transcript behind it — and on iOS
  // standalone it is the one piece of chrome that says "web page". The page has
  // notice strips already; this is one of them.
  const [actionError, setActionError] = useState<string | null>(null);
  const [dismissedNotices, setDismissedNotices] = useState<string[]>([]);
  useEffect(() => {
    setDismissedNotices([]);
  }, [source, id]);
  useEffect(() => {
    if (!data?.notices || data.notices.length === 0) {
      setDismissedNotices((prev) => (prev.length === 0 ? prev : []));
    }
  }, [data?.notices]);
  const visibleNotices = useMemo(
    () => (data?.notices ?? []).filter((msg) => !dismissedNotices.includes(msg)),
    [data?.notices, dismissedNotices],
  );
  // Which rows are waiting on a stop, keyed by the CLI's `task_id`.
  //
  // A set rather than the mutation's own `isPending` because several children
  // can be stopped in a row and only the ones asked about should spin. Cleared
  // by the task leaving the resident's list, which is also what removes the row
  // — so an entry that outlives its task is harmless.
  const [stoppingTasks, setStoppingTasks] = useState<ReadonlySet<string>>(new Set());
  const stopTask = useMutation({
    // The summary's own `source`, for the same reason `archive` takes one: this
    // component's prop is a bare string off the route.
    mutationFn: async (target: { source: Source; taskId: string }) => {
      const res = await api.POST("/api/sessions/{source}/{id}/tasks/{taskId}/stop", {
        params: { path: { source: target.source, id, taskId: target.taskId } },
      });
      if (res.error) throw new ApiError(res.error);
    },
    onSettled: (_data, _error, target) => {
      // Off on failure as well as success: a spinner that never stops is a
      // worse report of "that did not work" than the row simply staying put.
      setStoppingTasks((prev) => {
        const next = new Set(prev);
        next.delete(target.taskId);
        return next;
      });
    },
  });

  const archive = useArchiveSession();
  const [renameOpen, setRenameOpen] = useState(false);
  const { data: prefs } = usePrefs();
  const transcriptStyle: TranscriptStyle = prefs?.transcriptStyle ?? "flat";
  // Typeset unless asked not to: a server from before the pref sends none.
  const renderMath = prefs?.math !== "source";
  // Drawn unless asked not to, and only once the prefs are in (`drawsDiagrams`).
  const renderDiagrams = drawsDiagrams(prefs);
  // Preserve pairing object identity across pure text streaming deltas that
  // add/modify no tool calls or tool results, preventing `PairingContext` from
  // waking every mounted `<ItemBlock>` on every streamed token.
  const pairingRef = useRef<ReturnType<typeof pairToolResults> | null>(null);
  const pairing = useMemo(() => {
    const next = pairToolResults(data?.items ?? []);
    if (pairingRef.current && samePairing(pairingRef.current, next)) {
      return pairingRef.current;
    }
    pairingRef.current = next;
    return next;
  }, [data?.items]);
  // One scan for the floating panel and the composer strip both, so the two
  // cannot end up with different opinions about which children are still out.
  const scanned = useMemo(() => liveSubtasks(data?.items ?? []), [data?.items]);
  // And neither of them believes a transcript over a process that has gone: a
  // background child belongs to the CLI that launched it, so where this server
  // would be holding that CLI and is not, every child the transcript still
  // shows as unfinished died with it. See [`residentAbsenceIsFinal`], which is
  // careful about when that is knowable at all.
  //
  // The same constant every time rather than a fresh `[]`, so the composer's
  // props do not change identity twice a second for a session with nothing
  // running.
  const subtasks =
    data?.summary && residentAbsenceIsFinal(data.summary) ? NO_SUBTASKS : scanned;
  // Which children the resident is minding, for the ✓/⊘ on each subagent card.
  //
  // Two steps because of what a context costs: a state frame arrives twice a
  // second and rebuilding the set on each one would hand every consumer a new
  // object, which re-renders them all regardless of `memo`. The first memo
  // recomputes freely and yields a *string*; the second only runs when that
  // string changes, which is when a child actually starts or finishes.
  const residentTaskKey = useMemo(
    () => [...runningTaskIds(residentOf(data?.summary ?? { status: "idle" }))].join(TASK_ID_SEP),
    [data?.summary],
  );
  const residentTasks = useMemo<ReadonlySet<string>>(
    () => new Set(residentTaskKey ? residentTaskKey.split(TASK_ID_SEP) : []),
    [residentTaskKey],
  );
  // `status` is a guess derived from file mtimes; `activity` (through the same
  // banner decision the composer draws) is the driver's own answer. The old
  // reading meant that during the exact 37 minutes a session spent working
  // without its status flipping, the newest tool call — "what is it doing right
  // now" — was folded away with the rest.
  //
  // `working` and not merely "there is a banner": the other banner is `queued`,
  // which is reached with the resident at `phase: "idle"` — see `bannerCanStop`,
  // which refuses a Stop for exactly that reason. Everything downstream of this
  // takes it as "a turn is in flight", so counting a queue as one put a spinner
  // on tool calls of a session that had stopped working.
  const live =
    activityBanner(data?.summary ?? { status: "idle" }, data?.injection?.state === "running")?.kind === "working";
  // Stable identity, so the memoized rows below are not handed a fresh object
  // on every frame the socket delivers.
  const subagentSession = useMemo(
    () => (source === "claude" ? ({ source, id } as SubagentCtx) : undefined),
    [source, id],
  );
  // Questions are answered only where this page drives the session — not on
  // another device's, a copy, or another instance's: there a card is a record.
  const showingCopy = useShowingCopy();
  const answersHere = !readOnly && !showingCopy && data?.summary.scope !== "external";
  // What became of each question the agent asked, for the cards in the
  // transcript. Keyed on the list itself, which `applyStateFrame` holds by
  // identity until a question opens or closes — so a state frame twice a second
  // hands the context the same object, and no card hears about it.
  const questionIndex = useMemo<QuestionIndex>(
    () => ({ session: subagentSession, answers: answersHere, held: !stateLive, byToolUse: questionsByToolUse(data?.questions) }),
    [answersHere, stateLive, subagentSession, data?.questions],
  );
  // Chunking is pure and depends only on the window, so a state frame — which
  // arrives twice a second and leaves `items` untouched — reuses these objects
  // and every memoized row below bails out instead of reconciling.
  const chunks = useMemo(() => chunkItems(data?.items ?? [], live), [data?.items, live]);

  /**
   * The rows, built once per window instead of once per render.
   *
   * The elements themselves, not just the list: React reconciles a subtree it
   * is handed the *same element objects* for by skipping it entirely, so this
   * memo is what makes a render that did not touch the transcript cost nothing
   * below this point. Without it, every render — a state frame, a resize, a
   * keystroke in the composer — walked the whole window creating an element per
   * chunk and re-running [`ItemBlock`] for each one. `ItemBlock` is
   * deliberately not memoized (it is the context read that lets [`ItemRow`]
   * below it be), so "re-running it" is the real cost, and the window is capped
   * at `LIVE_WINDOW_CAP` rather than at anything a viewport implies, because
   * none of this is virtualized.
   *
   * What it is keyed on is [`transcriptRowDeps`], and that every entry of it is
   * something a *frame* changes rather than something a render creates is the
   * difference between a memo that holds and a memo that is decorative: one
   * callback rebuilt inline in this list would invalidate it on every render
   * and the elements would all be new objects again.
   *
   * The context providers around this in the JSX still reach the rows when
   * their values change, which is what makes bailing out safe: a subtree React
   * skipped is still re-rendered for the consumers of a context that moved, so
   * a new pairing or a task that started reaches the row it belongs to even
   * though the elements did not change.
   */
  const rows = useMemo(() => {
    const startIndex = data?.startIndex ?? 0;
    // The active fold a live turn is still extending, if any. It defaults to
    // collapsed while `chunkItems` keeps the newest executing call outside the
    // fold, and `runningStepGroup` stops at turn/prose boundaries so older
    // turns' groups are never tagged live.
    const running = runningStepGroup(chunks, live);
    // Every row carries its absolute index (`data-ti`): the one thing the
    // in-session search needs to find the row a match is drawn in. A wrapper
    // rather than a prop, because a row is a dozen different components.
    const runningAbsIndex = running ? startIndex + running.index : -1;
    // Enable block-memoized streaming Markdown on the actively streaming tail
    // assistant text item so long replies do not re-parse from character 0 on
    // every delta.
    const lastChunk = live && chunks.length > 0 ? chunks[chunks.length - 1] : undefined;
    const streamingAbsIndex =
      lastChunk?.kind === "item" && lastChunk.item.role === "assistant" && lastChunk.item.kind === "text"
        ? startIndex + lastChunk.index
        : -1;
    const renderChunk = (chunk: Chunk) =>
      renderTranscriptChunk(chunk, {
        startIndex,
        live: chunk === running,
        streaming: startIndex + chunk.index === streamingAbsIndex,
        externalResults: chunk.kind === "group" ? externalResultsForGroup(chunk.items, pairing) : undefined,
        subagentSession,
      });

    if (transcriptStyle !== "bubble") return chunks.map(renderChunk);
    return bubbleRuns(chunks).flatMap((run) => {
      const key = `run:${startIndex + run.chunks[0]!.index}`;
      if (run.role === "system") return run.chunks.map(renderChunk);
      let externalByAbsIndex: Map<number, ReadonlyMap<string, TranscriptItem>> | undefined;
      let runRunningAbsIndex = -1;
      let runStreamingAbsIndex = -1;
      for (const chunk of run.chunks) {
        const absIndex = startIndex + chunk.index;
        if (absIndex === streamingAbsIndex) runStreamingAbsIndex = absIndex;
        if (chunk.kind !== "group") continue;
        if (absIndex === runningAbsIndex) runRunningAbsIndex = absIndex;
        const ext = externalResultsForGroup(chunk.items, pairing);
        if (ext) (externalByAbsIndex ??= new Map()).set(absIndex, ext);
      }
      return (
        <TranscriptBubble
          key={key}
          role={run.role}
          model={run.model}
          chunks={run.chunks}
          startIndex={startIndex}
          runningAbsIndex={runRunningAbsIndex}
          streamingAbsIndex={runStreamingAbsIndex}
          subagentSession={subagentSession}
          externalByAbsIndex={externalByAbsIndex}
        />
      );
    });
  }, transcriptRowDeps(chunks, transcriptStyle, data, subagentSession, live));

  // Cache `lastContentBottom` across 60–120 Hz unpinned scroll frames until
  // either the transcript items or the scroller's `scrollHeight` changes.
  const latestItemsRef = useRef<TranscriptItem[] | undefined>(data?.items);
  latestItemsRef.current = data?.items;
  const contentBottomCacheRef = useRef<{
    items: TranscriptItem[] | undefined;
    scrollHeight: number;
    value: number | null;
  } | null>(null);

  /** Publish the pin and what arrived while it was off, without idle renders. */
  const publishPin = useCallback((pinned: boolean, box: ScrollBox) => {
    const moreAfter = windowHasMoreAfterRef.current;
    const effectivePinned = moreAfter ? false : pinned;
    stickToBottom.current = effectivePinned;
    if (!effectivePinned) cancelBottomClamp();
    // Mirrored into state only on a change, so the steady stream of pinned
    // publishes while a turn streams in costs no render.
    if (effectivePinned !== atBottomRef.current) {
      atBottomRef.current = effectivePinned;
      setAtBottom(effectivePinned);
    }
    const el = scrollRef.current;
    let contentBottom: number | null = null;
    if (!effectivePinned && !moreAfter && el) {
      const items = latestItemsRef.current;
      const cached = contentBottomCacheRef.current;
      if (cached && cached.items === items && cached.scrollHeight === box.scrollHeight) {
        contentBottom = cached.value;
      } else {
        contentBottom = lastContentBottom(el, el.scrollTop);
        contentBottomCacheRef.current = { items, scrollHeight: box.scrollHeight, value: contentBottom };
      }
    }
    const next = showJumpToBottom(
      effectivePinned,
      box,
      contentBottom,
      moreAfter,
    );
    if (next !== jumpShownRef.current) {
      jumpShownRef.current = next;
      if (!next) jumpPointerPendingRef.current = false;
      setJumpShown(next);
    }
    if (effectivePinned && unreadCursor.current.count !== 0) {
      unreadCursor.current = { ...unreadCursor.current, count: 0 };
      setUnread(0);
    }
  }, [cancelBottomClamp]);

  /** Next-frame clamp guard after a pinned shrink or `display: none` return. */
  const scheduleBottomClamp = useCallback(() => {
    const { source: reqSource, id: reqId } = latestSessionPropsRef.current;
    clampGuardRef.current?.schedule(() => {
      const el = scrollRef.current;
      if (!el || !paneVisibleRef.current || el.clientHeight === 0 || !stickToBottom.current || windowHasMoreAfterRef.current) return;
      if (latestSessionPropsRef.current.source !== reqSource || latestSessionPropsRef.current.id !== reqId) return;
      if (clampScrollToBottomIfDrifted(el)) {
        lastScrollTop.current = el.scrollTop;
        publishPin(true, boxOf(el));
      }
    });
  }, [publishPin]);

  /** Stick `el` to the clamped bottom, respecting the open landing window and scheduling a post-shrink rAF clamp. */
  const stickAtBottom = useCallback((el: HTMLElement, prevHeight: number) => {
    const shrank = prevHeight > 0 && el.scrollHeight < prevHeight;
    scrollToBottom(el);
    if (performance.now() < landingUntil.current) {
      const up = rowStartAtTop(el);
      if (up !== null) el.scrollTop = up;
    } else if (shrank) {
      scheduleBottomClamp();
    }
    lastScrollTop.current = el.scrollTop;
  }, [scheduleBottomClamp]);
  /** Put the view back on the newest row and follow it again. */
  const glueToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    cancelBottomClamp();
    openedForLatestRef.current = true;
    jumpGraceUntil.current = performance.now() + JUMP_GRACE_MS;
    if (windowHasMoreAfterRef.current) {
      prependAnchor.current = null;
      appendAnchor.current = null;
      pendingJumpToTail.current = true;
      void jumpToTail();
      return;
    }
    scrollToBottom(el, { smooth: false });
    const box = boxOf(el);
    lastScrollTop.current = box.scrollTop;
    publishPin(bottomGap(box) <= REPIN_GAP_PX, box);
    scheduleBottomClamp();
  }, [cancelBottomClamp, jumpToTail, publishPin, scheduleBottomClamp]);

  const beginLoadEarlier = useCallback(
    // `keepPinned` is the automatic top-up below, which runs while the view is
    // still glued to the newest row: a page arriving above must not read as the
    // user walking away from the bottom.
    //
    // Answers the request, or `null` when none went out — which the search's
    // page-in needs to tell "a page is coming" from "nothing will happen".
    //
    // `from` is the item a jump is after: everything back to it comes in one
    // request rather than a page at a time (`historyQueryFor`).
    (keepPinned = false, from?: number, auto = false): Promise<void> | null => {
      const el = scrollRef.current;
      if (!el || !data?.hasMoreBefore || isLoadingEarlier || isLoadingLater || isResyncing || isHistoryBusy()) return null;
      if (auto && historyError) return null;
      const request = loadEarlier(from, { auto });
      if (!request) return null;
      if (!keepPinned) publishPin(false, boxOf(el));
      appendAnchor.current = null;
      prependAnchor.current = captureViewportAnchor(el, rowsRef.current, "top", {
        startIndex: data.startIndex,
        endIndex: data.endIndex,
      });
      return request;
    },
    [data?.hasMoreBefore, data?.startIndex, data?.endIndex, isLoadingEarlier, isLoadingLater, isResyncing, historyError, isHistoryBusy, loadEarlier, publishPin],
  );

  const beginLoadLater = useCallback(
    (auto = false): Promise<void> | null => {
      const el = scrollRef.current;
      if (!el || !data || !windowHasMoreAfter || isLoadingLater || isLoadingEarlier || isResyncing || isHistoryBusy()) {
        return null;
      }
      if (auto && laterHistoryError) return null;
      const request = loadLater({ auto });
      if (!request) return null;
      pendingJumpToTail.current = false;
      prependAnchor.current = null;
      appendAnchor.current = captureViewportAnchor(el, rowsRef.current, "bottom", {
        startIndex: data.startIndex,
        endIndex: data.endIndex,
      });
      return request;
    },
    [data, windowHasMoreAfter, isLoadingLater, isLoadingEarlier, isResyncing, laterHistoryError, isHistoryBusy, loadLater],
  );

  const beginJumpToWindow = useCallback(
    (target: number): Promise<void> | null => {
      const el = scrollRef.current;
      openedForLatestRef.current = false;
      prependAnchor.current = null;
      appendAnchor.current = null;
      pendingJumpToTail.current = false;
      if (el) publishPin(false, boxOf(el));
      return jumpToWindow(target);
    },
    [jumpToWindow, publishPin],
  );

  /**
   * In-session search, over the whole transcript rather than this window. A
   * jump to an out-of-window match replaces the window with a centered slice
   * `[target - 200, target + 400]` through `beginJumpToWindow`, keeping DOM
   * weight bounded while letting the reader jump anywhere in either direction.
   */
  const unpinForSearch = useCallback(() => {
    openedForLatestRef.current = false;
    const el = scrollRef.current;
    if (el) publishPin(false, boxOf(el));
  }, [publishPin]);
  const loadEarlierForSearch = useCallback((from?: number) => beginLoadEarlier(false, from), [beginLoadEarlier]);
  const search = useSessionSearch({
    source,
    id,
    window: data,
    isLoadingEarlier,
    isResyncing,
    historyError,
    loadEarlier: loadEarlierForSearch,
    jumpToWindow: beginJumpToWindow,
    cancelLoadEarlier,
    isBusy: isHistoryBusy,
    scrollRef,
    rowsRef,
    unpin: unpinForSearch,
  });
  const rootRef = useRef<HTMLDivElement>(null);
  const railRowRef = useRef<HTMLDivElement>(null);
  // The find chord opens the bar, not from behind the recording modal.
  useFindShortcut(rootRef, () => viewHeld() || search.openBar(), !!data);
  // The way back to where the unread messages begin for a reader arriving at
  // the newest of them. The report their arrival sends is what marks those
  // messages read, so it is also what says where they began (`onArrival`);
  // the jump is the search's.
  const firstUnread = useFirstUnread({
    source,
    id,
    scrollRef,
    rowsRef,
    jumpToItem: search.jumpToItem,
    cancelJump: search.cancelJump,
    itemPaging: search.itemPaging,
    window: data,
  });
  // The way back to any input of the session's (`input-rail.tsx`): asked for only once live, never marks anything seen.
  const inputs = useInputRail({ source, id, window: data, ready: connection === "live" && !awaitingLive, scrollRef, rowsRef, paneRef: railRowRef, search });
  useReportSeen(session, {
    attentive: paneVisible && (seat?.attentive ?? true),
    atBottom: !windowHasMoreAfter && atBottom,
    // Do not mark newer server messages read while rendering a stale cached
    // device copy waiting for live sync (including across `cached -> reconnecting`
    // and remounts during backoff); once live lands, `ready` flips true and
    // triggers the arrival report cleanly.
    ready: !!data && !awaitingLive,
    onArrival: firstUnread.onArrival,
  });

  /** Take the pin back if what took it away left the view at the newest row. */
  const settlePin = useCallback(() => {
    const el = scrollRef.current;
    if (!el || stickToBottom.current || windowHasMoreAfterRef.current) return;
    const box = boxOf(el);
    if (pinOnSettle(false, box)) publishPin(true, box);
  }, [publishPin]);
  // A search that closes: the jump to a match unpinned, and nothing re-pins a
  // view too short to scroll. See `pinOnSettle`.
  const searchWasOpen = useRef(false);
  useEffect(() => {
    if (searchWasOpen.current && !search.open) settlePin();
    searchWasOpen.current = search.open;
  }, [search.open, settlePin]);
  // A jump that finishes (cancelled, failed, or landed on a short transcript):
  // re-pin if still at the bottom, while a landed jump scrolled up stays unpinned.
  const jumpWasActive = useRef(false);
  useEffect(() => {
    if (jumpWasActive.current && !search.jumping) settlePin();
    jumpWasActive.current = search.jumping;
  }, [search.jumping, settlePin]);

  useLayoutEffect(() => {
    const sessionSaveScroll = saveScroll;
    const sessionSource = source;
    const sessionId = id;
    const saved = getSavedScroll();
    const cachedMoreAfter = windowHasMoreAfterRef.current;
    const currentTotal = windowTotalRef.current;
    const savedHasNewItems =
      saved !== null &&
      !saved.stickToBottom &&
      currentTotal > 0 &&
      !shouldRestoreSavedScroll(saved, currentTotal);
    if (savedHasNewItems) sessionSaveScroll(null);
    const restoreSaved = saved !== null && !saved.stickToBottom && !savedHasNewItems;
    prependAnchor.current = null;
    appendAnchor.current = null;
    lastVisibleAnchor.current = null;
    cancelBottomClamp();
    lastScrollHeightRef.current = 0;
    if (scrollAnchorTimer.current) {
      clearTimeout(scrollAnchorTimer.current);
      scrollAnchorTimer.current = null;
    }
    pendingJumpToTail.current = false;
    jumpGraceUntil.current = 0;
    jumpPointerPendingRef.current = false;
    autoLoadedFrom.current = -1;
    unreadCursor.current = NO_UNREAD;
    jumpShownRef.current = cachedMoreAfter && !savedHasNewItems;
    setJumpShown(cachedMoreAfter && !savedHasNewItems);
    setUnread(0);
    if (restoreSaved) {
      stickToBottom.current = false;
      openedForLatestRef.current = false;
      atBottomRef.current = false;
      setAtBottom(false);
      pendingRestore.current = saved;
      lastScrollTop.current = saved.scrollTop;
      landingUntil.current = 0;
    } else if (cachedMoreAfter && savedHasNewItems) {
      stickToBottom.current = false;
      openedForLatestRef.current = true;
      atBottomRef.current = false;
      setAtBottom(false);
      pendingRestore.current = null;
      pendingJumpToTail.current = true;
      lastScrollTop.current = 0;
      landingUntil.current = performance.now() + LANDING_MS;
      void jumpToTail();
    } else if (cachedMoreAfter) {
      stickToBottom.current = false;
      openedForLatestRef.current = false;
      atBottomRef.current = false;
      setAtBottom(false);
      pendingRestore.current = null;
      lastScrollTop.current = 0;
      landingUntil.current = 0;
    } else {
      stickToBottom.current = true;
      openedForLatestRef.current = true;
      atBottomRef.current = true;
      setAtBottom(true);
      pendingRestore.current = null;
      lastScrollTop.current = 0;
      landingUntil.current = performance.now() + LANDING_MS;
    }
    return () => {
      cancelBottomClamp();
      const hadPendingScrollAnchor = scrollAnchorTimer.current !== null;
      if (scrollAnchorTimer.current) {
        clearTimeout(scrollAnchorTimer.current);
        scrollAnchorTimer.current = null;
      }
      const committed = committedRef.current;
      if (!committed.hasFeed || committed.source !== sessionSource || committed.id !== sessionId) return;
      const domStillMatches =
        latestSessionPropsRef.current.source === sessionSource &&
        latestSessionPropsRef.current.id === sessionId;
      const effectivelyPinned =
        stickToBottom.current || (committed.awaitingLive && openedForLatestRef.current);
      if (!effectivelyPinned && domStillMatches) {
        // Refresh the visible anchor synchronously while the departing session's
        // DOM is still mounted so switching within 150ms of scrolling (or during
        // momentum scrolling) saves the latest row rather than an older pause.
        readAnchorIndex();
      } else if (hadPendingScrollAnchor && !domStillMatches) {
        lastVisibleAnchor.current = null;
      }
      const anchor = lastVisibleAnchor.current;
      sessionSaveScroll({
        scrollTop: lastScrollTop.current,
        stickToBottom: effectivelyPinned,
        startIndex: committed.startIndex,
        endIndex: committed.endIndex,
        totalItems: committed.totalItems,
        anchor: !effectivelyPinned && anchor?.hasLayout
          ? { kind: anchor.kind, index: anchor.index, offsetTop: anchor.offsetTop }
          : null,
      });
    };
  }, [source, id, saveScroll, getSavedScroll, jumpToTail, readAnchorIndex, cancelBottomClamp]);

  /**
   * Chase the bottom while the height under it is still settling.
   *
   * A transcript is pinned by clamping `scrollTop` to `maxScrollTop`, and the
   * height that lands there is only as good as the moment it was read: an image
   * decodes, a fold opens, a web font swaps, the phone keyboard shortens the
   * box. Each one leaves the view halfway up — and an idle session gets no
   * further frames to re-stick from, because the server only pushes a state
   * frame when the state changed.
   *
   * It never moves a view the user took off the bottom, so prepend anchoring —
   * which only runs while unpinned — cannot collide with it. `pinAfterScroll`
   * is what keeps that line honest: any upward move that is not the browser
   * clamping against shrinking content surrenders the pin on the same frame,
   * before this observer can pull the reader back down.
   */
  // `hasFeed` is the dependency that matters: the transcript is only in the DOM
  // once the first frame has arrived, because the pending branch below renders
  // a spinner and no scroller at all.
  const hasFeed = !!data;
  useEffect(() => {
    const el = scrollRef.current;
    const rows = rowsRef.current;
    if (!hasFeed || !el || !rows) return;
    const observer = new ResizeObserver(() => {
      // A hidden keep-alive screen (`display: none`) reports 0×0 boxes: ignore
      // until it is visible again so scroll position and pin state stay intact.
      if (!paneVisibleRef.current || el.clientHeight === 0) return;
      const prevHeight = lastScrollHeightRef.current;
      lastScrollHeightRef.current = el.scrollHeight;
      if (stickToBottom.current && !windowHasMoreAfterRef.current) stickAtBottom(el, prevHeight);
      const box = boxOf(el);
      publishPin(stickToBottom.current, box);
      topUpIfShortRef.current?.(box);
    });
    // The viewport and the transcript rows: a phone keyboard opening, the
    // composer growing, or the sibling background-task strip resizing all
    // change the scroller's `clientHeight` or row height.
    observer.observe(el);
    observer.observe(rows);
    // A hand on the transcript ends the landing window and cancels any pending
    // post-shrink clamp; programmatic scrolls do not.
    const unbindInput = bindTranscriptScrollInput(el, {
      inJumpGrace: () => performance.now() < jumpGraceUntil.current,
      isWaitingTailResync: () => pendingJumpToTail.current && windowHasMoreAfterRef.current && isResyncingRef.current,
      onGraceInput: () => {
        if (stickToBottom.current && !windowHasMoreAfterRef.current) scheduleBottomClamp();
      },
      onExplicitPointerDown: () => {
        jumpGraceUntil.current = 0;
      },
      onClearLanding: (cancelPendingJump) => {
        landingUntil.current = 0;
        if (cancelPendingJump) pendingJumpToTail.current = false;
        cancelBottomClamp();
      },
      onUpwardWheel: () => {
        if (stickToBottom.current) publishPin(false, boxOf(el));
      },
    });
    return () => {
      cancelBottomClamp();
      topUpIfShortRef.current = null;
      observer.disconnect();
      unbindInput();
    };
  }, [hasFeed, publishPin, cancelBottomClamp, scheduleBottomClamp, stickAtBottom]);

  const bgPanel = data
    ? backgroundPanel({
        row: data.summary,
        subtasks,
        injectionRunning: data.injection?.state === "running",
      })
    : null;
  const hasPanel = bgPanel !== null;
  const windowItems = data?.items;
  const windowStart = data?.startIndex ?? 0;
  const windowEnd = data?.endIndex ?? 0;
  const windowTotal = data?.totalItems ?? windowEnd;
  const windowHasMore = data?.hasMoreBefore ?? false;

  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el || !hasFeed || !windowItems) {
      topUpIfShortRef.current = null;
      return;
    }

    const topUpIfShort = (currentBox: ScrollBox) => {
      if (
        // Never auto-fetch `/history` against a stale device copy while live
        // sync is still in flight (including through `cached -> reconnecting`):
        // the live endpoint returns the newer `totalItems`, which would mark
        // the cached slice `hasMoreAfter = true` and immediately unpin the view.
        !awaitingLive &&
        !search.jumping &&
        !isResyncing &&
        !windowHasMoreAfter &&
        shouldTopUpHistory({
          hasMoreBefore: windowHasMore,
          loading: isLoadingEarlier || isLoadingLater,
          failed: historyError !== null,
          startIndex: windowStart,
          alreadyLoadedFrom: autoLoadedFrom.current,
          loadedItems: windowItems.length,
          box: currentBox,
        })
      ) {
        autoLoadedFrom.current = windowStart;
        beginLoadEarlier(true, undefined, true);
      }
    };
    topUpIfShortRef.current = topUpIfShort;

    const prevCommitted = committedRef.current;
    const sameSession = prevCommitted.hasFeed && prevCommitted.source === source && prevCommitted.id === id;
    const transitionedFromCached =
      sameSession && prevCommitted.awaitingLive && !awaitingLive && connection === "live";

    if (windowHasMoreAfter) {
      stickToBottom.current = false;
      if (resyncWas.current && !isResyncing) pendingJumpToTail.current = false;
    } else if (pendingJumpToTail.current) {
      pendingJumpToTail.current = false;
      stickToBottom.current = true;
      openedForLatestRef.current = true;
    } else if (transitionedFromCached && openedForLatestRef.current) {
      // Switching from the stale cached copy to live data: unless the reader
      // deliberately scrolled up into history during the wait, cancel any
      // speculative earlier-history fetch and re-pin onto the live bottom so
      // newly synced messages never pile up below the fold.
      if (isLoadingEarlier) cancelLoadEarlier();
      pendingRestore.current = null;
      prependAnchor.current = null;
      appendAnchor.current = null;
      lastVisibleAnchor.current = null;
      stickToBottom.current = true;
      landingUntil.current = performance.now() + LANDING_MS;
    }

    const prevHeight = lastScrollHeightRef.current;
    const pAnchor = prependAnchor.current;
    const aAnchor = appendAnchor.current;
    const saved = pendingRestore.current;
    if (saved) {
      pendingRestore.current = null;
      prependAnchor.current = null;
      appendAnchor.current = null;
      if (!shouldRestoreSavedScroll(saved, windowTotal)) {
        saveScroll(null);
        if (windowHasMoreAfter) {
          openedForLatestRef.current = true;
          pendingJumpToTail.current = true;
          void jumpToTail();
        } else {
          stickToBottom.current = true;
          openedForLatestRef.current = true;
          scrollToBottom(el);
        }
        lastScrollTop.current = el.scrollTop;
      } else {
        let restored = false;
        if (saved.startIndex === windowStart) {
          el.scrollTop = saved.scrollTop;
          restored = true;
        }
        if (saved.anchor && saved.anchor.index >= windowStart && saved.anchor.index < windowEnd) {
          const synthetic: ViewportAnchor = {
            kind: saved.anchor.kind,
            index: saved.anchor.index,
            offsetTop: saved.anchor.offsetTop,
            hasLayout: true,
            startIndex: saved.startIndex,
            endIndex: saved.endIndex,
            scrollHeight: el.scrollHeight,
          };
          const delta = anchorScrollDelta(el, rowsRef.current, synthetic);
          if (delta !== null) {
            if (Math.abs(delta) > 0.5) el.scrollTop = Math.max(0, el.scrollTop + delta);
            restored = true;
          }
        }
        if (!restored && !windowHasMoreAfter) {
          stickToBottom.current = true;
          openedForLatestRef.current = true;
          scrollToBottom(el);
        }
        lastScrollTop.current = el.scrollTop;
      }
    } else if (stickToBottom.current) {
      prependAnchor.current = null;
      appendAnchor.current = null;
      stickAtBottom(el, prevHeight);
    } else if (pAnchor) {
      if (windowStart < pAnchor.startIndex) {
        const delta = anchorScrollDelta(el, rowsRef.current, pAnchor);
        if (delta !== null) {
          if (Math.abs(delta) > 0.5) el.scrollTop = Math.max(0, el.scrollTop + delta);
        } else {
          el.scrollTop = scrollTopAfterPrepend(el.scrollTop, pAnchor.scrollHeight, el.scrollHeight);
        }
        prependAnchor.current = null;
      } else if (!isLoadingEarlier) {
        prependAnchor.current = null;
      } else {
        // Ignore live tail growth while an earlier-page request is in flight.
        pAnchor.scrollHeight = el.scrollHeight;
      }
      lastScrollTop.current = el.scrollTop;
    } else if (aAnchor) {
      if (windowEnd > aAnchor.endIndex) {
        const delta = anchorScrollDelta(el, rowsRef.current, aAnchor);
        if (delta !== null && Math.abs(delta) > 0.5) {
          el.scrollTop = Math.max(0, el.scrollTop + delta);
        }
        appendAnchor.current = null;
      } else if (!isLoadingLater) {
        appendAnchor.current = null;
      }
      lastScrollTop.current = el.scrollTop;
    } else if (sameSession && windowStart > prevCommitted.startIndex) {
      const outcome = compensateUnpinnedHeadShift(el, rowsRef.current, {
        anchor: lastVisibleAnchor.current,
        windowStart,
        windowEnd,
        prevHeight,
        fallBackToBottom: transitionedFromCached && !windowHasMoreAfter && !search.jumping,
      });
      if (outcome === "pinned") {
        stickToBottom.current = true;
        openedForLatestRef.current = true;
      }
      lastScrollTop.current = el.scrollTop;
    }
    committedRef.current = {
      source,
      id,
      hasFeed: true,
      startIndex: windowStart,
      endIndex: windowEnd,
      totalItems: windowTotal,
      connection,
      awaitingLive,
    };
    windowBoundsRef.current = { startIndex: windowStart, endIndex: windowEnd };
    if (stickToBottom.current) {
      lastVisibleAnchor.current = null;
    }
    const cursor = trackUnread(unreadCursor.current, windowTotal, stickToBottom.current && !windowHasMoreAfter);
    if (cursor.count !== unreadCursor.current.count) setUnread(cursor.count);
    unreadCursor.current = cursor;
    if (el.clientHeight > 0) lastScrollHeightRef.current = el.scrollHeight;
    const box = boxOf(el);
    publishPin(stickToBottom.current, box);
    // A page of history that has settled in — or a request that came back with
    // nothing — leaves the view where the anchor put it; if that is the bottom
    // (a short transcript), it is pinned again. Never mid-jump: while a jump is
    // paging in from the bottom, re-pinning would let a live delta trim away
    // the history it just loaded before `land()` scrolls up. See `pinOnSettle`.
    const earlierSettled = loadingWas.current && !isLoadingEarlier;
    const laterSettled = loadingLaterWas.current && !isLoadingLater;
    if ((earlierSettled || laterSettled) && !search.jumping && !windowHasMoreAfter) settlePin();
    loadingWas.current = isLoadingEarlier;
    loadingLaterWas.current = isLoadingLater;
    resyncWas.current = isResyncing;

    topUpIfShort(box);
    // A transcript too short to scroll never fires a scroll event, and its
    // first unread message may be on screen from the start.
    firstUnread.check();
  }, [source, id, hasFeed, hasPanel, connection, awaitingLive, windowItems, windowStart, windowEnd, windowTotal, windowHasMore, windowHasMoreAfter, isLoadingEarlier, isLoadingLater, isResyncing, historyError, search.jumping, beginLoadEarlier, cancelLoadEarlier, saveScroll, jumpToTail, publishPin, settlePin, stickAtBottom, firstUnread.check]);

  const wasVisible = useRef(paneVisible);
  useLayoutEffect(() => {
    const returned = paneVisible && !wasVisible.current;
    wasVisible.current = paneVisible;
    if (!paneVisible) cancelBottomClamp();
    if (!returned || !hasFeed) return;
    const el = scrollRef.current;
    if (!el || el.clientHeight === 0) return;
    // Toggling `display: none` on a keep-alive screen resets browser `scrollTop`
    // to 0; restore the pinned bottom or the reader's saved scroll offset.
    if (stickToBottom.current && !windowHasMoreAfterRef.current) {
      scrollToBottom(el);
      lastScrollTop.current = el.scrollTop;
      scheduleBottomClamp();
    } else if (el.scrollTop !== lastScrollTop.current) {
      el.scrollTop = lastScrollTop.current;
    }
    lastScrollHeightRef.current = el.scrollHeight;
    publishPin(stickToBottom.current, boxOf(el));
    firstUnread.check();
  }, [paneVisible, hasFeed, publishPin, firstUnread.check, cancelBottomClamp, scheduleBottomClamp]);

  if (isPending || isError || !data) {
    return (
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {paneActions && (
          <SessionHeader
            titleRow={<span className="min-w-0 flex-1 truncate text-xs font-medium">{feedTitle ?? id.slice(0, 8)}</span>}
            paneActions={paneActions}
          />
        )}
        {isPending ? <SessionOpening opening={opening} live={info.live} /> : (
          <div data-signal="failed" className="flex flex-1 items-center justify-center font-mono text-xs text-danger">
            {t("session not found")}
          </div>
        )}
      </div>
    );
  }

  const { summary, items } = data;
  const displayTitle = feedTitle ?? summary.title;
  const findShortcut = IS_MAC ? "⌘F" : "Ctrl+F";
  const windowBoundaryNotice =
    data.hasMoreBefore || windowHasMoreAfter
      ? isCoarsePointer
        ? t("Showing {{shown}} of {{total}} items — use search for the full session", {
            shown: items.length,
            total: data.totalItems,
          })
        : t("Showing {{shown}} of {{total}} items — press {{shortcut}} to search the full session", {
            shown: items.length,
            total: data.totalItems,
            shortcut: findShortcut,
          })
      : null;
  return (
    <div
      ref={rootRef}
      // Esc anywhere in the view closes an open search, except in a text field,
      // where it belongs to the field (the search box handles its own).
      onKeyDown={(e) => {
        if (!search.open || e.key !== "Escape" || e.defaultPrevented || e.nativeEvent.isComposing) return;
        const target = e.target as HTMLElement;
        if (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable) return;
        search.close();
      }}
      className="session-pane-container flex min-h-0 min-w-0 flex-1 flex-col"
    >
      <SessionHeader
        paneActions={paneActions}
        titleRow={<>
          {!paneActions && <MachineLink
            to={chat ? "/chat" : "/sessions"}
            title={t("back")}
            className="flex size-9 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover md:hidden"
          >
            <CaretLeftIcon className="size-4" />
          </MachineLink>}
          <span className="min-w-0 flex-1 truncate text-[13px] font-semibold max-md:text-[15px]" title={displayTitle}>{displayTitle}</span>
          <PaneUnreadPill />
          <StatusBadge session={summary} />
          {data.injection?.state === "failed" && !data.injection.interrupted && (
            <span
              data-signal="failed"
              className="inline-flex h-4 shrink-0 items-center rounded-sm bg-danger/15 px-1 font-mono text-[10px] leading-none font-medium whitespace-nowrap text-danger shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--color-danger)_50%,transparent)]"
            >
              {t("failed")}
            </span>
          )}
          {!chat && !readOnly && summary.scope === "owned" && <SessionPinButton session={summary} onError={setActionError} />}
          <SearchButton onClick={search.openBar} />
          <InputListButton rail={inputs} />
          {!chat && !readOnly && (
            <SessionActionsMenu
              onRename={() => setRenameOpen(true)}
              archiving={archive.isPending}
              onArchive={onArchived ? () => archive.mutate({ source: summary.source, id, meta: undefined }, {
                onSuccess: (result) => {
                  onArchived(formatArchiveCleanup(result, t));
                },
                onError: (err) => setActionError(t("archive failed: {{msg}}", { msg: errorText(err) })),
              }) : undefined}
            />
          )}
        </>}
        metadata={<>
          {readOnly && !paneActions && <DeviceChip machine={machine} />}
          {chat ? (
            // An instant chat is Claude's or Codex's; the ACP agent has none.
            <Badge variant={summary.source === "acp" ? "default" : summary.source} className="shrink-0">
              {t("chat")}
            </Badge>
          ) : summary.source === "acp" ? (
            // Its agent's mark and name: the session's own, whatever else is configured.
            <AcpAgentChip agent={summary.acpAgent} />
          ) : (
            <SourceIcon source={summary.source} className="text-muted" />
          )}
          {summary.parentId && <ParentSessionLink source={summary.source} id={summary.parentId} />}
          {/* Only the machine's own state can say it: a copy's row may hold the
              name of a CLI long gone, and other agents address the live one. */}
          {stateIn && summary.agentName && <AgentNameChip name={summary.agentName} />}
          {/* An ACP agent runs on its own configuration: there is no account to show or bind. */}
          {!readOnly && summary.source !== "acp" && stateIn && (
            <SessionAccountBadge
              source={summary.source}
              id={id}
              claudeRoot={data.claudeRoot}
              account={data.account}
              scope={summary.scope}
              model={data.cliChoice?.model ?? null}
              rotation={data.rotation}
              onOpenSession={onOpenSession}
            />
          )}
          {summary.gitBranch && (
            <span className="flex min-w-0 items-center gap-1 font-mono text-2xs text-muted" title={summary.gitBranch}>
              <GitBranchIcon aria-hidden="true" className="size-3 shrink-0" />
              <span className="truncate">{summary.gitBranch}</span>
            </span>
          )}
          {stateIn && <ModelDriftBadge source={summary.source} id={id} cliChoice={data.cliChoice} />}
          <SessionMetaChip
            facts={sessionMetaFacts({
              // Chat sessions never showed their working directory and still
              // do not: the instant-chat presentation has no project to speak of.
              cwd: chat ? null : summary.cwd,
              updatedAt: summary.updatedAt,
              sizeBytes: summary.sizeBytes,
              totalItems: data.totalItems,
              omittedItems: data.omittedItems,
            })}
          />
        </>}
      />
      <RenameSessionDialog
        target={renameOpen ? { source: summary.source, id, title: displayTitle } : null}
        onOpenChange={(o) => !o && setRenameOpen(false)}
      />
      {/* The transcript below stays exactly as it was while this is up. The
          server broadcasts `Closed` to every feed when it restarts to install
          its own update, and blanking the page on it meant a release wiped
          every open session in every open tab. */}
      {connection !== "live" && (
        <div
          className={cn(
            "flex shrink-0 items-center gap-1.5 border-b border-border px-4 py-1 font-mono text-2xs",
            connection === "gone"
              ? "text-danger shadow-[inset_2px_0_0_var(--color-danger)]"
              : "text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)]",
          )}
          data-signal={connection === "gone" ? "offline" : "reconnecting"}
        >
          {connection === "reconnecting" ? (
            <>
              {/* Amber from the wrapper. A backoff that has given up on a
                  restarting server can sit here for minutes, so this is a
                  long-lived indicator too, not a submit spinner. */}
              <LiveDot />
              {t("connection lost — reconnecting…")}
            </>
          ) : connection === "cached" ? (
            // Drawn from the copy this device kept, before the server has
            // answered: honest about it, and gone with the first frame.
            <>
              <LiveDot />
              {t("showing the copy saved on this device — updating…")}
            </>
          ) : (
            // No retry button: the socket keeps going back on its own, and the
            // only "reconnect now" this component has is `refresh`, which
            // re-attaches by clearing the window first — which would throw away
            // the copy this banner exists to preserve.
            <span className="min-w-0 flex-1">
              {t("this session is no longer available on the server — what is below is the last copy loaded")}
            </span>
          )}
        </div>
      )}
      {/* Not in the floating panel, which is about work that is running *now*
          and is gone by the time you go looking for what a session actually
          did. This is history, so it lives with the rest of the session's
          chrome and is one folded line until it is asked for. */}
      {actionError && (
        <div data-signal="failed" className="flex shrink-0 items-start gap-1.5 border-b border-border px-4 py-1 font-mono text-2xs text-danger shadow-[inset_2px_0_0_var(--color-danger)]">
          <span className="min-w-0 flex-1 break-words">{actionError}</span>
          <button
            type="button"
            aria-label={t("dismiss")}
            onClick={() => setActionError(null)} data-signal="failed" className="flex size-4 shrink-0 items-center justify-center rounded hover:bg-danger/15"
          >
            <XIcon className="size-3" />
          </button>
        </div>
      )}
      {visibleNotices.length > 0 && (
        <div
          role="status"
          data-signal="warn"
          className="flex shrink-0 items-start gap-1.5 border-b border-border px-4 py-1 font-mono text-2xs text-warn shadow-[inset_2px_0_0_var(--color-warn)]"
        >
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            {visibleNotices.map((msg, i) => (
              <span key={i} className="min-w-0 break-words">
                {formatSessionNotice(msg, t)}
              </span>
            ))}
          </div>
          <button
            type="button"
            aria-label={t("dismiss")}
            onClick={() => setDismissedNotices((prev) => Array.from(new Set([...prev, ...visibleNotices])))}
            data-signal="warn"
            className="flex size-4 shrink-0 items-center justify-center rounded hover:bg-warn/15"
          >
            <XIcon className="size-3" />
          </button>
        </div>
      )}
      <SessionSearchBar search={search} />
      {/* The positioning context for the jump-to-bottom button: it floats over
          the transcript and must stay clear of the composer, so it hangs off
          the scroller's box rather than scrolling with the rows inside it. */}
      <div className="relative flex min-h-0 flex-1 flex-col">
      {/* Its own stacking context: the rail's count is drawn over the rows and
          the background-task strip, and stays under everything outside. */}
      <div ref={railRowRef} className="isolate flex min-h-0 flex-1">
      <InputRail rail={inputs} flush={paneActions !== undefined} />
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <BackgroundTaskPanel
        panel={bgPanel} source={summary.source}
        stopping={stoppingTasks}
        onStop={(subtask) => {
          const taskId = subtask.taskId;
          if (taskId === undefined) return;
          // The app's own dialog: the macOS app's webview answers `window.confirm` with no, unseen.
          void requestConfirm(t("Stop the background task \"{{name}}\"? It cannot be resumed.", { name: subtask.text }), { title: t("stop this background task"), confirmLabel: t("stop"), danger: true }).then((yes) => {
            if (!yes) return;
            setStoppingTasks((prev) => new Set(prev).add(taskId));
            stopTask.mutate({ source: summary.source, taskId });
          });
        }}
      />
      <div
        ref={scrollRef}
        onScroll={() => {
          const el = scrollRef.current;
          if (!el || !paneVisibleRef.current || el.clientHeight === 0) return;
          const box = boxOf(el);
          if (performance.now() < jumpGraceUntil.current && stickToBottom.current && !windowHasMoreAfterRef.current && !search.jumping) {
            if (clampScrollToBottomIfDrifted(el)) scheduleBottomClamp();
            lastScrollTop.current = el.scrollTop;
            return;
          }
          // Mid-jump or detached from the tail (`hasMoreAfter`), never re-pin
          // onto a window slice that is not at the newest messages.
          const pinned =
            search.jumping || windowHasMoreAfterRef.current
              ? false
              : pinAfterScroll(stickToBottom.current, box, lastScrollTop.current);
          lastScrollTop.current = box.scrollTop;
          if (pinned) {
            openedForLatestRef.current = true;
          } else if (isDeliberateHistoryBrowse(box)) {
            openedForLatestRef.current = false;
          }
          publishPin(pinned, box);
          // Never scan row rects on active scroll frames: snapshot the visible
          // anchor only after scrolling settles (for session-switch restore).
          if (scrollAnchorTimer.current) {
            clearTimeout(scrollAnchorTimer.current);
            scrollAnchorTimer.current = null;
          }
          if (!pinned) {
            scrollAnchorTimer.current = setTimeout(() => {
              scrollAnchorTimer.current = null;
              const cur = scrollRef.current;
              if (!cur || stickToBottom.current || !paneVisibleRef.current || cur.clientHeight === 0) return;
              const vis = captureViewportAnchor(cur, rowsRef.current, "top", windowBoundsRef.current);
              lastVisibleAnchor.current = vis.hasLayout ? vis : null;
            }, 150);
          } else {
            lastVisibleAnchor.current = null;
          }
          // Keep any in-flight bidirectional anchor locked onto the reader's
          // latest scroll position so fast scrolling during a fetch never snaps back.
          if (
            prependAnchor.current &&
            isLoadingEarlier &&
            windowBoundsRef.current.startIndex === prependAnchor.current.startIndex
          ) {
            prependAnchor.current = captureViewportAnchor(el, rowsRef.current, "top", windowBoundsRef.current);
          }
          if (
            appendAnchor.current &&
            isLoadingLater &&
            windowBoundsRef.current.endIndex === appendAnchor.current.endIndex
          ) {
            appendAnchor.current = captureViewportAnchor(el, rowsRef.current, "bottom", windowBoundsRef.current);
          }
          // Only while the view is off the bottom, which is the only way the
          // top can be what the user is heading for. A pinned view passing
          // through the same coordinates — the jump button animating down from
          // the top of a short window, a stick that landed under 120px — is
          // going the other way, and used to load a page and unpin for it.
          if (!pinned && !search.jumping && !historyError && el.scrollTop < 120 && (!awaitingLive || !openedForLatestRef.current)) {
            beginLoadEarlier(false, undefined, true);
          }
          if (!pinned && !search.jumping && !laterHistoryError && windowHasMoreAfterRef.current && bottomGap(box) < 160) beginLoadLater(true);
          // Scrolling up to the first unread message by hand retires its button.
          firstUnread.check();
        }}
        // `transcript-scroll` turns the browser's own scroll anchoring off:
        // the prepend anchor below is the only thing allowed to compensate for
        // history arriving above the viewport, and two of them double-count.
        // `overflow-x-hidden` is load-bearing, not tidiness. CSS has no state
        // for "scrolls on one axis, visible on the other": the `visible` side
        // computes to `auto`, so `overflow-y-auto` on its own also made this a
        // horizontal scroller, and any one row too wide out of a thousand — a
        // forty-six character MCP tool name, a thumbnail in a narrow split —
        // set the whole stream sliding sideways under a vertical drag. Every
        // row below is built to give instead (truncate, wrap, or scroll inside
        // its own box), so nothing should reach this clip. It is here so the
        // next row that forgets loses its own right edge rather than the
        // transcript's vertical scroll.
        className="transcript-scroll min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto"
      >
        {/* The top of an offline copy the plan's retention trimmed: the rest is on the computer (cloud mode only). */}
        {!data.hasMoreBefore && CopyWindowNotice && <CopyWindowNotice source={summary.source} id={id} />}
        {data.hasMoreBefore && (
          <>
            <button
              type="button"
              onClick={() => {
                openedForLatestRef.current = false;
                beginLoadEarlier();
              }}
              disabled={isLoadingEarlier}
              className="flex h-7 w-full items-center justify-center gap-1.5 border-b border-border font-mono text-2xs text-faint hover:bg-hover hover:text-muted disabled:pointer-events-none"
            >
              {isLoadingEarlier && <CircleNotchIcon className="size-3 animate-spin" />}
              {t(
                isLoadingEarlier
                  ? "loading earlier history…"
                  : historyError
                    ? "retry loading earlier history"
                    : "load earlier history",
              )}
            </button>
            {/* Used to be a `title` on the button, which is a hover — so on the
                phones this app is mostly used from, the reason a page would not
                load was unreachable. */}
            {historyError && (
              <div data-signal="failed" className="border-b border-border px-3 py-1 font-mono text-2xs break-words text-danger">
                {historyError}
              </div>
            )}
            {windowBoundaryNotice && (
              <div
                data-window-boundary="top"
                className="border-b border-border bg-bg px-3 py-1 text-center font-mono text-2xs tabular-nums text-faint"
              >
                {windowBoundaryNotice}
              </div>
            )}
          </>
        )}
        <OpenSessionContext.Provider value={openSessionNav}>
        <PairingContext.Provider value={pairing}>
        <RunningTasksContext.Provider value={residentTasks}>
        <QuestionsContext.Provider value={questionIndex}>
        <LiveContext.Provider value={live}>
        <MathRendering.Provider value={renderMath}>
        <DiagramRendering.Provider value={renderDiagrams}>
        {items.length === 0 && (pendingSends > 0 ? (
          // A first message is on its way in (a session just started, its
          // message pending below): it is starting, not empty.
          <div data-starting="" className="flex items-center justify-center gap-1.5 px-3 py-10 text-center font-mono text-2xs text-faint">
            <span data-signal="working" className="flex shrink-0 text-ok">
              <LiveDot />
            </span>
            <span>{t("starting the session…")}</span>
          </div>
        ) : (
          <div className="flex flex-col items-center gap-1 px-3 py-10 text-center font-mono text-2xs text-faint">
            <span>{t("nothing in this transcript yet")}</span>
            <span className="text-faint/70">{t("send a message below to start the session")}</span>
          </div>
        ))}
        {/* One box around every row, observed alongside the scroller so height
            changes in either keep a pinned view at the bottom. Deliberately not a virtual list — dynamic heights,
            stick-to-bottom and prepend anchoring all fight it, and taking
            message rows out of the DOM breaks visible text selection and
            in-page find. Collapsed `<details>` bodies mount lazily on open to
            keep DOM weight low (browser native Ctrl+F only searches mounted
            text; Droppen's built-in search expands and highlights collapsed
            matches). `content-visibility` was the cheap half of that trade and
            it is gone too: see `index.css`.
            What keeps the bill for that finite is the bidirectional sliding
            window (`trimLiveWindow` / `trimWindowTail`, 600 cap / 800
            hysteresis): every row here stays laid out, so the number of them is
            bounded at the window rather than the renderer.
            At the live tail (`!windowHasMoreAfter`), nothing provisional goes
            below it: in-flight thinking and turn status live in the activity
            bar above the composer (`turn-status.tsx`). When detached from the
            tail (`windowHasMoreAfter`), only the symmetric history-pagination
            boundary strip and "load newer history" control render below. */}
        <div ref={rowsRef} className="transcript-rows">{rows}</div>
        {windowHasMoreAfter && (
          <>
            {windowBoundaryNotice && (
              <div
                data-window-boundary="bottom"
                className="border-t border-border bg-bg px-3 py-1 text-center font-mono text-2xs tabular-nums text-faint"
              >
                {windowBoundaryNotice}
              </div>
            )}
            <button
              type="button"
              onClick={() => beginLoadLater()}
              disabled={isLoadingLater}
              className="flex h-7 w-full items-center justify-center gap-1.5 border-t border-border font-mono text-2xs text-faint hover:bg-hover hover:text-muted disabled:pointer-events-none"
            >
              {isLoadingLater && <CircleNotchIcon className="size-3 animate-spin" />}
              {t(
                isLoadingLater
                  ? "loading newer history…"
                  : laterHistoryError
                    ? "retry loading newer history"
                    : "load newer history",
              )}
            </button>
            {laterHistoryError && (
              <div data-signal="failed" className="border-t border-border px-3 py-1 font-mono text-2xs break-words text-danger">
                {laterHistoryError}
              </div>
            )}
          </>
        )}
        </DiagramRendering.Provider>
        </MathRendering.Provider>
        </LiveContext.Provider>
        </QuestionsContext.Provider>
        </RunningTasksContext.Provider>
        </PairingContext.Provider>
        </OpenSessionContext.Provider>
      </div>
      </div>
      </div>
      {/* A strip between the transcript and the composer, not a layer over the
          transcript: both controls used to sit on top of the newest rows and
          hide their text, timestamps and statuses. The strip only exists while
          one of them does, so the reading pane keeps its height otherwise. */}
      {(jumpShown || firstUnread.view !== null) && (
        <div className="relative flex h-8 shrink-0 items-center border-t border-border bg-bg px-3">
          {/* Where this visit's unread messages begin, for a reader who arrived
              at the newest of them. Centred, and narrow enough to leave the
              jump button its corner. */}
          <FirstUnreadButton
            view={firstUnread.view}
            paging={firstUnread.paging}
            onJump={firstUnread.jump}
            onCancel={firstUnread.cancel}
            className="mx-auto max-w-[calc(100%-5rem)]"
          />
          <button
            type="button"
            inert={!jumpShown}
            aria-label={t("jump to the newest messages")}
            title={t("jump to the newest messages")}
            onPointerDown={(e) => handleJumpPointerDown(e, jumpPointerPendingRef, glueToBottom)}
            onClick={(e) => handleJumpClick(e, jumpPointerPendingRef, glueToBottom)}
            className={cn(
              "ml-auto flex h-6 min-w-6 shrink-0 items-center justify-center gap-1 rounded-sm border border-border-strong bg-bg px-1.5 text-muted hover:bg-hover hover:text-fg",
              !jumpShown && "invisible",
            )}
          >
            <ArrowDownIcon className="size-4 shrink-0" />
            {/* What arrived while you were reading history — the reason to press it. */}
            {unread > 0 && (
              <span className="pr-0.5 font-mono text-2xs text-accent">{unreadLabel(unread)}</span>
            )}
          </button>
        </div>
      )}
      </div>
      <Composer
        key={`${source}/${id}`}
        source={source as Source}
        id={id}
        detail={data}
        drafts={drafts}
        subtasks={subtasks}
        chat={chat}
        live={stateLive}
        onQueueChanged={refreshState}
        // Another device shown read-only here takes no action, this one included.
        onOpenSession={readOnly ? undefined : onOpenSession}
      />
    </div>
  );
}
