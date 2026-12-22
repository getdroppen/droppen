/*
 * Single-line read-only account + quota strip tucked into a phone's bottom
 * safe-area inset inside an existing session's `.pb-safe` composer container.
 *
 * Both inset visibility and overflow clipping are pure CSS (zero DOM
 * measurement, zero ResizeObserver, single render pass):
 * - `.safe-status` in `index.css` opens to `1rem` only when the bottom inset is
 *   30–40px, otherwise 0px with `.safe-status-line` set to `visibility: hidden`
 *   via `@container (max-height: 1px)`.
 * - `.safe-status-line` is a `1rem`-tall `flex-wrap: wrap` container clipped by
 *   `overflow: hidden`. Items appear in fixed priority order: account (flexes
 *   from 48px up to `max-content` and truncates first with ellipsis) ->
 *   tightest window -> its reset time (separate item, only when low/blocked) ->
 *   remaining windows in original order (up to 3 windows total). Every segment
 *   carries its own leading ` · ` and `shrink-0`, so any item that does not fit
 *   wraps cleanly onto row 2 and is clipped whole without dangling dots.
 *
 * Data comes straight from `SessionTrayStateProvider` plus the cached
 * `useAccounts()` list (zero new network requests), ticking on the shared
 * `useTicker(30_000)` clock (which pauses when hidden) so expired rests, past
 * quota resets, and aging `~` marks refresh automatically while idle.
 */
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { restChipText, restSignal, restUntilText, sessionRest, type Translate } from "@/features/accounts/account-rest";
import { quotaDoubtLabel } from "@/features/accounts/providers";
import { quotaGaugesAriaLabel, quotaWindowLabel } from "@/features/accounts/quota-bits";
import {
  accountUsageState,
  accountsForProvider,
  activeWindows,
  isLocalAccountSignedOut,
  isWindowActive,
  localAccountFor,
  localLoginOf,
  localLoginSignedOut,
  quotaAge,
  quotaDoubt,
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
import { useTicker } from "@/lib/ticker";

const MOBILE_VIEWPORT_QUERY = "(max-width: 767px)";

/** Shared cadence used to expire rests, past window resets, and stale `~` markers while idle. */
export const SAFE_STATUS_TICK_MS = 30_000;

/** Hard cap on how many quota windows may appear on the one-line strip. */
export const MAX_SAFE_STATUS_WINDOWS = 3;

export type SafeStatusSignal = "warn" | "failed";

export interface SafeStatusSegment {
  key: string;
  text: string;
  signal?: SafeStatusSignal;
  tightest?: boolean;
  /** True on a reset-time item paired with the preceding alerted window so its leading ` · ` shares the signal color. */
  isReset?: boolean;
}

export interface SafeStatusModel {
  accountLabel: string;
  accountSignal?: SafeStatusSignal;
  /** True for an unbound managed Claude session ("no account"), which reads verbatim without an "account ..." prefix. */
  unbound?: boolean;
  segments: SafeStatusSegment[];
  /** All selected quota windows (up to 3) in display order, read verbatim by assistive tech. */
  windows: QuotaWindow[];
  /** Reset labels keyed by `windowKey(w)` for alerted windows so screen readers announce them too. */
  windowResets: Record<string, string>;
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

/** Recompute reading-level doubt against `now` using the same rule as `useComposerQuotaState`. */
function liveReadingDoubt(quota: ComposerQuotaData, t: Translate, now: number): string | null {
  if (quota.legacyCodex) {
    const age = quotaAge(quota.legacyCodex.updatedAt, now);
    return quotaDoubtLabel(age === "stale" || age === "unknown" ? age : null, t);
  }
  if (quota.active) {
    const usage = accountUsageState(quota.active.kind, quota.active.usageEnabled, quota.active.error);
    return quotaDoubtLabel(quotaDoubt(usage, quota.active.updatedAt, now), t);
  }
  if (quota.legacyLocal) {
    return quotaDoubtLabel(quotaDoubt("ready", quota.legacyLocal.updatedAt, now), t);
  }
  return quota.gaugeDoubt ?? null;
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
      windows: [],
      windowResets: {},
      restText: `${t("resting")}, ${restChipText(rest, t, now)}`,
    };
  }

  // Third-party gateway (`env`) accounts have no quota probes; unbound managed
  // Claude sessions have no bound account to read quota for.
  if (unbound || boundRecord?.kind === "env") {
    return { accountLabel, accountSignal, unbound: unbound || undefined, segments: [], windows: [], windowResets: {} };
  }

  const live = quota ? activeWindows(quota.gaugeWindows, now) : [];
  const isBlocked = quota?.isBlocked === true;
  const readingDoubt = quota ? liveReadingDoubt(quota, t, now) : null;

  if (live.length === 0) {
    if (isBlocked) {
      return {
        accountLabel,
        accountSignal,
        segments: [{ key: "blocked", text: `${t("blocked")}!`, signal: "failed", tightest: true }],
        windows: [],
        windowResets: {},
        blockedOnly: true,
        isBlocked: true,
      };
    }
    return { accountLabel, accountSignal, segments: [], windows: [], windowResets: {} };
  }

  // Tightest window always goes first, followed by remaining windows in their
  // original order, capped at 3 windows total.
  const tightest = tightestWindow(live, now);
  const ordered = tightest
    ? [tightest, ...live.filter((w) => w !== tightest)].slice(0, MAX_SAFE_STATUS_WINDOWS)
    : live.slice(0, MAX_SAFE_STATUS_WINDOWS);

  const segments: SafeStatusSegment[] = [];
  const windowResets: Record<string, string> = {};
  for (const w of ordered) {
    const remaining = Math.max(0, Math.min(100, w.remainingPercent));
    const rounded = Math.round(remaining);
    const isTightest = w === tightest;
    const ownAge = w.updatedAt ? quotaAge(w.updatedAt, now) : "fresh";
    const doubtful = Boolean(readingDoubt) || ownAge !== "fresh";
    const showBlocked = isBlocked && isTightest;

    // Only low remaining headroom (<=30% warn, <=10% failed) or blocked takes
    // state color and shows reset time; stale/doubtful readings alone keep `~`
    // in neutral `faint` so waking a phone after idle never flashes yellow.
    const signal: SafeStatusSignal | undefined =
      showBlocked || remaining <= 10 ? "failed" : remaining <= 30 ? "warn" : undefined;

    const key = windowKey(w);
    segments.push({
      key,
      text: `${w.label} ${rounded}%${doubtful ? "~" : ""}${showBlocked ? "!" : ""}`,
      signal,
      tightest: isTightest,
    });

    if (signal && w.resetsAt) {
      const resetAt = formatResetAt(w.resetsAt, now);
      if (resetAt) {
        const resetText = t("resets {{at}}", { at: resetAt });
        windowResets[key] = resetText;
        segments.push({
          key: `${key}\0reset`,
          text: resetText,
          signal,
          isReset: true,
        });
      }
    }
  }

  return {
    accountLabel,
    accountSignal,
    segments,
    windows: ordered,
    windowResets,
    gaugeDoubt: readingDoubt,
    isBlocked,
  };
}

