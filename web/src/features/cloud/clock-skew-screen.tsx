/*
 * Standalone calibration screen shown when the hub refuses this browser's
 * device-session sign-in with `401 clock_skew`. Keeps the browser's device
 * keys and kept session intact, shows the estimated clock direction and
 * offset when the hub reported `server_time_ms`, and retries automatically
 * when the page resumes (`onPageResume`) or the system clock jumps back
 * (`watchClockJump`).
 */
import { useCallback, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { formatClockSkewSpan, watchClockJump } from "@/lib/hub/clock-skew";
import { onPageResume } from "@/lib/page-resume";
import type { HeldSession } from "./sign-out";
import { SignOutChoice } from "./sign-out-dialog";
import { Centered, Note, Panel, primary, quiet } from "./ui";

export interface ClockSkewScreenProps {
  /** The hub's reported Unix epoch clock (ms), or `null` when omitted. */
  serverTimeMs: number | null;
  /** Local timestamp (ms) captured when `serverTimeMs` arrived. */
  detectedAtMs?: number;
  held?: HeldSession;
  onRetry: () => void;
  /** Injectable hooks for deterministic unit tests. */
  now?: () => number;
  mono?: () => number;
  resume?: (fn: () => void) => () => void;
  jumpCheckMs?: number;
  jumpThresholdMs?: number;
}

export function ClockSkewScreen({
  serverTimeMs,
  detectedAtMs,
  held,
  onRetry,
  now,
  mono,
  resume = onPageResume,
  jumpCheckMs,
  jumpThresholdMs,
}: ClockSkewScreenProps) {
  const { t } = useTranslation();
  const capturedAt = useRef(detectedAtMs ?? (now ?? Date.now)());
  const retrying = useRef(false);
  const onRetryRef = useRef(onRetry);
  onRetryRef.current = onRetry;

  const retryNow = useCallback(() => {
    if (retrying.current) return;
    retrying.current = true;
    onRetryRef.current();
  }, []);

  useEffect(() => {
    const offResume = resume(retryNow);
    const offJump = watchClockJump(retryNow, {
      now,
      mono,
      intervalMs: jumpCheckMs,
      thresholdMs: jumpThresholdMs,
    });
    return () => {
      offResume();
      offJump();
    };
  }, [resume, retryNow, now, mono, jumpCheckMs, jumpThresholdMs]);

  const offsetMs = serverTimeMs !== null ? capturedAt.current - serverTimeMs : null;
  const summary =
    offsetMs !== null
      ? (() => {
          const { direction, span } = formatClockSkewSpan(offsetMs, t);
          return direction === "ahead"
            ? t("This device's clock appears to be about {{span}} ahead of Droppen's servers.", { span })
            : t("This device's clock appears to be about {{span}} behind Droppen's servers.", { span });
        })()
      : t("This device's clock is too far off from Droppen's servers to verify its sign-in.");

  return (
    <Centered>
      <Panel title={t("check this device's clock")}>
        <div data-testid="clock-skew-screen" className="flex flex-col gap-3">
          <Note tone="warn">
            <p data-testid="clock-skew-summary" data-signal="warn" className="text-xs leading-5 text-warn-fg">
              {summary}
            </p>
            <p className="text-xs leading-5 text-muted">
              {t("Turn on automatic date and time (NTP) in your device's system settings, then try again. Your device keys and session stay saved in this browser.")}
            </p>
          </Note>
          <div className="flex flex-wrap gap-2">
            <button type="button" data-testid="clock-skew-retry" data-variant="primary" className={primary} onClick={retryNow}>
              {t("try again")}
            </button>
            <SignOutChoice held={held}>
              {(ask) => (
                <button type="button" className={quiet} onClick={ask}>
                  {t("sign out")}
                </button>
              )}
            </SignOutChoice>
          </div>
        </div>
      </Panel>
    </Centered>
  );
}
