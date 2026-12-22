/*
 * Top "Needs your approval" section for Settings › Scheduled Tasks, plus the
 * hook wiring `ScheduleSection` to the pending list and confirmation dialog.
 */
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { useFeedSettings } from "@/app/global-feed";
import { SourceIcon } from "@/components/source-icon";
import { Button } from "@/components/ui/button";
import { List, ListRow, ListState } from "@/components/ui/list";
import {
  SETTINGS_GROUP_BOX_CLASS,
  SettingsColumn,
  SettingsHeading,
  SettingsNote,
} from "@/features/settings/layout";
import { shortenHome } from "@/lib/format";
import { useMachine } from "@/lib/machines/context";
import {
  asStartSessionSchedule,
  formatApprovalOutcome,
  formatTriggerSummary,
  pendingApprovalSchedules,
  useSchedules,
  type Schedule,
  type ScheduleApproved,
  type SchedulesQueryResult,
  type StartSessionSchedule,
} from "./approval-model";
import { ScheduleApprovalDialog } from "./approval-dialog";
import { AskedByRef, PermissionDisplay, UntrustedText } from "./approval-parts";

export { ScheduleApprovalDialog } from "./approval-dialog";
export { UntrustedText } from "./approval-parts";

function UnsupportedPendingScheduleRow({ schedule }: { schedule: Schedule }) {
  const { t } = useTranslation();
  return (
    <ListRow
      data-pending-schedule={schedule.id}
      data-unsupported-action=""
      main={
        <div className="flex min-w-0 flex-col gap-0.5">
          <div className="min-w-0 truncate text-ui font-medium text-fg">
            <UntrustedText text={schedule.name} preserveSingleLine />
          </div>
          <SettingsNote as="p" mono={false} tone="warn" className="text-xs leading-5">
            {t("This version of the web app cannot read this schedule yet; update before approving.")}
          </SettingsNote>
        </div>
      }
    />
  );
}

function KnownPendingScheduleRow({
  schedule,
  homeDir,
  onReview,
}: {
  schedule: StartSessionSchedule;
  homeDir: string;
  onReview: (schedule: StartSessionSchedule) => void;
}) {
  const { t, i18n } = useTranslation();
  const askedBy = schedule.approval?.askedBy ?? schedule.createdBy;
  const triggerText = formatTriggerSummary(schedule.trigger, t, i18n.language);
  const shortCwd = shortenHome(schedule.action.cwd, homeDir);

  return (
    <ListRow
      data-pending-schedule={schedule.id}
      leading={
        <SourceIcon
          source={schedule.action.source}
          acpAgent={schedule.action.acpAgent}
          className="size-3.5 shrink-0 text-muted"
        />
      }
      main={
        <div className="flex min-w-0 flex-col gap-0.5">
          <div className="flex min-w-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => onReview(schedule)}
              className="min-w-0 max-w-full truncate text-left text-ui font-medium text-fg hover:underline"
            >
              <UntrustedText text={schedule.name} preserveSingleLine />
            </button>
          </div>
          <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 text-2xs text-muted">
            <PermissionDisplay schedule={schedule} compact />
            {askedBy && (
              <span className="min-w-0 max-w-full truncate">
                {t("asked by")}{" "}
                <AskedByRef askedBy={askedBy} />
              </span>
            )}
          </div>
          <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-2xs text-muted">
            <span className="shrink-0">{triggerText}</span>
            <span className="min-w-0 max-w-full truncate text-faint" title={schedule.action.cwd}>
              <UntrustedText text={shortCwd} preserveSingleLine />
            </span>
          </div>
        </div>
      }
      actions={
        <Button
          variant="secondary"
          onClick={() => onReview(schedule)}
          className="pointer-coarse:h-11"
        >
          {t("review")}
        </Button>
      }
    />
  );
}

function PendingScheduleRow({
  schedule,
  homeDir,
  onReview,
}: {
  schedule: Schedule;
  homeDir: string;
  onReview: (schedule: Schedule) => void;
}) {
  const known = asStartSessionSchedule(schedule);
  if (!known) {
    return <UnsupportedPendingScheduleRow schedule={schedule} />;
  }
  return <KnownPendingScheduleRow schedule={known} homeDir={homeDir} onReview={onReview} />;
}

/**
 * Top section of the Scheduled Tasks settings page showing schedules that a
 * session created or modified with dangerous or unrecognized permissions.
 *
 * Hidden completely when there are no pending schedules or when talking to an
 * older server without `/api/schedules` (404).
 */
