/*
 * The outer tray top bar of the nested double-layer composer: shows where the
 * session runs (device, directory, git branch, and relay/latency when present)
 * plus run-context readouts (account, quota, context, checklist) on the right.
 *
 * Below `40rem` (640px) tray container width (phones and narrow split panes),
 * right-side controls collapse into a single summary chip (`TraySummaryChip`)
 * instead of scrolling horizontally, while left-side items truncate safely so
 * long names never push the summary chip out of the tray.
 */
import { DesktopIcon, FolderIcon, GitBranchIcon } from "@phosphor-icons/react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { deviceLabel, deviceNote } from "@/features/machines/device-picker";
import { ComposerQuotaView, useComposerQuotaData, type ComposerQuotaData } from "@/features/sessions/composer-controls";
import { ChecklistChipView, ContextRing, useChecklist } from "@/features/sessions/composer-status";
import { TraySummaryChip, type TraySummaryData } from "@/features/sessions/composer-tray-summary";
import type { FeedState } from "@/features/sessions/session-feed-pool";
import { cn } from "@/lib/cn";
import { basename } from "@/lib/format";
import { useInfoOf, useMachine } from "@/lib/machines/context";
import type { MachineInfo } from "@/lib/machines/runtime";

type Source = components["schemas"]["Source"];
type Checklist = components["schemas"]["Checklist"];

/** Shared tray chip look: 32px tall, 4px corners (concentric inside 8px tray at 4px inset), truncatable. */
export const TRAY_CHIP_CLASS =
  "inline-flex h-8 min-w-0 shrink items-center gap-1.5 overflow-hidden rounded-sm px-2.5 text-ui text-muted transition-colors hover:bg-hover hover:text-fg data-[popup-open]:bg-selected data-[popup-open]:text-fg disabled:cursor-default disabled:opacity-40 max-md:px-1.5";

/** Static (read-only) tray item: same 32px height and truncation without interactive hover fill. */
const TRAY_ITEM_CLASS =
  "inline-flex h-8 min-w-0 shrink items-center gap-1.5 overflow-hidden rounded-sm px-2 text-ui text-muted max-md:px-1.5";

/** Compact device badge used when the device is fixed (existing session or single-device new session). */
export function TrayDeviceLabel({ info }: { info: MachineInfo }) {
  const { t, i18n } = useTranslation();
  const name = deviceLabel(info, t);
  const note = deviceNote(info, t, { lang: i18n.language });
  const offline = info.state === "offline";
  return (
    <span
      data-tray-device={info.key}
      data-signal={offline ? "offline" : undefined}
      title={note ? `${name} · ${note}` : name}
      className={cn(TRAY_ITEM_CLASS, "max-w-44 shrink-[0.5]", offline && "text-danger")}
    >
      <DesktopIcon aria-hidden="true" className={cn("size-4 shrink-0", offline ? "text-danger" : "text-faint")} />
      <span className="min-w-0 truncate">{name}</span>
    </span>
  );
}

/** Right-aligned connection/relay status in the wide tray top bar (in narrow widths it lives in TraySummaryChip). */
function TrayConnectionStatus({ info }: { info: MachineInfo }) {
  const { t } = useTranslation();
  const offline = info.state === "offline";
  if (offline) {
    return (
      <span
        data-tray-latency=""
        data-signal="offline"
        className="inline-flex shrink-0 items-center gap-1.5 pr-1.5 pl-1.5 font-mono text-2xs text-danger tabular-nums"
      >
        <span data-shape="dot" className="size-1.5 shrink-0 rounded-full bg-danger" />
        <span>{t("offline")}</span>
      </span>
    );
  }
  const path = info.path;
  if (!path || (path.rttMs === null && !path.relay)) return null;
  const parts: string[] = [];
  if (path.relay) parts.push(path.relay);
  if (path.rttMs !== null) parts.push(`${Math.round(path.rttMs)} ms`);
  return (
    <span
      data-tray-latency=""
      className="inline-flex shrink-0 items-center gap-1.5 pr-1.5 pl-1.5 font-mono text-2xs text-faint tabular-nums"
    >
      <span data-shape="dot" data-signal="online" className="size-1.5 shrink-0 rounded-full bg-ok" />
      <span>{parts.join(" · ")}</span>
    </span>
  );
}

/**
 * The tray top bar shared by session and new-session composers.
 *
 * Inside the outer tray (`rounded-xl` 8px, `border` 1px, `px-0.5` 2px), this
 * bar uses `py-[3px] px-[1px]` so both the leading top-left chip and the
 * narrow top-right summary chip (`h-8`, `rounded-sm` 4px) sit exactly 4px from
 * both outer edges (`8 = 4 + 4` concentric).
 */
