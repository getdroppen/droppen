/*
 * Pure status calculation and wording for session permission changes.
 *
 * One function drives both the permission picker (dot + option hints) and the
 * pending bar above the composer, so they can never disagree about whether a
 * pick is in force, waiting, or eligible for "Apply now".
 */
import type { components } from "@/api/schema";

/**
 * Turbo, for an ACP/Antigravity session: the server restarts that session's
 * agent process with its skip-all-permissions flag. Offered only where that
 * flag is known, after the agent's own modes, and never stored as a default.
 */
export const TURBO_PERMISSION = "turbo";

/**
 * Permission modes that drop the guard rails, drawn in the danger colour
 * wherever they are picked.
 */
export const DANGER_PERMISSIONS = new Set([
  "bypassPermissions",
  "full-access",
  "danger-full-access",
  "bypass-all",
  "yolo",
  TURBO_PERMISSION,
]);

type ResidentInfo = NonNullable<components["schemas"]["ResidentInfo"]>;
type Source = components["schemas"]["Source"];

/** Narrow slice of `ResidentInfo` needed to judge permission status. */
export type PermissionResident = Pick<
  ResidentInfo,
  "phase" | "permissionMode" | "background" | "scheduled" | "asking" | "turbo" | "awaitingBackground"
> &
  Partial<Pick<ResidentInfo, "requestedPermissionMode" | "queued" | "queuedMessages" | "turnStartedAt">>;

export type PermissionNoticeKind =
  | "claude-idle"
  | "claude-idle-tasks"
  | "claude-busy"
  | "claude-unavailable"
  | "next-turn"
  | "turbo-restarting"
  | "turbo-pending-on"
  | "turbo-pending-off"
  | "turbo-pending-on-idle"
  | "turbo-pending-off-idle";

export type ApplyDisabledReason = "turn-running" | "pending-approval";

export interface PermissionStatusInput {
  source: Source;
  /** The permission id currently picked in the composer. */
  picked: string;
  /** Live process state, or null/undefined when no process is running. */
  resident: PermissionResident | null | undefined;
  /** Whether a permission approval card or pending question blocks replacing the process. */
  hasPendingApproval?: boolean;
  /** Whether a turn/injection is running (guards against state-frame lag). */
  turnRunning?: boolean;
  /** True while an idle Turbo toggle is restarting the agent before `resident.turbo.on` flips. */
  turboRestarting?: boolean;
  /**
   * True when the head of the server queue is already parked for a settings
   * change (`resident.awaitingBackground`). In that state the queue row owns
   * the explanation and restart action, so the pending bar stays hidden while
   * the picker keeps its pending dot and dropdown labels.
   */
  hasParkedQueueHead?: boolean;
  /** Fallback flags for callers without `resident` (e.g. legacy tests or older servers). */
  turboFallback?: {
    stillOn?: boolean;
    pending?: boolean;
    unavailable?: boolean;
  };
}

export interface PermissionStatus {
  /** The mode currently in force on the live process, or null when unknown / no process. */
  effective: string | null;
  /** The currently selected mode id. */
  picked: string;
  /** True when a live process is running a known mode different from `picked` and waiting to take `picked`. */
  pending: boolean;
  /**
   * True when a Claude process was already launched with `picked`
   * (`requestedPermissionMode === picked`), yet the CLI downgraded itself to
   * another `effective` mode (e.g. `auto` on an unsupported model falling back
   * to `default`), so restarting would only downgrade again.
   */
  unavailable: boolean;
  /** Which explanation bar (if any) to display above the composer. */
  noticeKind: PermissionNoticeKind | null;
  /** True when `pending` is true but the parked queue head owns the banner & action. */
  suppressedByParkedHead: boolean;
  /** Whether the "Apply now" button is rendered (enabled or disabled). */
  showApply: boolean;
  /** Whether the "Apply now" button can be clicked right now. */
  canApply: boolean;
  /** Why "Apply now" is disabled, when `showApply && !canApply`. */
  applyDisabledReason: ApplyDisabledReason | null;
  /** Whether clicking "Apply now" must ask for confirmation first. */
  needsConfirm: boolean;
  /** Live background tasks that replacing/retiring the process would end. */
  backgroundCount: number;
  /** Live session-only scheduled tasks (`/loop`, scheduled wakeup) that replacing would end. */
  scheduledCount: number;
  /** Process is still running Turbo after the user picked another mode. */
  turboStillOn: boolean;
  /** User picked Turbo while the process is not yet running with it. */
  turboPending: boolean;
  /** The agent failed to start with its skip-all flag and fell back. */
  turboUnavailable: boolean;
  /** Idle Turbo toggle is actively restarting the agent right now. */
  restartingAgent: boolean;
}

