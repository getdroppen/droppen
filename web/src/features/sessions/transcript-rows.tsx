/*
 * The transcript's rows: one item, a folded group of steps, and a subagent's
 * tool call with its own transcript under it.
 */
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CaretRightIcon, ProhibitIcon, XCircleIcon } from "@phosphor-icons/react";
import { memo, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import { FileChip } from "@/components/file-chip";
import { LightboxImage } from "@/components/image-lightbox";
import { LiveDot } from "@/components/live-dot";
import { Markdown } from "@/components/markdown";
import { Spinner } from "@/components/ui/spinner";
import { asyncLaunchAckOf, latchOutcome, subagentOutcome, type AgentOutcome } from "@/features/sessions/session-activity";
import { QuestionCard } from "@/features/sessions/question-card";
import type { SessionQuestion } from "@/features/sessions/session-questions";
import { CommandChip, CompactDivider, McpNotice, ModelFallbackNotice, modelFallbackOf, SyntheticNotice, TurboNotice } from "@/features/sessions/transcript-notices";
import { userTextKind } from "@/features/sessions/cross-session";
import { PeerMessageRow, PeerReceiptLine } from "@/features/sessions/peer-message";
import { FOLD_MOUNTED_EVENT, OPEN_FOLD_EVENT } from "@/features/sessions/session-search";
import { countSteps, foldClassOf, modelOf, pairToolResults, runningCallIds, sameExternalResults } from "@/features/sessions/transcript-groups";
import { cn } from "@/lib/cn";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { usePaneVisible } from "@/lib/pane-visibility";
import { MessageHead, ROLE_STYLE } from "@/features/sessions/bubble-run";
import { dispatchFoldEvent, useLazyFold } from "@/features/sessions/lazy-fold";
import { SystemLine } from "@/features/sessions/system-line";
import { DetailPre, ToolLine } from "@/features/sessions/tool-line";
import { classifyToolStatus, formatToolDuration } from "@/features/sessions/tool-meta";
import {
  BubbleModelContext,
  InBubbleContext,
  InRaisedSurfaceContext,
  InStepGroupContext,
  LiveContext,
  PairingContext,
  QuestionsContext,
  RunningCallsContext,
  RunningTasksContext,
  StateLiveContext,
  StepNumberContext,
  type SubagentCtx,
  type TranscriptItem,
  useStableIdSet,
} from "@/features/sessions/transcript-context";

/**
 * Stable unique React key for a row inside [`StepGroup`].
 * Avoids index-only keys so `<details>` open/hover state stays bound to the
 * same transcript item across prepends and live appends.
 */
export function stepRowKey(item: TranscriptItem, absoluteIndex: number): string {
  if (item.toolUseId) return `use:${item.toolUseId}`;
  if (item.resultOf) return `res:${item.resultOf}:${absoluteIndex}`;
  return `${item.kind}:${absoluteIndex}:${item.timestamp ?? ""}`;
}

/**
 * Whether the active in-flight [`StepGroup`] defaults to expanded while its
 * turn is running. Kept as a single switch so the live expansion policy can be
 * toggled in one place.
 */
export const EXPAND_LIVE_STEP_GROUP: boolean = false;

/**
 * A folded run of steps. `base` is the absolute index of its first item: every
 * row is tagged with its own (`data-ti`), so a search can find the row an item
 * landed in even when it is folded away in here.
 *
 * `live` is the run a turn in flight is still writing into. When
 * {@link EXPAND_LIVE_STEP_GROUP} is enabled it opens while active unless the
 * reader collapsed it; when the turn ends it folds unless the reader explicitly
 * opened it.
 */
export const StepGroup = memo(function StepGroup({
  items,
  base,
  live = false,
  runningCount = 0,
  externalResults,
}: {
  items: TranscriptItem[];
  base: number;
  live?: boolean;
  /** Number of active in-turn running tool calls inside this group. */
  runningCount?: number;
  /** Tool results that landed outside `items`, keyed by `toolUseId`. */
  externalResults?: ReadonlyMap<string, TranscriptItem>;
}) {
  const { t } = useTranslation();
  const inBubble = useContext(InBubbleContext);
  const initialOpen = live && EXPAND_LIVE_STEP_GROUP;
  const [open, setOpen] = useState<boolean>(initialOpen);
  const expectedOpenRef = useRef<boolean>(initialOpen);
  const userPrefRef = useRef<"open" | "closed" | null>(null);
  const detailsRef = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    if (live) {
      // Kept behind the single-point EXPAND_LIVE_STEP_GROUP policy switch
      // (currently false -> live groups stay collapsed unless user opened them).
      if (EXPAND_LIVE_STEP_GROUP && userPrefRef.current !== "closed") {
        expectedOpenRef.current = true;
        setOpen(true);
      }
    } else if (userPrefRef.current !== "open") {
      expectedOpenRef.current = false;
      setOpen(false);
      if (userPrefRef.current === "closed") userPrefRef.current = null;
    }
  }, [live]);
  useEffect(() => {
    const el = detailsRef.current;
    if (!el) return;
    const onOpenFold = () => {
      userPrefRef.current = "open";
      expectedOpenRef.current = true;
      setOpen(true);
    };
    el.addEventListener(OPEN_FOLD_EVENT, onOpenFold);
    return () => el.removeEventListener(OPEN_FOLD_EVENT, onOpenFold);
  }, []);
  useLayoutEffect(() => {
    if (!open) return;
    let cancelled = false;
    queueMicrotask(() => {
      if (cancelled || !detailsRef.current?.isConnected) return;
      dispatchFoldEvent(detailsRef.current, FOLD_MOUNTED_EVENT, true);
    });
    return () => {
      cancelled = true;
    };
  }, [open]);
  const groupPairing = useMemo(() => pairToolResults(items), [items]);
  const { steps, failedCount, rejectedCount, fullSummary, summary, groupDuration, summarySignal, stepNumbers, hasStatusEdge } = useMemo(() => {
    const counts = new Map<string, number>();
    // The same rule the fold threshold used, so a group can no longer collapse on
    // one count and then announce another.
    const steps = countSteps(items);
    let failedCount = 0;
    let rejectedCount = 0;
    let minMs = Number.POSITIVE_INFINITY;
    let maxMs = Number.NEGATIVE_INFINITY;
    const recordTs = (ts: string | null | undefined) => {
      if (!ts) return;
      const ms = Date.parse(ts);
      if (Number.isNaN(ms)) return;
      if (ms < minMs) minMs = ms;
      if (ms > maxMs) maxMs = ms;
    };
    for (const item of items) {
      recordTs(item.timestamp);
      if (item.kind === "tool_use") {
        const result = item.toolUseId
          ? (groupPairing.resultFor.get(item.toolUseId) ?? externalResults?.get(item.toolUseId))
          : undefined;
        recordTs(result?.timestamp);
        const status = classifyToolStatus(item, result, false);
        if (status.kind === "failed") failedCount++;
        else if (status.kind === "rejected") rejectedCount++;
      } else if (item.kind === "tool_result" && !groupPairing.consumed.has(item)) {
        const status = classifyToolStatus(item, undefined, false);
        if (status.kind === "failed") failedCount++;
        else if (status.kind === "rejected") rejectedCount++;
      }
      if (foldClassOf(item) !== "step") continue;
      const key = item.kind === "thinking" ? t("thinking") : (item.toolName ?? t("tool"));
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    const sortedTools = [...counts.entries()].sort((a, b) => b[1] - a[1]);
    const fullSummary = sortedTools.map(([name, n]) => `${name} ×${n}`).join(" · ");
    const topSummary = sortedTools
      .slice(0, 3)
      .map(([name, n]) => `${name} ×${n}`)
      .join(" · ");
    const extraTools = Math.max(0, sortedTools.length - 3);
    const summary = extraTools > 0 ? `${topSummary} · +${extraTools}` : topSummary;
    const groupDuration = formatToolDuration(
      Number.isFinite(minMs) && Number.isFinite(maxMs) && maxMs >= minMs ? maxMs - minMs : null,
    );
    const summarySignal = failedCount > 0 ? "failed" : rejectedCount > 0 ? "rejected" : undefined;
    // 01, 02, … for the rows a reader sees: calls and thinking, not the results
    // that fold into their call.
    let counter = 0;
    const stepNumbers = items.map((item) => (item.kind === "tool_use" || item.kind === "thinking" ? ++counter : null));
    const hasStatusEdge = failedCount > 0 || rejectedCount > 0;
    return { steps, failedCount, rejectedCount, fullSummary, summary, groupDuration, summarySignal, stepNumbers, hasStatusEdge };
  }, [items, groupPairing, externalResults, t]);
  const allowWrap = runningCount > 0;
  const hasAllThreeBadges = failedCount > 0 && rejectedCount > 0 && runningCount > 0;
  const lead = (
    <>
      <CaretRightIcon data-group-caret="" className="size-3 shrink-0 text-faint group-open/steps:rotate-90" />
      <span data-label="" data-group-label="" className="shrink-0 font-sans text-xs font-medium text-fg">{t("{{n}} steps", { n: steps })}</span>
      <span className={cn("min-w-0 truncate text-muted", !allowWrap && !inBubble && "mr-1.5")} title={fullSummary}>{summary}</span>
    </>
  );
  return (
    <div className={cn(allowWrap && !inBubble && "@container/step", inBubble ? "my-1.5" : "px-4 py-1.5")}>
      <details
        ref={detailsRef}
        data-step-group=""
        data-ti-group={base}
        className="group/steps w-fit max-w-full rounded-sm bg-raised open:w-full open:rounded-md"
        open={open}
        onToggle={(e) => {
          if (e.target !== e.currentTarget) return;
          const nextOpen = e.currentTarget.open;
          if (nextOpen !== expectedOpenRef.current) {
            expectedOpenRef.current = nextOpen;
            userPrefRef.current = nextOpen ? "open" : "closed";
          }
          setOpen(nextOpen);
        }}
      >
        <summary
          data-signal={summarySignal}
          className={cn(
            "relative block cursor-pointer list-none rounded-sm group-open/steps:rounded-md hover:bg-hover [&::-webkit-details-marker]:hidden",
            inBubble ? "px-2" : "px-3",
          )}
        >
          {hasStatusEdge && (
            <span
              aria-hidden="true"
              data-step-status-edge=""
              data-signal={summarySignal}
              className={cn(
                "pointer-events-none absolute inset-y-1.5 left-0 w-0.5",
                failedCount > 0 ? "bg-danger" : "bg-warn-fg",
              )}
            />
          )}
          <span
            className={
              allowWrap
                ? cn(
                    "flex min-h-7.5 flex-wrap items-center gap-x-1.5 gap-y-0.5 py-1 font-mono text-2xs",
                    inBubble
                      ? hasAllThreeBadges
                        ? "@min-[30.5rem]/step:flex-nowrap"
                        : "@min-[28rem]/step:flex-nowrap"
                      : hasAllThreeBadges
                        ? "@min-[24rem]/step:flex-nowrap"
                        : "@min-[22rem]/step:flex-nowrap",
                  )
                : "flex min-h-7.5 items-center gap-1.5 py-1 font-mono text-2xs"
            }
          >
            {allowWrap ? (
              <span
                className={cn(
                  "flex min-w-0 max-w-full items-center gap-1.5",
                  !inBubble && (hasAllThreeBadges ? "@min-[24rem]/step:mr-1.5" : "@min-[22rem]/step:mr-1.5"),
                )}
              >
                {lead}
              </span>
            ) : (
              lead
            )}
            {failedCount > 0 && (
              <span
                data-signal="failed"
                className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap tabular-nums text-danger"
                title={t("contains a failed tool call")}
              >
                <XCircleIcon aria-hidden="true" className="size-3 shrink-0" />
                <span>{t("{{n}} failed", { n: failedCount })}</span>
              </span>
            )}
            {rejectedCount > 0 && (
              <span
                data-signal="rejected"
                className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap tabular-nums text-warn-fg"
                title={t("contains a rejected tool call")}
              >
                <ProhibitIcon aria-hidden="true" className="size-3 shrink-0" />
                <span>{t("{{n}} rejected", { n: rejectedCount })}</span>
              </span>
            )}
            {runningCount > 0 ? (
              <span
                data-step-running=""
                className={cn(
                  "inline-flex shrink-0 items-center gap-1 whitespace-nowrap tabular-nums text-muted",
                  !groupDuration && "ml-auto",
                )}
                title={t("still running")}
              >
                <LiveDot className="bg-ok" />
                <span>{t("{{n}} running", { n: runningCount })}</span>
              </span>
            ) : live ? (
              <span className={cn("inline-flex shrink-0 items-center", !groupDuration && "ml-auto")}>
                <LiveDot title={t("still running")} className="bg-ok" />
                <span className="sr-only">{t("still running")}</span>
              </span>
            ) : null}
            {groupDuration && (
              <span className={cn("ml-auto shrink-0 whitespace-nowrap tabular-nums text-faint", !inBubble && "pl-1.5")}>{groupDuration}</span>
            )}
          </span>
        </summary>
        <div className="px-0.5 pt-0.5 pb-0.5">
          <div data-step-guide="" className={inBubble ? "ml-[12px] pl-[11px]" : "ml-[16px] pl-[11px]"}>
            <InRaisedSurfaceContext.Provider value={true}>
              <InStepGroupContext.Provider value={true}>
                {items.map((item, i) => (
                  <div key={stepRowKey(item, base + i)} data-ti={base + i}>
                    {open && (
                      <StepNumberContext.Provider value={stepNumbers[i] ?? null}>
                        <ItemBlock item={item} />
                      </StepNumberContext.Provider>
                    )}
                  </div>
                ))}
              </InStepGroupContext.Provider>
            </InRaisedSurfaceContext.Provider>
          </div>
        </div>
      </details>
    </div>
  );
}, (prev, next) =>
  prev.base === next.base &&
  prev.live === next.live &&
  prev.runningCount === next.runningCount &&
  prev.items.length === next.items.length &&
  prev.items.every((item, i) => item === next.items[i]) &&
  sameExternalResults(prev.externalResults, next.externalResults),
);

