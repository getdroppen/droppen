/*
 * Direct, visible explanation above the composer whenever the picked permission
 * differs from the mode the live process is running in, plus explicit "Apply
 * now" for Claude sessions and rollback error reporting when saving a pick
 * fails.
 */
import { CheckIcon, XIcon } from "@phosphor-icons/react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { ApiError, errorText } from "@/api/errors";
import { requestConfirm } from "@/components/confirm-dialog";
import { LiveDot } from "@/components/live-dot";
import type { useComposerChoice } from "@/features/sessions/composer-controls";
import {
  formatApplyConfirmMessage,
  formatApplyDisabledReason,
  formatPermissionNotice,
  isPermissionApplied,
  permissionStatus,
  type PermissionResident,
} from "@/features/sessions/permission-status";
import { thrownFailure, timeoutSignal } from "@/features/sessions/send-receipts";
import { useApi, useMachine } from "@/lib/machines/context";
import { sessionKey } from "@/lib/machines/key";

type Source = components["schemas"]["Source"];

/** Timing knobs (exported so unit tests can drive fast timeouts without waiting 30s). */
export const permissionApplyTiming = {
  timeoutMs: 30_000,
  appliedDismissMs: 4_000,
};

type ApplyPhase =
  | { session: string; picked: string; phase: "applying" }
  | { session: string; picked: string; phase: "applied" }
  | { session: string; picked: string; phase: "failed"; error: string }
  | { session: string; picked: string; phase: "timed-out" };

type PendingBarChoice = Pick<
  ReturnType<typeof useComposerChoice>,
  "permissionOptions" | "activePermission" | "permissionSaveError" | "clearPermissionSaveError" | "turboRestarting"
