/*
 * Settings › Scheduled tasks, on a device with `/api/schedules`: what waits
 * for the owner first, then every task in the order the device keeps them
 * (they do not move under a finger as their times go by), then the ones that
 * are over, folded away.
 */
import { CaretRightIcon, ClockIcon, PlusIcon } from "@phosphor-icons/react";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useFeedSettings } from "@/app/global-feed";
import { Button } from "@/components/ui/button";
import { List, ListState } from "@/components/ui/list";
import { SETTINGS_GROUP_BOX_CLASS, SettingsHeader, SettingsHint } from "@/features/settings/layout";
import { SettingsPage } from "@/features/settings/settings-page";
import { useMachineInfo } from "@/lib/machines/context";
import { LOCAL } from "@/lib/machines/key";
import { pendingApprovalSchedules, plainName, type Schedule, type SchedulesQueryResult } from "./approval-model";
import { deviceClockDiff } from "./device-time";
import { Panel } from "./editor/save-notices";
import { useOpenEditor } from "./editor/use-open-editor";
import { usePendingScheduleApproval } from "./pending-approvals";
import { ScheduleRow, UnsupportedScheduleRow } from "./schedule-row";
import { formatSpan } from "./schedule-words";
import { useStillOn } from "./still-on";
import { useToggleSchedule } from "./use-schedule-actions";

type LoadedSchedules = Extract<SchedulesQueryResult, { status: "ok" }>;

function isOver(schedule: Schedule): boolean {
  return schedule.state === "completed" || schedule.state === "expired";
}

/**
 * Whose clock the recurring times are read by, and how far it is from this
 * browser's when that is known. Every other time on the page is this
 * browser's, which is only worth saying where the two may differ.
 */
function DeviceTimeHint({ schedules }: { schedules: readonly Schedule[] }) {
  const { t } = useTranslation();
  const { key, name } = useMachineInfo();
  const diff = deviceClockDiff(schedules);
  const sentences = [
    key === LOCAL ? t("Recurring times are this device's.") : t("Recurring times are {{device}}'s.", { device: name }),
  ];
  if (diff) {
    const span = formatSpan(Math.abs(diff) * 60_000, t);
    sentences.push(diff > 0 ? t("Its clock is {{span}} ahead of yours.", { span }) : t("Its clock is {{span}} behind yours.", { span }));
  }
  if (schedules.length > 0 && diff !== 0) sentences.push(t("One-time tasks, next runs and run records are in your time."));
  return (
    <SettingsHint data-schedule-clock={diff === null ? "unknown" : String(diff)}>
      {/* A Chinese or Japanese full stop has its own space. */}
      {sentences.join(" ").replaceAll("。 ", "。")}
    </SettingsHint>
  );
}

/** Where the list was when it was left for the form: how far down, and what was open. */
export interface ListPlace {
  top: number;
  rows: ReadonlySet<string>;
  finished: boolean;
}

function FinishedSchedules({
  schedules,
  row,
  open,
  setOpen,
}: {
  schedules: Schedule[];
  row: (schedule: Schedule) => React.ReactNode;
  open: boolean;
  setOpen: (open: boolean) => void;
}) {
  const { t } = useTranslation();
  const listId = useId();
  return (
    <section data-finished-schedules="" className="flex flex-col gap-2">
      <Button
        variant="ghost"
        aria-expanded={open}
        aria-controls={listId}
        onClick={() => setOpen(!open)}
        className="justify-start self-start px-1.5 pointer-coarse:h-11"
      >
        <CaretRightIcon aria-hidden="true" className={open ? "rotate-90" : undefined} />
        <span className="first-letter:uppercase">{t("finished tasks")}</span>
        <span className="font-mono text-2xs font-normal tabular-nums text-faint">{schedules.length}</span>
      </Button>
      <div id={listId} hidden={!open} data-settings-group-box="" className={SETTINGS_GROUP_BOX_CLASS}>
        <List label={t("finished tasks")} density="compact">
          {schedules.map(row)}
        </List>
      </div>
    </section>
  );
}

/** The last list the device gave, kept on the page while a refresh of it fails. */
function useLastList(result: SchedulesQueryResult | undefined): LoadedSchedules | null {
  const [kept, setKept] = useState<LoadedSchedules | null>(null);
  // Refused is not a refresh that failed: nothing of it is this reader's to
  // see any more, nor once a later refresh fails for another reason.
  const list = result?.status === "ok" ? result : result?.status === "forbidden" ? null : kept;
  if (list !== kept) setKept(list);
  return list;
}

/** A task that was to go off for the new one in its place, and did not: the form that said so may have been left. */
function StillOnNotice({ schedules }: { schedules: readonly Schedule[] }) {
  const { t } = useTranslation();
  const still = useStillOn(schedules);
  const toggle = useToggleSchedule(still?.old.id ?? "");
  const notice = useRef<HTMLDivElement>(null);
  const oldId = still?.old.id;
  // The list opens where it was left, and this is at its top.
  useEffect(() => {
    const area = oldId === undefined ? null : notice.current?.closest("[data-settings-page]");
    if (area) area.scrollTop = 0;
  }, [oldId]);
  if (!still) return null;
  return (
    <div ref={notice}>
      <Panel
        tone="failed"
        title={t("“{{name}}” could not be switched off, so it is on beside the new task in its place. {{reason}}", {
          name: plainName(still.old.name),
          reason: toggle.error?.message ?? still.reason,
        })}
        actions={
          <Button variant="secondary" disabled={toggle.isPending} onClick={() => toggle.mutate(false)} className="pointer-coarse:h-11">
            {t("switch the old one off again")}
          </Button>
        }
      />
    </div>
  );
}