/**
 * Number of leading items preserved when the server truncates an over-long
 * subagent transcript. Mirrors `HEAD_KEEP` in `crates/droppen-drive/src/feed.rs`.
 */
export const SUBAGENT_HEAD_KEEP = 200;

/**
 * One agent's own transcript, fetched on demand.
 *
 * Shared by the card a `Task` call draws in the stream and by the list of
 * agents that hang off nothing in it — the second kind is reached only through
 * that list, and giving it a different reader would have been two answers to
 * "what did this agent do".
 */
export function useAgentTranscript(
  session: SubagentCtx,
  agentId: string | null,
  open: boolean,
  active = true,
  revision: string | null = null,
) {
  const api = useApi();
  const machine = useMachine();
  const qc = useQueryClient();
  const visible = usePaneVisible();
  const enabled = open && !!agentId;
  const queryKey = useMemo(
    () => mq(machine, "subagent", session.source, session.id, agentId),
    [machine, session.source, session.id, agentId],
  );
  const query = useQuery({
    enabled,
    queryKey,
    queryFn: async () => {
      const res = await api.GET("/api/sessions/{source}/{id}/agents/{agentId}", {
        params: { path: { source: session.source, id: session.id, agentId: agentId! } },
      });
      if (res.error) throw new ApiError(res.error);
      return res.data;
    },
    // A running subagent keeps appending; once settled or hidden, stop polling.
    refetchInterval: visible && open && active ? 4000 : false,
  });

  // When an active subagent reaches a terminal state (or its metadata revision
  // advances while idle), do one final fetch so trailing steps written after
  // the last poll are not missed, then remain idle.
  const targetKey = `${machine}\0${session.source}\0${session.id}\0${agentId ?? ""}`;
  const stateRef = useRef<{
    key: string;
    active: boolean;
    revision: string | null;
    enabled: boolean;
    everEnabled: boolean;
    pendingFinal: boolean;
  } | null>(null);
  const refetchRef = useRef(query.refetch);
  refetchRef.current = query.refetch;

  useEffect(() => {
    const prev = stateRef.current;
    if (!prev || prev.key !== targetKey) {
      stateRef.current = { key: targetKey, active, revision, enabled, everEnabled: enabled, pendingFinal: false };
      return;
    }
    const settled = prev.active && !active;
    const revised = prev.revision !== null && revision !== null && prev.revision !== revision;
    const justEnabled = !prev.enabled && enabled;
    if (active) {
      prev.pendingFinal = false;
    } else if (prev.everEnabled && (settled || revised)) {
      prev.pendingFinal = true;
    }
    if (justEnabled && qc.getQueryState(queryKey)?.fetchStatus === "fetching") {
      // Re-enabling `useQuery` already started a fetch (stale data); avoid
      // firing a duplicate `refetch()` right behind it. When cached data is
      // still fresh (within `staleTime`), `useQuery` skips fetching so we keep
      // `pendingFinal` to pull any trailing steps written while collapsed.
      prev.pendingFinal = false;
    }
    if (enabled) prev.everEnabled = true;
    prev.enabled = enabled;
    prev.active = active;
    prev.revision = revision;

    if (prev.pendingFinal && enabled && visible) {
      prev.pendingFinal = false;
      void refetchRef.current();
    }
  }, [enabled, visible, targetKey, active, revision, qc, queryKey]);

  return query;
}

