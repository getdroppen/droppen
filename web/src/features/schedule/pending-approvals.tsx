/*
 * Pending approval list and confirmation dialog for schedules created or edited
 * by sessions with dangerous or unrecognized permission modes.
 */
import { useQueryClient } from "@tanstack/react-query";
import { CircleNotchIcon, WarningIcon } from "@phosphor-icons/react";
import { useEffect, useMemo, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useFeedSessions, useFeedSettings } from "@/app/global-feed";
import { MachineLink } from "@/app/machine-route";
import { SourceIcon } from "@/components/source-icon";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription } from "@/components/ui/dialog";
import { List, ListRow, ListState } from "@/components/ui/list";
import { useAccounts } from "@/features/accounts/use-accounts";
import { shortSessionRef } from "@/features/sessions/cross-session";
import {
  SETTINGS_GROUP_BOX_CLASS,
  SettingsColumn,
  SettingsHeading,
  SettingsNote,
} from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { shortenHome } from "@/lib/format";
import { useApi, useMachine, useMachineInfo } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import {
  asStartSessionSchedule,
  classifyPermission,
  classifyScheduleFailure,
  countPromptStats,
  diffSchedules,
  formatApprovalOutcome,
  formatChangedReasons,
  formatDiffField,
  formatEndCondition,
  formatScheduleDateTime,
  formatTriggerSummary,
  parseScheduleSessionRef,
  pendingApprovalSchedules,
  schedulesKey,
  sourceDisplayName,
  tokenizeUntrustedText,
  useSchedules,
  type Schedule,
  type ScheduleApproved,
  type ScheduleDiffField,
  type SchedulesQueryResult,
  type StartSessionSchedule,
} from "./approval-model";

/**
 * Plain-text renderer for session-supplied values:
 * - No Markdown, HTML, or auto-linking.
 * - Wrapped in `<bdi>` for BiDi isolation.
 * - Invisible, zero-width, BiDi override, and control characters render as
 *   explicit `U+XXXX` tokens so hidden text cannot disguise a schedule.
 */
export function UntrustedText({
  text,
  multiline = false,
  className,
}: {
  text: string;
  multiline?: boolean;
  className?: string;
}) {
  const segments = tokenizeUntrustedText(text, { multiline });
  return (
    <bdi dir="auto" className={className}>
      {segments.map((segment, index) =>
        segment.kind === "text" ? (
          <span key={index}>{segment.value}</span>
        ) : (
          <span
            key={index}
            data-invisible-char={segment.code}
            className="mx-0.5 inline-block rounded-xs border border-border-strong bg-raised px-1 font-mono text-2xs font-medium text-warn-fg align-baseline select-all"
          >
            {segment.code}
          </span>
        ),
      )}
    </bdi>
  );
}

function AskedByRef({ askedBy }: { askedBy: string }) {
  const sessions = useFeedSessions();
  const target = parseScheduleSessionRef(askedBy);
  if (!target) {
    return <UntrustedText text={askedBy} />;
  }
  const matched = sessions?.find((s) => s.source === target.source && s.id === target.id);
  const label = matched?.title?.trim() || shortSessionRef(askedBy);
  return (
    <MachineLink
      to="/sessions/$source/$id"
      params={{ source: target.source, id: target.id }}
      onClick={(e) => e.stopPropagation()}
      title={askedBy}
      className="underline decoration-border-strong underline-offset-2 hover:text-fg"
    >
      <UntrustedText text={label} />
    </MachineLink>
  );
}