const NONE_STATUS = (
  picked: string,
  extra: Partial<PermissionStatus> = {},
): PermissionStatus => ({
  effective: null,
  picked,
  pending: false,
  unavailable: false,
  noticeKind: null,
  suppressedByParkedHead: false,
  showApply: false,
  canApply: false,
  applyDisabledReason: null,
  needsConfirm: false,
  backgroundCount: 0,
  scheduledCount: 0,
  turboStillOn: false,
  turboPending: false,
  turboUnavailable: false,
  restartingAgent: false,
  ...extra,
});

function effectiveModeOf(resident: PermissionResident, picked: string): string | null {
  if (typeof resident.permissionMode === "string" && resident.permissionMode.trim() !== "") {
    return resident.permissionMode;
  }
  if (resident.turbo?.on === true) {
    return TURBO_PERMISSION;
  }
  if (resident.turbo?.on === false && resident.turbo.mode && picked === TURBO_PERMISSION) {
    return resident.turbo.mode;
  }
  return null;
}

/**
 * Whether `resident` currently has a queued head message parked behind
 * background work because of a settings change.
 */
export function hasParkedHeadOf(resident: PermissionResident | null | undefined): boolean {
  if (!resident?.awaitingBackground) return false;
  if (Array.isArray(resident.queuedMessages)) {
    return resident.queuedMessages.some((m) => !m.steered);
  }
  return true;
}

/**
 * Derive the complete permission pending/apply state from engine, live process,
 * and picked permission.
 */
export function permissionStatus(input: PermissionStatusInput): PermissionStatus {
  const {
    source,
    picked,
    resident,
    hasPendingApproval = false,
    turnRunning = false,
    turboRestarting = false,
    hasParkedQueueHead,
    turboFallback,
  } = input;

  if (!resident) {
    if (turboFallback?.unavailable) return NONE_STATUS(picked, { turboUnavailable: true });
    if (turboFallback?.stillOn) {
      return NONE_STATUS(picked, { turboStillOn: true, noticeKind: "turbo-pending-off" });
    }
    if (turboFallback?.pending) {
      return NONE_STATUS(picked, { turboPending: true, noticeKind: "turbo-pending-on" });
    }
    return NONE_STATUS(picked);
  }

  const turboUnavailable = resident.turbo?.unavailable === true;
  if (turboUnavailable) {
    return NONE_STATUS(picked, { turboUnavailable: true });
  }

  const effective = effectiveModeOf(resident, picked);
  if (!effective || !picked || effective === picked) {
    return NONE_STATUS(picked, { effective });
  }

  const backgroundCount = Math.max(0, resident.background ?? 0);
  const scheduledCount = Math.max(0, resident.scheduled ?? 0);
  const awaitingApproval = hasPendingApproval || resident.asking === true;
  const turnInFlight = resident.phase === "working" || resident.phase === "starting" || turnRunning;
  const parkedHead = hasParkedQueueHead ?? hasParkedHeadOf(resident);

  const isTurboTransition =
    (source === "agy" || resident.turbo != null) &&
    (picked === TURBO_PERMISSION || effective === TURBO_PERMISSION);

  if (isTurboTransition) {
    const turboStillOn = effective === TURBO_PERMISSION && picked !== TURBO_PERMISSION;
    const turboPending = picked === TURBO_PERMISSION && effective !== TURBO_PERMISSION;
    const restartingAgent = turboRestarting || resident.phase === "starting";
    const noticeKind: PermissionNoticeKind = restartingAgent
      ? "turbo-restarting"
      : resident.phase === "working" || turnRunning || awaitingApproval
        ? turboStillOn
          ? "turbo-pending-off"
          : "turbo-pending-on"
        : turboStillOn
          ? "turbo-pending-off-idle"
          : "turbo-pending-on-idle";

    return {
      effective,
      picked,
      pending: true,
      unavailable: false,
      noticeKind,
      suppressedByParkedHead: false,
      showApply: false,
      canApply: false,
      applyDisabledReason: null,
      needsConfirm: false,
      backgroundCount,
      scheduledCount,
      turboStillOn,
      turboPending,
      turboUnavailable: false,
      restartingAgent,
    };
  }

  if (source === "claude") {
    if (parkedHead) {
      return {
        effective,
        picked,
        pending: true,
        unavailable: false,
        noticeKind: null,
        suppressedByParkedHead: true,
        showApply: false,
        canApply: false,
        applyDisabledReason: null,
        needsConfirm: false,
        backgroundCount,
        scheduledCount,
        turboStillOn: false,
        turboPending: false,
        turboUnavailable: false,
        restartingAgent: false,
      };
    }

    const requested =
      typeof resident.requestedPermissionMode === "string" && resident.requestedPermissionMode.trim() !== ""
        ? resident.requestedPermissionMode.trim()
        : null;
    if (requested !== null && requested === picked && effective !== requested) {
      return {
        effective,
        picked,
        pending: false,
        unavailable: true,
        noticeKind: "claude-unavailable",
        suppressedByParkedHead: false,
        showApply: false,
        canApply: false,
        applyDisabledReason: null,
        needsConfirm: false,
        backgroundCount,
        scheduledCount,
        turboStillOn: false,
        turboPending: false,
        turboUnavailable: false,
        restartingAgent: false,
      };
    }

    if (awaitingApproval || turnInFlight) {
      return {
        effective,
        picked,
        pending: true,
        unavailable: false,
        noticeKind: "claude-busy",
        suppressedByParkedHead: false,
        showApply: true,
        canApply: false,
        applyDisabledReason: awaitingApproval ? "pending-approval" : "turn-running",
        needsConfirm: false,
        backgroundCount,
        scheduledCount,
        turboStillOn: false,
        turboPending: false,
        turboUnavailable: false,
        restartingAgent: false,
      };
    }

    const needsConfirm = backgroundCount > 0 || scheduledCount > 0;
    return {
      effective,
      picked,
      pending: true,
      unavailable: false,
      noticeKind: needsConfirm ? "claude-idle-tasks" : "claude-idle",
      suppressedByParkedHead: false,
      showApply: true,
      canApply: true,
      applyDisabledReason: null,
      needsConfirm,
      backgroundCount,
      scheduledCount,
      turboStillOn: false,
      turboPending: false,
      turboUnavailable: false,
      restartingAgent: false,
    };
  }

  return {
    effective,
    picked,
    pending: true,
    unavailable: false,
    noticeKind: "next-turn",
    suppressedByParkedHead: false,
    showApply: false,
    canApply: false,
    applyDisabledReason: null,
    needsConfirm: false,
    backgroundCount,
    scheduledCount,
    turboStillOn: false,
    turboPending: false,
    turboUnavailable: false,
    restartingAgent: false,
  };
}

