/*
 * Settings › Scheduled tasks, on a device with `/api/schedules`: what waits
 * for the owner first, then every task in the order the device keeps them
 * (they do not move under a finger as their times go by), then the ones that
 * are over, folded away.
 */
import { CaretRightIcon, ClockIcon, PlusIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useFeedSettings } from "@/app/global-feed";
import { Button } from "@/components/ui/button";
import { List, ListState } from "@/components/ui/list";
import { SETTINGS_GROUP_BOX_CLASS, SettingsHeader, SettingsHint } from "@/features/settings/layout";
import { TaskForm } from "@/features/settings/legacy-schedule-section";
import { SettingsPage } from "@/features/settings/settings-page";
import { cn } from "@/lib/cn";
import { useMachine, useMachineInfo } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { pendingApprovalSchedules, type Schedule, type SchedulesQueryResult, type TranslateFn } from "./approval-model";
import { deviceClockDiff } from "./device-time";
import { usePendingScheduleApproval } from "./pending-approvals";
import { ScheduleRow, UnsupportedScheduleRow } from "./schedule-row";

type LoadedSchedules = Extract<SchedulesQueryResult, { status: "ok" }>;

const NEW = "new";

function isOver(schedule: Schedule): boolean {
  return schedule.state === "completed" || schedule.state === "expired";
}

/** "9h", "30m", "5h 30m": how far apart two clocks are. */
function spanOf(minutes: number, t: TranslateFn): string {
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  if (hours === 0) return t("{{n}} minutes", { n: rest });
  if (rest === 0) return hours === 1 ? t("1 hour") : t("{{n}} hours", { n: hours });
  return t("{{h}} h {{m}} min", { h: hours, m: rest });
}

/** Whose clock the recurring times are read by, and how far it is from this browser's when that is known. */
function DeviceTimeHint({ schedules }: { schedules: readonly Schedule[] }) {
  const { t } = useTranslation();
  const { name } = useMachineInfo();
  const diff = deviceClockDiff(schedules);
  return (
    <SettingsHint data-schedule-clock={diff === null ? "unknown" : String(diff)}>
      {t("Recurring times are {{device}}'s.", { device: name })}
      {diff !== null && diff !== 0 && (
        <>
          {" "}
          {diff > 0
            ? t("Its clock is {{span}} ahead of yours.", { span: spanOf(diff, t) })
            : t("Its clock is {{span}} behind yours.", { span: spanOf(-diff, t) })}
        </>
      )}
    </SettingsHint>
  );
}

function FinishedSchedules({ schedules, row }: { schedules: Schedule[]; row: (schedule: Schedule) => React.ReactNode }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <section data-finished-schedules="" className="flex flex-col gap-2">
      <Button
        variant="ghost"
        aria-expanded={open}
        aria-controls="finished-schedules"
        onClick={() => setOpen(!open)}
        className="justify-start self-start px-1.5 pointer-coarse:h-11"
      >
        <CaretRightIcon aria-hidden="true" className={open ? "rotate-90" : undefined} />
        <span className="first-letter:uppercase">{t("finished tasks")}</span>
        <span className="font-mono text-2xs font-normal tabular-nums text-faint">{schedules.length}</span>
      </Button>
      <div
        id="finished-schedules"
        hidden={!open}
        data-settings-group-box=""
        className={cn(SETTINGS_GROUP_BOX_CLASS)}
      >
        <List label={t("finished tasks")} density="compact">
          {schedules.map(row)}
        </List>
      </div>
    </section>
  );
}

/** The last list the device gave, kept on the page while a refresh of it fails. */
function useLastList(result: SchedulesQueryResult | undefined): LoadedSchedules | null {
  const machine = useMachine();
  const [kept, setKept] = useState<{ machine: MachineKey; list: LoadedSchedules } | null>(null);
  if (result?.status === "ok") {
    if (kept?.list !== result) setKept({ machine, list: result });
    return result;
  }
  // Refused is not a refresh that failed: nothing of it is this reader's to see.
  return result?.status !== "forbidden" && kept?.machine === machine ? kept.list : null;
}

export function SchedulesPage({
  result,
  retrying,
  onRetry,
}: {
  /** Undefined while the device has not answered. */
  result: SchedulesQueryResult | undefined;
  retrying: boolean;
  onRetry: () => void;
}) {
  const { t } = useTranslation();
  const homeDir = useFeedSettings()?.homeDir ?? "";
  // One form at a time: the new task's (`new`), or the task's being edited.
  const [form, setForm] = useState<string | null>(null);
  const list = useLastList(result);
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
      editing={form === schedule.id}
      onEdit={setForm}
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
      <div data-schedules-page={list ? "list" : (failure?.status ?? "loading")} className="flex flex-col gap-6">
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
              list &&
              form !== NEW && (
                <Button
                  // The open form's own button is the page's one primary action.
                  variant={form === null ? "primary" : "secondary"}
                  onClick={() => setForm(NEW)}
                  className="pointer-coarse:h-11"
                >
                  <PlusIcon aria-hidden="true" />
                  {t("new task")}
                </Button>
              )
            }
          />
          {list && <DeviceTimeHint schedules={schedules} />}
        </div>

        {form === NEW && <TaskForm onDone={() => setForm(null)} />}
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
        {finished.length > 0 && <FinishedSchedules schedules={finished} row={row} />}
      </div>
      {approval.dialog}
    </SettingsPage>
  );
}