>;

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

  const status = useMemo(
    () =>
      permissionStatus({
        source,
        picked: choice.activePermission,
        resident,
        hasPendingApproval,
        turnRunning,
        turboRestarting: choice.turboRestarting === true,
      }),
    [source, choice.activePermission, resident, hasPendingApproval, turnRunning, choice.turboRestarting],
  );

  const labels = useMemo(
    () => new Map(choice.permissionOptions.map((o) => [o.value, o.label])),
    [choice.permissionOptions],
  );

  const [applyState, setApplyState] = useState<ApplyPhase | null>(null);
  const inFlightRef = useRef(false);
  const timeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;

  const clearApplyTimer = () => {
    if (timeoutRef.current !== null) {
      clearTimeout(timeoutRef.current);
      timeoutRef.current = null;
    }
  };

  useEffect(() => clearApplyTimer, []);

  // Only keep apply state belonging to this session and the pick it was
  // started for (changing sessions or picking a new mode clears stale state).
  const activeApply =
    applyState && applyState.session === session && applyState.picked === choice.activePermission
      ? applyState
      : null;

  // Clear stale apply state once the live process matches the picked mode or
  // exits so the next message starts fresh.
  useEffect(() => {
    if (!activeApply) return;
    if (activeApply.phase !== "applying" && activeApply.phase !== "timed-out") return;
    if (!isPermissionApplied(resident, activeApply.picked)) return;
    clearApplyTimer();
    setApplyState({ session, picked: activeApply.picked, phase: "applied" });
  }, [activeApply, resident, session]);

  // Auto-hide the "Applied" confirmation after ~4 seconds.
  useEffect(() => {
    if (activeApply?.phase !== "applied") return;
    const timer = setTimeout(() => {
      setApplyState((cur) => (cur?.session === session && cur.phase === "applied" ? null : cur));
    }, permissionApplyTiming.appliedDismissMs);
    return () => clearTimeout(timer);
  }, [activeApply?.phase, activeApply?.picked, session]);

  // Reset the in-flight guard if the panel moved to another session.
  const prevSessionRef = useRef(session);
  if (prevSessionRef.current !== session) {
    prevSessionRef.current = session;
    inFlightRef.current = false;
    clearApplyTimer();
  }

  const handleApply = async () => {
    if (inFlightRef.current || !status.canApply) return;
    const targetPicked = choice.activePermission;
    const targetSession = session;

    if (status.needsConfirm) {
      const message = formatApplyConfirmMessage(status, t, labels);
      const ok = await requestConfirm(message, { confirmLabel: t("Apply now"), danger: true });
      if (!ok) return;
    }

    inFlightRef.current = true;
    clearApplyTimer();
    setApplyState({ session: targetSession, picked: targetPicked, phase: "applying" });

    timeoutRef.current = setTimeout(() => {
      timeoutRef.current = null;
      setApplyState((cur) =>
        cur?.session === targetSession && cur.picked === targetPicked && cur.phase === "applying"
          ? { session: targetSession, picked: targetPicked, phase: "timed-out" }
          : cur,
      );
      onChangedRef.current();
    }, permissionApplyTiming.timeoutMs);

    try {
      const res = await api.POST("/api/sessions/{source}/{id}/settings/apply", {
        params: { path: { source, id } },
        signal: timeoutSignal(permissionApplyTiming.timeoutMs),
      });
      if (res.error || !res.response.ok) {
        clearApplyTimer();
        const reason = res.error ? errorText(new ApiError(res.error)) : `HTTP ${res.response.status}`;
        setApplyState({ session: targetSession, picked: targetPicked, phase: "failed", error: reason });
        onChangedRef.current();
        return;
      }
      // Refresh session state immediately so `resident` converges without
      // waiting for the next 2s state frame.
      onChangedRef.current();
      if (res.data?.applied === "notNeeded") {
        clearApplyTimer();
        setApplyState({ session: targetSession, picked: targetPicked, phase: "applied" });
      }
    } catch (err) {
      clearApplyTimer();
      if (thrownFailure(err).kind === "timeout") {
        setApplyState({ session: targetSession, picked: targetPicked, phase: "timed-out" });
        onChangedRef.current();
      } else {
        setApplyState({
          session: targetSession,
          picked: targetPicked,
          phase: "failed",
          error: errorText(err),
        });
        onChangedRef.current();
      }
    } finally {
      inFlightRef.current = false;
    }
  };

  const noticeText = formatPermissionNotice(status, t, labels);
  const disabledReasonText = status.applyDisabledReason
    ? formatApplyDisabledReason(status.applyDisabledReason, t)
    : null;

  const showSaveError = Boolean(choice.permissionSaveError);
  const showBar = activeApply !== null || (status.pending && noticeText !== null);

  if (!showSaveError && !showBar) return null;

  return (
    <>
      {showSaveError && (
        <div
          role="status"
          data-permission-save-error=""
          data-signal="failed"
          className="flex items-start gap-2 border-t border-border px-4 py-1.5 font-mono text-2xs leading-4 text-danger shadow-[inset_2px_0_0_var(--color-danger)] max-md:px-3"
        >
          <span className="min-w-0 flex-1 break-words">
            {t("Could not save permission:")} {choice.permissionSaveError}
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
          className="flex items-center gap-2 border-t border-border px-4 py-1.5 font-mono text-2xs leading-4 text-ok shadow-[inset_2px_0_0_var(--color-ok)] max-md:px-3"
        >
          <CheckIcon aria-hidden="true" className="size-3 shrink-0" />
          <span className="min-w-0 flex-1 break-words">{t("Applied")}</span>
        </div>
      )}

      {showBar && activeApply?.phase === "failed" && (
        <div
          role="status"
          data-permission-pending-bar=""
          data-apply-state="failed"
          data-signal="failed"
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-t border-border px-4 py-1.5 font-mono text-2xs leading-4 text-danger shadow-[inset_2px_0_0_var(--color-danger)] max-md:px-3"
        >
          <span className="min-w-0 flex-1 break-words">
            {t("Apply failed:")} {activeApply.error}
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
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-t border-border px-4 py-1.5 font-mono text-2xs leading-4 text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)] max-md:px-3"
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
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-t border-border px-4 py-1.5 font-mono text-2xs leading-4 text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)] max-md:px-3"
        >
          <span className="min-w-0 flex-1 break-words">{noticeText}</span>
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

      {showBar && activeApply === null && status.pending && noticeText !== null && (
        <div
          data-permission-pending-bar=""
          data-apply-state="idle"
          data-permission-notice-kind={status.noticeKind ?? undefined}
          data-signal="waiting"
          className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 border-t border-border px-4 py-1.5 font-mono text-2xs leading-4 text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)] max-md:px-3"
        >
          <div className="flex min-w-0 flex-1 items-center gap-2">
            {status.restartingAgent && (
              <span data-signal="waiting" className="flex shrink-0 text-warn-fg">
                <LiveDot />
              </span>
            )}
            <span className="min-w-0 flex-1 break-words">{noticeText}</span>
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