function PermissionDisplay({ schedule, compact = false }: { schedule: StartSessionSchedule; compact?: boolean }) {
  const { t } = useTranslation();
  const kind = classifyPermission(schedule.action.source, schedule.action.permission, schedule.legacyStart);
  const raw = schedule.action.permission?.trim() ?? "";

  if (kind === "dangerous") {
    return (
      <span data-signal="failed" data-permission-kind="dangerous" className="font-mono font-medium text-danger">
        <UntrustedText text={raw} />
      </span>
    );
  }
  if (kind === "unknown") {
    return (
      <span
        data-signal="failed"
        data-permission-kind="unknown"
        className="inline-flex flex-wrap items-center gap-1 font-mono font-medium text-danger"
      >
        <UntrustedText text={raw} />
        <span className="font-sans text-2xs font-normal text-danger">
          {compact ? `(${t("unknown permission")})` : `— ${t("unknown permission")}`}
        </span>
      </span>
    );
  }
  if (kind === "cli_default") {
    return (
      <span data-signal="failed" data-permission-kind="cli_default" className="font-medium text-danger">
        {t("CLI default (depends on CLI settings)")}
      </span>
    );
  }
  return (
    <span data-permission-kind="safe" className="font-mono text-fg">
      {raw ? <UntrustedText text={raw} /> : t("safe default")}
    </span>
  );
}