type AgentTranscriptQuery = ReturnType<typeof useAgentTranscript>;

export function AgentTranscriptBody({
  query,
  session,
  flush = false,
}: {
  query: AgentTranscriptQuery;
  session: SubagentCtx;
  /** The agent's own page rather than a card's drill-down: no indent, no rule. */
  flush?: boolean;
}) {
  const { t } = useTranslation();
  const live = useContext(LiveContext);
  const stateLive = useContext(StateLiveContext);
  // Read `query.isFetching` only inside the error-retry branch so TanStack Query's
  // tracked properties do not re-render a populated transcript on background polls.
  const { data, error, refetch } = query;
  // The subagent's transcript is its own window, so it pairs and tracks
  // in-flight calls on its own (never inheriting the parent session's ids,
  // and still gated on `StateLiveContext` so disconnects clear its dots too).
  const items = data?.items ?? [];
  const omitted = data?.omittedItems ?? 0;
  const headCount = omitted > 0 && items.length <= SUBAGENT_HEAD_KEEP ? 0 : SUBAGENT_HEAD_KEEP;
  const headItems = items.slice(0, headCount);
  const tailItems = items.slice(headCount);
  const subPairing = useMemo(() => pairToolResults(data?.items ?? []), [data?.items]);
  const subRunningCalls = useStableIdSet(
    useMemo(
      () => runningCallIds(data?.items ?? [], subPairing, { live: live && stateLive, source: session.source }),
      [data?.items, subPairing, live, stateLive, session.source],
    ),
  );
  return (
    <div className={flush ? undefined : "ml-3 border-l border-border pr-1.5 pb-1.5"}>
      {/* A refused drill-down used to spin here for ever, which reads as a
          subagent that is still loading rather than as one that cannot be
          read at all — and the retry is one click, so offer it. */}
      {!data && error && (
        <div data-signal="failed" className="flex flex-wrap items-center gap-2 px-3 py-1.5 font-mono text-2xs text-danger">
          <span className="min-w-0 break-words">
            {t("could not load this subagent:")} {errorText(error)}
          </span>
          <button
            type="button"
            disabled={query.isFetching}
            onClick={() => void refetch()} data-signal="failed" className="shrink-0 rounded bg-danger/15 px-1.5 py-0.5 text-danger hover:bg-danger/25 disabled:opacity-50"
          >
            {t("retry")}
          </button>
        </div>
      )}
      {!data && !error && <Spinner className="py-2" />}
      <PairingContext.Provider value={subPairing}>
        <RunningCallsContext.Provider value={subRunningCalls}>
          {/* The card's own header names the *parent's* model; these messages are
              the child's, so nothing above them has said which model wrote them. */}
          <BubbleModelContext.Provider value={null}>
            {headItems.map((sub: TranscriptItem, i: number) => (
              <ItemBlock key={stepRowKey(sub, i)} item={sub} subagentSession={session} />
            ))}
            {omitted > 0 && (
              <div
                data-subagent-omitted=""
                className="my-1 border-y border-border px-3 py-1 font-mono text-2xs tabular-nums text-faint"
              >
                {t("…{{n}} earlier steps omitted", { n: omitted })}
              </div>
            )}
            {tailItems.map((sub: TranscriptItem, i: number) => (
              <ItemBlock key={stepRowKey(sub, headCount + i + omitted)} item={sub} subagentSession={session} />
            ))}
          </BubbleModelContext.Provider>
        </RunningCallsContext.Provider>
      </PairingContext.Provider>
    </div>
  );
}

