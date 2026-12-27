/*
 * Confirmation dialog for reviewing and approving a schedule waiting in
 * `needs_approval`.
 *
 * Captures the displayed snapshot so background list refreshes never swap the
 * content under review, requires explicit acknowledgment after a `409` reload
 * before re-enabling approval (resetting scroll & focus to the conflict banner),
 * and surfaces every executable field including past one-shot behaviour,
 * `approval.then`, `missed`, `overlap`, `statusReceipts`, and `jitterSeconds`.
 */
import { useQueryClient } from "@tanstack/react-query";
import { CircleNotchIcon, WarningIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { SourceIcon } from "@/components/source-icon";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription } from "@/components/ui/dialog";
import { useAccounts } from "@/features/accounts/use-accounts";
import { SettingsNote } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { useApi, useMachine, useMachineInfo } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { useWidthChange } from "@/lib/use-width-change";
import {
  asStartSessionSchedule,
  browserTimeZone,
  classifyScheduleFailure,
  countPromptStats,
  diffSchedules,
  formatChangedReasons,
  formatDiffField,
  formatEndCondition,
  formatScheduleDateTime,
  formatTriggerSummary,
  isScheduleExpired,
  pastOneShotEffect,
  schedulesKey,
  sourceDisplayName,
  type Schedule,
  type ScheduleApproved,
  type ScheduleDiffField,
} from "./approval-model";
import { AskedByRef, PermissionDisplay, UntrustedText } from "./approval-parts";

type ConflictState =
  | "idle"
  | "refreshing"
  | "needs_ack"
  | "refreshed"
  | "refresh_failed"
  | "gone"
  | "unsupported"
  | "resolved";

