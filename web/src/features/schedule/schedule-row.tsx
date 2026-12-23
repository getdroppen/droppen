/*
 * One scheduled task in the list: its name, what comes next and its switch on
 * the first line; when, what and how it last went on the second. The rest —
 * the runs, "run now" beside them, a problem in full — is behind the caret.
 */
import { EnvelopeSimpleIcon, WarningIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { requestConfirm } from "@/components/confirm-dialog";
import { SourceIcon } from "@/components/source-icon";
import { ListRow } from "@/components/ui/list";
import { RowMenu, type RowMenuItem } from "@/components/ui/row-menu";
import { Switch } from "@/components/ui/switch";
import { TaskForm, type TaskDraft } from "@/features/settings/legacy-schedule-section";
import { cn } from "@/lib/cn";
import { shortenHome } from "@/lib/format";
import {
  readSchedule,
  tokenizeUntrustedText,
  type Schedule,
  type SendMessageSchedule,
  type StartSessionSchedule,
  type TranslateFn,
  type UnsupportedSchedule,
} from "./approval-model";
import { UntrustedText } from "./approval-parts";
import { useFirstTurnGoing } from "./first-turn";
import { ScheduleDetails, ToneDot } from "./schedule-runs";
import {
  isPastOneShot,
  nextWords,
  problemText,
  runWords,
  TONE_CLASS,
  TONE_SIGNAL,
  whenText,
  type Words,
} from "./schedule-words";
import { useSessionTitle } from "./session-link";
import { useRefreshSchedules, useRemoveSchedule, useRunSchedule, useToggleSchedule } from "./use-schedule-actions";

/** A name for a plain-text question: the characters nobody can see are spelled out in it too. */
function plainName(name: string): string {
  return tokenizeUntrustedText(name)
    .map((segment) => (segment.kind === "text" ? segment.value : `[${segment.code}]`))
    .join("");
}

/** Ask, then delete: the one action here that cannot be taken back. */
export function useDeleteSchedule(id: string, name: string) {
  const { t } = useTranslation();
  const remove = useRemoveSchedule(id);
  const leaving = useRef(false);
  // The menu it was asked from goes with the row: leave the keyboard somewhere on the page.
  useEffect(
    () => () => {
      if (leaving.current && (document.activeElement === null || document.activeElement === document.body)) {
        document.querySelector<HTMLElement>("[data-schedule-new]")?.focus();
      }
    },
    [],
  );
  const ask = async () => {
    const yes = await requestConfirm(t("Delete this task and its run records? The sessions it started are kept."), {
      title: plainName(name),
      danger: true,
      confirmLabel: t("delete"),
    });
    if (!yes) return;
    leaving.current = true;
    try {
      await remove.mutateAsync();
    } catch {
      leaving.current = false; // Said on the row, which stays.
    }
  };
  const item: RowMenuItem = {
    id: `delete-schedule-${id}`,
    label: t("delete"),
    blocked: null,
    busy: remove.isPending,
    danger: true,
    onSelect: () => void ask(),
  };
  return { item, error: remove.isError ? remove.error.message : null };
}

/** What did not work, under the row it was asked of. */
function RowError({ message }: { message: string }) {
  return (
    <p role="alert" data-signal="failed" className="wrap-anywhere text-xs text-danger">
      {message}
    </p>
  );
}

/**
 * The form of older servers can carry this one: a recurring schedule that
 * starts a session on one of the three CLIs. It saves only what it shows, so
 * an account, a title or a report target set elsewhere stays.
 */
function draftOf(schedule: Schedule): TaskDraft | null {
  const { trigger, action } = schedule;
  if (!("cron" in trigger) || action.kind !== "start_session" || action.source === "acp") return null;
  return {
    id: schedule.id,
    name: schedule.name,
    source: action.source,
    cwd: action.cwd,
    expr: trigger.cron,
    prompt: action.prompt,
    model: action.model ?? null,
    effort: action.effort ?? null,
    permission: action.permission ?? null,
    skipIfBusy: schedule.overlap === "skip",
  };
}

/** The last part of the second line: the most pressing thing to know, else how the last run went. */
function newsOf(
  schedule: StartSessionSchedule | SendMessageSchedule,
  missing: { target: boolean; reportTo: boolean },
  running: boolean,
  t: TranslateFn,
): Words {
  if (schedule.problem) return { text: problemText(schedule.problem, t), tone: "warn" };
  if (missing.target) return { text: t("session not found; it may be archived"), tone: "warn" };
  const last = schedule.lastRun ? runWords(schedule.lastRun, t, { running, short: true }) : null;
  if (missing.reportTo && last?.tone !== "danger") return { text: t("the session it reports to was not found"), tone: "warn" };
  return last ?? { text: t("has not run yet"), tone: "neutral" };
}

function News({ words, className }: { words: Words; className?: string }) {
  return (
    <span
      data-schedule-news=""
      data-signal={TONE_SIGNAL[words.tone]}
      title={words.text}
      className={cn("inline-flex min-w-0 items-center gap-1.5", TONE_CLASS[words.tone], className)}
    >
      <ToneDot tone={words.tone} />
      <span className="truncate">
        <UntrustedText text={words.text} preserveSingleLine />
      </span>
    </span>
  );
}

/** The session shows its first turn over before the run does: ask for the run again then, not at the next refresh. */
function useRefreshOnceOver(id: string, running: boolean) {
  const refresh = useRefreshSchedules();
  const latest = useRef(refresh);
  latest.current = refresh;
  const was = useRef(running);
  useEffect(() => {
    const over = was.current && !running;
    was.current = running;
    if (!over) return;
    // The device writes the end down just after it tells of it.
    const timer = setTimeout(() => void latest.current(id), 1_000);
    return () => clearTimeout(timer);
  }, [id, running]);
}

function KnownScheduleRow({
  schedule,
  homeDir,
  editing,
  onEdit,
}: {
  schedule: StartSessionSchedule | SendMessageSchedule;
  homeDir: string;
  editing: boolean;
  onEdit: (id: string | null) => void;
}) {
  const { t, i18n } = useTranslation();
  const [expanded, setExpanded] = useState(false);
  const toggle = useToggleSchedule(schedule.id);
  const run = useRunSchedule(schedule.id);
  const deletion = useDeleteSchedule(schedule.id, schedule.name);

  const over = schedule.state === "completed" || schedule.state === "expired";
  const action = schedule.action;
  const target = useSessionTitle(action.kind === "send_message" ? action.target : null);
  const reportTo = useSessionTitle(action.kind === "start_session" ? action.reportTo : null);
  // One that is over sends nothing any more: a session it can no longer find is no news.
  const missing = { target: !over && target === null, reportTo: !over && reportTo === null };

  const on = toggle.isPending ? toggle.variables : schedule.state === "active";
  const tooLate = !on && isPastOneShot(schedule);
  const next = nextWords(schedule, t, i18n.language);
  const when = whenText(schedule.trigger, t, i18n.language);
  const running = useFirstTurnGoing(schedule.lastRun);
  useRefreshOnceOver(schedule.id, running);
  const news = newsOf(schedule, missing, running, t);
  const problems = [
    schedule.problem && problemText(schedule.problem, t),
    missing.target
      ? t("The session it sends to is not in the session list; it may be archived. Every run fails until it is back.")
      : null,
    missing.reportTo
      ? t("The session it reports to is not in the session list; it may be archived. Its reports are not delivered until it is back.")
      : null,
  ].filter((problem): problem is string => Boolean(problem));

  const startRun = () => {
    setExpanded(true);
    run.mutate();
  };
  const draft = over ? null : draftOf(schedule);
  const items: RowMenuItem[] = [
    { id: `run-schedule-${schedule.id}`, label: t("run now"), blocked: null, busy: run.isPending, onSelect: startRun },
    ...(draft
      ? [{ id: `edit-schedule-${schedule.id}`, label: t("edit"), blocked: null, onSelect: () => onEdit(schedule.id) }]
      : []),
    deletion.item,
  ];
  const failures = [toggle, run]
    .map((request) => (request.isError ? request.error.message : null))
    .concat(deletion.error)
    .filter((message): message is string => message !== null);
  // Two things that failed for one reason: said once.
  const errors = [...new Set(failures)];

  return (
    <ListRow
      data-schedule={schedule.id}
      data-schedule-state={schedule.state}
      expanded={expanded}
      onExpandedChange={setExpanded}
      detailsLabel={t("runs of {{name}}", { name: plainName(schedule.name) })}
      leading={
        action.kind === "send_message" ? (
          <EnvelopeSimpleIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted" />
        ) : (
          <SourceIcon source={action.source} acpAgent={action.acpAgent} className="size-3.5 shrink-0 text-muted" />
        )
      }
      // Cut short on one line until the row is open.
      title={<UntrustedText text={schedule.name} preserveSingleLine={!expanded} />}
      secondary={
        // Only what is typed somewhere else, a path or an expression, is in the mono the list gives this line.
        <span className="flex min-w-0 items-center gap-1.5 font-sans tabular-nums">
          <span className={cn("max-w-[60%] shrink-0 truncate", when.raw && "font-mono")}>{when.text}</span>
          <span aria-hidden="true">·</span>
          {action.kind === "send_message" ? (
            <span data-schedule-target="" className="min-w-0 truncate" title={target ?? action.target}>
              {t("message to")} <UntrustedText text={target ?? action.target} preserveSingleLine />
            </span>
          ) : (
            <span className="min-w-0 truncate" title={action.cwd}>
              {t("new session")} <UntrustedText text={shortenHome(action.cwd, homeDir)} preserveSingleLine className="font-mono" />
            </span>
          )}
          <span aria-hidden="true" className="hidden @min-[44rem]/list:inline">
            ·
          </span>
          <News words={news} className="hidden max-w-[45%] shrink-0 @min-[44rem]/list:inline-flex" />
        </span>
      }
      status={
        // Capped on a narrow list, so a long reason is cut short instead of
        // pushing the menu beside it onto a line of its own.
        <span className="flex max-w-[calc(100cqi-9rem)] min-w-0 items-center gap-2 @min-[44rem]/list:max-w-none">
          <span
            data-schedule-next=""
            data-signal={TONE_SIGNAL[next.tone]}
            className={cn("shrink-0 whitespace-nowrap", TONE_CLASS[next.tone])}
          >
            {next.text}
          </span>
          {/* On a narrow list the second line has no room left for it. */}
          <News words={news} className="text-2xs @min-[44rem]/list:hidden" />
        </span>
      }
      toggle={
        over ? undefined : (
          <Switch
            on={on}
            blocked={toggle.isPending || tooLate}
            label={
              tooLate
                ? t("its time has passed, so there is nothing to switch on")
                : on
                  ? t("enabled — click to pause")
                  : t("paused — click to enable")
            }
            title={tooLate ? t("its time has passed, so there is nothing to switch on") : undefined}
            labelHidden
            onChange={(enabled) => toggle.mutate(enabled)}
          />
        )
      }
      actions={<RowMenu id={`schedule-${schedule.id}`} items={items} />}
      panel={
        errors.length > 0 || (editing && draft) ? (
          <div className="flex flex-col gap-2">
            {errors.map((message) => (
              <RowError key={message} message={message} />
            ))}
            {editing && draft && <TaskForm initial={draft} framed={false} onDone={() => onEdit(null)} />}
          </div>
        ) : undefined
      }
      details={
        // A closed row asks for no runs.
        <>{expanded && <ScheduleDetails schedule={schedule} problems={problems} homeDir={homeDir} starting={run.isPending} onRun={startRun} />}</>
      }
    />
  );
}

/** One this page, or the device itself, cannot read: named, with why, and nothing to do but delete it. */
function UnreadableScheduleRow({
  id,
  name,
  reason,
  said,
}: {
  id: string;
  name: string;
  reason: string;
  /** The device's own sentence for it, in English. */
  said?: string;
}) {
  const { t } = useTranslation();
  const deletion = useDeleteSchedule(id, name);
  return (
    <ListRow
      data-schedule={id}
      data-schedule-unreadable=""
      leading={<WarningIcon aria-hidden="true" className="size-3.5 shrink-0 text-warn-fg" />}
      main={
        <div className="flex min-w-0 flex-col gap-0.5">
          <div className="min-w-0 truncate text-ui text-fg">
            {name ? <UntrustedText text={name} preserveSingleLine /> : t("unnamed task")}
          </div>
          <p data-signal="warn" title={said} className="wrap-anywhere text-xs text-warn-fg">
            <UntrustedText text={reason} />
          </p>
        </div>
      }
      pinActions
      actions={<RowMenu id={`schedule-${id}`} items={[deletion.item]} />}
      panel={deletion.error ? <RowError message={deletion.error} /> : undefined}
    />
  );
}

/** What the device says of a schedule only a newer version of it can read. */
export function UnsupportedScheduleRow({ schedule }: { schedule: UnsupportedSchedule }) {
  const { t } = useTranslation();
  const unknown = (schedule.unknown ?? []).join(", ");
  return (
    <UnreadableScheduleRow
      id={schedule.id}
      name={schedule.name}
      reason={
        unknown
          ? t("This device's version does not know what it uses ({{unknown}}), so it does not run. Update the device, or delete it.", { unknown })
          : schedule.reason
      }
      said={schedule.reason}
    />
  );
}

export function ScheduleRow(props: {
  schedule: Schedule;
  homeDir: string;
  editing: boolean;
  onEdit: (id: string | null) => void;
}) {
  const { t } = useTranslation();
  const known = readSchedule(props.schedule);
  if (!known) {
    return (
      <UnreadableScheduleRow
        id={props.schedule.id}
        name={props.schedule.name}
        reason={t("This page cannot read it. Reload, or update the app.")}
      />
    );
  }
  return <KnownScheduleRow {...props} schedule={known} />;
}