/**
 * The glyph and colour each terminal state wears.
 *
 * One character, in the transcript's own monospace column, rather than a badge:
 * a fan-out of eight cards is read down the left edge, and eight badges is a
 * wall. `unknown` deliberately borrows `stopped`'s glyph in a fainter tone —
 * both mean "no more work is coming from this one", and the difference between
 * them is the tooltip, not a shape somebody has to learn.
 */
const OUTCOME_MARK: Record<Exclude<AgentOutcome, "running">, { glyph: string; className: string }> = {
  completed: { glyph: "✓", className: "text-ok/80" },
  failed: { glyph: "✗", className: "text-danger" },
  stopped: { glyph: "⊘", className: "text-muted" },
  unknown: { glyph: "⊘", className: "text-faint/60" },
};

/**
 * The receipt a subagent call came back with, folded onto its card.
 *
 * The server now stamps this result with the launching call's `agent`, so
 * without this it renders as a top-level row of its own directly under the
 * card — a second line saying the thing the card's own ✓ already says. The
 * terminal receipt belongs to the card.
 */
function AgentResultLine({
  result,
  defaultOpen = false,
}: {
  result: TranscriptItem;
  defaultOpen?: boolean;
}) {
  const { t } = useTranslation();
  const fold = useLazyFold(defaultOpen);
  const ack = asyncLaunchAckOf(result);
  const text = ack
    ? ack === "agent"
      ? t("async agent started")
      : t("running in the background")
    : result.text;
  const row = (
    <span
      className={cn(
        "flex min-w-0 items-baseline gap-1.5 font-mono text-2xs",
        result.isError ? "text-danger" : "text-faint",
      )}
    >
      <span className="shrink-0">↳</span>
      <span className="min-w-0 truncate" title={result.text}>
        {text}
      </span>
    </span>
  );
  if (!result.detail) return <div className="px-3 py-[3px] pl-9">{row}</div>;
  return (
    <details ref={fold.ref} open={fold.open} onToggle={fold.onToggle} className="px-3 py-[3px] pl-9">
      <summary className="-mx-1 cursor-pointer list-none rounded px-1 hover:bg-hover">{row}</summary>
      {fold.open && <DetailPre item={result} />}
    </details>
  );
}