function DetailRow({
  label,
  changed = false,
  field,
  children,
}: {
  label: string;
  changed?: boolean;
  field?: string;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  return (
    <div
      data-detail-field={field}
      data-diff-changed={changed ? "true" : undefined}
      className={cn(
        "grid grid-cols-1 gap-0.5 px-2.5 py-1.5 sm:grid-cols-[7.5rem_minmax(0,1fr)] sm:items-baseline sm:gap-3",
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
  onBusyChange,
  onApproved,
  onDeleted,
}: {
  initialSchedule: Schedule;
  onClose: (id: string) => void;
  onBusyChange: (busy: boolean) => void;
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
  const [ackCooldown, setAckCooldown] = useState(false);

  const submittingRef = useRef(false);
  const deletingRef = useRef(false);
  const mountedRef = useRef(true);
  const ackTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const bodyScrollRef = useRef<HTMLDivElement>(null);
  const promptRef = useRef<HTMLDivElement>(null);
  const conflictBannerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (ackTimerRef.current) {
        clearTimeout(ackTimerRef.current);
        ackTimerRef.current = null;
      }
      onBusyChange(false);
    };
  }, [onBusyChange]);

  useEffect(() => {
    onBusyChange(approving || deleting);
  }, [approving, deleting, onBusyChange]);

  const known = asStartSessionSchedule(displayed);
  const promptText = known ? known.action.prompt : "";
  const promptStats = countPromptStats(promptText);

  const measurePrompt = () => {
    const el = promptRef.current;
    if (el) setPromptScrollable(el.scrollHeight > el.clientHeight + 2);
  };
  useEffect(measurePrompt, [promptText]);
  // A narrower one shows less of it: that there is more is still said.
  useWidthChange(promptRef, measurePrompt, known !== null);

  // After a 409 reload renders new content, reset BOTH scroll containers to the
  // top and move focus to the conflict banner so the reviewer cannot miss what changed.
  useEffect(() => {
    if (conflictState !== "needs_ack") return;
    if (bodyScrollRef.current) bodyScrollRef.current.scrollTop = 0;
    if (promptRef.current) promptRef.current.scrollTop = 0;
    conflictBannerRef.current?.focus();
  }, [conflictState, displayed.updatedAt]);

  const invalidateBothLists = () => {
    void queryClient.invalidateQueries({ queryKey: schedulesKey(machine) });
    void queryClient.invalidateQueries({ queryKey: mq(machine, "scheduled-tasks") });
  };

  const reloadLatest = async (previous: Schedule) => {
    if (ackTimerRef.current) {
      clearTimeout(ackTimerRef.current);
      ackTimerRef.current = null;
    }
    setAckCooldown(false);
    setConflictState("refreshing");
    setConflictError(null);
    setActionError(null);
    try {
      const res = await api.GET("/api/schedules");
      invalidateBothLists();
      if (!mountedRef.current) return;
      if (!res.data || !Array.isArray(res.data.schedules)) {
        const failure = classifyScheduleFailure(res.response.status, res.error, t);
        setConflictState("refresh_failed");
        setConflictError(failure.message);
        return;
      }
      const fresh = res.data.schedules.find((item) => item.id === previous.id);
      if (!fresh) {
        const inUnsupported = Array.isArray(res.data.unsupported)
          ? res.data.unsupported.some((item) => item.id === previous.id)
          : false;
        setConflictState(inUnsupported ? "unsupported" : "gone");
        return;
      }
      if (fresh.state !== "needs_approval") {
        setDisplayed(fresh);
        setConflictState("resolved");
        return;
      }
      setConflictDiff(diffSchedules(previous, fresh));
      setDisplayed(fresh);
      setConflictState("needs_ack");
    } catch (err) {
      if (!mountedRef.current) return;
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
    !ackCooldown &&
    (conflictState === "idle" || conflictState === "refreshed");

  const handleAckChanges = (event?: MouseEvent<HTMLButtonElement>) => {
    if (event && event.detail > 1) return;
    if (conflictState !== "needs_ack") return;
    setConflictState("refreshed");
    setAckCooldown(true);
    if (ackTimerRef.current) clearTimeout(ackTimerRef.current);
    ackTimerRef.current = setTimeout(() => {
      ackTimerRef.current = null;
      if (mountedRef.current) setAckCooldown(false);
    }, 500);
    conflictBannerRef.current?.focus({ preventScroll: true });
  };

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
        if (!mountedRef.current) return;
        onApproved(res.data);
        onClose(snapshot.id);
        return;
      }
      if (!mountedRef.current) return;
      if (res.response.status === 409) {
        await reloadLatest(snapshot);
        return;
      }
      const failure = classifyScheduleFailure(res.response.status, res.error, t);
      if (failure.kind === "not_found") {
        invalidateBothLists();
        setConflictState("gone");
      } else {
        setActionError(failure.message);
      }
    } catch (err) {
      if (!mountedRef.current) return;
      const failure = classifyScheduleFailure(null, null, t, err);
      setActionError(failure.message);
    } finally {
      submittingRef.current = false;
      if (mountedRef.current) setApproving(false);
    }
  };

  const handleDelete = async (event?: MouseEvent<HTMLButtonElement>) => {
    if (event && event.detail > 1) return;
    if (deletingRef.current || deleting || approving) return;
    deletingRef.current = true;
    setDeleting(true);
    setActionError(null);
    const targetId = displayed.id;
    try {
      const res = await api.DELETE("/api/schedules/{id}", {
        params: { path: { id: targetId } },
      });
      if (res.error) {
        const failure = classifyScheduleFailure(res.response.status, res.error, t, undefined, "delete");
        if (failure.kind === "not_found") {
          invalidateBothLists();
          if (!mountedRef.current) return;
          onDeleted(targetId);
          onClose(targetId);
          return;
        }
        if (!mountedRef.current) return;
        setActionError(failure.message);
        return;
      }
      invalidateBothLists();
      if (!mountedRef.current) return;
      onDeleted(targetId);
      onClose(targetId);
    } catch (err) {
      if (!mountedRef.current) return;
      const failure = classifyScheduleFailure(null, null, t, err, "delete");
      setActionError(failure.message);
    } finally {
      deletingRef.current = false;
      if (mountedRef.current) setDeleting(false);
    }
  };

  const { approval } = displayed;
  const changedLabels = formatChangedReasons(approval?.changed ?? [], t);
  const diffSet = new Set(conflictDiff);
  const diffLabels = conflictDiff.map((field) => formatDiffField(field, t));

  const accountDisplay = (() => {
    if (!known) return "";
    const raw = known.action.account?.trim();
    if (known.action.source === "acp" && !raw) return t("not applicable (ACP)");
    if (!raw) return t("default account");
    if (raw === "local") return t("local login");
    const matched = accountList?.accounts.find((a) => a.id === raw || a.label === raw);
    if (matched) return `${matched.label} (${raw})`;
    return raw;
  })();

  const modelDisplay = (() => {
    if (!known) return "";
    const base = known.action.model?.trim()
      ? known.action.model.trim()
      : known.action.source === "acp"
        ? t("agent default")
        : displayed.legacyStart
          ? known.action.source === "claude"
            ? t("Claude Code's own default")
            : t("CLI default")
          : t("New Session default");
    return known.action.effort?.trim() ? `${base} · ${known.action.effort.trim()}` : base;
  })();

  const isOneShot = known ? "at" in known.trigger : false;
  const startsPaused = approval?.then === "paused";
  const isWaiting =
    displayed.state === "needs_approval" &&
    conflictState !== "gone" &&
    conflictState !== "resolved" &&
    conflictState !== "unsupported";
  const triggerHuman = known ? formatTriggerSummary(known.trigger, t, i18n.language) : "";
  const triggerRaw = known && "cron" in known.trigger ? known.trigger.cron : null;
  const triggerZone = isOneShot
    ? t("browser time zone ({{zone}})", { zone: browserTimeZone() })
    : t("server time zone");
  const isExpired = known ? isScheduleExpired(known) : false;
  const pastEffect = known ? pastOneShotEffect(known) : null;
  const endCondition = known ? formatEndCondition(known, t, i18n.language) : "";
  const showScrollHint = promptScrollable || promptStats.lines > 8 || promptStats.chars > 320;
  const isGone = conflictState === "gone";

  const defaultMissed = isOneShot ? "run_once" : "skip";
  const showMissedRow = known !== null && (known.missed !== defaultMissed || diffSet.has("missed"));
  const showOverlapRow = known !== null && (known.overlap !== "skip" || diffSet.has("overlap"));
  const showJitterRow = known !== null && (known.jitterSeconds > 0 || diffSet.has("jitterSeconds"));
  const showReceiptsRow =
    known !== null && (known.action.statusReceipts === false || diffSet.has("statusReceipts"));
  const showTitleRow = known !== null && (Boolean(known.action.title) || diffSet.has("title"));
  const showReportToRow = known !== null && (Boolean(known.action.reportTo) || diffSet.has("reportTo"));
  const showAfterRunRow = known !== null && (known.action.afterRun === "archive" || diffSet.has("afterRun"));

  const afterApprovalText = (() => {
    const then = approval?.then ?? "active";
    if (then === "paused") {
      return {
        tone: "warn" as const,
        text: t("Starts paused — a session can turn it on later without asking again"),
      };
    }
    if (then === "completed" || then === "expired") {
      return {
        tone: "muted" as const,
        text: t("Already finished — will not run automatically"),
      };
    }
    if (isExpired) {
      return {
        tone: "muted" as const,
        text: t("End time already passed — approving will not run it"),
      };
    }
    if (pastEffect === "runs_now") {
      return {
        tone: "warn" as const,
        text: t("Time already passed — approving runs it right away"),
      };
    }
    if (pastEffect === "will_not_run") {
      return {
        tone: "muted" as const,
        text: t("Time already passed — will not run"),
      };
    }
    return {
      tone: "muted" as const,
      text: t("Runs on schedule"),
    };
  })();

  const willNotRunAfterApproval =
    !isWaiting ||
    approval?.then === "completed" ||
    approval?.then === "expired" ||
    isExpired ||
    pastEffect === "will_not_run";

  const approvalNoticeText = (() => {
    if (!known) {
      return t("This version of the web app cannot read this schedule yet; update before approving.");
    }
    const second = t(
      "If a session later changes its name, prompt, directory, account, CLI, or ACP agent, switches to another dangerous or an unknown permission, widens its end conditions, turns a one-shot into a recurring schedule, or restarts a finished task, it will wait for approval again. Other changes (such as run time, model, report target, or on/off state) will not.",
    );
    if (willNotRunAfterApproval) return second;
    const first = startsPaused
      ? t("Once approved, it starts paused and runs automatically without asking again after you turn it on.")
      : pastEffect === "runs_now"
        ? t("Once approved, it runs once right away without asking again.")
        : isOneShot
          ? t("Once approved, it runs once automatically when due without asking again.")
          : t("Once approved, it runs automatically on schedule without asking again.");
    return t("{{first}} {{second}}", { first, second });
  })();

  const showConflictBanner = conflictState === "needs_ack" || conflictState === "refreshed";

  return (
    <div data-approval-dialog={displayed.id} className="flex min-h-0 flex-1 flex-col">
      <div
        ref={bodyScrollRef}
        data-approval-body=""
        className="flex min-h-0 flex-1 flex-col gap-2.5 overflow-y-auto pr-0.5 [&>*]:shrink-0"
      >
        {/* Top conflict banner listing changed fields after a 409 reload */}
        {showConflictBanner && (
          <div
            ref={conflictBannerRef}
            tabIndex={-1}
            role="alert"
            data-approval-conflict={conflictState}
            className="flex flex-col gap-1 rounded-sm border border-border-strong bg-raised px-2.5 py-2 outline-none"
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

        {/* 1. Who asked & what changed since last approval */}
        {approval && (
          <div
            data-approval-changed=""
            className="flex flex-col gap-0.5 rounded-sm border border-border bg-raised px-2.5 py-1.5 text-xs"
          >
            <div className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-0.5 text-muted">
              <span className="min-w-0 break-words">
                {t("asked by")}{" "}
                <AskedByRef askedBy={approval.askedBy} wrap />
              </span>
              <span className="shrink-0 font-mono text-2xs tabular-nums text-faint">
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
            {/* 2. Core fields: task name, permission, directory, schedule */}
            <div
              data-approval-core=""
              className="divide-y divide-border overflow-hidden rounded-sm border border-border bg-card"
            >
              <DetailRow field="name" label={t("task name")} changed={diffSet.has("name")}>
                <UntrustedText text={known.name} className="font-medium" />
              </DetailRow>
              <DetailRow field="permission" label={t("permission")} changed={diffSet.has("permission")}>
                <PermissionDisplay schedule={known} />
              </DetailRow>
              <DetailRow field="cwd" label={t("working directory")} changed={diffSet.has("cwd")}>
                <span className="font-mono break-all">
                  <UntrustedText text={known.action.cwd} />
                </span>
              </DetailRow>
              <DetailRow field="trigger" label={t("schedule")} changed={diffSet.has("trigger")}>
                <div className="flex flex-col gap-0.5">
                  <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                    <span>{triggerHuman}</span>
                    {triggerRaw && <span className="font-mono text-2xs text-faint">{triggerRaw}</span>}
                    <span className="text-2xs text-faint">({triggerZone})</span>
                  </div>
                  {isWaiting && isExpired && (
                    <SettingsNote as="span" mono={false} tone="muted" className="text-xs">
                      {t("End time already passed — approving will not run it")}
                    </SettingsNote>
                  )}
                  {isWaiting && !isExpired && pastEffect === "runs_now" && (
                    <SettingsNote as="span" mono={false} tone="warn" className="text-xs font-medium">
                      {t("Time already passed — approving runs it right away")}
                    </SettingsNote>
                  )}
                  {isWaiting && !isExpired && pastEffect === "will_not_run" && (
                    <SettingsNote as="span" mono={false} tone="muted" className="text-xs">
                      {t("Time already passed — will not run")}
                    </SettingsNote>
                  )}
                </div>
              </DetailRow>
            </div>

            {/* 3. Full prompt — visible above the fold on 390×844, scrollable with vertical scroll chaining */}
            <div
              data-approval-prompt-section=""
              className="flex flex-col gap-1"
              data-diff-changed={diffSet.has("prompt") ? "true" : undefined}
            >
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
                  {`${
                    promptStats.lines === 1 ? t("1 line") : t("{{n}} lines", { n: promptStats.lines })
                  } · ${
                    promptStats.chars === 1 ? t("1 char") : t("{{n}} chars", { n: promptStats.chars })
                  }`}
                </span>
              </div>
              <div
                ref={promptRef}
                data-approval-prompt=""
                tabIndex={0}
                aria-label={t("full prompt")}
                style={{ overscrollBehaviorY: "auto" }}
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

            {/* 4. Secondary & execution details */}
            <div
              data-approval-extra=""
              className="divide-y divide-border overflow-hidden rounded-sm border border-border bg-card"
            >
              {isWaiting && (
                <DetailRow field="then" label={t("after approval")} changed={diffSet.has("then")}>
                  {afterApprovalText.tone === "warn" ? (
                    <SettingsNote as="span" mono={false} tone="warn" className="text-xs font-medium">
                      {afterApprovalText.text}
                    </SettingsNote>
                  ) : (
                    <span>{afterApprovalText.text}</span>
                  )}
                </DetailRow>
              )}
              <DetailRow field="source" label={t("CLI")} changed={diffSet.has("source") || diffSet.has("acpAgent")}>
                <span className="inline-flex items-center gap-1.5">
                  <SourceIcon
                    source={known.action.source}
                    acpAgent={known.action.acpAgent}
                    className="size-3.5 shrink-0 text-muted"
                  />
                  <UntrustedText text={sourceDisplayName(known.action.source, known.action.acpAgent)} />
                </span>
              </DetailRow>
              <DetailRow field="account" label={t("account")} changed={diffSet.has("account")}>
                <UntrustedText text={accountDisplay} />
              </DetailRow>
              <DetailRow field="model" label={t("model")} changed={diffSet.has("model") || diffSet.has("effort")}>
                <span className="font-mono">
                  <UntrustedText text={modelDisplay} />
                </span>
              </DetailRow>
              <DetailRow field="end" label={t("end condition")} changed={diffSet.has("expiresAt") || diffSet.has("maxRuns")}>
                <span>{endCondition}</span>
              </DetailRow>
              {showMissedRow && (
                <DetailRow field="missed" label={t("missed run rule")} changed={diffSet.has("missed")}>
                  <span>
                    {known.missed === "run_once"
                      ? t("run once if missed within 24 hours")
                      : t("skip missed runs")}
                  </span>
                </DetailRow>
              )}
              {showOverlapRow && (
                <DetailRow field="overlap" label={t("overlap rule")} changed={diffSet.has("overlap")}>
                  {known.overlap === "allow" ? (
                    <SettingsNote as="span" mono={false} tone="warn" className="text-xs font-medium">
                      {t("allow overlapping runs (may run multiple sessions at once)")}
                    </SettingsNote>
                  ) : (
                    <span>{t("skip if previous session is still running")}</span>
                  )}
                </DetailRow>
              )}
              {showJitterRow && (
                <DetailRow field="jitterSeconds" label={t("jitter")} changed={diffSet.has("jitterSeconds")}>
                  <span>
                    {known.jitterSeconds > 0
                      ? t("up to {{seconds}}s delay", { seconds: known.jitterSeconds })
                      : t("none")}
                  </span>
                </DetailRow>
              )}
              {showTitleRow && (
                <DetailRow field="title" label={t("session title")} changed={diffSet.has("title")}>
                  {known.action.title ? <UntrustedText text={known.action.title} /> : <span className="text-faint">{t("none")}</span>}
                </DetailRow>
              )}
              {showReportToRow && (
                <DetailRow field="reportTo" label={t("report to")} changed={diffSet.has("reportTo")}>
                  {known.action.reportTo ? (
                    <span className="font-mono break-all">
                      <UntrustedText text={known.action.reportTo} />
                    </span>
                  ) : (
                    <span className="text-faint">{t("none")}</span>
                  )}
                </DetailRow>
              )}
              {showReceiptsRow && (
                <DetailRow field="statusReceipts" label={t("status receipts")} changed={diffSet.has("statusReceipts")}>
                  <span>
                    {known.action.statusReceipts === false
                      ? t("off (report target will not receive automatic status receipts)")
                      : t("on")}
                  </span>
                </DetailRow>
              )}
              {showAfterRunRow && (
                <DetailRow field="afterRun" label={t("after run")} changed={diffSet.has("afterRun")}>
                  <span>
                    {known.action.afterRun === "archive"
                      ? t("archive session after first turn")
                      : t("keep session open")}
                  </span>
                </DetailRow>
              )}
            </div>
          </>
        )}

        <DialogDescription data-approval-notice="" className="text-xs leading-5 text-muted">
          {approvalNoticeText}
        </DialogDescription>
      </div>

      {/* Pinned footer — always visible with one alert/status slot above buttons */}
      <div
        data-approval-footer=""
        className="mt-3 flex shrink-0 flex-wrap items-center gap-2 border-t border-border pt-3"
      >
        {confirmingDelete ? (
          <>
            {actionError && (
              <div
                role="alert"
                data-approval-footer-notice=""
                data-approval-action-error=""
                className="max-h-24 w-full overflow-y-auto break-words text-left"
              >
                <SettingsNote as="p" mono={false} tone="danger" className="text-xs leading-4">
                  {actionError}
                </SettingsNote>
              </div>
            )}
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
                onClick={() => {
                  setActionError(null);
                  setConfirmingDelete(false);
                }}
                className="pointer-coarse:h-11"
              >
                {t("cancel")}
              </Button>
            </div>
          </>
        ) : (
          <>
            {actionError ? (
              <div
                role="alert"
                data-approval-footer-notice=""
                data-approval-action-error=""
                className="order-first max-h-24 basis-full overflow-y-auto break-words text-left"
              >
                <SettingsNote as="p" mono={false} tone="danger" className="text-xs leading-4">
                  {actionError}
                </SettingsNote>
              </div>
            ) : conflictState === "refresh_failed" ? (
              <div
                role="alert"
                data-approval-footer-notice=""
                data-approval-conflict="refresh_failed"
                className="order-first flex max-h-28 basis-full flex-wrap items-center justify-between gap-2 overflow-y-auto break-words text-left"
              >
                <SettingsNote as="p" mono={false} tone="danger" className="min-w-0 flex-1 text-xs leading-4">
                  {t("This schedule changed, and the latest version could not be loaded: {{reason}}", {
                    reason: conflictError ?? t("could not reach this device"),
                  })}
                </SettingsNote>
                <Button variant="secondary" size="sm" onClick={() => void reloadLatest(displayed)}>
                  {t("reload latest")}
                </Button>
              </div>
            ) : conflictState === "gone" ? (
              <div
                role="alert"
                data-approval-footer-notice=""
                data-approval-conflict="gone"
                className="order-first basis-full break-words text-left"
              >
                <SettingsNote as="p" mono={false} tone="warn" className="text-xs leading-4">
                  {t("This schedule was deleted and can no longer be approved.")}
                </SettingsNote>
              </div>
            ) : conflictState === "resolved" ? (
              <div
                role="alert"
                data-approval-footer-notice=""
                data-approval-conflict="resolved"
                className="order-first basis-full break-words text-left"
              >
                <SettingsNote as="p" mono={false} tone="warn" className="text-xs leading-4">
                  {t("This schedule is no longer waiting for approval.")}
                </SettingsNote>
              </div>
            ) : conflictState === "unsupported" ? (
              <div
                role="alert"
                data-approval-footer-notice=""
                data-approval-conflict="unsupported"
                className="order-first basis-full break-words text-left"
              >
                <SettingsNote as="p" mono={false} tone="warn" className="text-xs leading-4">
                  {t("This version of the web app cannot read this schedule yet; update before approving.")}
                </SettingsNote>
              </div>
            ) : conflictState === "refreshing" ? (
              <div
                role="alert"
                data-approval-footer-notice=""
                data-approval-conflict="refreshing"
                className="order-first flex basis-full items-center gap-1.5 text-left"
              >
                <CircleNotchIcon className="size-3.5 shrink-0 animate-spin text-warn-fg" />
                <SettingsNote as="span" mono={false} tone="warn" className="text-xs leading-4">
                  {t("This schedule just changed — loading the latest version…")}
                </SettingsNote>
              </div>
            ) : isOffline ? (
              <div
                role="alert"
                data-approval-footer-notice=""
                data-approval-offline=""
                className="order-first basis-full break-words text-left"
              >
                <SettingsNote as="p" mono={false} tone="danger" className="text-xs leading-4">
                  {t("this device is offline; reconnect to review and approve schedules")}
                </SettingsNote>
              </div>
            ) : conflictState === "needs_ack" ? (
              <span
                role="alert"
                data-approval-footer-notice=""
                data-footer-conflict-hint=""
                className="order-first basis-full text-left sm:order-2 sm:basis-auto"
              >
                <SettingsNote as="span" mono={false} tone="warn" className="text-xs leading-4">
                  {t("content just changed")}
                </SettingsNote>
              </span>
            ) : null}
            <Button
              variant="danger"
              data-signal="failed"
              disabled={approving || deleting || isGone}
              onClick={() => {
                setActionError(null);
                setConfirmingDelete(true);
              }}
              className="mr-auto pointer-coarse:h-11 sm:order-1"
            >
              {t("delete task")}
            </Button>
            <Button
              variant="ghost"
              disabled={approving || deleting}
              onClick={() => onClose(displayed.id)}
              className="pointer-coarse:h-11 sm:order-3"
            >
              {t("not now")}
            </Button>
            {conflictState === "needs_ack" ? (
              <Button
                key="approve-ack"
                variant="primary"
                data-approve-ack=""
                disabled={approving || deleting || isOffline || known === null}
                onClick={handleAckChanges}
                className="pointer-coarse:h-11 sm:order-4"
              >
                {t("i've seen the changes")}
              </Button>
            ) : (
              <Button
                key="approve-submit"
                variant="primary"
                data-approve-submit=""
                disabled={!canApprove}
                onClick={handleApprove}
                className="pointer-coarse:h-11 sm:order-4"
              >
                {approving && <CircleNotchIcon className="size-3 animate-spin" />}
                {approving ? t("approving…") : t("approve")}
              </Button>
            )}
          </>
        )}
      </div>
    </div>
  );
}

/** Confirmation modal for reviewing and approving a waiting schedule. */
export function ScheduleApprovalDialog({
  schedule,
  onClose,
  onApproved,
  onDeleted,
}: {
  schedule: Schedule | null;
  onClose: (id?: string) => void;
  onApproved: (result: ScheduleApproved) => void;
  onDeleted: (id: string) => void;
}) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);

  return (
    <Dialog
      open={schedule !== null}
      onOpenChange={(open) => {
        if (!open && !busy) {
          onClose(schedule?.id);
        }
      }}
    >
      <DialogContent
        title={t("approve schedule")}
        closeLabel={t("close")}
        className="flex w-[min(36rem,calc(100vw-2rem))] flex-col overflow-hidden"
      >
        {schedule && (
          <ApprovalDialogBody
            key={schedule.id}
            initialSchedule={schedule}
            onClose={(id) => onClose(id)}
            onBusyChange={setBusy}
            onApproved={onApproved}
            onDeleted={onDeleted}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}
