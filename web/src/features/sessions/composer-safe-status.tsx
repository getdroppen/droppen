/*
 * Single-line read-only account + quota strip tucked into a phone's bottom
 * safe-area inset inside an existing session's `.pb-safe` composer container.
 *
 * Visibility is gated purely by CSS (`.safe-status` in `index.css` opens to
 * 16px only when the bottom inset is 30–40px, otherwise 0px and `visibility:
 * hidden` via a size container query) so it takes zero layout height and needs
 * no keyboard heuristics. Data comes straight from `SessionTrayStateProvider`
 * plus the cached `useAccounts()` list — zero new requests or timers.
 */
import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { restChipText, restSignal, restUntilText, sessionRest, type Translate } from "@/features/accounts/account-rest";
import { quotaGaugesAriaLabel } from "@/features/accounts/quota-bits";
import {
  accountsForProvider,
  activeWindows,
  isLocalAccountSignedOut,
  localAccountFor,
  localLoginOf,
  localLoginSignedOut,
  quotaAge,
  tightestWindow,
  useAccounts,
  type AccountList,
  type QuotaWindow,
  type SessionSource,
} from "@/features/accounts/use-accounts";
import type { ComposerQuotaData } from "@/features/sessions/composer-controls";
import type { SessionTraySnapshot } from "@/features/sessions/composer-tray";
import type { FeedState } from "@/features/sessions/session-feed-pool";
import { cn } from "@/lib/cn";
import { formatResetAt } from "@/lib/format";
import type { MachineInfo } from "@/lib/machines/runtime";

const MOBILE_VIEWPORT_QUERY = "(max-width: 767px)";

/** Hard cap on how many quota windows may appear on the one-line strip. */
export const MAX_SAFE_STATUS_WINDOWS = 3;

/** Minimum width kept for the truncated account label before dropping non-tightest quota items. */
export const MIN_SAFE_STATUS_ACCOUNT_PX = 48;

export type SafeStatusSignal = "warn" | "failed";

export interface SafeStatusSegment {
  key: string;
  text: string;
  signal?: SafeStatusSignal;
  tightest?: boolean;
  /** Underlying quota window (when this segment represents one) for screen-reader text. */
  window?: QuotaWindow;
}

export interface SafeStatusModel {
  accountLabel: string;
  accountSignal?: SafeStatusSignal;
  segments: SafeStatusSegment[];
  /** Present when the account is resting; reused verbatim for the screen-reader label. */
  restText?: string;
  /** True when the account is blocked with no active windows to attach `!` to. */
  blockedOnly?: boolean;
  gaugeDoubt?: string | null;
  isBlocked?: boolean;
}

export interface BuildSafeStatusInput {
  source: SessionSource;
  detail: Pick<FeedState, "account" | "claudeRoot" | "cliChoice" | "summary">;
  info: Pick<MachineInfo, "readOnly">;
  stateIn: boolean;
  quota: ComposerQuotaData | null;
  accountList: AccountList | undefined;
}

function windowKey(w: Pick<QuotaWindow, "label" | "windowMinutes">): string {
  return `${w.label}\0${w.windowMinutes}`;
}

/**
 * Pure projection from the existing session/tray snapshot to the one-line
 * safe-area status model. Returns `null` when the strip must not render
 * (ACP, read-only, or still loading).
 */