/**
 * Leaf subscriber to {@link LiveContext} mounted only for unanswered foreground
 * subagents so finished subagent cards skip re-rendering at turn boundaries.
 */
function LiveSubagentMark({ fallbackTitle }: { fallbackTitle: string }) {
  const { t } = useTranslation();
  const live = useContext(LiveContext);
  if (live) return <LiveDot className="bg-ok" title={t("this subagent is still running")} />;
  const mark = OUTCOME_MARK.unknown;
  return (
    <span className={cn("shrink-0", mark.className)} title={fallbackTitle}>
      {mark.glyph}
    </span>
  );
}

/** Syncs {@link LiveContext} to an expanded, unanswered subagent card's poll interval. */
function SubagentLivePoller({ onLive }: { onLive: (live: boolean) => void }) {
  const live = useContext(LiveContext);
  useEffect(() => {
    onLive(live);
  }, [live, onLive]);
  return null;
}

/**
 * Expandable view of a subagent's own transcript, with how it ended on the head.
 *
 * The mark on the right is the whole point of the card being a card. Before it,
 * a fan-out of eight `Task` calls was eight identical rows whatever had become
 * of them — three finished, one failed, one stopped and three still out looked
 * exactly alike, and the only way to tell was to open each one. The state is
 * derived by [`subagentOutcome`] and *latched*: every source that could say
 * "this finished" goes quiet eventually (the resident drops the task, the
 * notification pages out of the window), and a card that recomputed freely
 * would go from ✓ back to ⊘ for work that is demonstrably over.
 */