/** Plain screen-reader text covering all selected windows (including reset times on alerted windows). */
export function buildSafeStatusAriaLabel(
  model: SafeStatusModel,
  t: Translate,
  now: number = Date.now(),
): string {
  const accountPart = model.unbound
    ? model.accountLabel
    : t("account {{label}}", { label: model.accountLabel });
  if (model.restText) return `${accountPart}, ${model.restText}`;
  if (model.blockedOnly) return `${accountPart}, ${t("subscription quota")}: ${t("blocked")}`;
  if (model.windows.length === 0) return accountPart;

  const hasAlertReset = Object.keys(model.windowResets).length > 0;
  let quotaPart: string;
  if (!hasAlertReset) {
    quotaPart = quotaGaugesAriaLabel(model.windows, t, now);
  } else {
    const live = model.windows.filter((w) => isWindowActive(w, now));
    const heading = t("subscription quota");
    quotaPart =
      live.length === 0
        ? `${heading}: ${t("no current data")}`
        : `${heading}: ${live
            .map((w) => {
              const base = quotaWindowLabel(w, t);
              const reset = model.windowResets[windowKey(w)];
              return reset ? `${base}, ${reset}` : base;
            })
            .join(", ")}`;
  }

  const parts = [accountPart, quotaPart];
  if (model.isBlocked) parts.push(t("blocked"));
  if (model.gaugeDoubt) parts.push(model.gaugeDoubt);
  return parts.join(", ");
}

function signalClass(signal: SafeStatusSignal | undefined): string | undefined {
  if (signal === "failed") return "text-danger";
  if (signal === "warn") return "text-warn-fg";
  return undefined;
}

/** Pure single-pass presentation of a `SafeStatusModel` with CSS-only wrapping and clipping. */
export function ComposerSafeStatusView({ model, now }: { model: SafeStatusModel; now?: number }) {
  const { t } = useTranslation();
  const srLabel = buildSafeStatusAriaLabel(model, t, now);

  return (
    <div data-composer-safe-status="" className="safe-status">
      <div
        data-safe-status-line=""
        className="safe-status-line flex h-4 w-full flex-wrap content-start items-start justify-center overflow-hidden font-mono text-2xs leading-4 whitespace-nowrap tabular-nums text-faint"
      >
        <span data-safe-status-sr="" className="sr-only">
          {srLabel}
        </span>
        <span
          aria-hidden="true"
          data-safe-status-account=""
          data-signal={model.accountSignal}
          className={cn(
            "h-4 min-w-0 max-w-max flex-[1_1_48px] truncate",
            signalClass(model.accountSignal),
          )}
        >
          {model.accountLabel}
        </span>
        {model.segments.map((seg) => (
          <span
            key={seg.key}
            aria-hidden="true"
            data-safe-status-segment={seg.key}
            data-safe-status-tightest={seg.tightest ? "" : undefined}
            data-safe-status-reset={seg.isReset ? "" : undefined}
            data-signal={seg.signal}
            className={cn("inline-flex h-4 shrink-0 items-center whitespace-nowrap", signalClass(seg.signal))}
          >
            <span className={cn("whitespace-pre", !seg.isReset && "text-faint")}>{" · "}</span>
            <span>{seg.text}</span>
          </span>
        ))}
      </div>
    </div>
  );
}

function MobileComposerSafeStatus({ snapshot }: { snapshot: SessionTraySnapshot }) {
  const { t } = useTranslation();
  const { data: accountList } = useAccounts();
  const now = useTicker(SAFE_STATUS_TICK_MS);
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
    now,
  );
  if (!model) return null;
  return <ComposerSafeStatusView model={model} now={now} />;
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
