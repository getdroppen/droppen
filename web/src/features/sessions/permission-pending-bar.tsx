/*
 * Direct, visible explanation above the composer whenever the picked permission
 * differs from the mode the live process is running in, plus explicit "Apply
 * now" for Claude sessions and rollback error reporting when saving a pick
 * fails.
 */
import { CheckIcon, XIcon } from "@phosphor-icons/react";
import { Fragment, useEffect, useMemo, useRef, useSyncExternalStore, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { ApiError, errorText } from "@/api/errors";
import { requestConfirm } from "@/components/confirm-dialog";
import { LiveDot } from "@/components/live-dot";
import type { useComposerChoice } from "@/features/sessions/composer-controls";
import {
  effectiveActivityBanner,
  formatApplyConfirmMessage,
  formatApplyDisabledReason,
  formatApplyFailureReason,
  formatPermissionNotice,
  hasParkedHeadOf,
  isPermissionApplied,
  permissionStatus,
  type PermissionResident,
} from "@/features/sessions/permission-status";
import { thrownFailure } from "@/features/sessions/send-receipts";
import { useApi, useMachine } from "@/lib/machines/context";
import { sessionKey } from "@/lib/machines/key";

export { effectiveActivityBanner };

type Source = components["schemas"]["Source"];

/** Timing knobs (exported so unit tests can drive fast timeouts without waiting 30s/60s). */
export const permissionApplyTiming = {
  timeoutMs: 30_000,
  requestTimeoutMs: 60_000,
  appliedDismissMs: 4_000,
};

type ApplyEntry =
  | { reqId: number; picked: string; phase: "applying"; inFlight: true }
  | { reqId: number; picked: string; phase: "timed-out"; inFlight: true }
  | { reqId: number; picked: string; phase: "applied"; inFlight: false }
  | {
      reqId: number;
      picked: string;
      phase: "failed";
      inFlight: false;
      statusCode: number | null;
      error: string;
      transportFailure?: "timeout" | "network" | null;
    };

interface SessionTimers {
  visual: ReturnType<typeof setTimeout> | null;
  dismiss: ReturnType<typeof setTimeout> | null;
}

/*
 * Session-scoped apply state held outside the React tree so navigating to
 * another session (or resizing across the mobile/desktop breakpoint) and
 * returning never drops an in-flight lock or permits a duplicate apply POST.
 */
const applyEntries = new Map<string, ApplyEntry>();
const applyTimers = new Map<string, SessionTimers>();
const applyListeners = new Map<string, Set<() => void>>();
const sessionOnChanged = new Map<string, () => void>();
const confirmingSessions = new Set<string>();
let nextApplyReqId = 1;

function subscribeApply(session: string, listener: () => void): () => void {
  let set = applyListeners.get(session);
  if (!set) {
    set = new Set();
    applyListeners.set(session, set);
  }
  set.add(listener);
  return () => {
    set.delete(listener);
    if (set.size === 0) applyListeners.delete(session);
  };
}

function getApplyEntry(session: string): ApplyEntry | null {
  return applyEntries.get(session) ?? null;
}

function emitApply(session: string): void {
  const set = applyListeners.get(session);
  if (!set) return;
  for (const listener of set) listener();
}

function clearSessionTimers(session: string, which: "visual" | "dismiss" | "all"): void {
  const timers = applyTimers.get(session);
  if (!timers) return;
  if ((which === "visual" || which === "all") && timers.visual !== null) {
    clearTimeout(timers.visual);
    timers.visual = null;
  }
  if ((which === "dismiss" || which === "all") && timers.dismiss !== null) {
    clearTimeout(timers.dismiss);
    timers.dismiss = null;
  }
  if (timers.visual === null && timers.dismiss === null) {
    applyTimers.delete(session);
  }
}

function ensureTimers(session: string): SessionTimers {
  let timers = applyTimers.get(session);
  if (!timers) {
    timers = { visual: null, dismiss: null };
    applyTimers.set(session, timers);
  }
  return timers;
}

function setApplyEntry(session: string, entry: ApplyEntry | null): void {
  if (entry === null) {
    clearSessionTimers(session, "all");
    applyEntries.delete(session);
    emitApply(session);
    return;
  }
  if (entry.phase !== "applying") clearSessionTimers(session, "visual");
  if (entry.phase !== "applied") clearSessionTimers(session, "dismiss");
  applyEntries.set(session, entry);
  if (entry.phase === "applied") {
    clearSessionTimers(session, "dismiss");
    const timers = ensureTimers(session);
    timers.dismiss = setTimeout(() => {
      const cur = applyEntries.get(session);
      if (cur && cur.reqId === entry.reqId && cur.phase === "applied") {
        setApplyEntry(session, null);
      }
    }, permissionApplyTiming.appliedDismissMs);
  }
  emitApply(session);
}

/** Clear all session-scoped apply entries and timers (for isolated tests/fixtures). */
export function resetPermissionApplyStore(): void {
  for (const session of [...applyTimers.keys()]) clearSessionTimers(session, "all");
  const sessions = [...applyEntries.keys()];
  applyEntries.clear();
  confirmingSessions.clear();
  for (const session of sessions) emitApply(session);
}

type PendingBarChoice = Pick<
  ReturnType<typeof useComposerChoice>,
  "permissionOptions" | "activePermission" | "permissionSaveError" | "clearPermissionSaveError" | "turboRestarting"
> &
  Partial<Pick<ReturnType<typeof useComposerChoice>, "permissionSaveRevertedTo">>;

/**
 * Render prose in the body sans font while styling permission mode identifiers
 * in monospace for crisp visual separation.
 */
function renderWithMonoModes(text: string, modes: readonly (string | null | undefined)[]): ReactNode {
  const unique = [...new Set(modes.filter((m): m is string => Boolean(m && m.trim())))].sort(
    (a, b) => b.length - a.length,
  );
  if (unique.length === 0) return text;
  const escaped = unique.map((m) => m.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  const re = new RegExp(`(${escaped.join("|")})`, "g");
  const parts = text.split(re);
  const set = new Set(unique);
  return parts.map((part, idx) =>
    set.has(part) ? (
      <span key={idx} className="font-mono">
        {part}
      </span>
    ) : (
      <Fragment key={idx}>{part}</Fragment>
    ),
  );
}

export function PermissionPendingBar({
  source,
  id,
  choice,
  resident,
  hasPendingApproval = false,
  turnRunning = false,
  onChanged,
}: {
  source: Source;
  id: string;
  choice: PendingBarChoice;
  resident: PermissionResident | null;
  hasPendingApproval?: boolean;
  turnRunning?: boolean;
  onChanged: () => void;
}) {
  const { t } = useTranslation();
  const api = useApi();
  const session = sessionKey({ machine: useMachine(), source, id });

  const parkedQueueHead = hasParkedHeadOf(resident);
  const status = useMemo(
    () =>
      permissionStatus({
        source,
        picked: choice.activePermission,
        resident,
        hasPendingApproval,
        turnRunning,
        turboRestarting: choice.turboRestarting === true,
        hasParkedQueueHead: parkedQueueHead,
      }),
    [source, choice.activePermission, resident, hasPendingApproval, turnRunning, choice.turboRestarting, parkedQueueHead],
  );

  const labels = useMemo(
    () => new Map(choice.permissionOptions.map((o) => [o.value, o.label])),
    [choice.permissionOptions],
  );

  const storedApply = useSyncExternalStore(
    (cb) => subscribeApply(session, cb),
    () => getApplyEntry(session),
    () => null,
  );
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;
  useEffect(() => {
    const notify = () => onChangedRef.current();
    sessionOnChanged.set(session, notify);
    return () => {
      if (sessionOnChanged.get(session) === notify) {
        sessionOnChanged.delete(session);
      }
    };
  }, [session]);

  // Keep any in-flight entry locked for this session across remounts and pick
  // changes until the request settles. Settled entries (`applied` / `failed`)
  // apply only to the pick they were started for, and a `failed` banner clears
  // immediately once the live process converges or the pending state is gone.
  const failedObsolete =
    storedApply?.phase === "failed" &&
    (isPermissionApplied(resident, storedApply.picked) || !status.pending || status.suppressedByParkedHead);
  const activeApply =
    storedApply &&
    (storedApply.inFlight || (storedApply.picked === choice.activePermission && !failedObsolete))
      ? storedApply
      : null;

  // Converge session-scoped apply state when the live process matches the
  // picked mode or exits so the next message starts fresh.
  useEffect(() => {
    if (!storedApply) return;
    if (storedApply.phase === "failed") {
      if (isPermissionApplied(resident, storedApply.picked) || !status.pending || status.suppressedByParkedHead) {
        setApplyEntry(session, null);
      }
      return;
    }
    if (!storedApply.inFlight) return;
    if (!isPermissionApplied(resident, storedApply.picked)) return;
    setApplyEntry(session, {
      reqId: storedApply.reqId,
      picked: storedApply.picked,
      phase: "applied",
      inFlight: false,
    });
  }, [resident, session, status.pending, status.suppressedByParkedHead, storedApply]);

  const handleApply = async () => {
    if (applyEntries.get(session)?.inFlight || confirmingSessions.has(session) || !status.canApply) return;
    const targetPicked = choice.activePermission;
    const targetSession = session;

    if (status.needsConfirm) {
      confirmingSessions.add(targetSession);
      let ok = false;
      try {
        const message = formatApplyConfirmMessage(status, t, labels);
        ok = await requestConfirm(message, { confirmLabel: t("Apply now"), danger: true });
      } finally {
        confirmingSessions.delete(targetSession);
      }
      if (!ok || applyEntries.get(targetSession)?.inFlight) return;
    }

    const reqId = nextApplyReqId++;
    setApplyEntry(targetSession, { reqId, picked: targetPicked, phase: "applying", inFlight: true });

    clearSessionTimers(targetSession, "visual");
    const timers = ensureTimers(targetSession);
    timers.visual = setTimeout(() => {
      const cur = applyEntries.get(targetSession);
      if (cur && cur.inFlight && cur.reqId === reqId && cur.phase === "applying") {
        setApplyEntry(targetSession, { reqId, picked: targetPicked, phase: "timed-out", inFlight: true });
        sessionOnChanged.get(targetSession)?.();
      }
    }, permissionApplyTiming.timeoutMs);

    const controller = new AbortController();
    let requestTimer: ReturnType<typeof setTimeout> | null = null;
    let onAbort: (() => void) | null = null;

    try {
      const abortPromise = new Promise<never>((_, reject) => {
        onAbort = () =>
          reject(controller.signal.reason ?? new DOMException("The operation was aborted due to timeout", "TimeoutError"));
        controller.signal.addEventListener("abort", onAbort, { once: true });
      });
      requestTimer = setTimeout(() => {
        controller.abort(new DOMException("The operation was aborted due to timeout", "TimeoutError"));
      }, permissionApplyTiming.requestTimeoutMs);

      const res = await Promise.race([
        api.POST("/api/sessions/{source}/{id}/settings/apply", {
          params: { path: { source, id } },
          signal: controller.signal,
        }),
        abortPromise,
      ]);

      const cur = applyEntries.get(targetSession);
      if (!cur || !cur.inFlight || cur.reqId !== reqId) return;

      if (res.error || !res.response.ok) {
        const reason = res.error ? errorText(new ApiError(res.error)) : `HTTP ${res.response.status}`;
        setApplyEntry(targetSession, {
          reqId,
          picked: targetPicked,
          phase: "failed",
          inFlight: false,
          statusCode: res.response.status,
          error: reason,
        });
        sessionOnChanged.get(targetSession)?.();
        return;
      }

      // Refresh session state immediately so `resident` converges without
      // waiting for the next 2s state frame.
      sessionOnChanged.get(targetSession)?.();
      if (res.data?.applied === "notNeeded") {
        setApplyEntry(targetSession, { reqId, picked: targetPicked, phase: "applied", inFlight: false });
      }
    } catch (err) {
      const cur = applyEntries.get(targetSession);
      if (!cur || !cur.inFlight || cur.reqId !== reqId) return;
      const transportFailure = thrownFailure(err).kind === "timeout" ? "timeout" : "network";
      setApplyEntry(targetSession, {
        reqId,
        picked: targetPicked,
        phase: "failed",
        inFlight: false,
        statusCode: null,
        error: errorText(err),
        transportFailure,
      });
      sessionOnChanged.get(targetSession)?.();
    } finally {
      if (requestTimer !== null) clearTimeout(requestTimer);
      if (onAbort !== null) controller.signal.removeEventListener("abort", onAbort);
    }
  };

  const noticeText = formatPermissionNotice(status, t, labels);
  const disabledReasonText = status.applyDisabledReason
    ? formatApplyDisabledReason(status.applyDisabledReason, t)
    : null;
  const pickedLabel = labels.get(status.picked) ?? status.picked;
  const effectiveLabel = status.effective ? (labels.get(status.effective) ?? status.effective) : null;
  const modeTokens = [pickedLabel, effectiveLabel];

  const revertedLabel = choice.permissionSaveRevertedTo
    ? (labels.get(choice.permissionSaveRevertedTo) ?? choice.permissionSaveRevertedTo)
    : null;
  const saveErrorText = choice.permissionSaveError
    ? revertedLabel
      ? t("Could not save permission, reverted to {{mode}}: {{reason}}", {
          mode: revertedLabel,
          reason: choice.permissionSaveError,
        })
      : t("Could not save permission: {{reason}}", { reason: choice.permissionSaveError })
    : null;

  const applyFailedReason =
    activeApply?.phase === "failed"
      ? formatApplyFailureReason(
          {
            statusCode: activeApply.statusCode,
            serverReason: activeApply.error,
            transportFailure: activeApply.transportFailure,
            resident,
            hasPendingApproval,
            turnRunning,
            canApply: status.canApply,
          },
          t,
        )
      : null;

  const showSaveError = Boolean(saveErrorText);
  const showBar = activeApply !== null || ((status.pending || status.unavailable) && noticeText !== null);

  if (!showSaveError && !showBar) return null;

  return (
    <>
      {showSaveError && saveErrorText && (
        <div
          role="status"
          data-permission-save-error=""
          data-signal="failed"
          className="flex items-start gap-2 border-t border-border px-4 py-1.5 font-sans text-xs leading-4 text-danger shadow-[inset_2px_0_0_var(--color-danger)] max-md:px-3"
        >
          <span className="min-w-0 flex-1 break-words">
            {renderWithMonoModes(saveErrorText, [revertedLabel])}
          </span>
          {choice.clearPermissionSaveError && (
            <button
              type="button"
              aria-label={t("dismiss")}
              onClick={choice.clearPermissionSaveError}
              className="flex size-5 shrink-0 items-center justify-center rounded-sm text-danger hover:bg-hover pointer-coarse:size-9"
            >
              <XIcon className="size-3" />
            </button>
          )}
        </div>
      )}

      {showBar && activeApply?.phase === "applied" && (
        <div
          role="status"
          data-permission-pending-bar=""
          data-apply-state="applied"
          data-signal="ok"
          className="flex items-center gap-2 border-t border-border px-4 py-1.5 font-sans text-xs leading-4 text-ok shadow-[inset_2px_0_0_var(--color-ok)] max-md:px-3"
        >
          <CheckIcon aria-hidden="true" className="size-3 shrink-0" />
          <span className="min-w-0 flex-1 break-words">{t("Applied")}</span>
        </div>
      )}

      {showBar && activeApply?.phase === "failed" && applyFailedReason !== null && (
        <div
          role="status"
          data-permission-pending-bar=""
          data-apply-state="failed"
          data-signal="failed"
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-t border-border px-4 py-1.5 font-sans text-xs leading-4 text-danger shadow-[inset_2px_0_0_var(--color-danger)] max-md:px-3"
        >
          <span className="min-w-0 flex-1 break-words">
            {t("Apply failed: {{reason}}", { reason: applyFailedReason })}
          </span>
          {status.showApply && (
            <div className="flex shrink-0 items-center gap-2">
              {!status.canApply && disabledReasonText && (
                <span data-permission-disabled-reason="" className="text-muted">
                  {disabledReasonText}
                </span>
              )}
              <button
                type="button"
                data-permission-apply-button=""
                disabled={!status.canApply}
                title={disabledReasonText ?? undefined}
                onClick={() => void handleApply()}
                className="flex h-6 shrink-0 items-center gap-1.5 rounded-sm border border-border-strong bg-bg px-2 font-sans text-2xs font-medium text-fg hover:bg-hover disabled:cursor-default disabled:border-border disabled:bg-raised disabled:text-faint pointer-coarse:h-9 pointer-coarse:px-3"
              >
                {t("Retry")}
              </button>
            </div>
          )}
        </div>
      )}

      {showBar && activeApply?.phase === "timed-out" && (
        <div
          role="status"
          data-permission-pending-bar=""
          data-apply-state="timed-out"
          data-signal="waiting"
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-t border-border px-4 py-1.5 font-sans text-xs leading-4 text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)] max-md:px-3"
        >
          <span className="min-w-0 flex-1 break-words">
            {t("Still applying — check session status for the latest state.")}
          </span>
          <button
            type="button"
            data-permission-apply-button=""
            disabled
            className="flex h-6 shrink-0 items-center gap-1.5 rounded-sm border border-border bg-raised px-2 font-sans text-2xs font-medium text-faint disabled:cursor-default pointer-coarse:h-9 pointer-coarse:px-3"
          >
            <span data-signal="waiting" className="flex shrink-0 text-warn-fg">
              <LiveDot />
            </span>
            {t("Applying…")}
          </button>
        </div>
      )}

      {showBar && activeApply?.phase === "applying" && (
        <div
          role="status"
          data-permission-pending-bar=""
          data-apply-state="applying"
          data-signal="waiting"
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-t border-border px-4 py-1.5 font-sans text-xs leading-4 tabular-nums text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)] max-md:px-3"
        >
          <span className="min-w-0 flex-1 break-words">
            {noticeText ? renderWithMonoModes(noticeText, modeTokens) : t("Applying…")}
          </span>
          <button
            type="button"
            data-permission-apply-button=""
            disabled
            className="flex h-6 shrink-0 items-center gap-1.5 rounded-sm border border-border bg-raised px-2 font-sans text-2xs font-medium text-faint disabled:cursor-default pointer-coarse:h-9 pointer-coarse:px-3"
          >
            <span data-signal="waiting" className="flex shrink-0 text-warn-fg">
              <LiveDot />
            </span>
            {t("Applying…")}
          </button>
        </div>
      )}

      {showBar && activeApply === null && (status.pending || status.unavailable) && noticeText !== null && (
        <div
          data-permission-pending-bar=""
          data-apply-state="idle"
          data-permission-notice-kind={status.noticeKind ?? undefined}
          data-signal={status.unavailable ? "warn" : "waiting"}
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-t border-border px-4 py-1.5 font-sans text-xs leading-4 tabular-nums text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)] max-md:px-3"
        >
          <div className="flex min-w-0 flex-1 items-center gap-2">
            {status.restartingAgent && (
              <span data-signal="waiting" className="flex shrink-0 text-warn-fg">
                <LiveDot />
              </span>
            )}
            <span className="min-w-0 flex-1 break-words">
              {renderWithMonoModes(noticeText, modeTokens)}
            </span>
          </div>
          {status.showApply && (
            <div className="flex shrink-0 items-center gap-2">
              {!status.canApply && disabledReasonText && (
                <span data-permission-disabled-reason="" className="text-muted">
                  {disabledReasonText}
                </span>
              )}
              <button
                type="button"
                data-permission-apply-button=""
                disabled={!status.canApply}
                title={disabledReasonText ?? undefined}
                onClick={() => void handleApply()}
                className="flex h-6 shrink-0 items-center gap-1.5 rounded-sm border border-border-strong bg-bg px-2 font-sans text-2xs font-medium text-fg hover:bg-hover disabled:cursor-default disabled:border-border disabled:bg-raised disabled:text-faint pointer-coarse:h-9 pointer-coarse:px-3"
              >
                {t("Apply now")}
              </button>
            </div>
          )}
        </div>
      )}
    </>
  );
}