/**
 * Suppress the generic "working on your message / Stop" activity bar only when
 * this browser explicitly initiated an idle Turbo toggle (`turboRestarting`).
 * A message dequeued while Turbo is pending also puts the resident in
 * `phase: "starting"` before the turn starts, and must keep the activity bar
 * (and its Stop button) visible.
 */
export function effectiveActivityBanner<T extends { kind: string; queued: number }>(
  banner: T | null,
  input: PermissionStatusInput,
): T | null {
  if (!input.turboRestarting) return banner;
  if (!banner || banner.kind !== "working" || banner.queued > 0 || input.turnRunning) {
    return banner;
  }
  if (input.resident?.turnStartedAt) return banner;
  return permissionStatus(input).restartingAgent ? null : banner;
}

type TranslateFn = (key: string, opts?: Record<string, unknown>) => string;

function labelOf(id: string | null, labels?: ReadonlyMap<string, string>): string {
  if (!id) return "";
  return labels?.get(id) ?? id;
}

function backgroundPhrase(n: number, t: TranslateFn): string {
  return n === 1 ? t("1 background task") : t("{{n}} background tasks", { n });
}

function scheduledPhrase(n: number, t: TranslateFn): string {
  return n === 1 ? t("1 scheduled task") : t("{{n}} scheduled tasks", { n });
}

