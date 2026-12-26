/*
 * What a row of the scheduled tasks list opens onto: anything wrong with the
 * task in full, when it stops, and its runs, newest first, each with a way
 * into the session it started or sent its message to.
 */
import { useInfiniteQuery } from "@tanstack/react-query";
import { CircleNotchIcon, PlayIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { MachineLink } from "@/app/machine-route";
import { Button } from "@/components/ui/button";
import { ListState } from "@/components/ui/list";
import { cn } from "@/lib/cn";
import { formatExactTime, shortenHome } from "@/lib/format";
import { failureParts, runsInAutoMode } from "@/features/sessions/auto-mode-failure";
import { useApi, useMachine } from "@/lib/machines/context";
import {
  classifyScheduleFailure,
  formatEndCondition,
  parseScheduleSessionRef,
  type SendMessageSchedule,
  type StartSessionSchedule,
} from "./approval-model";
import { AskedByRef, UntrustedText } from "./approval-parts";
import { useOpenEditor } from "./editor/use-open-editor";
import { useFirstTurnGoing } from "./first-turn";
import {
  formatDayTime,
  runNotes,
  runWarnings,
  runWords,
  TONE_CLASS,
  TONE_SIGNAL,
  type ScheduleRun,
  type Words,
} from "./schedule-words";
import { scheduleRunsKey } from "./use-schedule-actions";

/** Runs asked for at a time; fewer on a phone, where ten of them are two screens. */
const PAGE = 10;
const PHONE_PAGE = 5;

/** The dot before a result: its tone, for the eye that skims. The words beside it say the same. */
export function ToneDot({ tone }: { tone: Words["tone"] }) {
  return (
    <span
      aria-hidden="true"
      data-shape=""
      data-signal={TONE_SIGNAL[tone]}
      className={cn(
        "inline-block size-1.5 shrink-0 rounded-full bg-current",
        tone === "neutral" ? "text-faint" : TONE_CLASS[tone],
      )}
    />
  );
}

function useScheduleRuns(id: string, page: number) {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  return useInfiniteQuery({
    queryKey: scheduleRunsKey(machine, id, page),
    initialPageParam: undefined as string | undefined,
    queryFn: async ({ pageParam }): Promise<ScheduleRun[]> => {
      let res;
      try {
        res = await api.GET("/api/schedules/{id}/runs", {
          params: { path: { id }, query: { limit: page, ...(pageParam ? { before: pageParam } : {}) } },
        });
      } catch (thrown) {
        throw new Error(classifyScheduleFailure(null, null, t, thrown, "list").message);
      }
      if (!res.data) throw new Error(classifyScheduleFailure(res.response.status, res.error, t, undefined, "list").message);
      return res.data.runs.filter((run) => run !== null);
    },
    // A short page is the last one; a full one may have more before it.
    getNextPageParam: (last) => (last.length < page ? undefined : last[last.length - 1]?.firedAt),
    refetchInterval: 30_000,
  });
}

/** What to change so that the next run does not go the same way, beside the last one that did. */
function OtherModeHint({ scheduleId }: { scheduleId: string }) {
  const { t } = useTranslation();
  const openEditor = useOpenEditor();
  return (
    <div data-run-hint="" className="flex flex-wrap items-center gap-x-3 gap-y-1.5 py-1 pl-3 text-2xs text-fg">
      <span className="min-w-0 flex-1 basis-60">
        {t("Change the permission under the task's prompt to acceptEdits. Runs then edit files without asking, but stop and wait when a command needs your approval, so they may not finish while you are away.")}
      </span>
      <Button
        variant="secondary"
        size="sm"
        className="pointer-coarse:h-11"
        onClick={() => openEditor({ kind: "edit", id: scheduleId })}
      >
        {t("edit task")}
      </Button>
    </div>
  );
}

function RunRow({ run, sends, hint }: { run: ScheduleRun; sends: boolean; hint: boolean }) {
  const { t, i18n } = useTranslation();
  const running = useFirstTurnGoing(run);
  const words = runWords(run, t, { running });
  const notes = runNotes(run, t);
  const session = parseScheduleSessionRef(run.sessionRef);
  return (
    <li
      data-schedule-run={run.runId}
      data-run-status={run.status}
      className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-0.5 border-border py-2 not-first:border-t @min-[36rem]/runs:grid-cols-[7.5rem_minmax(0,1fr)_auto] @min-[36rem]/runs:items-baseline"
    >
      <time
        dateTime={run.firedAt}
        title={formatExactTime(run.firedAt)}
        className="text-2xs tabular-nums text-muted"
      >
        {formatDayTime(run.firedAt, i18n.language)}
      </time>
      <div className="col-span-2 row-start-2 flex min-w-0 flex-col gap-0.5 @min-[36rem]/runs:col-span-1 @min-[36rem]/runs:col-start-2 @min-[36rem]/runs:row-start-1">
        <div className="flex min-w-0 items-baseline gap-1.5">
          <span className="flex h-3 shrink-0 items-center">
            <ToneDot tone={words.tone} />
          </span>
          <span data-signal={TONE_SIGNAL[words.tone]} className={cn("min-w-0", words.tone === "danger" ? "text-danger" : "text-fg")}>
            <UntrustedText text={words.text} />
          </span>
        </div>
        {notes.length > 0 && <div className="pl-3 text-2xs text-muted">{notes.join(" · ")}</div>}
        {runWarnings(run, t).map((warning) => (
          <div
            key={warning.text}
            data-signal={TONE_SIGNAL[warning.tone]}
            className={cn("pl-3 text-2xs", TONE_CLASS[warning.tone])}
          >
            <UntrustedText text={warning.text} />
          </div>
        ))}
        {hint && <OtherModeHint scheduleId={run.scheduleId} />}
      </div>
      {session && (
        <MachineLink
          to="/sessions/$source/$id"
          params={{ source: session.source, id: session.id }}
          // 44px to the finger, one line to the eye.
          className="col-start-2 row-start-1 inline-flex items-center text-xs text-fg underline decoration-border-strong underline-offset-2 hover:decoration-fg pointer-coarse:-my-3.5 pointer-coarse:min-h-11 @min-[36rem]/runs:col-start-3"
        >
          {sends ? t("open target session") : t("open session")}
        </MachineLink>
      )}
    </li>
  );
}

function RunList({ schedule }: { schedule: StartSessionSchedule | SendMessageSchedule }) {
  const { t } = useTranslation();
  // Settled when the row opens: turning the phone must not start the list over.
  const phone = useMediaQuery("(max-width: 767px)");
  const [page] = useState(phone ? PHONE_PAGE : PAGE);
  const query = useScheduleRuns(schedule.id, page);
  const sends = schedule.action.kind === "send_message";

  if (query.isPending) return <ListState kind="loading">{t("loading…")}</ListState>;
  if (query.isError && !query.data) {
    return (
      <ListState
        kind="error"
        action={
          <Button variant="secondary" size="sm" className="pointer-coarse:h-11" onClick={() => void query.refetch()}>
            {t("retry")}
          </Button>
        }
      >
        {query.error.message}
      </ListState>
    );
  }
  // Runs that came in between two pages push the older page down: one seen twice is one run.
  const runs = [...new Map((query.data?.pages.flat() ?? []).map((run) => [run.runId, run])).values()];
  if (runs.length === 0) return <ListState kind="empty">{t("has not run yet")}</ListState>;
  // One still going says nothing yet; a task changed since is as it should be.
  const last = runs.find((run) => run.outcome !== null);
  const hinted = last && failureParts(last.error).unchecked && runsInAutoMode(schedule) ? last.runId : null;
  return (
    <>
      <ul aria-label={t("recent runs")}>
        {runs.map((run) => (
          <RunRow key={run.runId} run={run} sends={sends} hint={run.runId === hinted} />
        ))}
      </ul>
      {query.isError && (
        <p role="alert" data-signal="failed" className="py-1 text-danger">
          {query.error.message}
        </p>
      )}
      {query.hasNextPage && (
        <Button
          variant="ghost"
          size="sm"
          disabled={query.isFetchingNextPage}
          onClick={() => void query.fetchNextPage()}
          className="-ml-2 self-start pointer-coarse:h-11"
        >
          {query.isFetchingNextPage && <CircleNotchIcon className="animate-spin" />}
          {t("show earlier runs")}
        </Button>
      )}
    </>
  );
}

export function ScheduleDetails({
  schedule,
  problems,
  homeDir,
  starting,
  onRun,
}: {
  schedule: StartSessionSchedule | SendMessageSchedule;
  /** What is wrong with the task itself, in full; the row has room for a word of it. */
  problems: string[];
  homeDir: string;
  /** A run by hand is being asked for. */
  starting: boolean;
  onRun: () => void;
}) {
  const { t, i18n } = useTranslation();
  const createdBy = parseScheduleSessionRef(schedule.createdBy) ? schedule.createdBy : null;
  const ends = !("at" in schedule.trigger) && (schedule.expiresAt || schedule.maxRuns != null);
  return (
    <div data-schedule-details={schedule.id} className="@container/runs flex flex-col gap-1">
      {problems.map((problem) => (
        <p key={problem} data-signal="warn" className="text-warn-fg">
          <UntrustedText text={problem} />
        </p>
      ))}
      <p className="flex flex-wrap gap-x-3 text-muted">
        {/* In full here: the row cuts it to what fits. */}
        {schedule.action.kind === "start_session" ? (
          <span>
            {t("new session")} <UntrustedText text={shortenHome(schedule.action.cwd, homeDir)} className="font-mono" />
          </span>
        ) : (
          <span>
            {t("message to")} <AskedByRef askedBy={schedule.action.target} wrap />
          </span>
        )}
        {ends && <span>{formatEndCondition(schedule, t, i18n.language)}</span>}
        {createdBy && (
          <span>
            <Trans i18nKey="created by <by/>" components={{ by: <AskedByRef askedBy={createdBy} wrap /> }} />
          </span>
        )}
      </p>
      <div className="flex min-h-7 items-center justify-between gap-3">
        <span className="font-medium text-fg first-letter:uppercase">{t("recent runs")}</span>
        <Button variant="secondary" disabled={starting} onClick={onRun} data-schedule-run-now="" className="pointer-coarse:h-11">
          {starting ? <CircleNotchIcon className="animate-spin" /> : <PlayIcon aria-hidden="true" />}
          {starting ? t("starting…") : t("run now")}
        </Button>
      </div>
      <RunList schedule={schedule} />
    </div>
  );
}
