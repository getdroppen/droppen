/*
 * The outer tray top bar of the nested double-layer composer:
 * - New sessions show where the session runs on the left (device, relay/latency
 *   status right after the device, directory, git branch) and account on the right.
 * - Existing sessions show only run-context readouts (quota, context, checklist)
 *   on the right at >= 40rem tray width, and omit the top bar entirely when all
 *   three are absent or below 40rem (where the summary chip moves into the
 *   bottom toolbar right after the effort chip).
 *
 * Below `40rem` (640px) tray container width (phones and narrow split panes),
 * new-session right-side controls collapse into `TraySummaryChip` in the top
 * bar while existing-session run context renders as `SessionNarrowSummaryChip`
 * in the bottom toolbar so the top bar takes 0px height.
 */
import { DesktopIcon, FolderIcon, GitBranchIcon } from "@phosphor-icons/react";
import { createContext, useContext, useMemo, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { deviceLabel, deviceNote } from "@/features/machines/device-picker";
import { ComposerQuotaView, useComposerQuotaState, type ComposerQuotaData } from "@/features/sessions/composer-controls";
import { ComposerSafeStatus } from "@/features/sessions/composer-safe-status";
import { ChecklistChipView, ContextRing, contextPct, useChecklistState } from "@/features/sessions/composer-status";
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

/** Connection/relay status shown in the new-session tray top-left (in narrow widths it lives in TraySummaryChip). */
function TrayConnectionStatus({ info, className }: { info: MachineInfo; className?: string }) {
  const { t } = useTranslation();
  const offline = info.state === "offline";
  if (offline) {
    return (
      <span
        data-tray-latency=""
        data-signal="offline"
        className={cn("inline-flex h-8 shrink-0 items-center gap-1.5 px-1.5 font-mono text-2xs text-danger tabular-nums", className)}
      >
        <span data-shape="dot" className="size-1.5 shrink-0 rounded-full bg-danger" />
        <span>{t("offline")}</span>
      </span>
    );
  }
  const path = info.path;
  if (!path || (path.rttMs === null && !path.relay)) return null;
  const rtt = path.rttMs !== null ? `${Math.round(path.rttMs)} ms` : null;
  const label = [path.relay, rtt].filter(Boolean).join(" · ");
  return (
    <span
      data-tray-latency=""
      title={label}
      className={cn(
        "inline-flex h-8 min-w-0 max-w-52 shrink-[0.5] items-center gap-1.5 overflow-hidden px-1.5 font-mono text-2xs text-faint tabular-nums",
        className,
      )}
    >
      <span data-shape="dot" data-signal="online" className="size-1.5 shrink-0 rounded-full bg-ok" />
      <span className="flex min-w-0 items-center gap-1">
        {path.relay && (
          <span data-tray-relay="" className="min-w-0 truncate">
            {path.relay}
          </span>
        )}
        {rtt && (
          <span data-tray-rtt="" className="shrink-0 whitespace-nowrap">
            {path.relay ? `· ${rtt}` : rtt}
          </span>
        )}
      </span>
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
  showWhere = true,
  wideOnly = false,
  deviceControl,
  directoryControl,
  cwd,
  gitBranch,
  extra,
  summary,
}: {
  /** Show device, directory, branch, and connection status in the top-left (new session only; omitted on existing sessions). */
  showWhere?: boolean;
  /** Hide the entire top bar (and its outer tray chrome) below `40rem` tray width (existing sessions whose narrow chip lives in the bottom toolbar). */
  wideOnly?: boolean;
  /** Interactive device picker (new session with multiple devices); falls back to a static device label. */
  deviceControl?: ReactNode;
  /** Interactive directory chip (new session); falls back to a static directory label when `cwd` is set. */
  directoryControl?: ReactNode;
  /** Working directory (when `showWhere` is true and no interactive directory control is supplied). */
  cwd?: string | null;
  /** Git branch (when `showWhere` is true and known). */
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
      data-composer-tray-top={wideOnly ? "wide" : "always"}
      className={cn(
        "min-h-[38px] min-w-0 items-center gap-1 overflow-hidden px-[1px] py-[3px]",
        wideOnly ? "hidden @[40rem]/tray:flex" : "flex",
      )}
    >
      {showWhere && (
        <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-hidden">
          {deviceControl ?? <TrayDeviceLabel info={info} />}
          <TrayConnectionStatus info={info} className="hidden @[40rem]/tray:inline-flex" />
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
      )}
      {extra && (
        <div className="ml-auto hidden shrink-0 items-center gap-1 @[40rem]/tray:flex">
          <div data-tray-extra="" className="flex shrink-0 items-center gap-1">
            {extra}
          </div>
        </div>
      )}
      {summary && (
        <div className="ml-auto flex shrink-0 items-center @[40rem]/tray:hidden">
          <TraySummaryChip info={info} summary={summary} />
        </div>
      )}
    </div>
  );
}

export interface SessionTraySnapshot {
  source: Source;
  info: MachineInfo;
  detail: FeedState;
  checklist: Checklist | null;
  quota: ComposerQuotaData | null;
  loading: boolean;
  stateIn: boolean;
}

const SessionTrayContext = createContext<SessionTraySnapshot | null>(null);

/** Read the lifted existing-session tray snapshot from the nearest provider, if any. */
export function useSessionTraySnapshot(): SessionTraySnapshot | null {
  return useContext(SessionTrayContext);
}

/** Mounted only when `stateIn && source !== "acp"` so neither `useQuota` nor `useLocalAccountSupport` probes early. */
function LiveSessionTrayStateProvider({
  source,
  info,
  detail,
  checklist,
  checklistLoading,
  safeStatus,
  children,
}: {
  source: Source;
  info: MachineInfo;
  detail: FeedState;
  checklist: Checklist | null;
  checklistLoading: boolean;
  safeStatus: boolean;
  children: ReactNode;
}) {
  const quotaState = useComposerQuotaState(source, detail.account?.id ?? null);
  const value = useMemo<SessionTraySnapshot>(
    () => ({
      source,
      info,
      detail,
      checklist,
      quota: quotaState.data,
      loading: checklistLoading || quotaState.loading,
      stateIn: true,
    }),
    [source, info, detail, checklist, quotaState.data, checklistLoading, quotaState.loading],
  );
  return (
    <SessionTrayContext.Provider value={value}>
      {children}
      {safeStatus && <ComposerSafeStatus snapshot={value} />}
    </SessionTrayContext.Provider>
  );
}

/**
 * Lifts shared existing-session checklist and quota queries once so both the
 * wide tray top bar (`>= 40rem`) and the narrow bottom-toolbar summary chip
 * (`< 40rem`) read the same snapshot without duplicate subscriptions or timers.
 */
export function SessionTrayStateProvider({
  source,
  id,
  detail,
  toolTick,
  stateIn,
  safeStatus = true,
  children,
}: {
  source: Source;
  id: string;
  detail: FeedState;
  toolTick: number;
  stateIn: boolean;
  /** Mount the phone bottom-inset account/quota line alongside the composer (off for standalone tray mounts). */
  safeStatus?: boolean;
  children: ReactNode;
}) {
  // Checklist stays in the provider so wide and narrow layouts share one
  // refetch timer across stateIn changes; quota hooks mount only when stateIn.
  const info = useInfoOf(useMachine());
  const checklistState = useChecklistState(source, id, toolTick);
  const loading = info.state !== "offline" && checklistState.loading;
  const fallbackValue = useMemo<SessionTraySnapshot>(
    () => ({
      source,
      info,
      detail,
      checklist: checklistState.data,
      quota: null,
      loading,
      stateIn,
    }),
    [source, info, detail, checklistState.data, loading, stateIn],
  );
  if (stateIn && source !== "acp") {
    return (
      <LiveSessionTrayStateProvider
        source={source}
        info={info}
        detail={detail}
        checklist={checklistState.data}
        checklistLoading={checklistState.loading}
        safeStatus={safeStatus}
      >
        {children}
      </LiveSessionTrayStateProvider>
    );
  }
  return <SessionTrayContext.Provider value={fallbackValue}>{children}</SessionTrayContext.Provider>;
}

function SessionComposerTrayBody({ detail, checklist, quota, loading, stateIn }: Omit<SessionTraySnapshot, "info" | "source">) {
  const hasContext = stateIn && contextPct(detail.contextTokens, detail.contextWindow) !== null;
  const hasContent = Boolean(quota || hasContext || checklist);
  if (!hasContent && !loading) return null;
  return (
    <ComposerTrayTop
      showWhere={false}
      wideOnly
      extra={
        hasContent ? (
          <>
            {quota && <ComposerQuotaView quota={quota} />}
            {hasContext && <ContextRing used={detail.contextTokens} contextWindow={detail.contextWindow} />}
            {checklist && <ChecklistChipView data={checklist} />}
          </>
        ) : undefined
      }
    />
  );
}

function SessionComposerTrayFromContext() {
  const snapshot = useContext(SessionTrayContext);
  if (!snapshot) return null;
  return <SessionComposerTrayBody {...snapshot} />;
}

/**
 * Presentational tray top bar for an existing session composer (`>= 40rem` only).
 * Consumes `SessionTrayStateProvider` when present, or lifts state directly when
 * mounted standalone.
 */
export function SessionComposerTray(
  props:
    | {
        source: Source;
        id: string;
        detail: FeedState;
        toolTick: number;
        stateIn: boolean;
      }
    | Record<string, never>,
) {
  const snapshot = useContext(SessionTrayContext);
  if (snapshot) return <SessionComposerTrayBody {...snapshot} />;
  if (!("source" in props) || !props.source) return null;
  return (
    <SessionTrayStateProvider
      source={props.source}
      id={props.id}
      detail={props.detail}
      toolTick={props.toolTick}
      stateIn={props.stateIn}
      safeStatus={false}
    >
      <SessionComposerTrayFromContext />
    </SessionTrayStateProvider>
  );
}

/**
 * Narrow-width (`< 40rem`) existing-session summary chip rendered inside the
 * bottom composer toolbar right after effort so the top bar takes 0px height.
 */
export function SessionNarrowSummaryChip() {
  const snapshot = useContext(SessionTrayContext);
  if (!snapshot) return null;
  const { info, detail, checklist, quota, stateIn } = snapshot;
  const hasContext = stateIn && contextPct(detail.contextTokens, detail.contextWindow) !== null;
  if (!quota && !hasContext && !checklist) return null;
  return (
    <span data-composer-narrow-summary="" className="inline-flex shrink-0 items-center @[40rem]/tray:hidden">
      <TraySummaryChip
        info={info}
        inline
        summary={{
          kind: "session",
          quota,
          checklist,
          contextTokens: stateIn ? detail.contextTokens : null,
          contextWindow: detail.contextWindow,
        }}
      />
    </span>
  );
}
