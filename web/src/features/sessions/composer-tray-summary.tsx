/*
 * Narrow-width (< 40rem tray width) summary chip for the composer tray top bar.
 *
 * Collapses right-side run context (quota, context usage, task checklist,
 * connection/relay latency, and new-session account selection) into a single
 * non-scrolling chip that opens one flat popover — never nesting a popover
 * inside another popover. Surfaces offline, quota, context, staleness (`~`),
 * blocked, and signed-out alerts on the chip itself (V4: neutral at rest,
 * state colour only on alert).
 *
 * Consumes lifted quota and checklist snapshots from the parent tray so wide
 * and narrow layouts never mount duplicate queries or refetch timers.
 */
import { Popover as BasePopover } from "@base-ui/react/popover";
import { CaretDownIcon, GaugeIcon, StackIcon, WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { AccountRows, resolveAccountTrigger, type AccountRowsProps } from "@/features/accounts/account-picker";
import { quotaDoubtLabel } from "@/features/accounts/providers";
import { tightestWindow, type Quota } from "@/features/accounts/use-accounts";
import { deviceLabel, deviceNote } from "@/features/machines/device-picker";
import { ComposerQuotaPanel, type ComposerQuotaData } from "@/features/sessions/composer-controls";
import { ChecklistItems, contextPct, contextSignal, contextTone } from "@/features/sessions/composer-status";
import { cn } from "@/lib/cn";
import { formatInt } from "@/lib/format";
import type { MachineInfo } from "@/lib/machines/runtime";

type Checklist = components["schemas"]["Checklist"];

export interface SessionSummaryProps {
  kind: "session";
  quota: ComposerQuotaData | null;
  checklist: Checklist | null;
  contextTokens: number | null | undefined;
  contextWindow: number;
}

export interface NewSessionSummaryProps {
  kind: "new";
  account?: AccountRowsProps;
  quota?: Quota;
}

export type TraySummaryData = SessionSummaryProps | NewSessionSummaryProps;

type AlertLevel = "failed" | "warn" | null;

function worseAlert(a: AlertLevel, b: AlertLevel): AlertLevel {
  if (a === "failed" || b === "failed") return "failed";
  if (a === "warn" || b === "warn") return "warn";
  return null;
}

/** Connection + relay/latency readout rendered inside the narrow summary popover. */
function ConnectionSection({ info }: { info: MachineInfo }) {
  const { t, i18n } = useTranslation();
  const offline = info.state === "offline";
  const path = info.path;
  if (!offline && (!path || (path.rttMs === null && !path.relay))) return null;
  const note = deviceNote(info, t, { lang: i18n.language });
  const parts: string[] = [];
  if (path?.relay) parts.push(path.relay);
  if (path && path.rttMs !== null) parts.push(`${Math.round(path.rttMs)} ms`);
  return (
    <div data-summary-section="connection" className="flex flex-col gap-1">
      <div className="text-xs font-medium text-faint first-letter:uppercase">{t("connection")}</div>
      <div className="flex items-center justify-between gap-2 rounded-sm border border-border px-2.5 py-1.5 font-mono text-2xs">
        <span className="flex min-w-0 items-center gap-1.5 text-fg">
          <span
            data-shape="dot"
            data-signal={offline ? "offline" : "online"}
            className={cn("size-1.5 shrink-0 rounded-full", offline ? "bg-danger" : "bg-ok")}
          />
          <span className="truncate">{deviceLabel(info, t)}</span>
        </span>
        <span
          data-signal={offline ? "offline" : undefined}
          className={cn("shrink-0 tabular-nums", offline ? "text-danger" : "text-faint")}
        >
          {offline ? (note ?? t("offline")) : parts.join(" · ")}
        </span>
      </div>
    </div>
  );
}

/** Narrow summary chip for an existing session: quota + context + checklist. */
function SessionTraySummaryChip({
  data,
  inline = false,
}: {
  data: SessionSummaryProps;
  inline?: boolean;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const { quota: activeQuota, checklist } = data;
  const pct = contextPct(data.contextTokens, data.contextWindow);

  if (!activeQuota && pct === null && !checklist) return null;

  const tightest = activeQuota ? tightestWindow(activeQuota.gaugeWindows) : null;
  const windowDoubt = tightest ? (activeQuota?.gaugeDoubt ?? null) : null;
  const quotaAlert: AlertLevel = activeQuota?.isBlocked || (tightest && tightest.remainingPercent <= 10)
    ? "failed"
    : (tightest && tightest.remainingPercent <= 30) || windowDoubt
      ? "warn"
      : null;
  const ctxAlert: AlertLevel = pct !== null ? contextSignal(pct) : null;
  const alert: AlertLevel = worseAlert(quotaAlert, ctxAlert);

  const formatQuotaPct = (p: number) =>
    `${Math.round(p)}%${windowDoubt ? "~" : ""}${activeQuota?.isBlocked ? "!" : ""}`;

  const chipText = quotaAlert && tightest
    ? formatQuotaPct(tightest.remainingPercent)
    : activeQuota?.isBlocked
      ? t("blocked")
      : ctxAlert && pct !== null
        ? `${Math.round(pct)}%`
        : tightest
          ? formatQuotaPct(tightest.remainingPercent)
          : pct !== null
            ? `${Math.round(pct)}%`
            : checklist
              ? `${checklist.done}/${checklist.total}`
              : "";

  return (
    <SummaryPopoverShell
      open={open}
      onOpenChange={setOpen}
      alert={alert}
      label={chipText}
      title={windowDoubt ?? undefined}
      inline={inline}
    >
      {pct !== null && data.contextTokens !== null && data.contextTokens !== undefined && (
        <div data-summary-section="context" className="flex flex-col gap-1">
          <div className="text-xs font-medium text-faint first-letter:uppercase">{t("context")}</div>
          <div
            data-signal={ctxAlert ?? undefined}
            className="flex flex-col gap-1 rounded-sm border border-border px-2.5 py-1.5 font-mono text-2xs"
          >
            <div className="flex items-center justify-between gap-2">
              <span className={cn("flex items-center gap-1.5 tabular-nums", contextTone(pct))}>
                <StackIcon aria-hidden="true" className="size-3 shrink-0" />
                <span>{Math.round(pct)}%</span>
              </span>
              <span className="text-faint tabular-nums">
                {formatInt(data.contextTokens)} / {formatInt(data.contextWindow)}
              </span>
            </div>
            <div className="h-1 w-full bg-border">
              <div className={cn("h-full", pct > 85 ? "bg-danger" : pct >= 60 ? "bg-warn" : "bg-fg/70")} style={{ width: `${pct}%` }} />
            </div>
          </div>
        </div>
      )}
      {activeQuota && (
        <div data-summary-section="quota" className="flex flex-col gap-1">
          <div className="text-xs font-medium text-faint first-letter:uppercase">{t("subscription quota")}</div>
          <ComposerQuotaPanel quota={activeQuota} />
        </div>
      )}
      {checklist && (
        <div data-summary-section="checklist" className="flex flex-col gap-1">
          <div className="flex items-center justify-between text-xs font-medium text-faint">
            <span className="first-letter:uppercase">{t("task checklist")}</span>
            <span className="font-mono text-2xs tabular-nums">
              {checklist.done}/{checklist.total}
            </span>
          </div>
          <div className="rounded-sm border border-border px-2.5 py-2">
            <ChecklistItems items={checklist.items} />
          </div>
        </div>
      )}
    </SummaryPopoverShell>
  );
}

/** Narrow summary chip for the new-session view: account rows + connection/relay status. */
function NewSessionTraySummaryChip({
  info,
  data,
}: {
  info: MachineInfo;
  data: NewSessionSummaryProps;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const offline = info.state === "offline";
  const hasConnection = offline || Boolean(info.path && (info.path.rttMs !== null || info.path.relay));
  const account = data.account;
  if (!account && !hasConnection) return null;

  const resolved = account ? resolveAccountTrigger(account, data.quota, t) : null;
  const summaryWin = resolved?.summary ?? null;
  const signedOut = resolved?.signedOutPick ?? false;
  const windowDoubt = summaryWin ? (resolved?.doubt ?? null) : null;
  const blocked = resolved?.blocked ?? false;
  const doubtTitle = windowDoubt ? quotaDoubtLabel(windowDoubt, t) : null;

  const quotaAlert: AlertLevel = blocked || (summaryWin && summaryWin.remainingPercent <= 10)
    ? "failed"
    : signedOut || windowDoubt !== null || (summaryWin && summaryWin.remainingPercent <= 30)
      ? "warn"
      : null;
  const alert: AlertLevel = worseAlert(offline ? "failed" : null, quotaAlert);

  const chipLabel = offline
    ? t("offline")
    : resolved
      ? resolved.shortLabel
      : info.path?.rttMs !== null && info.path?.rttMs !== undefined
        ? `${Math.round(info.path.rttMs)} ms`
        : t("account");
  const chipMetric = offline
    ? undefined
    : summaryWin
      ? `${Math.round(summaryWin.remainingPercent)}%${windowDoubt ? "~" : ""}${blocked ? "!" : ""}`
      : blocked
        ? "!"
        : undefined;

  return (
    <SummaryPopoverShell
      open={open}
      onOpenChange={setOpen}
      alert={alert}
      label={chipLabel}
      metric={chipMetric}
      title={doubtTitle ?? undefined}
    >
      <ConnectionSection info={info} />
      {account && (
        <div data-summary-section="account" className="flex flex-col gap-1">
          <div className="text-xs font-medium text-faint first-letter:uppercase">{t("account")}</div>
          <AccountRows
            {...account}
            onSelect={(id) => {
              account.onSelect(id);
              setOpen(false);
            }}
          />
        </div>
      )}
    </SummaryPopoverShell>
  );
}

/** Shared trigger + flat popover shell for the narrow tray summary chip. */
function SummaryPopoverShell({
  open,
  onOpenChange,
  alert,
  label,
  metric,
  title,
  inline = false,
  children,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  alert: AlertLevel;
  label: string;
  metric?: string;
  title?: string;
  /** True when rendered inside the bottom composer toolbar rather than the tray top bar. */
  inline?: boolean;
  children: React.ReactNode;
}) {
  const { t } = useTranslation();
  const tone =
    alert === "failed"
      ? "text-danger hover:text-danger data-[popup-open]:text-danger"
      : alert === "warn"
        ? "text-warn-fg hover:text-warn-fg data-[popup-open]:text-warn-fg"
        : "text-muted hover:text-fg data-[popup-open]:text-fg";
  return (
    <BasePopover.Root open={open} onOpenChange={onOpenChange}>
      <BasePopover.Trigger
        type="button"
        data-tray-summary=""
        data-signal={alert ?? undefined}
        aria-label={t("run details")}
        title={title ? `${t("run details")} · ${title}` : t("run details")}
        className={cn(
          "group inline-flex max-w-36 shrink-0 cursor-pointer items-center gap-1 rounded-sm font-mono text-2xs transition-colors hover:bg-hover data-[popup-open]:bg-selected",
          inline ? "h-7.5 px-2 max-md:px-1.5" : "h-8 px-2",
          tone,
        )}
      >
        {alert ? (
          <WarningIcon aria-hidden="true" className="size-3.5 shrink-0" />
        ) : (
          <GaugeIcon aria-hidden="true" className="size-3.5 shrink-0 text-faint" />
        )}
        {label && <span className="min-w-0 truncate tabular-nums">{label}</span>}
        {metric && (
          <span
            className={cn(
              "shrink-0 tabular-nums",
              alert === "failed" ? "text-danger" : alert === "warn" ? "text-warn-fg" : "text-faint",
            )}
          >
            · {metric}
          </span>
        )}
        <CaretDownIcon
          aria-hidden="true"
          data-summary-caret=""
          className={cn(
            "size-2.5 shrink-0 text-faint transition-transform duration-150 ease-out group-data-[popup-open]:rotate-180",
            inline && "@max-[25rem]/tray:hidden",
          )}
        />
      </BasePopover.Trigger>
      <BasePopover.Portal>
        <BasePopover.Positioner
          side="top"
          align={inline ? "center" : "end"}
          sideOffset={inline ? 8 : 10}
          collisionPadding={8}
          collisionAvoidance={{ side: "flip", align: "shift" }}
          className="z-50 outline-none"
        >
          <BasePopover.Popup
            data-tray-summary-popover=""
            className="popup-motion flex max-h-[min(var(--available-height),24rem)] w-80 max-w-[min(var(--available-width),calc(100vw-1rem))] flex-col gap-3 overflow-y-auto overscroll-contain rounded-md border border-border-pop bg-pop p-2.5 text-fg shadow-popover outline-none"
          >
            {children}
          </BasePopover.Popup>
        </BasePopover.Positioner>
      </BasePopover.Portal>
    </BasePopover.Root>
  );
}

/** Narrow-width tray summary chip dispatcher. */
export function TraySummaryChip({
  info,
  summary,
  inline = false,
}: {
  info: MachineInfo;
  summary: TraySummaryData;
  inline?: boolean;
}) {
  return summary.kind === "session" ? (
    <SessionTraySummaryChip data={summary} inline={inline} />
  ) : (
    <NewSessionTraySummaryChip info={info} data={summary} />
  );
}