export function buildSafeStatusModel(
  input: BuildSafeStatusInput,
  t: Translate,
  now: number = Date.now(),
): SafeStatusModel | null {
  const { source, detail, info, stateIn, quota, accountList } = input;
  if (!stateIn || source === "acp" || info.readOnly === true || detail.summary.scope === "external") {
    return null;
  }

  const allProviderAccounts = accountsForProvider(accountList?.accounts ?? [], source);
  const inPlace = source === "codex" || source === "agy";
  const local = inPlace ? !detail.account : detail.claudeRoot === "local";
  const unbound = !local && !detail.account;

  let accountLabel: string;
  let accountSignal: SafeStatusSignal | undefined;
  const boundRecord = detail.account ? allProviderAccounts.find((a) => a.id === detail.account?.id) : undefined;
  const localRecord = local ? localAccountFor(allProviderAccounts, source) : null;

  if (detail.account) {
    accountLabel = detail.account.label;
  } else if (local) {
    if (source === "claude") {
      const localQuota = localRecord ? quota?.accounts.find((a) => a.id === localRecord.id) : undefined;
      const login = localLoginOf(accountList, "claude");
      const signedOut = localRecord ? isLocalAccountSignedOut(localRecord, localQuota) : localLoginSignedOut(login);
      accountLabel = signedOut ? t("local (not signed in)") : (localRecord?.label ?? t("local"));
      if (signedOut) accountSignal = "failed";
    } else {
      accountLabel = localRecord?.label ?? t("local");
    }
  } else if (detail.claudeRoot === "managed") {
    accountLabel = t("no account");
    accountSignal = "warn";
  } else {
    return null;
  }

  // Active rest on the bound account or local login takes the status slot with
  // the existing rest + recovery wording.
  const restTarget = detail.account
    ? boundRecord
    : local
      ? (localRecord ?? localLoginOf(accountList, source) ?? undefined)
      : undefined;
  const rest = sessionRest(restTarget, detail.cliChoice?.model ?? null, now);
  if (rest) {
    const until = restUntilText(rest, t, now);
    const text = until ? `${t("resting")} · ${until}` : t("resting");
    return {
      accountLabel,
      accountSignal,
      segments: [{ key: "rest", text, signal: restSignal(rest.class), tightest: true }],
      restText: `${t("resting")}, ${restChipText(rest, t, now)}`,
    };
  }

  // Third-party gateway (`env`) accounts have no quota probes; unbound managed
  // Claude sessions have no bound account to read quota for.
  if (unbound || boundRecord?.kind === "env") {
    return { accountLabel, accountSignal, segments: [] };
  }

  const live = quota ? activeWindows(quota.gaugeWindows, now) : [];
  const isBlocked = quota?.isBlocked === true;
  const readingDoubt = quota?.gaugeDoubt ?? null;

  if (live.length === 0) {
    if (isBlocked) {
      return {
        accountLabel,
        accountSignal,
        segments: [{ key: "blocked", text: `${t("blocked")}!`, signal: "failed", tightest: true }],
        blockedOnly: true,
        isBlocked: true,
      };
    }
    return { accountLabel, accountSignal, segments: [] };
  }

  const tightest = tightestWindow(live, now);
  let selected = live.slice(0, MAX_SAFE_STATUS_WINDOWS);
  if (tightest && !selected.includes(tightest)) {
    selected = [...live.slice(0, MAX_SAFE_STATUS_WINDOWS - 1), tightest];
  }

  const segments: SafeStatusSegment[] = selected.map((w) => {
    const remaining = Math.max(0, Math.min(100, w.remainingPercent));
    const rounded = Math.round(remaining);
    const isTightest = w === tightest;
    const ownAge = w.updatedAt ? quotaAge(w.updatedAt, now) : "fresh";
    const doubtful = Boolean(readingDoubt) || ownAge !== "fresh";
    const showBlocked = isBlocked && isTightest;

    const signal: SafeStatusSignal | undefined =
      showBlocked || remaining <= 10
        ? "failed"
        : remaining <= 30 || doubtful
          ? "warn"
          : undefined;

    let text = `${w.label} ${rounded}%${doubtful ? "~" : ""}${showBlocked ? "!" : ""}`;
    if (signal && w.resetsAt) {
      const resetAt = formatResetAt(w.resetsAt, now);
      if (resetAt) text = `${text} · ${t("resets {{at}}", { at: resetAt })}`;
    }

    return {
      key: windowKey(w),
      text,
      signal,
      tightest: isTightest,
      window: w,
    };
  });

  return {
    accountLabel,
    accountSignal,
    segments,
    gaugeDoubt: readingDoubt,
    isBlocked,
  };
}

export interface SafeStatusWidthInput {
  availableWidth: number;
  accountWidth: number;
  separatorWidth: number;
  segments: readonly { key: string; width: number; tightest?: boolean }[];
  minAccountWidth?: number;
}

/**
 * Choose which whole segments fit in `availableWidth` without clipping any
 * quota item in half:
 * 1. The account label truncates first down to `min(accountWidth, minAccountWidth)`.
 * 2. If the line still exceeds `availableWidth`, drop non-tightest segments
 *    from the right one whole item at a time.
 * 3. Always keep the tightest segment.
 */