function UnsupportedPendingScheduleRow({ schedule }: { schedule: Schedule }) {
  const { t } = useTranslation();
  return (
    <ListRow
      data-pending-schedule={schedule.id}
      data-unsupported-action=""
      main={
        <div className="flex min-w-0 flex-col gap-0.5">
          <div className="min-w-0 truncate text-ui font-medium text-fg">
            <UntrustedText text={schedule.name} />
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
              <UntrustedText text={schedule.name} />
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
              <UntrustedText text={shortCwd} />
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
        className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border bg-card px-3 py-2"
      >
        <SettingsNote as="span" mono={false} tone="ok" className="text-xs leading-5">
          {formatApprovalOutcome(lastOutcome, t, i18n.language)}
        </SettingsNote>
        <Button variant="ghost" size="sm" onClick={onDismissOutcome}>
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

type ConflictState = "idle" | "refreshing" | "refreshed" | "refresh_failed" | "gone" | "resolved";

function DetailRow({
  label,
  changed = false,
  children,
}: {
  label: string;
  changed?: boolean;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  return (
    <div
      data-diff-changed={changed ? "true" : undefined}
      className={cn(
        "grid grid-cols-1 gap-0.5 px-2.5 py-2 sm:grid-cols-[7.5rem_minmax(0,1fr)] sm:items-baseline sm:gap-3",
        changed && "bg-raised",
      )}
    >
      <div className="flex items-center gap-1.5 font-mono text-2xs text-faint">
        <span>{label}</span>
        {changed && (
          <Badge variant="outline" className="text-warn-fg">
            {t("updated")}
          </Badge>
        )}
      </div>
      <div className="min-w-0 wrap-anywhere text-xs text-fg">{children}</div>
    </div>
  );
}

function ApprovalDialogBody({
  initialSchedule,
  onClose,
  onApproved,
  onDeleted,
}: {
  initialSchedule: Schedule;
  onClose: () => void;
  onApproved: (result: ScheduleApproved) => void;
  onDeleted: (id: string) => void;
}) {
  const api = useApi();
  const machine = useMachine();
  const machineInfo = useMachineInfo();
  const queryClient = useQueryClient();
  const { t, i18n } = useTranslation();
  const { data: accountList } = useAccounts();

  // Captured snapshot: background list refetches never silently replace what
  // the user is reading; `displayed.updatedAt` is always what Approve sends.
  const [displayed, setDisplayed] = useState<Schedule>(initialSchedule);
  const [approving, setApproving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const [conflictState, setConflictState] = useState<ConflictState>("idle");
  const [conflictDiff, setConflictDiff] = useState<ScheduleDiffField[]>([]);
  const [conflictError, setConflictError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [promptScrollable, setPromptScrollable] = useState(false);

  const submittingRef = useRef(false);
  const deletingRef = useRef(false);
  const promptRef = useRef<HTMLDivElement>(null);

  const known = asStartSessionSchedule(displayed);
  const promptText = known ? known.action.prompt : "";
  const promptStats = countPromptStats(promptText);

  useEffect(() => {
    const el = promptRef.current;
    if (!el) return;
    setPromptScrollable(el.scrollHeight > el.clientHeight + 2);
  }, [promptText]);

  const invalidateBothLists = () => {
    void queryClient.invalidateQueries({ queryKey: schedulesKey(machine) });
    void queryClient.invalidateQueries({ queryKey: mq(machine, "scheduled-tasks") });
  };

  const reloadLatest = async (previous: Schedule) => {
    setConflictState("refreshing");
    setConflictError(null);
    setActionError(null);
    try {
      const res = await api.GET("/api/schedules");
      invalidateBothLists();
      if (!res.data || !Array.isArray(res.data.schedules)) {
        const failure = classifyScheduleFailure(res.response.status, res.error, t);
        setConflictState("refresh_failed");
        setConflictError(failure.message);
        return;
      }
      const fresh = res.data.schedules.find((item) => item.id === previous.id);
      if (!fresh) {
        setConflictState("gone");
        return;
      }
      if (fresh.state !== "needs_approval") {
        setDisplayed(fresh);
        setConflictState("resolved");
        return;
      }
      setConflictDiff(diffSchedules(previous, fresh));
      setDisplayed(fresh);
      setConflictState("refreshed");
    } catch (err) {
      const failure = classifyScheduleFailure(null, null, t, err);
      setConflictState("refresh_failed");
      setConflictError(failure.message);
    }
  };

  const isOffline = machineInfo.state === "offline";
  const canApprove =
    known !== null &&
    !approving &&
    !deleting &&
    !isOffline &&
    conflictState !== "refreshing" &&
    conflictState !== "refresh_failed" &&
    conflictState !== "gone" &&
    conflictState !== "resolved";

  const handleApprove = async (event?: MouseEvent<HTMLButtonElement>) => {
    if (event && event.detail > 1) return;
    if (submittingRef.current || !canApprove) return;
    submittingRef.current = true;
    setApproving(true);
    setActionError(null);

    const snapshot = displayed;
    try {
      const res = await api.POST("/api/schedules/{id}/approve", {
        params: { path: { id: snapshot.id } },
        body: { updatedAt: snapshot.updatedAt },
      });
      if (res.data) {
        invalidateBothLists();
        onApproved(res.data);
        onClose();
        return;
      }
      if (res.response.status === 409) {
        await reloadLatest(snapshot);
        return;
      }
      const failure = classifyScheduleFailure(res.response.status, res.error, t);
      if (failure.kind === "not_found") {
        setConflictState("gone");
        invalidateBothLists();
      } else {
        setActionError(failure.message);
      }
    } catch (err) {
      const failure = classifyScheduleFailure(null, null, t, err);
      setActionError(failure.message);
    } finally {
      submittingRef.current = false;
      setApproving(false);
    }
  };

  const handleDelete = async (event?: MouseEvent<HTMLButtonElement>) => {
    if (event && event.detail > 1) return;
    if (deletingRef.current || deleting || approving) return;
    deletingRef.current = true;
    setDeleting(true);
    setActionError(null);
    try {
      const res = await api.DELETE("/api/schedules/{id}", {
        params: { path: { id: displayed.id } },
      });
      if (res.error) {
        const failure = classifyScheduleFailure(res.response.status, res.error, t);
        if (failure.kind === "not_found") {
          invalidateBothLists();
          onDeleted(displayed.id);
          onClose();
          return;
        }
        setActionError(failure.message);
        return;
      }
      invalidateBothLists();
      onDeleted(displayed.id);
      onClose();
    } catch (err) {
      const failure = classifyScheduleFailure(null, null, t, err);
      setActionError(failure.message);
    } finally {
      deletingRef.current = false;
      setDeleting(false);
    }
  };

  const { approval } = displayed;
  const changedLabels = formatChangedReasons(approval?.changed ?? [], t);
  const diffSet = new Set(conflictDiff);
  const diffLabels = conflictDiff.map((field) => formatDiffField(field, t));

  const accountDisplay = (() => {
    if (!known) return "";
    const raw = known.action.account?.trim();
    if (!raw) return displayed.legacyStart ? t("CLI default") : t("default account");
    if (raw === "local") return t("local login");
    const matched = accountList?.accounts.find((a) => a.id === raw || a.label === raw);
    if (matched) return `${matched.label} (${raw})`;
    return raw;
  })();

  const modelDisplay = (() => {
    if (!known) return "";
    const base = known.action.model?.trim()
      ? known.action.model.trim()
      : displayed.legacyStart
        ? t("CLI default")
        : t("New Session default");
    return known.action.effort?.trim() ? `${base} · ${known.action.effort.trim()}` : base;
  })();

  const triggerHuman = formatTriggerSummary(displayed.trigger, t, i18n.language);
  const triggerRaw = "cron" in displayed.trigger ? displayed.trigger.cron : null;
  const endCondition = formatEndCondition(displayed, t, i18n.language);
  const showScrollHint = promptScrollable || promptStats.lines > 8 || promptStats.chars > 320;
  const isGone = conflictState === "gone";

  return (
    <div data-approval-dialog={displayed.id} className="flex min-h-0 flex-1 flex-col">
      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto pr-0.5 [&>*]:shrink-0">
        <DialogDescription className="text-xs leading-5 text-muted">
          {t(
            "Once approved, this schedule runs automatically on time without asking again. If a session changes key details later, it will wait for approval again.",
          )}
        </DialogDescription>

        {/* Conflict & reload states */}
        {conflictState === "refreshing" && (
          <div
            role="status"
            data-approval-conflict="refreshing"
            className="flex items-center gap-2 rounded-sm border border-border-strong bg-raised px-2.5 py-2"
          >
            <CircleNotchIcon className="size-3.5 shrink-0 animate-spin text-warn-fg" />
            <SettingsNote as="span" mono={false} tone="warn" className="text-xs leading-5">
              {t("This schedule just changed — loading the latest version…")}
            </SettingsNote>
          </div>
        )}

        {conflictState === "refreshed" && (
          <div
            role="alert"
            data-approval-conflict="refreshed"
            className="flex flex-col gap-1 rounded-sm border border-border-strong bg-raised px-2.5 py-2"
          >
            <div className="flex items-start gap-1.5">
              <WarningIcon className="mt-0.5 size-3.5 shrink-0 text-warn-fg" />
              <SettingsNote as="span" mono={false} tone="warn" className="text-xs font-medium leading-5">
                {t("This schedule just changed — please review it again")}
              </SettingsNote>
            </div>
            {diffLabels.length > 0 && (
              <p className="pl-5 text-xs leading-5 text-muted">
                {t("Changed since you opened it: {{fields}}", { fields: diffLabels.join(", ") })}
              </p>
            )}
          </div>
        )}

        {conflictState === "refresh_failed" && (
          <div
            role="alert"
            data-approval-conflict="refresh_failed"
            className="flex flex-col gap-2 rounded-sm border border-border-strong bg-raised px-2.5 py-2"
          >
            <SettingsNote as="p" mono={false} tone="danger" className="text-xs leading-5">
              {t("This schedule changed, and the latest version could not be loaded: {{reason}}", {
                reason: conflictError ?? t("could not reach this device"),
              })}
            </SettingsNote>
            <div>
              <Button variant="secondary" size="sm" onClick={() => void reloadLatest(displayed)}>
                {t("reload latest")}
              </Button>
            </div>
          </div>
        )}

        {conflictState === "gone" && (
          <div role="status" data-approval-conflict="gone" className="rounded-sm border border-border bg-raised px-2.5 py-2">
            <SettingsNote as="p" mono={false} tone="warn" className="text-xs leading-5">
              {t("This schedule was deleted and can no longer be approved.")}
            </SettingsNote>
          </div>
        )}

        {conflictState === "resolved" && (
          <div role="status" data-approval-conflict="resolved" className="rounded-sm border border-border bg-raised px-2.5 py-2">
            <SettingsNote as="p" mono={false} tone="warn" className="text-xs leading-5">
              {t("This schedule is no longer waiting for approval.")}
            </SettingsNote>
          </div>
        )}

        {isOffline && (
          <div role="alert" data-approval-offline="" className="rounded-sm border border-border bg-raised px-2.5 py-2">
            <SettingsNote as="p" mono={false} tone="danger" className="text-xs leading-5">
              {t("this device is offline; reconnect to review and approve schedules")}
            </SettingsNote>
          </div>
        )}

        {/* Who asked & what changed since last approval */}
        {approval && (
          <div
            data-approval-changed=""
            className="flex flex-col gap-1 rounded-sm border border-border bg-raised px-2.5 py-2 text-xs"
          >
            <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-0.5 text-muted">
              <span className="min-w-0">
                {t("asked by")}{" "}
                <AskedByRef askedBy={approval.askedBy} />
              </span>
              <span className="font-mono text-2xs tabular-nums text-faint">
                {formatScheduleDateTime(approval.askedAt, i18n.language)}
              </span>
            </div>
            {changedLabels.length > 0 && (
              <div className="text-xs text-fg">
                <span className="text-muted">{t("why it needs approval")}: </span>
                <span className="font-medium">{changedLabels.join(" · ")}</span>
              </div>
            )}
          </div>
        )}

        {/* Schedule settings table */}
        {!known ? (
          <div
            role="status"
            data-unsupported-action=""
            className="flex flex-col gap-1.5 rounded-sm border border-border bg-raised px-2.5 py-2"
          >
            <div className="text-xs font-medium text-fg">
              <UntrustedText text={displayed.name} />
            </div>
            <SettingsNote as="p" mono={false} tone="warn" className="text-xs leading-5">
              {t("This version of the web app cannot read this schedule yet; update before approving.")}
            </SettingsNote>
          </div>
        ) : (
          <>
            <div className="divide-y divide-border overflow-hidden rounded-sm border border-border bg-card">
              <DetailRow label={t("task name")} changed={diffSet.has("name")}>
                <UntrustedText text={known.name} className="font-medium" />
              </DetailRow>
              <DetailRow label={t("CLI")} changed={diffSet.has("source") || diffSet.has("acpAgent")}>
                <span className="inline-flex items-center gap-1.5">
                  <SourceIcon
                    source={known.action.source}
                    acpAgent={known.action.acpAgent}
                    className="size-3.5 shrink-0 text-muted"
                  />
                  <UntrustedText text={sourceDisplayName(known.action.source, known.action.acpAgent)} />
                </span>
              </DetailRow>
              <DetailRow label={t("account")} changed={diffSet.has("account")}>
                <UntrustedText text={accountDisplay} />
              </DetailRow>
              <DetailRow label={t("model")} changed={diffSet.has("model") || diffSet.has("effort")}>
                <span className="font-mono">
                  <UntrustedText text={modelDisplay} />
                </span>
              </DetailRow>
              <DetailRow label={t("permission")} changed={diffSet.has("permission")}>
                <PermissionDisplay schedule={known} />
              </DetailRow>
              <DetailRow label={t("working directory")} changed={diffSet.has("cwd")}>
                <span className="font-mono break-all">
                  <UntrustedText text={known.action.cwd} />
                </span>
              </DetailRow>
              <DetailRow label={t("schedule")} changed={diffSet.has("trigger")}>
                <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                  <span>{triggerHuman}</span>
                  {triggerRaw && <span className="font-mono text-2xs text-faint">{triggerRaw}</span>}
                </div>
              </DetailRow>
              <DetailRow label={t("end condition")} changed={diffSet.has("expiresAt") || diffSet.has("maxRuns")}>
                <span>{endCondition}</span>
              </DetailRow>
              {known.action.title && (
                <DetailRow label={t("session title")} changed={diffSet.has("title")}>
                  <UntrustedText text={known.action.title} />
                </DetailRow>
              )}
              {known.action.reportTo && (
                <DetailRow label={t("report to")} changed={diffSet.has("reportTo")}>
                  <span className="font-mono break-all">
                    <UntrustedText text={known.action.reportTo} />
                  </span>
                </DetailRow>
              )}
              {known.action.afterRun === "archive" && (
                <DetailRow label={t("after run")} changed={diffSet.has("afterRun")}>
                  <span>{t("archive session after first turn")}</span>
                </DetailRow>
              )}
            </div>

            {/* Full prompt — scrollable, never truncated */}
            <div className="flex flex-col gap-1" data-diff-changed={diffSet.has("prompt") ? "true" : undefined}>
              <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-0.5">
                <div className="flex items-center gap-1.5">
                  <span className="text-xs font-medium text-fg">{t("prompt")}</span>
                  {diffSet.has("prompt") && (
                    <Badge variant="outline" className="text-warn-fg">
                      {t("updated")}
                    </Badge>
                  )}
                </div>
                <span data-prompt-stats="" className="font-mono text-2xs tabular-nums text-faint">
                  {t("{{lines}} lines · {{chars}} chars", promptStats)}
                </span>
              </div>
              <div
                ref={promptRef}
                data-approval-prompt=""
                tabIndex={0}
                aria-label={t("full prompt")}
                className="max-h-52 overflow-y-auto rounded-sm border border-border bg-raised p-2.5 font-mono text-xs leading-5 whitespace-pre-wrap wrap-anywhere text-fg"
              >
                <UntrustedText text={known.action.prompt} multiline />
              </div>
              {showScrollHint && (
                <span data-prompt-scroll-hint="" className="text-2xs text-faint">
                  {t("scroll to read the full prompt")}
                </span>
              )}
            </div>
          </>
        )}

        {actionError && (
          <SettingsNote as="p" mono={false} tone="danger" className="text-xs leading-5">
            {actionError}
          </SettingsNote>
        )}
      </div>

      {/* Pinned footer — always visible */}
      <div
        data-approval-footer=""
        className="mt-3 flex shrink-0 flex-wrap items-center justify-between gap-2 border-t border-border pt-3"
      >
        {confirmingDelete ? (
          <div className="flex w-full flex-wrap items-center justify-end gap-2">
            <SettingsNote tone="warn">{t("delete this task?")}</SettingsNote>
            <Button
              variant="danger"
              data-signal="failed"
              disabled={deleting}
              onClick={handleDelete}
              className="pointer-coarse:h-11"
            >
              {deleting ? t("removing…") : t("remove")}
            </Button>
            <Button
              variant="ghost"
              disabled={deleting}
              onClick={() => setConfirmingDelete(false)}
              className="pointer-coarse:h-11"
            >
              {t("cancel")}
            </Button>
          </div>
        ) : (
          <>
            <Button
              variant="danger"
              data-signal="failed"
              disabled={approving || deleting || isGone}
              onClick={() => setConfirmingDelete(true)}
              className="pointer-coarse:h-11"
            >
              {t("delete task")}
            </Button>
            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button
                variant="ghost"
                disabled={approving || deleting}
                onClick={onClose}
                className="pointer-coarse:h-11"
              >
                {t("Not now")}
              </Button>
              <Button
                variant="primary"
                data-approve-submit=""
                disabled={!canApprove}
                onClick={handleApprove}
                className="pointer-coarse:h-11"
              >
                {approving && <CircleNotchIcon className="size-3 animate-spin" />}
                {approving ? t("approving…") : t("Approve")}
              </Button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}

/** Confirmation modal for reviewing and approving a waiting schedule. */
export function ScheduleApprovalDialog({
  schedule,
  onOpenChange,
  onApproved,
  onDeleted,
}: {
  schedule: Schedule | null;
  onOpenChange: (open: boolean) => void;
  onApproved: (result: ScheduleApproved) => void;
  onDeleted: (id: string) => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={schedule !== null} onOpenChange={onOpenChange}>
      <DialogContent
        title={t("approve schedule")}
        closeLabel={t("close")}
        className="flex w-[min(36rem,calc(100vw-2rem))] flex-col overflow-hidden"
      >
        {schedule && (
          <ApprovalDialogBody
            key={schedule.id}
            initialSchedule={schedule}
            onClose={() => onOpenChange(false)}
            onApproved={onApproved}
            onDeleted={onDeleted}
          />
        )}
      </DialogContent>
    </Dialog>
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

  return {
    pendingById,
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
        onOpenChange={(open) => {
          if (!open) setReviewing(null);
        }}
        onApproved={(result) => setLastOutcome(result)}
        onDeleted={() => setLastOutcome(null)}
      />
    ),
  };
}