/** Human-readable explanation for the pending bar above the composer. */
export function formatPermissionNotice(
  status: PermissionStatus,
  t: TranslateFn,
  labels?: ReadonlyMap<string, string>,
): string | null {
  if (!status.noticeKind) return null;
  const picked = labelOf(status.picked, labels);
  const effective = labelOf(status.effective, labels);

  switch (status.noticeKind) {
    case "claude-idle":
      return t("Selected {{picked}}, process still running {{effective}}; restarts on the next message.", {
        picked,
        effective,
      });
    case "claude-idle-tasks": {
      const { backgroundCount: bg, scheduledCount: sched } = status;
      if (bg > 0 && sched > 0) {
        return t(
          "Selected {{picked}}, process still running {{effective}}; next message waits for {{bgLabel}}; applying now stops {{bgLabel}} and {{schedLabel}}.",
          { picked, effective, bgLabel: backgroundPhrase(bg, t), schedLabel: scheduledPhrase(sched, t) },
        );
      }
      if (bg > 0) {
        return bg === 1
          ? t(
              "Selected {{picked}}, process still running {{effective}}; next message waits for 1 background task to finish; applying now stops it.",
              { picked, effective },
            )
          : t(
              "Selected {{picked}}, process still running {{effective}}; next message waits for {{bg}} background tasks to finish; applying now stops them.",
              { picked, effective, bg },
            );
      }
      return sched === 1
        ? t(
            "Selected {{picked}}, process still running {{effective}}; restarts on the next message; applying now stops 1 scheduled task.",
            { picked, effective },
          )
        : t(
            "Selected {{picked}}, process still running {{effective}}; restarts on the next message; applying now stops {{sched}} scheduled tasks.",
            { picked, effective, sched },
          );
    }
    case "claude-busy":
      return t("Selected {{picked}}, process still running {{effective}}; takes effect on the next message after this turn ends.", {
        picked,
        effective,
      });
    case "claude-unavailable":
      return t(
        "{{picked}} is not supported by the current model; process is running {{effective}}. Switch models or choose another mode.",
        { picked, effective },
      );
    case "next-turn":
      return t("Selected {{picked}}, running {{effective}}; takes effect on the next turn.", {
        picked,
        effective,
      });
    case "turbo-restarting":
      return t("Restarting agent…");
    case "turbo-pending-on":
      return t("Turbo pending — restarts agent on the next message after this turn ends.");
    case "turbo-pending-off":
      return t("Turbo still on — switches to {{picked}} and restarts agent on the next message after this turn ends.", {
        picked,
      });
    case "turbo-pending-on-idle":
      return t("Turbo pending — restarts agent on the next message.");
    case "turbo-pending-off-idle":
      return t("Turbo still on — switches to {{picked}} and restarts agent on the next message.", {
        picked,
      });
  }
}

/** Concise visible reason why "Apply now" is disabled. */
export function formatApplyDisabledReason(reason: ApplyDisabledReason, t: TranslateFn): string {
  return reason === "pending-approval" ? t("Pending approval") : t("Turn in progress");
}

/** Confirmation message shown before "Apply now" when background or scheduled tasks are active. */
export function formatApplyConfirmMessage(
  status: PermissionStatus,
  t: TranslateFn,
  labels?: ReadonlyMap<string, string>,
): string {
  const picked = labelOf(status.picked, labels);
  const { backgroundCount: bg, scheduledCount: sched } = status;
  const tasks =
    bg > 0 && sched > 0
      ? t("{{bg}} and {{sched}}", { bg: backgroundPhrase(bg, t), sched: scheduledPhrase(sched, t) })
      : bg > 0
        ? backgroundPhrase(bg, t)
        : scheduledPhrase(sched, t);
  return t("Applying {{picked}} now replaces the running process and stops {{tasks}}. Continue?", {
    picked,
    tasks,
  });
}

const TRANSIENT_APPLY_409_RE = /turn is running|waiting for an answer|reading back its history|about to start/i;

/**
 * Localize an "Apply now" failure using the refreshed session state when HTTP
 * 409 arrives without a machine error code, or when the request timed out /
 * lost its network reply:
 *   1. Transport timeout or network loss → localized retryable no-reply message.
 *   2. HTTP 409 + pending question or permission prompt → localized prompt reason.
 *   3. HTTP 409 + turn still in flight → localized turn-in-progress reason.
 *   4. HTTP 409 + state already cleared back to idle (`canApply`) after a
 *      transient refusal → clear retryable fallback instead of stale English text.
 *   5. Otherwise → the server's original message.
 */
export function formatApplyFailureReason(
  input: {
    statusCode: number | null;
    serverReason: string;
    transportFailure?: "timeout" | "network" | null;
    resident: PermissionResident | null | undefined;
    hasPendingApproval: boolean;
    turnRunning: boolean;
    canApply: boolean;
  },
  t: TranslateFn,
): string {
  if (input.transportFailure === "timeout" || input.transportFailure === "network") {
    return t("No reply received; you can retry.");
  }
  if (input.statusCode === 409) {
    if (input.hasPendingApproval || input.resident?.asking === true) {
      return t("Answer the pending question or permission request first.");
    }
    if (input.resident?.phase === "working" || input.resident?.phase === "starting" || input.turnRunning) {
      return t("Turn in progress: takes effect on the next message after this turn ends, or stop the turn first.");
    }
    if (input.canApply && (!input.serverReason || TRANSIENT_APPLY_409_RE.test(input.serverReason))) {
      return t("Could not apply just now; you can retry now.");
    }
  }
  return input.serverReason;
}

/** Whether `resident` has converged on `picked` (or exited so the next message starts fresh). */
export function isPermissionApplied(
  resident: Pick<ResidentInfo, "permissionMode"> | null | undefined,
  picked: string,
): boolean {
  if (!resident) return true;
  return resident.permissionMode === picked;
}