export function ComposerTrayTop({
  deviceControl,
  directoryControl,
  cwd,
  gitBranch,
  extra,
  summary,
}: {
  /** Interactive device picker (new session with multiple devices); falls back to a static device label. */
  deviceControl?: ReactNode;
  /** Interactive directory chip (new session); falls back to a static directory label when `cwd` is set. */
  directoryControl?: ReactNode;
  /** Working directory for an existing session (omitted for instant chats). */
  cwd?: string | null;
  /** Git branch for an existing session, when known. */
  gitBranch?: string | null;
  /** Wide-layout right-aligned run-context controls (account picker, quota gauges, context ring, checklist). */
  extra?: ReactNode;
  /** Narrow-layout (< 40rem) summary data rendered as a single chip + popover. */
  summary?: TraySummaryData;
}) {
  const machine = useMachine();
  const info = useInfoOf(machine);
  const dirName = cwd ? basename(cwd) || cwd : null;
  return (
    <div
      data-composer-tray-top=""
      className="flex min-h-[38px] min-w-0 items-center gap-1 overflow-hidden px-[1px] py-[3px]"
    >
      <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-hidden">
        {deviceControl ?? <TrayDeviceLabel info={info} />}
        {directoryControl ??
          (dirName && (
            <span data-tray-dir="" title={cwd ?? undefined} className={cn(TRAY_ITEM_CLASS, "max-w-44")}>
              <FolderIcon aria-hidden="true" className="size-4 shrink-0 text-faint" />
              <span className="min-w-0 truncate">{dirName}</span>
            </span>
          ))}
        {gitBranch && (
          <span data-tray-branch="" title={gitBranch} className={cn(TRAY_ITEM_CLASS, "max-w-48 shrink-[2]")}>
            <GitBranchIcon aria-hidden="true" className="size-4 shrink-0 text-faint" />
            <span className="min-w-0 truncate font-mono text-xs">{gitBranch}</span>
          </span>
        )}
      </div>
      <div className="hidden shrink-0 items-center gap-1 @[40rem]/tray:flex">
        {extra && (
          <div data-tray-extra="" className="flex shrink-0 items-center gap-1">
            {extra}
          </div>
        )}
        <TrayConnectionStatus info={info} />
      </div>
      {summary && (
        <div className="flex shrink-0 items-center @[40rem]/tray:hidden">
          <TraySummaryChip info={info} summary={summary} />
        </div>
      )}
    </div>
  );
}

function SessionComposerTrayBody({
  detail,
  chat,
  checklist,
  quota,
  stateIn,
}: {
  detail: FeedState;
  chat: boolean;
  checklist: Checklist | null;
  quota: ComposerQuotaData | null;
  stateIn: boolean;
}) {
  return (
    <ComposerTrayTop
      cwd={chat ? null : detail.summary.cwd}
      gitBranch={detail.summary.gitBranch}
      extra={
        <>
          {quota && <ComposerQuotaView quota={quota} />}
          {stateIn && <ContextRing used={detail.contextTokens} contextWindow={detail.contextWindow} />}
          {checklist && <ChecklistChipView data={checklist} />}
        </>
      }
      summary={{
        kind: "session",
        quota,
        checklist,
        contextTokens: stateIn ? detail.contextTokens : null,
        contextWindow: detail.contextWindow,
      }}
    />
  );
}

/** Mounted only when `stateIn && source !== "acp"` so neither `useQuota` nor `useLocalAccountSupport` probes early. */
function LiveSessionComposerTray({
  source,
  detail,
  chat,
  checklist,
}: {
  source: Source;
  detail: FeedState;
  chat: boolean;
  checklist: Checklist | null;
}) {
  const quota = useComposerQuotaData(source, detail.account?.id ?? null);
  return <SessionComposerTrayBody detail={detail} chat={chat} checklist={checklist} quota={quota} stateIn />;
}

/** Presentational tray top bar for an existing session composer (lifts shared checklist once and mounts quota only when live). */
export function SessionComposerTray({
  source,
  id,
  detail,
  chat,
  toolTick,
  stateIn,
}: {
  source: Source;
  id: string;
  detail: FeedState;
  chat: boolean;
  toolTick: number;
  stateIn: boolean;
}) {
  // Checklist stays in the outer tray so wide and narrow layouts share one
  // refetch timer across stateIn changes; quota hooks mount only when stateIn.
  const checklist = useChecklist(source, id, toolTick);
  if (stateIn && source !== "acp") {
    return <LiveSessionComposerTray source={source} detail={detail} chat={chat} checklist={checklist} />;
  }
  return <SessionComposerTrayBody detail={detail} chat={chat} checklist={checklist} quota={null} stateIn={stateIn} />;
}