export function selectFittingSegmentKeys(input: SafeStatusWidthInput): string[] {
  const { availableWidth, accountWidth, separatorWidth, segments } = input;
  if (segments.length === 0) return [];
  if (availableWidth <= 0) return segments.map((s) => s.key);

  const minAccount = Math.min(Math.max(0, accountWidth), input.minAccountWidth ?? MIN_SAFE_STATUS_ACCOUNT_PX);
  const kept = [...segments];
  const totalWidth = (list: typeof kept) =>
    minAccount + list.reduce((sum, seg) => sum + separatorWidth + seg.width, 0);

  while (kept.length > 1 && totalWidth(kept) > availableWidth) {
    let dropIdx = -1;
    for (let i = kept.length - 1; i >= 0; i--) {
      if (!kept[i]?.tightest) {
        dropIdx = i;
        break;
      }
    }
    if (dropIdx === -1) break;
    kept.splice(dropIdx, 1);
  }
  return kept.map((s) => s.key);
}

/** Plain screen-reader text reusing `quotaGaugesAriaLabel` and `restChipText`. */
export function buildSafeStatusAriaLabel(
  model: SafeStatusModel,
  visibleSegments: readonly SafeStatusSegment[],
  t: Translate,
): string {
  const accountPart = t("account {{label}}", { label: model.accountLabel });
  if (model.restText) return `${accountPart}, ${model.restText}`;
  if (model.blockedOnly) return `${accountPart}, ${t("subscription quota")}: ${t("blocked")}`;

  const windows = visibleSegments
    .map((s) => s.window)
    .filter((w): w is QuotaWindow => w !== undefined);
  if (windows.length === 0) return accountPart;

  const parts = [accountPart, quotaGaugesAriaLabel(windows, t)];
  if (model.isBlocked) parts.push(t("blocked"));
  if (model.gaugeDoubt) parts.push(model.gaugeDoubt);
  return parts.join(", ");
}

function signalClass(signal: SafeStatusSignal | undefined): string | undefined {
  if (signal === "failed") return "text-danger";
  if (signal === "warn") return "text-warn-fg";
  return undefined;
}

