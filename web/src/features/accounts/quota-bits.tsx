import { useId } from "react";
import { CalendarBlankIcon, CalendarDotsIcon, ClockIcon, TimerIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import {
  displayColumns,
  estimateRowInlineRem,
  inlineResetBreakpointClass,
  parseQuotaWindowLabel,
  planAccountQuotaLayout,
  sideBySideGroupsClass,
  type AccountQuotaLayout,
  type ParsedQuotaLabel,
  type QuotaModelGroup,
  type QuotaWindowItem,
} from "@/features/accounts/quota-layout";
import {
  accountKindLabel,
  accountUsageState,
  activeWindows,
  isWindowActive,
  quotaAge,
  usageNotice,
  type AccountProvider,
  type AccountQuota,
  type AccountUsageState,
  type AgyQuota,
  type ClaudeQuota,
  type CodexQuotaSource,
  type QuotaReadingSource,
  type QuotaWindow,
} from "@/features/accounts/use-accounts";
import { cn } from "@/lib/cn";
import { formatRelative, formatResetAt, formatUntil } from "@/lib/format";
import type { IconComponent } from "@/lib/icon";
import { MachineLink } from "@/app/machine-route";
import { agentsSearch } from "@/features/settings/agents/agents-tabs";

/**
 * The quota readouts shared by the composer gauges, the account picker and the
 * popover overview. They all draw the same window twice over — a thin "how much
 * is left" bar and a fuller "how much is gone" row — so the colour thresholds
 * live here once rather than drifting per call site.
 */

/** Bars that read as "left" go red as the window empties. */
export function remainingTone(remaining: number): string {
  return remaining <= 10 ? "bg-danger" : remaining <= 30 ? "bg-warn" : "bg-fg/70";
}

/** Overview bars read as "used", so they warn as the window fills up. */
export function usedTone(used: number): string {
  return used >= 90 ? "bg-danger" : used >= 80 ? "bg-warn" : "bg-fg/70";
}

/**
 * What is true of a reading *besides* its numbers: how old it is, where it came
 * from, and whether the account is out.
 *
 * Every place that shows a percentage shows this too. The bug it exists for was
 * a Codex panel reporting "30% of the week left" for an account that was at
 * 100% and blocked: the number was three days old, scraped out of a session
 * log, and nothing on screen said either thing. A reading that cannot be dated
 * (`unknown`) is drawn as differently from a fresh one as a stale reading is —
 * "no timestamp" is not "just now".
 */
export function QuotaReadingNote({
  updatedAt,
  source,
  blocked,
  className,
}: {
  updatedAt: string | null | undefined;
  /**
   * Codex: `session_log` is the fallback, and says so. Claude: `session` is a
   * live session's rate-limit events, `probe` the idle-time `/usage` fallback.
   */
  source?: CodexQuotaSource | QuotaReadingSource;
  /** Codex only; `null`/undefined is unknown, which says nothing either way. */
  blocked?: boolean | null;
  className?: string;
}) {
  const { t } = useTranslation();
  const age = quotaAge(updatedAt);
  return (
    <div className={cn("flex flex-wrap items-center gap-x-1.5 font-mono text-[9px] leading-none", className)}>
      {blocked === true && (
        <span data-signal="failed" className="rounded bg-danger/15 px-1 py-0.5 text-danger" title={t("Codex is refusing ordinary usage on this account until the window resets.")}>
          {t("blocked")}
        </span>
      )}
      {age === "fresh" && (
        <span className="text-faint" title={updatedAt ? new Date(updatedAt).toLocaleString() : undefined}>
          {t("read {{ago}} ago", { ago: formatRelative(updatedAt ?? null) })}
        </span>
      )}
      {age === "stale" && (
        <span data-signal="warn" className="text-warn-fg" title={updatedAt ? new Date(updatedAt).toLocaleString() : undefined}>
          {t("stale")} · {t("read {{ago}} ago", { ago: formatRelative(updatedAt ?? null) })}
        </span>
      )}
      {age === "unknown" && (
        <span data-signal="warn" className="text-warn-fg" title={t("nothing says when this reading was taken, so it may be any age")}>
          {t("age unknown")}
        </span>
      )}
      {source === "session_log" && (
        <span className="text-faint" title={t("the codex app server could not be reached; these numbers come out of session logs")}>
          {t("from session logs")}
        </span>
      )}
      {source === "session" && <span className="text-faint">{t("from sessions")}</span>}
      {source === "probe" && <span className="text-faint">{t("from /usage")}</span>}
    </div>
  );
}

/** Pick a Phosphor icon describing a quota window's cadence and scope. */
export function quotaWindowIcon(window: Pick<QuotaWindow, "label" | "windowMinutes">): IconComponent {
  if (window.windowMinutes <= 0) return TimerIcon;
  if (window.windowMinutes < 1440) return ClockIcon;
  return window.label.includes("(") ? CalendarDotsIcon : CalendarBlankIcon;
}

type QuotaTranslate = (key: string, vars?: Record<string, string | number>) => string;

function quotaWindowLabel(
  w: Pick<QuotaWindow, "label" | "remainingPercent">,
  t: QuotaTranslate,
): string {
  const rounded = Math.round(Math.max(0, Math.min(100, w.remainingPercent)));
  return t("{{label}}: {{pct}}% left", { label: w.label, pct: rounded });
}

/** Accessible name combining the quota trigger heading with each active window's remaining % (or empty state). */
export function quotaGaugesAriaLabel(
  windows: readonly QuotaWindow[] | null | undefined,
  t: QuotaTranslate,
  now: number = Date.now(),
  windowSuffix?: (w: QuotaWindow) => string | null | undefined,
): string {
  const heading = t("subscription quota");
  const live = activeWindows(windows, now);
  if (live.length === 0) return `${heading}: ${t("no current data")}`;
  return `${heading}: ${live
    .map((w) => {
      const base = quotaWindowLabel(w, t);
      const suffix = windowSuffix?.(w);
      return suffix ? `${base}, ${suffix}` : base;
    })
    .join(", ")}`;
}

/** The composer's inline fuel gauges: one tiny bar per active window, % left. */
export function QuotaGauges({
  windows,
  showIcons = false,
}: {
  windows: QuotaWindow[];
  /** Prefix each gauge with a cadence icon (short rolling vs daily/weekly). */
  showIcons?: boolean;
}) {
  const { t } = useTranslation();
  const live = activeWindows(windows);
  if (live.length === 0) return null;
  return (
    <>
      {live.map((w) => {
        const remaining = Math.max(0, Math.min(100, w.remainingPercent));
        const rounded = Math.round(remaining);
        const Icon = showIcons ? quotaWindowIcon(w) : null;
        return (
          <span
            key={`${w.label} ${w.windowMinutes}`}
            className="flex items-center gap-0.5"
            title={quotaWindowLabel(w, t)}
          >
            {Icon && <Icon aria-hidden="true" className="mr-0.5 size-3 shrink-0 text-faint" />}
            <span data-signal="quota" className="h-[3px] w-5 overflow-hidden bg-border">
              {/* Anything left gets two pixels of bar: at one per cent the
                  honest width is a fifth of a pixel, which draws as nothing
                  and leaves the number sitting after an empty track. */}
              <span
                className={cn("block h-full", remainingTone(remaining))}
                style={{ width: remaining > 0 ? `max(2px, ${remaining}%)` : undefined }}
              />
            </span>
            <span className="font-mono text-[9px] leading-none tabular-nums text-faint">
              {rounded}%
            </span>
          </span>
        );
      })}
    </>
  );
}

export {
  parseQuotaWindowLabel,
  planAccountQuotaLayout,
  type AccountQuotaLayout,
  type ParsedQuotaLabel,
  type QuotaModelGroup,
  type QuotaWindowItem,
};

interface PreparedQuotaItem {
  item: QuotaWindowItem;
  remaining: number;
  rounded: number;
  resetText: string;
  signal: "failed" | "warn" | undefined;
  pctColor: string;
  rowTitle: string;
}

function prepareQuotaItem(item: QuotaWindowItem, t: QuotaTranslate): PreparedQuotaItem {
  const w = item.window;
  const remaining = Math.max(0, Math.min(100, w.remainingPercent));
  const rounded = Math.round(remaining);
  const resetRel = w.resetsAt ? formatUntil(w.resetsAt) : "";
  const resetAbs = formatResetAt(w.resetsAt);
  const resetLabel = resetRel && resetAbs ? `${resetRel} · ${resetAbs}` : resetAbs || resetRel;
  const resetText = resetLabel ? `↻ ${resetLabel}` : "";
  const signal = remaining <= 10 ? "failed" : remaining <= 30 ? "warn" : undefined;
  const pctColor = remaining <= 10 ? "text-danger" : remaining <= 30 ? "text-warn-fg" : "text-fg";
  const rowTitle = w.resetsAt
    ? `${w.label}: ${rounded}% ${t("left")} · ${resetRel}${resetAbs ? ` (${resetAbs})` : ""}`
    : `${w.label}: ${rounded}% ${t("left")}`;
  return { item, remaining, rounded, resetText, signal, pctColor, rowTitle };
}

function AccountQuotaWindowRow({
  entry,
  inlineResetClass,
}: {
  entry: PreparedQuotaItem;
  inlineResetClass: string;
}) {
  const { item, remaining, rounded, resetText, signal, pctColor, rowTitle } = entry;
  const w = item.window;
  return (
    <div
      data-quota-window={w.label}
      title={rowTitle}
      className="col-span-full grid min-w-0 grid-cols-subgrid items-center gap-y-0.5 font-mono text-2xs leading-4"
    >
      <div className="min-w-0">
        <span data-quota-label="" className="inline-block max-w-full break-words align-top text-faint">
          {item.label}
        </span>
        {item.model && <span className="sr-only"> ({item.model})</span>}
      </div>
      <span data-signal="quota" className="block h-[3px] w-10 shrink-0 overflow-hidden bg-border">
        <span
          className={cn("block h-full", remainingTone(remaining))}
          style={{ width: remaining > 0 ? `max(2px, ${remaining}%)` : "0%" }}
        />
      </span>
      <span data-signal={signal} className={cn("shrink-0 text-right tabular-nums", pctColor)}>
        {rounded}%
      </span>
      {resetText && (
        <span
          data-quota-reset=""
          className={cn(
            "col-span-full block min-w-0 whitespace-nowrap font-mono text-3xs leading-3.5 tabular-nums text-faint",
            inlineResetClass,
          )}
        >
          {resetText}
        </span>
      )}
    </div>
  );
}

/**
 * Compact quota meters for Settings › Agents & accounts rows: labels (period
 * and model) never truncate; when the column is narrow, reset timestamps wrap
 * cleanly underneath based on the column's own container width (`@container/quota`).
 * Multi-model accounts with multiple periods per model group under model headings.
 */
export function AccountQuotaBars({
  windows,
  updatedAt,
  dimmed = false,
  className,
}: {
  windows: readonly QuotaWindow[] | null | undefined;
  updatedAt?: string | null;
  dimmed?: boolean;
  className?: string;
}) {
  const { t } = useTranslation();
  const groupIdPrefix = useId();
  const live = activeWindows(windows);
  if (live.length === 0) return null;
  const age = quotaAge(updatedAt);
  const stale = age === "stale";
  const staleTitle =
    stale && updatedAt
      ? `${t("stale")} · ${t("read {{ago}} ago", { ago: formatRelative(updatedAt) })}`
      : undefined;
  const layout = planAccountQuotaLayout(live);

  if (layout.kind === "grouped") {
    const preparedGroups = layout.groups.map((group) => {
      const entries = group.items.map((item) => prepareQuotaItem(item, t));
      const rowRem = estimateRowInlineRem(
        entries.map((e) => e.item.label),
        entries.map((e) => e.resetText),
        0.5,
      );
      const headingRem = displayColumns(group.model) * 0.44 + 0.5;
      return {
        model: group.model,
        entries,
        inlineRem: Math.max(rowRem, headingRem),
      };
    });
    const maxInlineRem = preparedGroups.reduce((max, g) => Math.max(max, g.inlineRem), 0);
    const inlineResetClass = inlineResetBreakpointClass(maxInlineRem);
    const sideBySideClass = sideBySideGroupsClass(preparedGroups.map((g) => g.inlineRem));

    return (
      <div
        data-account-quota=""
        data-quota-layout="grouped"
        title={staleTitle}
        className={cn("@container/quota w-full min-w-0", (dimmed || stale) && "opacity-60", className)}
      >
        <div className={cn("flex min-w-0 flex-col items-start gap-y-2", sideBySideClass)}>
          {preparedGroups.map((group, idx) => {
            const headingId = `${groupIdPrefix}-group-${idx}`;
            return (
              <div
                key={group.model}
                role="group"
                aria-labelledby={headingId}
                data-quota-group={group.model}
                className="min-w-0 max-w-full"
              >
                <div
                  id={headingId}
                  data-quota-group-title=""
                  className="mb-0.5 min-w-0 break-words font-mono text-2xs font-medium leading-4 text-muted"
                >
                  {group.model}
                </div>
                <div className="grid min-w-0 grid-cols-[minmax(0,max-content)_2.5rem_2.1rem_minmax(0,1fr)] items-center gap-x-2 gap-y-1 pl-2">
                  {group.entries.map((entry) => (
                    <AccountQuotaWindowRow
                      key={`${entry.item.window.label} ${entry.item.window.windowMinutes}`}
                      entry={entry}
                      inlineResetClass={inlineResetClass}
                    />
                  ))}
                </div>
              </div>
            );
          })}
        </div>
      </div>
    );
  }

  const entries = layout.items.map((item) => prepareQuotaItem(item, t));
  const inlineRem = estimateRowInlineRem(
    entries.map((e) => e.item.label),
    entries.map((e) => e.resetText),
    0,
  );
  const inlineResetClass = inlineResetBreakpointClass(inlineRem);

  return (
    <div
      data-account-quota=""
      data-quota-layout="flat"
      title={staleTitle}
      className={cn("@container/quota w-full min-w-0", (dimmed || stale) && "opacity-60", className)}
    >
      <div className="grid min-w-0 grid-cols-[minmax(0,max-content)_2.5rem_2.1rem_minmax(0,1fr)] items-center gap-x-2 gap-y-1">
        {entries.map((entry) => (
          <AccountQuotaWindowRow
            key={`${entry.item.window.label} ${entry.item.window.windowMinutes}`}
            entry={entry}
            inlineResetClass={inlineResetClass}
          />
        ))}
      </div>
    </div>
  );
}

/** One active "5h" / "weekly" / "weekly (opus)" row of the popover overview. */
export function QuotaWindowRow({ w }: { w: QuotaWindow }) {
  const { t } = useTranslation();
  // Past-reset windows describe an interval that has already ended and must
  // never be shown (nor rendered with "now · <old date>").
  if (!isWindowActive(w)) return null;
  // The bar fills as the window is consumed (as on the stats page), while the
  // number stays the "left" reading the rest of the UI shows.
  const used = Math.max(0, Math.min(100, w.usedPercent));
  const resetAt = formatResetAt(w.resetsAt);
  // Windows of one reading can differ in age — a session reports the ones it
  // was told about, and the rest are whatever was read last — while the note
  // under them dates only the newest. A window that carries its own time and
  // is no longer fresh is dimmed, with its age on hover, rather than passing
  // for as current as its siblings.
  const age = w.updatedAt ? quotaAge(w.updatedAt) : "fresh";
  return (
    <div
      className={age !== "fresh" ? "opacity-50" : undefined}
      title={
        age === "stale"
          ? t("read {{ago}} ago", { ago: formatRelative(w.updatedAt ?? null) })
          : age === "unknown"
            ? t("age unknown")
            : undefined
      }
    >
      {/*
        Keep all three readings on one dense row. The label and reset cells may
        truncate independently, with the exact reset timestamp still available
        in the title, so a long localized date cannot double every row's height.
      */}
      <div className="grid grid-cols-[minmax(0,1.15fr)_auto_minmax(0,1.35fr)] items-baseline gap-x-1.5 font-mono text-2xs leading-4">
        <span className="min-w-0 truncate text-muted">{w.label}</span>
        <span
          data-signal={used >= 80 ? "warn" : undefined}
          className={cn("shrink-0 tabular-nums", used >= 80 ? "text-warn-fg" : "text-fg")}
        >
          {Math.round(w.remainingPercent)}% {t("left")}
        </span>
        {w.resetsAt && (
          <span
            className="min-w-0 truncate text-right text-[10px] leading-none whitespace-nowrap tabular-nums text-faint"
            title={resetAt ? new Date(w.resetsAt).toLocaleString() : undefined}
          >
            ↻ {formatUntil(w.resetsAt)}
            {resetAt && ` · ${resetAt}`}
          </span>
        )}
      </div>
      <div data-signal="quota" className="mt-0.5 h-1 overflow-hidden bg-border">
        <div className={cn("h-full", usedTone(used))} style={{ width: `${used}%` }} />
      </div>
    </div>
  );
}

/** One account (or the local login) inside the popover overview. */
export function QuotaBlock({
  title,
  chip,
  email,
  windows,
  current,
  provider = "claude",
  usage = "ready",
  updatedAt,
  source,
  blocked,
  notice,
}: {
  title: string;
  chip?: string;
  email?: string;
  windows: QuotaWindow[];
  current: boolean;
  /** Provider whose settings section the inline Settings link targets. */
  provider?: AccountProvider;
  /**
   * When these numbers were read. Passed wherever the caller has it — a block
   * that draws percentages without saying how old they are is the whole defect
   * this note exists for — and omitted only where there is nothing to date.
   */
  updatedAt?: string | null;
  /** Which reading this is: Codex's app server or log, Claude's session or probe. */
  source?: CodexQuotaSource | QuotaReadingSource;
  /** Codex only: whether ordinary usage is blocked right now. */
  blocked?: boolean | null;
  /**
   * Account blocks only, and only for the line about the /usage fallback: a
   * missing login points at the wizard, and a failed probe is transient — it
   * says nothing about the login, so it must not read as one that needs
   * redoing. Windows are drawn whatever this is.
   */
  usage?: AccountUsageState;
  /** A line above the readings, such as the account resting after a limit. */
  notice?: React.ReactNode;
}) {
  const { t } = useTranslation();
  const live = activeWindows(windows);
  // Session readings are primary and `/usage` is an optional idle-time
  // fallback. While a reading is fresh (<10 min), keep the composer card quiet
  // (`login_expired_idle` stays in Settings only); surface the banner here only
  // once readings are stale or absent.
  const usageLine = usageNotice(usage, updatedAt, live.length > 0);
  const showEmptyData = usage === "ready" || updatedAt != null || windows.length > 0;
  return (
    <div
      data-quota-card={current ? "current" : "other"}
      className={cn("rounded-sm border px-2.5 py-2", current ? "border-border-strong bg-selected" : "border-border")}
    >
      {notice}
      <div className="mb-0.5 flex min-w-0 items-center gap-1.5">
        <span className={cn("min-w-0 truncate font-mono text-2xs text-fg", current && "font-semibold")}>
          {title}
        </span>
        {chip && <Badge variant="outline">{chip}</Badge>}
        {email && (
          <span className="ml-auto min-w-0 truncate font-mono text-[9px] leading-none text-faint">{email}</span>
        )}
      </div>
      {usageLine === "unavailable" && (
        <div className="font-mono text-[10px] text-faint" title={t("the last quota probe failed; it will be retried")}>
          {t("usage unavailable")}
        </div>
      )}
      {(usageLine === "login_needed" || usageLine === "login_needed_idle") && (
        <div className="font-mono text-[10px] text-faint">
          {usageLine === "login_needed"
            ? t("usage not enabled")
            : t("usage not enabled · only affects the idle-time fallback")}
          {" · "}
          <MachineLink to="/settings" search={agentsSearch(provider)} className="text-accent hover:underline">
            {t("Settings")}
          </MachineLink>
        </div>
      )}
      {usageLine === "login_expired" && (
        <div data-signal="warn" className="font-mono text-[10px] text-warn-fg">
          {t("usage login expired")}
          {" · "}
          <MachineLink to="/settings" search={agentsSearch(provider)} className="text-accent hover:underline">
            {t("Settings")}
          </MachineLink>
        </div>
      )}
      {/* Render only active reported windows — never invent a missing window,
          never show a past-reset window, and present idle/expired accounts with
          a clean "no current data" state rather than 0%, expired, or "now". */}
      {live.length > 0 ? (
        <div className="flex flex-col gap-0.5">
          {live.map((w) => (
            <QuotaWindowRow key={`${w.label} ${w.windowMinutes}`} w={w} />
          ))}
          {updatedAt !== undefined && (
            <QuotaReadingNote updatedAt={updatedAt} source={source} blocked={blocked} className="mt-0.5" />
          )}
        </div>
      ) : (
        showEmptyData && <div className="font-mono text-[10px] text-faint">{t("no current data")}</div>
      )}
    </div>
  );
}

/**
 * The Claude popover overview: the current session's login first, followed by
 * any other accounts and the local login — each enclosed in its own bordered
 * card so one login's reading note can never look like a header above the next
 * account's card.
 */
export function ClaudeQuotaOverview({
  local,
  accounts,
  accountId,
  provider = "claude",
  activeNotice,
}: {
  /** Legacy transitional local quota when the server omits a `kind === "local"` entry from `accounts`. */
  local?: ClaudeQuota | AgyQuota | null;
  accounts: AccountQuota[];
  /** Bound account for the current session; null/undefined highlights the local row if any. */
  accountId?: string | null;
  /** Provider owning these quota cards (defaults to `"claude"`). */
  provider?: AccountProvider;
  /** Optional notice rendered inside the current account's card (e.g. rest). */
  activeNotice?: React.ReactNode;
}) {
  const { t } = useTranslation();
  const hasLocalAccount = accounts.some((a) => a.kind === "local");
  const active = accountId
    ? (accounts.find((a) => a.id === accountId) ?? null)
    : hasLocalAccount
      ? (accounts.find((a) => a.kind === "local") ?? null)
      : null;
  const others = active ? accounts.filter((a) => a.id !== active.id) : accounts;
  const showLegacyLocal = !hasLocalAccount && local != null;
  const localPlan = local && "plan" in local ? local.plan : null;
  const localBlock = showLegacyLocal && local ? (
    <QuotaBlock
      key="local"
      provider={provider}
      title={localPlan ? `${t("local login")} · ${localPlan}` : t("local login")}
      chip="local"
      windows={local.windows ?? []}
      current={!accountId}
      updatedAt={local.updatedAt ?? null}
      source={local.source}
    />
  ) : null;
  const renderAccount = (a: AccountQuota) => (
    <QuotaBlock
      key={a.id}
      provider={provider}
      title={a.plan ? `${a.label} · ${a.plan}` : a.label}
      chip={accountKindLabel(a.kind)}
      email={a.email}
      windows={a.windows}
      current={a.id === active?.id}
      usage={accountUsageState(a.kind, a.usageEnabled, a.error)}
      updatedAt={a.updatedAt}
      source={a.source}
      blocked={a.blocked}
      notice={a.id === active?.id ? activeNotice : undefined}
    />
  );

  return (
    <div className="flex flex-col gap-2">
      {active ? (
        <>
          {renderAccount(active)}
          {others.map(renderAccount)}
          {localBlock}
        </>
      ) : (
        <>
          {localBlock}
          {others.map(renderAccount)}
        </>
      )}
    </div>
  );
}