export function PendingScheduleApprovals({
  result,
  isPending,
  onRetry,
  onReview,
  lastOutcome,
  onDismissOutcome,
}: {
  result: SchedulesQueryResult | undefined;
  isPending: boolean;
  onRetry: () => void;
  onReview: (schedule: Schedule) => void;
  lastOutcome: ScheduleApproved | null;
  onDismissOutcome: () => void;
}) {
  const { t, i18n } = useTranslation();
  const settings = useFeedSettings();
  const homeDir = settings?.homeDir ?? "";

  const outcomeBanner = lastOutcome ? (
    <SettingsColumn>
      <div
        role="status"
        data-approval-outcome={lastOutcome.run}
        className="flex flex-col items-start gap-1 rounded-md border border-border bg-card px-3 py-2"
      >
        <div className="flex w-full min-w-0 flex-wrap items-baseline gap-x-1.5 gap-y-0.5 text-xs leading-5">
          <span
            data-approval-outcome-name=""
            title={lastOutcome.schedule.name}
            className="min-w-0 max-w-full truncate font-medium text-fg"
          >
            <UntrustedText text={lastOutcome.schedule.name} preserveSingleLine />
          </span>
          <SettingsNote as="span" mono={false} tone="ok" className="text-xs leading-5">
            {formatApprovalOutcome(lastOutcome, t, i18n.language)}
          </SettingsNote>
        </div>
        <Button variant="ghost" size="sm" onClick={onDismissOutcome} className="h-auto px-0 py-0.5 text-xs">
          {t("dismiss")}
        </Button>
      </div>
    </SettingsColumn>
  ) : null;

  if (isPending || !result || result.status === "unsupported") {
    return outcomeBanner;
  }

  if (result.status === "forbidden" || result.status === "offline" || result.status === "error") {
    return (
      <>
        {outcomeBanner}
        <section data-pending-schedule-approvals={result.status} className="flex flex-col">
          <SettingsHeading>{t("needs your approval")}</SettingsHeading>
          <div data-settings-group-box="" className={SETTINGS_GROUP_BOX_CLASS}>
            <ListState
              kind="error"
              action={
                result.status !== "forbidden" ? (
                  <Button variant="secondary" size="sm" onClick={onRetry}>
                    {t("retry")}
                  </Button>
                ) : undefined
              }
            >
              {result.message}
            </ListState>
          </div>
        </section>
      </>
    );
  }

  const pending = pendingApprovalSchedules(result.schedules);
  if (pending.length === 0) {
    return outcomeBanner;
  }

  return (
    <>
      {outcomeBanner}
      <section data-pending-schedule-approvals="list" className="flex flex-col">
        <SettingsHeading className="flex items-center gap-2">
          <span className="first-letter:uppercase">{t("needs your approval")}</span>
          <span className="font-mono text-2xs font-normal tabular-nums text-faint">
            {pending.length}
          </span>
        </SettingsHeading>
        <div data-settings-group-box="" className={SETTINGS_GROUP_BOX_CLASS}>
          <List
            data-pending-schedules-list=""
            label={t("needs your approval")}
            density="compact"
          >
            {pending.map((schedule) => (
              <PendingScheduleRow
                key={schedule.id}
                schedule={schedule}
                homeDir={homeDir}
                onReview={onReview}
              />
            ))}
          </List>
        </div>
      </section>
    </>
  );
}

/** Shared state wiring `ScheduleSection` to the pending approval list and dialog. */
export function usePendingScheduleApproval() {
  const machine = useMachine();
  const [reviewing, setReviewing] = useState<Schedule | null>(null);
  const [lastOutcome, setLastOutcome] = useState<ScheduleApproved | null>(null);

  useEffect(() => {
    setReviewing(null);
    setLastOutcome(null);
  }, [machine]);

  const query = useSchedules();
  const pendingById = useMemo(() => {
    const map = new Map<string, Schedule>();
    if (query.data?.status === "ok") {
      for (const item of pendingApprovalSchedules(query.data.schedules)) {
        map.set(item.id, item);
      }
    }
    return map;
  }, [query.data]);

  const openReview = (schedule: Schedule) => {
    setLastOutcome(null);
    setReviewing(schedule);
  };

  const closeIfSame = (id?: string) => {
    setReviewing((current) => (!id || current?.id === id ? null : current));
  };

  return {
    pendingById,
    schedulesPending: query.isPending,
    openReview,
    topSection: (
      <PendingScheduleApprovals
        result={query.data}
        isPending={query.isPending}
        onRetry={() => void query.refetch()}
        onReview={openReview}
        lastOutcome={lastOutcome}
        onDismissOutcome={() => setLastOutcome(null)}
      />
    ),
    dialog: (
      <ScheduleApprovalDialog
        schedule={reviewing}
        onClose={closeIfSame}
        onApproved={(result) => setLastOutcome(result)}
        onDeleted={() => setLastOutcome(null)}
      />
    ),
  };
}