export const SubagentTool = memo(function SubagentTool({
  item,
  session,
  result,
  taskStatus,
  residentRunning = false,
  live,
  defaultResultOpen = false,
}: {
  item: TranscriptItem;
  session: SubagentCtx;
  /** The launching call's own result: a real answer, or an async receipt. */
  result?: TranscriptItem;
  /** `taskStatus` from the `⏱` notification that named this call, when in window. */
  taskStatus?: string;
  /** The resident is minding this `tool_use` id right now. */
  residentRunning?: boolean;
  /** Explicit override; when omitted, unanswered foreground cards read {@link LiveContext}. */
  live?: boolean;
  /** Initial disclosure state for the folded receipt line (collapsed by default). */
  defaultResultOpen?: boolean;
}) {
  const { t } = useTranslation();
  const inBubble = useContext(InBubbleContext);
  const [open, setOpen] = useState(false);
  const [openLive, setOpenLive] = useState(false);

  // A ref rather than state: the latch changes nothing about what would be
  // rendered on its own, it only refuses to un-render a verdict already shown,
  // and a `setState` here would be a second render per frame for every card.
  const latch = useRef<AgentOutcome | null>(null);
  latch.current = latchOutcome(
    latch.current,
    subagentOutcome({ result, taskStatus, residentRunning, live: Boolean(live) }),
  );
  const outcome = latch.current;
  const needsLive = live === undefined && !result && !residentRunning && outcome === "unknown";
  const query = useAgentTranscript(
    session,
    item.agent ?? null,
    open,
    outcome === "running" || (needsLive && openLive),
  );
  const data = query.data;
  const mark = outcome === "running" ? null : OUTCOME_MARK[outcome];
  const markTitle =
    outcome === "completed"
      ? t("this subagent finished")
      : outcome === "failed"
        ? t("this subagent failed")
        : outcome === "stopped"
          ? t("this subagent was stopped")
          : t("no result and nothing is minding it any more — how this subagent ended is unknown");

  return (
    <div className={inBubble ? "my-1.5" : "px-4 py-1.5"}>
      <div data-subagent-card="" className="rounded-md bg-raised">
        {open && needsLive && <SubagentLivePoller onLive={setOpenLive} />}
        <button
          type="button"
          onClick={() => setOpen((o) => !o)}
          className={cn(
            "flex w-full cursor-pointer items-center gap-1.5 rounded-md py-1.5 text-left font-mono text-2xs hover:bg-hover",
            inBubble ? "px-2" : "px-3",
          )}
        >
          <CaretRightIcon className={cn("size-3 shrink-0 text-faint transition-transform", open && "rotate-90")} />
          <span className="shrink-0 text-accent">⚡ {t("subagent")}</span>
          <span className="min-w-0 flex-1 truncate text-muted">{data?.description ?? item.text}</span>
          {data && (
            <span className="shrink-0 text-faint">
              {data.agentType ?? ""} · {t("{{n}} items", { n: data.totalItems })}
            </span>
          )}
          {needsLive ? (
            <LiveSubagentMark fallbackTitle={markTitle} />
          ) : mark ? (
            <span className={cn("shrink-0", mark.className)} title={markTitle}>
              {mark.glyph}
            </span>
          ) : (
            <LiveDot className="bg-ok" title={t("this subagent is still running")} />
          )}
        </button>
        <InRaisedSurfaceContext.Provider value={true}>
          {result && <AgentResultLine result={result} defaultOpen={defaultResultOpen} />}
          {open && <AgentTranscriptBody query={query} session={session} />}
        </InRaisedSurfaceContext.Provider>
      </div>
    </div>
  );
});

interface ItemBlockProps {
  item: TranscriptItem;
  /** Present when subagent drill-down applies (claude sessions). */
  subagentSession?: SubagentCtx;
  /** True only for the actively streaming trailing assistant text or thinking row. */
  streaming?: boolean;
}

/**
 * The pairing lookup, done once per row and outside the memo.
 *
 * Everything the transcript renders goes through here, and this is the only
 * component that reads [`PairingContext`]. Keeping the read here — in a function
 * that renders nothing itself — is what lets [`ItemRow`] below skip its whole
 * subtree when the window grows: it receives the one result that answers it
 * instead of a map that is a new object on every frame.
 */
export function ItemBlock(props: ItemBlockProps) {
  const pairing = useContext(PairingContext);
  const running = useContext(RunningTasksContext);
  const runningCalls = useContext(RunningCallsContext);
  const questions = useContext(QuestionsContext);
  const item = props.item;
  // Its call renders it; a second standalone row would repeat the same output.
  if (item.kind === "tool_result" && pairing.consumed.has(item)) return null;
  const id = item.kind === "tool_use" ? (item.toolUseId ?? null) : null;
  const result = id ? pairing.resultFor.get(id) : undefined;
  const asks = id !== null && item.toolName === "AskUserQuestion";
  const question = asks ? questions.byToolUse.get(id) : undefined;
  return (
    <ItemRow
      {...props}
      result={result}
      // Plain values, so a memoized row still bails out on a frame that did not
      // change *its* answer — which is every frame, for every row but the one
      // that just started or finished.
      taskStatus={id ? pairing.taskStatusFor.get(id) : undefined}
      residentRunning={id ? running.has(id) : false}
      callRunning={id ? runningCalls.has(id) : false}
      noticeJoined={pairing.noticeJoined.has(item)}
      // The record itself, held by identity while its list is: only the card
      // whose question moved re-renders when one does.
      question={question}
      questionSession={asks ? questions.session : undefined}
      questionAnswers={asks && questions.answers}
      questionHeld={asks && questions.held}
    />
  );
}

