/*
 * The outer tray top bar of the nested double-layer composer: shows where the
 * session runs (device, directory, git branch, and relay/latency when present)
 * plus compact run-context readouts (account, quota, context, checklist) on
 * the right. Pure presentational; owns no business logic or state mutations.
 */
import { DesktopIcon, FolderIcon, GitBranchIcon } from "@phosphor-icons/react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { deviceLabel, deviceNote } from "@/features/machines/device-picker";
import { ComposerQuota } from "@/features/sessions/composer-controls";
import { ChecklistChip, ContextRing } from "@/features/sessions/composer-status";
import type { FeedState } from "@/features/sessions/session-feed-pool";
import { cn } from "@/lib/cn";
import { basename } from "@/lib/format";
import { useInfoOf, useMachine } from "@/lib/machines/context";
import type { MachineInfo } from "@/lib/machines/runtime";

type Source = components["schemas"]["Source"];

/** Shared tray chip look: 32px tall, 4px corners (concentric inside 8px tray at 4px inset). */
export const TRAY_CHIP_CLASS =
  "inline-flex h-8 min-w-0 shrink-0 items-center gap-1.5 rounded-sm px-2.5 text-[13px] text-muted transition-colors hover:bg-hover hover:text-fg data-[popup-open]:bg-selected data-[popup-open]:text-fg disabled:cursor-default disabled:opacity-40 max-md:px-2";

/** Static (read-only) tray item: same 32px height and spacing without interactive hover fill. */
const TRAY_ITEM_CLASS =
  "inline-flex h-8 min-w-0 shrink-0 items-center gap-1.5 rounded-sm px-2 text-[13px] text-muted max-md:px-1.5";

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
      className={cn(TRAY_ITEM_CLASS, "max-w-44", offline && "text-danger")}
    >
      <DesktopIcon aria-hidden="true" className={cn("size-4 shrink-0", offline ? "text-danger" : "text-faint")} />
      <span className="truncate">{name}</span>
    </span>
  );
}

/** Right-aligned connection/relay status in the tray top bar (hidden on narrow mobile). */
function TrayConnectionStatus({ info }: { info: MachineInfo }) {
  const { t } = useTranslation();
  const offline = info.state === "offline";
  if (offline) {
    return (
      <span
        data-tray-latency=""
        data-signal="offline"
        className="hidden shrink-0 items-center gap-1.5 pl-1.5 font-mono text-2xs text-danger tabular-nums md:inline-flex"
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
      className="hidden shrink-0 items-center gap-1.5 pl-1.5 font-mono text-2xs text-faint tabular-nums md:inline-flex"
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
 * bar uses `py-[3px] pl-[1px] pr-2` so the leading 32px (`h-8`, `rounded-sm`
 * 4px) chip sits exactly 4px from both outer edges (`8 = 4 + 4` concentric).
 */
export function ComposerTrayTop({
  deviceControl,
  directoryControl,
  cwd,
  gitBranch,
  extra,
}: {
  /** Interactive device picker (new session with multiple devices); falls back to a static device label. */
  deviceControl?: ReactNode;
  /** Interactive directory chip (new session); falls back to a static directory label when `cwd` is set. */
  directoryControl?: ReactNode;
  /** Working directory for an existing session (omitted for instant chats). */
  cwd?: string | null;
  /** Git branch for an existing session, when known. */
  gitBranch?: string | null;
  /** Right-aligned run-context controls (account picker, quota gauges, context ring, checklist). */
  extra?: ReactNode;
}) {
  const machine = useMachine();
  const info = useInfoOf(machine);
  const dirName = cwd ? basename(cwd) || cwd : null;
  return (
    <div
      data-composer-tray-top=""
      className="flex min-h-[38px] min-w-0 items-center gap-0.5 overflow-x-auto py-[3px] pr-2 pl-[1px] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
    >
      {deviceControl ?? <TrayDeviceLabel info={info} />}
      {directoryControl ??
        (dirName && (
          <span data-tray-dir="" title={cwd ?? undefined} className={cn(TRAY_ITEM_CLASS, "max-w-44")}>
            <FolderIcon aria-hidden="true" className="size-4 shrink-0 text-faint" />
            <span className="truncate">{dirName}</span>
          </span>
        ))}
      {gitBranch && (
        <span data-tray-branch="" title={gitBranch} className={cn(TRAY_ITEM_CLASS, "max-w-48")}>
          <GitBranchIcon aria-hidden="true" className="size-4 shrink-0 text-faint" />
          <span className="truncate font-mono text-xs">{gitBranch}</span>
        </span>
      )}
      <span className="min-w-2 flex-1" />
      {extra && <div className="flex shrink-0 items-center gap-1">{extra}</div>}
      <TrayConnectionStatus info={info} />
    </div>
  );
}

/** Presentational tray top bar for an existing session composer. */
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
  return (
    <ComposerTrayTop
      cwd={chat ? null : detail.summary.cwd}
      gitBranch={detail.summary.gitBranch}
      extra={
        <>
          {stateIn && <ComposerQuota source={source} accountId={detail.account?.id ?? null} />}
          {stateIn && <ContextRing used={detail.contextTokens} contextWindow={detail.contextWindow} />}
          <ChecklistChip source={source} id={id} toolTick={toolTick} />
        </>
      }
    />
  );
}