/** Start the page's scroll area at `top`, and say how far down it is as the page goes. */
function useListPlace(top: number, onLeft: (top: number) => void) {
  const page = useRef<HTMLDivElement>(null);
  const left = useRef(onLeft);
  useLayoutEffect(() => {
    left.current = onLeft;
  });
  const [start] = useState(top);
  useLayoutEffect(() => {
    const area = page.current?.closest("[data-settings-page]");
    if (!area) return;
    if (start > 0) area.scrollTop = start;
    return () => left.current(area.scrollTop);
  }, [start]);
  return page;
}

export function SchedulesPage({
  result,
  retrying,
  onRetry,
  initialPlace,
  onLeft,
}: {
  /** Undefined while the device has not answered. */
  result: SchedulesQueryResult | undefined;
  retrying: boolean;
  onRetry: () => void;
  /** Where to take it up again; null to start at the top. */
  initialPlace: ListPlace | null;
  /** The page goes, with where it was. */
  onLeft: (place: ListPlace) => void;
}) {
  const { t } = useTranslation();
  const homeDir = useFeedSettings()?.homeDir ?? "";
  const openEditor = useOpenEditor();
  const list = useLastList(result);
  const [open, setOpen] = useState<ReadonlySet<string>>(() => initialPlace?.rows ?? new Set());
  const [finishedOpen, setFinishedOpen] = useState(initialPlace?.finished ?? false);
  const page = useListPlace(initialPlace?.top ?? 0, (top) => onLeft({ top, rows: open, finished: finishedOpen }));
  const failure = result && result.status !== "ok" && result.status !== "unsupported" ? result : null;

  const schedules = list?.schedules ?? [];
  const approval = usePendingScheduleApproval(pendingApprovalSchedules(schedules));
  const current = schedules.filter((schedule) => schedule.state !== "needs_approval" && !isOver(schedule));
  const finished = schedules.filter(isOver);
  const unsupported = list?.unsupported ?? [];
  const count = schedules.length + unsupported.length;

  const row = (schedule: Schedule) => (
    <ScheduleRow
      key={schedule.id}
      schedule={schedule}
      homeDir={homeDir}
      expanded={open.has(schedule.id)}
      onExpandedChange={(expanded) =>
        setOpen((rows) => new Set(expanded ? [...rows, schedule.id] : [...rows].filter((id) => id !== schedule.id)))
      }
    />
  );
  const failed = failure && (
    <ListState
      kind="error"
      action={
        failure.status === "forbidden" ? undefined : (
          <Button variant="secondary" size="sm" disabled={retrying} onClick={onRetry} className="pointer-coarse:h-11">
            {t("retry")}
          </Button>
        )
      }
    >
      {failure.message}
    </ListState>
  );

  return (
    <SettingsPage>
      <div ref={page} data-schedules-page={list ? "list" : (failure?.status ?? "loading")} className="flex flex-col gap-6">
        <div className="flex flex-col gap-1.5">
          <SettingsHeader
            pinActionOnMobile
            icon={<ClockIcon aria-hidden="true" className="size-4 shrink-0 text-fg" />}
            title={
              <>
                {t("scheduled tasks")}
                {count > 0 && (
                  <span data-schedule-count="" className="ml-2.5 font-mono text-2xs font-normal text-faint tabular-nums">
                    {count}
                  </span>
                )}
              </>
            }
            actions={
              list && (
                <Button variant="primary" data-schedule-new="" onClick={() => openEditor({ kind: "new" })} className="pointer-coarse:h-11">
                  <PlusIcon aria-hidden="true" />
                  {t("new task")}
                </Button>
              )
            }
          />
          {list && <DeviceTimeHint schedules={schedules} />}
        </div>

        <StillOnNotice schedules={schedules} />
        {approval.topSection}

        {list && failure && (
          <div data-schedules-stale="" data-settings-group-box="" className={SETTINGS_GROUP_BOX_CLASS}>
            {failed}
          </div>
        )}
        {(!list || current.length + unsupported.length > 0 || count === 0) && (
          <div data-settings-group-box="" className={SETTINGS_GROUP_BOX_CLASS}>
            <List
              data-schedules-list=""
              label={t("scheduled tasks")}
              density="compact"
              state={
                !list ? (
                  (failed ?? <ListState kind="loading">{t("loading…")}</ListState>)
                ) : count === 0 ? (
                  <ListState kind="empty">{t("no scheduled tasks yet")}</ListState>
                ) : null
              }
            >
              {current.map(row)}
              {unsupported.map((schedule) => (
                <UnsupportedScheduleRow key={schedule.id} schedule={schedule} />
              ))}
            </List>
          </div>
        )}
        {finished.length > 0 && <FinishedSchedules schedules={finished} row={row} open={finishedOpen} setOpen={setFinishedOpen} />}
      </div>
      {approval.dialog}
    </SettingsPage>
  );
}