const ThinkingRow = memo(function ThinkingRow({
  item,
  inBubble,
  running = false,
}: {
  item: TranscriptItem;
  inBubble: boolean;
  running?: boolean;
}) {
  const { t } = useTranslation();
  const stepNo = useContext(StepNumberContext);
  const inStepGroup = useContext(InStepGroupContext);
  const inRaisedSurface = useContext(InRaisedSurfaceContext);
  const onRaisedSurface = inStepGroup || inRaisedSurface;
  const fold = useLazyFold(false);
  const rowClass = inStepGroup ? undefined : inBubble ? "py-0.5" : "px-4 py-0.5";
  const summaryClass = inStepGroup
    ? inBubble
      ? "-ml-[23px] block cursor-pointer list-none rounded-sm py-1 pr-2 pl-[24px] [&:hover]:bg-hover [&::-webkit-details-marker]:hidden"
      : "-ml-[27px] block cursor-pointer list-none rounded-sm py-1 pr-2.5 pl-[28px] [&:hover]:bg-hover [&::-webkit-details-marker]:hidden"
    : inBubble
      ? "block cursor-pointer list-none rounded-sm px-2 py-1 [&:hover]:bg-hover [&::-webkit-details-marker]:hidden"
      : "block cursor-pointer list-none rounded-sm px-3 py-1 [&:hover]:bg-hover [&::-webkit-details-marker]:hidden";
  const runningHighlight = running ? (onRaisedSurface ? "bg-hover" : "bg-raised") : false;
  return (
    <details
      ref={fold.ref}
      open={fold.open}
      onToggle={fold.onToggle}
      data-step-row="thinking"
      className={cn(rowClass, "group/thinking")}
    >
      {/* The fold's caret, so a thinking row reads as something that opens
          rather than as a line that ends in an ellipsis. */}
      <summary className={cn(summaryClass, runningHighlight)}>
        <span className="flex min-w-0 flex-nowrap items-center gap-1.5 font-mono text-2xs leading-4 text-faint italic">
          <CaretRightIcon data-row-caret="" className="size-3 shrink-0 not-italic group-open/thinking:rotate-90" />
          {stepNo !== null && (
            <span aria-hidden="true" className="w-4 shrink-0 not-italic tabular-nums text-faint">
              {String(stepNo).padStart(2, "0")}
            </span>
          )}
          <span className="shrink-0 whitespace-nowrap">∴ {t("thinking")}</span>
          <span className="min-w-0 flex-1 truncate not-italic text-faint/70">
            {item.text.slice(0, 90).replace(/\s+/g, " ")}…
          </span>
          {running && (
            <span className="ml-auto flex shrink-0 flex-nowrap items-center gap-1.5 whitespace-nowrap not-italic">
              <LiveDot title={t("still running")} className="bg-ok" />
              <span className="sr-only">{t("still running")}</span>
            </span>
          )}
        </span>
      </summary>
      {fold.open && (
        <div
          className={cn(
            "mt-1 mb-1.5 pr-2.5 text-2xs leading-4 whitespace-pre-wrap text-faint italic",
            inStepGroup ? "ml-px" : inBubble ? "ml-[26px]" : "ml-[30px]",
          )}
        >
          {item.text}
        </div>
      )}
    </details>
  );
});

