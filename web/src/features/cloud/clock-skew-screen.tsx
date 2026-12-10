/*
 * Standalone calibration screen shown when the hub refuses this browser's
 * device-session sign-in with `401 clock_skew`. Keeps the browser's device
 * keys and kept session intact, shows the estimated clock direction and
 * offset when the hub reported `server_time_ms`, and retries automatically
 * when the page resumes (`onPageResume`) or the system clock jumps back
 * (`watchClockJump`).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { WarningIcon } from "@phosphor-icons/react";
import { Button } from "@/components/ui/button";
import { hubShell } from "@/features/machines/shells";
import type { CloudAccount } from "@/lib/hub/account";
import { formatClockSkewSpan, watchClockJump } from "@/lib/hub/clock-skew";
import type { HubLink } from "@/lib/hub/link";
import { meStore } from "@/lib/hub/me";
import { onPageResume } from "@/lib/page-resume";
import { useAccountClockSkew, useHubClockSkew } from "./context";
import type { HeldSession } from "./sign-out";
import { SignOutChoice } from "./sign-out-dialog";
import { Centered, Note, Panel, primary, quiet } from "./ui";

type T = (key: string, vars?: Record<string, unknown>) => string;

function clockSkewSummary(offsetMs: number | null, t: T): string {
  if (offsetMs === null) {
    return t("This device's clock is too far off from Droppen's servers to verify its sign-in.");
  }
  const { direction, span } = formatClockSkewSpan(offsetMs, t);
  return direction === "ahead"
    ? t("This device's clock appears to be about {{span}} ahead of Droppen's servers.", { span })
    : t("This device's clock appears to be about {{span}} behind Droppen's servers.", { span });
}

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
  const summary = clockSkewSummary(offsetMs, t);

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

/**
 * Account-wide clock-skew warning banner shown inside the open cloud shell
 * (`/devices`, `/account`, and machine views) when session renewal or the hub
 * link is refused with `clock_skew`.
 */
export function ClockSkewBanner({
  account,
  link,
  where,
}: {
  account: CloudAccount;
  link: HubLink;
  where: "bar" | "devices" | "account";
}) {
  const { t } = useTranslation();
  const accountSkew = useAccountClockSkew(account.account);
  const hubSkew = useHubClockSkew(link);
  // The machine bar already shows the short WS clock-skew status; keep the full banner on bar only for HTTP renewal skew.
  const info = where === "bar" ? accountSkew : (accountSkew ?? hubSkew);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);

  const retry = useCallback(() => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    void (async () => {
      try {
        await account.renewSession();
        link.wake();
        void meStore(account, link).refresh().catch(() => undefined);
        const relays = hubShell()?.relays;
        if (relays) void relays.refresh().then(() => relays.measure(), () => undefined);
      } catch {
        link.wake();
      } finally {
        busyRef.current = false;
        setBusy(false);
      }
    })();
  }, [account, link]);

  const active = info !== null;
  useEffect(() => {
    if (!active) return;
    return watchClockJump(retry);
  }, [active, retry]);

  if (!info) return null;
  return (
    <div
      role="alert"
      data-testid="clock-skew-banner"
      data-signal="warn"
      className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-border px-4 py-2.5 shadow-[inset_2px_0_0_var(--color-warn)]"
    >
      <span className="flex min-w-[min(100%,16rem)] flex-1 items-start gap-3">
        <WarningIcon className="mt-1 size-3.5 shrink-0 text-warn-fg" />
        <span className="min-w-0 flex-1 text-xs leading-5 text-muted">
          <span className="text-warn-fg">{clockSkewSummary(info.offsetMs, t)}</span>{" "}
          {t("Turn on automatic date and time (NTP) in your device's system settings, then try again. Your device keys and session stay saved in this browser.")}
        </span>
      </span>
      <Button variant="secondary" data-testid="clock-skew-banner-retry" disabled={busy} onClick={retry}>
        {t("try again")}
      </Button>
    </div>
  );
}
