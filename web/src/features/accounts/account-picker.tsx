import { CaretDownIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { quotaDoubtLabel } from "@/features/accounts/providers";
import { QuotaGauges } from "@/features/accounts/quota-bits";
import { useOrderedAccounts } from "@/features/accounts/account-order";
import {
  accountKindLabel,
  accountUsageState,
  isLocalAccountSignedOut,
  localLoginLabel,
  localLoginSignedOut,
  quotaAge,
  quotaDoubt,
  tightestWindow,
  useQuota,
  type Account,
  type AccountProvider,
  type AccountUsageState,
  type LocalLogin,
  type Quota,
  type QuotaWindow,
  type StartReason,
} from "@/features/accounts/use-accounts";
import { cn } from "@/lib/cn";
import { formatRelative, formatResetAt } from "@/lib/format";
import { MachineLink } from "@/app/machine-route";
import { addEnvSearch, agentsSearch } from "@/features/settings/agents/agents-tabs";

/**
 * Which login to run under, with how much fuel each one has left.
 *
 * The choice used to be a bare `<select>` of names, which made the one thing
 * that decides it — remaining quota — invisible until after the session was
 * started. Every row therefore carries the tightest of that account's windows:
 * a login with 80% of its week but 3% of its five hours is empty *now*, so the
 * summary shows the window closest to running out rather than an average.
 *
 * Readings come from the shared quota cache only. Opening the list never
 * triggers a probe: the server spends a small hourly budget of `claude /usage`
 * calls per account, and a picker that refetched on open would burn it.
 */

/** The one-line usage summary at the right of a row, or its excuse for having none. */
function RowQuota({
  usage,
  windows,
  updatedAt,
}: {
  usage: AccountUsageState;
  windows: QuotaWindow[];
  updatedAt: string | null;
}) {
  const { t } = useTranslation();

  // Sessions report windows for any account — one that never had a /usage
  // login, an env block on a relay that passes rate limits through — so the
  // tightest window is shown whenever there is one, in every usage state. The
  // usage state is only the excuse for having no numbers, and then reads
  // exactly as it always has.
  const w = tightestWindow(windows);
  if (!w) {
    // An API key has no /usage endpoint to read, so it gets no summary at all —
    // the "API key" chip beside the label is the whole explanation.
    if (usage === "not_applicable") return null;
    if (usage === "unavailable") {
      return (
        <span
          className="ml-auto shrink-0 font-mono text-[9px] leading-none text-faint"
          title={t("the last quota probe failed; it will be retried")}
        >
          {t("usage unavailable")}
        </span>
      );
    }
    if (usage === "login_needed") {
      return (
        <span className="ml-auto shrink-0 font-mono text-[9px] leading-none text-faint">{t("usage not enabled")}</span>
      );
    }
    if (usage === "login_expired") {
      return (
        <span data-signal="warn" className="ml-auto shrink-0 font-mono text-[9px] leading-none text-warn-fg">{t("usage login expired")}</span>
      );
    }
    return <span className="ml-auto shrink-0 font-mono text-[9px] leading-none text-faint">{t("no current data")}</span>;
  }

  // A number the server has not refreshed in a while is a number about the
  // past. Say so rather than letting it pass for the current reading — and say
  // it for a reading that carries no timestamp at all, which by this point in
  // the row means windows nobody can date rather than an account still warming
  // up (that one returned above with no windows to show).
  const age = quotaAge(updatedAt);
  // This row prints the reset *time* rather than the countdown the overview
  // shows: there is no width here for both, "5h · 2h" read as two durations
  // with no hint which was which, and the clock reading is the one a person
  // plans around.
  const resetAt = formatResetAt(w.resetsAt);
  return (
    <span className="ml-auto flex shrink-0 items-center gap-1">
      <QuotaGauges windows={[w]} />
      <span
        className="font-mono text-[9px] leading-none text-faint"
        title={resetAt && w.resetsAt ? new Date(w.resetsAt).toLocaleString() : undefined}
      >
        {w.label}
        {resetAt ? ` · ${resetAt}` : ""}
      </span>
      {age !== "fresh" && (
        <span data-signal="warn" className="font-mono text-[9px] leading-none text-warn-fg"
          title={
            age === "stale"
              ? t("last read {{ago}} ago", { ago: formatRelative(updatedAt) })
              : t("nothing says when this reading was taken, so it may be any age")
          }
        >
          {age === "stale" ? t("stale") : t("age unknown")}
        </span>
      )}
    </span>
  );
}

function AccountRow({
  label,
  chip,
  email,
  note,
  local,
  autoRow,
  selected,
  disabled,
  onSelect,
  usage,
  windows,
  updatedAt,
}: {
  label: string;
  chip?: string;
  email?: string;
  /** A warning under the name: what is wrong with this login and how to fix it. */
  note?: string;
  /** The local login's state, for a stored `kind === "local"` account row. */
  local?: string;
  /** True for the automatic-rotation row. */
  autoRow?: boolean;
  selected: boolean;
  disabled: boolean;
  onSelect: () => void;
  usage: AccountUsageState;
  windows: QuotaWindow[];
  updatedAt: string | null;
}) {
  return (
    <button
      type="button"
      data-local-login={local}
      data-auto-account={autoRow ? "" : undefined}
      // Re-picking what is already in force is a no-op everywhere this is used,
      // and in the session badge it would open a pointless confirmation.
      disabled={disabled || selected}
      onClick={onSelect}
      className={cn(
        "flex w-full cursor-pointer flex-col gap-0.5 rounded-sm px-2.5 py-1.5 text-left font-mono text-2xs transition-colors",
        selected ? "bg-selected font-medium text-fg" : "text-fg hover:bg-hover",
        disabled && !selected && "cursor-default opacity-40",
      )}
    >
      {/*
        The name is what the picker exists to show, so it never pays for the
        quota summary beside it: once a reset time is spelled out in full the
        pair no longer fits a phone-width row, and the quota drops to a second
        line of its own (`ml-auto` keeps it right) rather than truncating the
        name. `flex-auto` rather than `flex-1` so the wrap is decided against
        the name's real width; a row that fits still renders as one line.
      */}
      <span className="flex w-full flex-wrap items-center gap-x-1.5 gap-y-0.5">
        <span className="min-w-0 flex-auto truncate">{label}</span>
        {chip && <Badge variant="outline">{chip}</Badge>}
        <RowQuota usage={usage} windows={windows} updatedAt={updatedAt} />
      </span>
      {email && <span className="w-full truncate text-[10px] text-faint">{email}</span>}
      {note && <span data-signal="warn" className="w-full text-[10px] leading-snug whitespace-normal text-warn-fg">{note}</span>}
    </button>
  );
}

export type AccountRowsProps = {
  /** The stored accounts (including any `kind === "local"` account), in the order the server lists them. */
  accounts: Account[];
  /** The account in force; `null` means automatic rotation (when `allowAuto` is set), or legacy local login when `legacyLocal` is set. */
  value: string | null;
  /** A row was picked. `null` means automatic rotation (or legacy local login when `legacyLocal` is set). */
  onSelect: (id: string | null) => void;
  /** Offer "automatic rotation" / "default account" as the first row (new sessions & chats). */
  allowAuto?: boolean;
  /** The account the server's start rule would currently pick, when known from `GET /api/accounts/start`. */
  autoAccount?: Account | null;
  /** Why `autoAccount` was chosen (`"default"`, `"rotated"`, `"auto"`, etc.), so a configured default is not labelled automatic rotation. */
  autoReason?: StartReason | null;
  /** Legacy (`<= v0.2.155`) local login option when talking to a server without `kind === "local"` accounts. */
  legacyLocal?: LocalLogin | null;
  /** Which CLI these accounts belong to. */
  provider?: AccountProvider;
  disabled?: boolean;
  /** A borderless trigger, for a composer's chips row (`ComposerSelect` ghost). */
  ghost?: boolean;
  /** Tray top-bar trigger (32px, rounded-sm, matches composer tray chips). */
  tray?: boolean;
};

/** How to sign the local login back in, said where a `local` account is signed out. */
export function localLoginHint(provider: AccountProvider, t: (key: string) => string): string {
  if (provider === "codex") {
    return t(
      "your own codex login on this device is signed out: run `codex login` in a terminal on this device. API key or custom endpoint in your shell? Add a Codex · env account.",
    );
  }
  if (provider === "agy") {
    return t("your own Antigravity login on this device is signed out: run `agy acp --login` in a terminal on this device");
  }
  return t(
    "your own claude login on this device is signed out: run `claude` in a terminal on this device, then `/login`. API key or gateway in your shell? Add a Claude Code · env account.",
  );
}

/**
 * Rich signed-out notice for a local login, with a direct link/button to the
 * provider's `env` account flow for users whose API key or gateway is set in
 * their shell settings (which Droppen does not take keys from).
 */
export function LocalLoginHint({
  provider,
  onAddEnv,
  onNavigate,
  suffix,
}: {
  provider: AccountProvider;
  /** Open the add-account modal directly on the provider's `env` step when already in Settings. */
  onAddEnv?: () => void;
  /** Called before navigating away to Settings (e.g. to close an open popover). */
  onNavigate?: () => void;
  /** Optional trailing text (e.g. "or pick an account below"), shown inline on desktop and cleanly below on mobile. */
  suffix?: string;
}) {
  const { t } = useTranslation();
  if (provider === "agy") {
    return (
      <>
        {localLoginHint("agy", t)}
        {suffix && (
          <>
            {" — "}
            {suffix}
          </>
        )}
      </>
    );
  }

  const lead =
    provider === "codex"
      ? t(
          "your own codex login on this device is signed out: run `codex login` in a terminal on this device. API key or custom endpoint in your shell?",
        )
      : t(
          "your own claude login on this device is signed out: run `claude` in a terminal on this device, then `/login`. API key or gateway in your shell?",
        );
  const actionLabel =
    provider === "codex" ? t("Add a Codex · env account") : t("Add a Claude Code · env account");
  const actionClass =
    "inline-flex cursor-pointer items-center underline underline-offset-2 hover:text-fg pointer-coarse:min-h-11 max-md:min-h-11";

  return (
    <>
      {lead}{" "}
      <span className="inline max-md:block">
        {onAddEnv ? (
          <button type="button" data-add-env-link={provider} onClick={onAddEnv} className={actionClass}>
            {actionLabel}
          </button>
        ) : (
          <MachineLink
            to="/settings"
            search={addEnvSearch(provider)}
            data-add-env-link={provider}
            onClick={onNavigate}
            className={actionClass}
          >
            {actionLabel}
          </MachineLink>
        )}
        {suffix && (
          <>
            <span className="max-md:hidden">{" — "}</span>
            <span className="max-md:block max-md:first-letter:uppercase">{suffix}</span>
          </>
        )}
      </span>
    </>
  );
}

/**
 * The rows on their own, for callers that already own a popover — the session
 * badge keeps its two-step confirmation in the same panel, so it supplies the
 * container and this only renders the choices and reports the pick.
 */
export function AccountRows({
  accounts,
  value,
  onSelect,
  allowAuto = false,
  autoAccount = null,
  autoReason = null,
  legacyLocal,
  provider = "claude",
  disabled = false,
}: AccountRowsProps) {
  const { t } = useTranslation();
  // Cache read only: never a fetch of its own (see the note at the top).
  const { data: quota } = useQuota();
  const quotaById = new Map((quota?.accounts ?? []).map((a) => [a.id, a]));
  const orderedAccounts = useOrderedAccounts(accounts);
  const autoQuota = autoAccount ? quotaById.get(autoAccount.id) : undefined;
  const legacyMode = legacyLocal !== undefined;
  const legacySignedOut = localLoginSignedOut(legacyLocal);
  const autoRowLabel =
    autoReason === "default"
      ? t("default account")
      : autoReason === "rotated"
        ? t("default (rotated)")
        : t("automatic rotation");
  const autoRowSub = !autoAccount
    ? undefined
    : autoReason === "default"
      ? autoAccount.label
      : autoReason === "rotated"
        ? t("using {{label}}", { label: autoAccount.label })
        : t("next: {{label}}", { label: autoAccount.label });

  return (
    <div className="flex flex-col gap-0.5">
      {legacyMode && (
        <AccountRow
          label={localLoginLabel(legacyLocal, t)}
          chip="local"
          local={legacyLocal?.state ?? "unknown"}
          note={legacySignedOut ? localLoginHint(provider, t) : undefined}
          selected={value === null}
          disabled={disabled}
          onSelect={() => onSelect(null)}
          usage="ready"
          windows={provider === "codex" ? (quota?.codex?.windows ?? []) : provider === "agy" ? (quota?.agy?.windows ?? []) : (quota?.claude?.windows ?? [])}
          updatedAt={provider === "codex" ? (quota?.codex?.updatedAt ?? null) : provider === "agy" ? (quota?.agy?.updatedAt ?? null) : (quota?.claude?.updatedAt ?? null)}
        />
      )}
      {!legacyMode && allowAuto && orderedAccounts.length > 0 && (
        <AccountRow
          autoRow
          label={autoRowLabel}
          email={autoRowSub}
          selected={value === null}
          disabled={disabled}
          onSelect={() => onSelect(null)}
          usage={autoAccount ? accountUsageState(autoAccount.kind, autoAccount.usageEnabled, autoQuota?.error) : "not_applicable"}
          windows={autoQuota?.windows ?? []}
          updatedAt={autoQuota?.updatedAt ?? null}
        />
      )}
      {orderedAccounts.map((a) => {
        const q = quotaById.get(a.id);
        const signedOut = isLocalAccountSignedOut(a, q);
        const rowLabel = a.kind === "local" && signedOut
          ? `${a.label} (${t("signed out")})`
          : q?.plan
            ? `${a.label} · ${q.plan}`
            : a.label;
        return (
          <AccountRow
            key={a.id}
            label={rowLabel}
            chip={accountKindLabel(a.kind)}
            email={q?.email ?? a.email}
            local={a.kind === "local" ? (signedOut ? "signed_out" : "signed_in") : undefined}
            note={signedOut ? localLoginHint(provider, t) : undefined}
            selected={a.id === value}
            disabled={disabled}
            onSelect={() => onSelect(a.id)}
            usage={accountUsageState(a.kind, a.usageEnabled, q?.error)}
            windows={q?.windows ?? []}
            updatedAt={q?.updatedAt ?? null}
          />
        );
      })}
      {!legacyMode && accounts.length === 0 && (
        <div className="px-1 py-1 text-2xs text-faint">
          {t("no accounts yet")}
          {" · "}
          <MachineLink to="/settings" search={agentsSearch(provider)} className="text-accent hover:underline">
            {t("Settings")}
          </MachineLink>
        </div>
      )}
    </div>
  );
}

/**
 * Shared trigger summary resolver for `AccountPicker` and the narrow composer
 * tray summary chip: resolves label, legacy local quota window, staleness
 * doubt (`~`), signed-out state, and blocked flag in one place.
 */
export function resolveAccountTrigger(
  {
    accounts,
    value,
    allowAuto = false,
    autoAccount = null,
    autoReason = null,
    legacyLocal,
    provider = "claude",
  }: Pick<AccountRowsProps, "accounts" | "value" | "allowAuto" | "autoAccount" | "autoReason" | "legacyLocal" | "provider">,
  quota: Quota | undefined,
  t: (key: string) => string,
) {
  const legacyMode = legacyLocal !== undefined;
  const selected = value === null ? null : (accounts.find((a) => a.id === value) ?? null);
  const shown = selected ?? (!legacyMode && allowAuto ? autoAccount : null);
  const activeQuota = shown ? quota?.accounts.find((a) => a.id === shown.id) : undefined;
  const signedOutPick = legacyMode
    ? value === null && localLoginSignedOut(legacyLocal)
    : isLocalAccountSignedOut(shown, activeQuota);
  const autoTriggerLabel =
    autoReason === "default"
      ? autoAccount
        ? `${t("default")} · ${autoAccount.label}`
        : t("default account")
      : autoReason === "rotated"
        ? autoAccount
          ? `${t("default (rotated)")} · ${autoAccount.label}`
          : t("default (rotated)")
        : autoAccount
          ? `${t("auto")} · ${autoAccount.label}`
          : t("automatic rotation");
  const label = legacyMode
    ? selected
      ? selected.label
      : localLoginLabel(legacyLocal, t)
    : accounts.length === 0
      ? t("no accounts")
      : value === null && allowAuto
        ? autoTriggerLabel
        : selected
          ? signedOutPick
            ? `${selected.label} (${t("signed out")})`
            : selected.label
          : t("no account");
  const shortLabel = legacyMode
    ? selected
      ? selected.label
      : localLoginLabel(legacyLocal, t)
    : shown
      ? shown.label
      : label;
  const legacyQuota =
    legacyMode && value === null
      ? provider === "codex"
        ? quota?.codex
        : provider === "agy"
          ? quota?.agy
          : quota?.claude
      : null;
  const windows = legacyQuota ? legacyQuota.windows : (activeQuota?.windows ?? []);
  const summary = tightestWindow(windows);
  const doubt = legacyQuota
    ? quotaDoubt("ready", legacyQuota.updatedAt ?? null)
    : shown
      ? quotaDoubt(accountUsageState(shown.kind, shown.usageEnabled, activeQuota?.error), activeQuota?.updatedAt ?? null)
      : null;
  const blocked =
    activeQuota?.blocked === true || (legacyQuota != null && "blocked" in legacyQuota && legacyQuota.blocked === true);
  return { legacyMode, selected, shown, activeQuota, signedOutPick, label, shortLabel, legacyQuota, windows, summary, doubt, blocked };
}

/**
 * The rows behind a select-shaped trigger, for forms. The trigger repeats the
 * chosen login's tightest window, so the quota is legible without opening it.
 */
export function AccountPicker({
  accounts,
  value,
  onSelect,
  allowAuto = false,
  autoAccount = null,
  autoReason = null,
  legacyLocal,
  provider = "claude",
  disabled = false,
  ghost = false,
  tray = false,
}: AccountRowsProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const { data: quota } = useQuota();
  const { signedOutPick, label, summary, doubt } = resolveAccountTrigger(
    { accounts, value, allowAuto, autoAccount, autoReason, legacyLocal, provider },
    quota,
    t,
  );

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        disabled={disabled}
        title={signedOutPick ? localLoginHint(provider, t) : t("account")}
        aria-label={t("account")}
        data-signal={signedOutPick ? "warn" : undefined}
        className={cn(
          tray
            ? "flex h-8 max-w-full shrink-0 cursor-pointer items-center gap-1.5 rounded-sm px-2 font-mono text-2xs transition-colors hover:bg-hover data-[popup-open]:bg-selected data-[popup-open]:text-fg"
            : ghost
              ? "flex h-6 min-w-0 max-w-44 shrink cursor-pointer items-center gap-1 rounded-sm pr-1 pl-1.5 font-mono text-2xs hover:bg-hover data-[popup-open]:bg-selected data-[popup-open]:text-fg max-md:max-w-32"
              : "flex h-6 max-w-full cursor-pointer items-center gap-1 rounded-sm border border-border-field bg-bg px-1.5 font-mono text-2xs focus:border-fg",
          signedOutPick ? "text-warn-fg" : "text-muted hover:text-fg",
          "focus:outline-none disabled:cursor-default disabled:opacity-40",
        )}
      >
        <span className="max-w-40 truncate">{label}</span>
        {summary && <QuotaGauges windows={[summary]} />}
        {summary && doubt && (
          <span
            data-signal="warn"
            className="font-mono text-[9px] leading-none text-warn-fg"
            title={quotaDoubtLabel(doubt, t) ?? undefined}
          >
            ~
          </span>
        )}
        <CaretDownIcon className="size-2.5 shrink-0 text-faint" />
      </PopoverTrigger>
      <PopoverContent side={tray ? "top" : "bottom"} className="max-h-[50vh] w-72 max-w-[calc(100vw-2rem)] overflow-y-auto p-px">
        <AccountRows
          accounts={accounts}
          value={value}
          allowAuto={allowAuto}
          autoAccount={autoAccount}
          autoReason={autoReason}
          legacyLocal={legacyLocal}
          provider={provider}
          disabled={disabled}
          onSelect={(id) => {
            onSelect(id);
            setOpen(false);
          }}
        />
      </PopoverContent>
    </Popover>
  );
}