const ItemRow = memo(function ItemRow({
  item,
  result,
  taskStatus,
  residentRunning,
  callRunning = false,
  noticeJoined,
  question,
  questionSession,
  questionAnswers = false,
  questionHeld = false,
  subagentSession,
  streaming = false,
}: ItemBlockProps & {
  result?: TranscriptItem;
  taskStatus?: string;
  residentRunning?: boolean;
  callRunning?: boolean;
  noticeJoined?: boolean;
  /** The server's record of this `AskUserQuestion`, when it keeps one. */
  question?: SessionQuestion;
  /** The session that question was asked in; stable for the life of the view. */
  questionSession?: SubagentCtx;
  /** Whether this page answers it there, and whether an answer waits for the state to be current. */
  questionAnswers?: boolean;
  questionHeld?: boolean;
}) {
  const { t } = useTranslation();
  const inBubble = useContext(InBubbleContext);
  // Which model wrote this row, and whether anything above it has said so: a
  // bubble's header speaks for its rows, but only about its own model — a
  // subagent ran on whatever model *it* was handed, which the card knows
  // nothing about. Read before the test, not inside it: a hook behind a `||` is
  // a hook the next row skips.
  const bubbleModel = useContext(BubbleModelContext);
  const model = modelOf(item);
  const modelSaidAbove = model === null || model === bubbleModel;
  const rowClass = inBubble ? "py-[3px]" : "px-4 py-1";
  if (item.kind === "tool_use" && item.agent && subagentSession) {
    return (
      <SubagentTool
        item={item}
        session={subagentSession}
        result={result}
        taskStatus={taskStatus}
        residentRunning={residentRunning}
      />
    );
  }
  if (item.kind === "tool_use" && item.toolName === "AskUserQuestion") {
    return <QuestionCard item={item} record={question} session={questionSession} answerable={questionAnswers} held={questionHeld} />;
  }
  if (item.kind === "tool_use" || item.kind === "tool_result") {
    return <ToolLine item={item} result={result} live={callRunning} />;
  }

  if (item.kind === "thinking") {
    return <ThinkingRow item={item} inBubble={inBubble} running={streaming} />;
  }

  // Neither is a message: one is the seam where the context was dropped, the
  // other an instruction to the CLI. Both draw themselves.
  if (item.kind === "compact") return <CompactDivider item={item} />;
  if (item.kind === "command") return <CommandChip item={item} />;

  if (item.role === "system") {
    // A model swap is the one system line nobody may scroll past: every answer
    // after it comes from a different model, and it used to be one grey
    // monospace line among all the other grey monospace lines.
    const fallback = item.kind === "text" ? modelFallbackOf(item.text) : null;
    if (fallback) return <ModelFallbackNotice fallback={fallback} rowClass={rowClass} />;
    // The session's process going into Turbo, or out: not a quiet line.
    if (item.turbo) return <TurboNotice change={item.turbo} rowClass={rowClass} />;
    // Extra MCP servers the session runs without: a tool the user set up is missing.
    if (item.mcpNotice) return <McpNotice notice={item.mcpNotice} rowClass={rowClass} />;
    // Everything else — notifications, interrupts — stays one quiet line.
    return <SystemLine item={item} rowClass={rowClass} joined={noticeJoined} />;
  }

  // The CLI apologising in the model's voice: a rate-limit wall, a "Not logged
  // in", an API error phrased as a turn. Drawn as chrome rather than as speech.
  if (item.synthetic) {
    return (
      <SyntheticNotice
        item={item}
        rowClass={inBubble ? "my-1 rounded-sm px-2.5 py-1.5" : "mx-4 my-1.5 rounded-md border border-border px-3 py-2"}
      />
    );
  }

  const role = ROLE_STYLE[item.role] ?? ROLE_STYLE.system!;

  // Two things arrive on the user side that the person did not type: Droppen's
  // own notices, and another session's message in its envelope. Both keep the
  // user role in the record, and both read as the user speaking until they are
  // drawn for what they are.
  if (item.role === "user" && item.kind === "text") {
    const classified = userTextKind(item.text);
    if (classified.kind === "notice") {
      return <SystemLine item={{ ...item, text: classified.text }} rowClass={rowClass} />;
    }
    // Droppen's own receipt is a system line: no USER head, no chip, the
    // session it is about a link. One an older server wrote in prose is one
    // too, its first line the headline.
    if (classified.kind === "status_receipt") {
      return <PeerReceiptLine receipt={classified.receipt} subject={classified.subject} rowClass={rowClass} />;
    }
    if (classified.kind === "prose_receipt") {
      return (
        <SystemLine
          item={{ ...item, text: classified.body, isError: classified.event === "error" || classified.event === "exit" }}
          rowClass={rowClass}
        />
      );
    }
    // Another session's message: signed by that session, not by the person.
    if (classified.kind === "peer") return <PeerMessageRow item={item} message={classified.message} inBubble={inBubble} />;
  }
  const messageBody = (
    <>
      {/* In a bubble the wrapper already labelled the turn — unless it cannot
          have named this model, which is a subagent's message under a card. */}
      {inBubble ? (
        model &&
        !modelSaidAbove && (
          <div className="mb-0.5 min-w-0 font-mono text-3xs break-words text-muted" title={model}>
            {model}
          </div>
        )
      ) : (
        <MessageHead role={role} model={model} timestamp={item.timestamp} />
      )}
      <Markdown
        text={item.text}
        // Prose keeps the 48em measure; tables and fences are the blocks allowed
        // to use the pane, and pan inside themselves when even that is not enough.
        className={inBubble ? undefined : "max-w-none [&>*:not(div):not(pre)]:max-w-[48em]"}
        lineBreaks={item.role === "user"}
        streaming={streaming}
      />
      {item.images && item.images.length > 0 && (
        <div className="mt-2 flex flex-wrap items-start gap-1.5">
          {item.images.map((p) => (
            <LightboxImage
              key={p}
              source={{ kind: "host", path: p }}
              alt={p}
              frameClassName="max-w-[min(15rem,100%)]"
              thumbClassName="max-h-40 rounded-sm border border-border object-contain"
            />
          ))}
        </div>
      )}
      {item.files && item.files.length > 0 && (
        <div className="mt-2 flex flex-wrap gap-1.5">
          {item.files.map((f) => (
            <FileChip key={f.path} name={f.name} path={f.path} />
          ))}
        </div>
      )}
      {item.truncated && <span data-signal="truncated" className="font-mono text-2xs text-warn-fg"> {t("…[truncated]")}</span>}
    </>
  );

  if (inBubble) {
    return <div className="py-1">{messageBody}</div>;
  }
  if (item.role === "user") {
    return (
      <div className="px-4 py-1.5">
        <div data-message-card="user" className="rounded-md border border-border bg-raised px-3.5 py-2.5">
          {messageBody}
        </div>
      </div>
    );
  }
  return <div className="px-4 py-2.5">{messageBody}</div>;
});