function sameStringArray(a: readonly string[] | null, b: readonly string[]): boolean {
  if (!a || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

/**
 * Pure presentation of a `SafeStatusModel`, performing synchronous pre-paint
 * measurement so quota segments either render whole or drop whole while the
 * account label truncates first with ellipsis.
 */
export function ComposerSafeStatusView({ model }: { model: SafeStatusModel }) {
  const { t } = useTranslation();
  const containerRef = useRef<HTMLDivElement | null>(null);
  const accountRef = useRef<HTMLSpanElement | null>(null);
  const sepRef = useRef<HTMLSpanElement | null>(null);
  const widthsRef = useRef<Map<string, number>>(new Map());
  const sepWidthRef = useRef<number>(0);

  const signature = useMemo(
    () => `${model.accountLabel}\0${model.segments.map((s) => `${s.key}:${s.text}:${s.tightest ? 1 : 0}`).join("\0")}`,
    [model.accountLabel, model.segments],
  );

  // `null` means we are in the synchronous pre-paint measurement pass showing
  // every candidate segment (at most 3) so we can read their exact widths.
  const [fitState, setFitState] = useState<{ sig: string; fontTick: number; keys: string[] | null }>({
    sig: signature,
    fontTick: 0,
    keys: null,
  });
  const [fontTick, setFontTick] = useState(0);

  useEffect(() => {
    if (typeof document === "undefined" || !document.fonts?.ready) return;
    let alive = true;
    void document.fonts.ready.then(() => {
      if (!alive) return;
      widthsRef.current.clear();
      sepWidthRef.current = 0;
      setFontTick((n) => n + 1);
    });
    return () => {
      alive = false;
    };
  }, []);

  const visibleKeys = fitState.sig === signature && fitState.fontTick === fontTick ? fitState.keys : null;

  useLayoutEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const recompute = () => {
      const avail = Math.floor(container.clientWidth);
      if (avail <= 0 || model.segments.length === 0) return;

      const accountEl = accountRef.current;
      const accountWidth = accountEl ? Math.ceil(accountEl.scrollWidth) : 0;
      if (sepRef.current) {
        const w = Math.ceil(sepRef.current.getBoundingClientRect().width);
        if (w > 0) sepWidthRef.current = w;
      }

      for (const node of container.querySelectorAll<HTMLElement>("[data-safe-status-segment]")) {
        const text = node.dataset.safeStatusText;
        if (!text) continue;
        const w = Math.ceil(node.getBoundingClientRect().width);
        if (w > 0) widthsRef.current.set(text, w);
      }

      const measured = model.segments.map((seg) => ({
        key: seg.key,
        width: widthsRef.current.get(seg.text) ?? 0,
        tightest: seg.tightest,
      }));
      // Wait for an unmeasured segment before committing a filtered list.
      if (measured.some((m) => m.width <= 0) || sepWidthRef.current <= 0) return;

      const nextKeys = selectFittingSegmentKeys({
        availableWidth: avail,
        accountWidth,
        separatorWidth: sepWidthRef.current,
        segments: measured,
      });

      setFitState((prev) =>
        prev.sig === signature && prev.fontTick === fontTick && sameStringArray(prev.keys, nextKeys)
          ? prev
          : { sig: signature, fontTick, keys: nextKeys },
      );
    };

    recompute();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(recompute);
    ro.observe(container);
    return () => ro.disconnect();
  }, [model.segments, signature, fontTick]);

  const renderedSegments = useMemo(() => {
    if (!visibleKeys) return model.segments;
    const allowed = new Set(visibleKeys);
    return model.segments.filter((seg) => allowed.has(seg.key));
  }, [model.segments, visibleKeys]);

  const srLabel = buildSafeStatusAriaLabel(model, renderedSegments, t);

  return (
    <div ref={containerRef} data-composer-safe-status="" className="safe-status">
      <div
        data-safe-status-line=""
        className="safe-status-line flex h-4 w-full items-center justify-center font-mono text-2xs leading-4 whitespace-nowrap tabular-nums text-faint"
      >
        <span data-safe-status-sr="" className="sr-only">
          {srLabel}
        </span>
        <span
          aria-hidden="true"
          data-safe-status-visual=""
          className="flex min-w-0 max-w-full items-center justify-center"
        >
          <span
            ref={accountRef}
            data-safe-status-account=""
            data-signal={model.accountSignal}
            className={cn("min-w-0 truncate", signalClass(model.accountSignal))}
          >
            {model.accountLabel}
          </span>
          {renderedSegments.map((seg, idx) => (
            <Fragment key={seg.key}>
              <span
                ref={idx === 0 ? sepRef : undefined}
                data-safe-status-sep=""
                className="shrink-0 whitespace-pre"
              >
                {" · "}
              </span>
              <span
                data-safe-status-segment={seg.key}
                data-safe-status-text={seg.text}
                data-safe-status-tightest={seg.tightest ? "" : undefined}
                data-signal={seg.signal}
                className={cn("shrink-0 whitespace-nowrap", signalClass(seg.signal))}
              >
                {seg.text}
              </span>
            </Fragment>
          ))}
        </span>
      </div>
    </div>
  );
}

function MobileComposerSafeStatus({ snapshot }: { snapshot: SessionTraySnapshot }) {
  const { t } = useTranslation();
  const { data: accountList } = useAccounts();
  const model = buildSafeStatusModel(
    {
      source: snapshot.source,
      detail: snapshot.detail,
      info: snapshot.info,
      stateIn: snapshot.stateIn,
      quota: snapshot.quota,
      accountList,
    },
    t,
  );
  if (!model) return null;
  return <ComposerSafeStatusView model={model} />;
}

/**
 * Mobile-only safe-area status line mounted inside `SessionTrayStateProvider`.
 * Desktop viewports, ACP sessions, read-only sessions, and loading sessions
 * render nothing at all.
 */
export function ComposerSafeStatus({ snapshot }: { snapshot: SessionTraySnapshot }) {
  const mobileViewport = useMediaQuery(MOBILE_VIEWPORT_QUERY, {
    defaultValue: false,
    initializeWithValue: true,
  });
  if (!mobileViewport) return null;
  if (
    !snapshot.stateIn ||
    snapshot.source === "acp" ||
    snapshot.info.readOnly === true ||
    snapshot.detail.summary.scope === "external"
  ) {
    return null;
  }
  return <MobileComposerSafeStatus snapshot={snapshot} />;
}
