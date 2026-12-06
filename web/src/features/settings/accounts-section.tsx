import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ArrowsClockwiseIcon,
  CaretRightIcon,
  CheckIcon,
  CircleNotchIcon,
  LockSimpleIcon,
  PencilSimpleIcon,
  PlusIcon,
  TrashIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { SelectField } from "@/components/ui/select";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { EnvBlockField } from "@/features/accounts/env-block-field";
import { parseEnvBlock } from "@/features/accounts/env-block";
import {
  accountsKey,
  accountEnvKeys,
  accountKindLabel,
  accountRotationToggleShown,
  accountsForProvider,
  accountUsageState,
  activeWindows,
  AUTO_COMPACT_WINDOW_ENV,
  compactTriggerAt,
  compactWindowCappedByBlock,
  compactWindowSetByBlock,
  compactWindowShown,
  formatCompactWindow,
  MAX_CONTEXT_TOKENS_ENV,
  parseCompactWindow,
  SMALL_CONTEXT_WINDOW,
  localLoginOf,
  localLoginSignedOut,
  quotaKey,
  useAccounts,
  usageNotice,
  useQuota,
  withAccount,
  type Account,
  type AccountKind,
  type AccountList,
  type AccountProvider,
  type AccountUsageState,
  type LocalLogin,
  type UsageNotice,
} from "@/features/accounts/use-accounts";
import { localLoginHint } from "@/features/accounts/account-picker";
import { useComposerStart } from "@/features/sessions/composer-controls";
import { activeRests, limitEventsKey, restSignal } from "@/features/accounts/account-rest";
import { RestChip } from "@/features/accounts/rest-chip";
import { ReauthDialog, SetupTokenDialog, UsageLoginDialog } from "@/features/settings/account-wizards";
import { LimitEventsPanel } from "@/features/settings/limit-events-panel";
import { cn } from "@/lib/cn";
import { PROVIDER_NAME } from "@/lib/provider-name";
import { SETTING_LABEL_CLASS, SettingsColumn, SettingField, SettingsHint, SettingsNote } from "@/features/settings/layout";
import { InlineEdit } from "@/features/settings/inline-edit";
import { isImeKeydown } from "@/lib/ime";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";

type AccountConflict = components["schemas"]["AccountConflict"];

/** POST /api/accounts answered 409: the same secret is already stored. */
class DuplicateAccountError extends Error {
  readonly existingLabel: string;
  constructor(existingLabel: string) {
    super("duplicate_account");
    this.existingLabel = existingLabel;
  }
}

function AccountLabel({ account }: { account: Account }) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();

  const rename = useMutation({
    mutationFn: async (label: string) => {
      const res = await api.PATCH("/api/accounts/{id}", {
        params: { path: { id: account.id } },
        body: { label },
      });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      void queryClient.invalidateQueries({ queryKey: quotaKey(machine) });
    },
  });

  return (
    <InlineEdit
      value={account.label}
      title={`${account.label} — ${t("rename account")}`}
      onCommit={(label) => rename.mutateAsync(label)}
      className={cn(SETTING_LABEL_CLASS, "min-w-0 max-w-full truncate text-left hover:underline hover:underline-offset-2")}
    />
  );
}

/** How long the collapsed auto-compact summary shows `saved` before clearing. */
export const COMPACT_SAVED_SUMMARY_MS = 4_000;

function useCompactWindowEditor(account: Account) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const saved = account.autoCompactWindow ?? null;
  // What is being typed; `null` is the box showing what is saved.
  const [draft, setDraft] = useState<string | null>(null);
  // What the last save did, for the note after it: a window saved (or a
  // cleared one, which the CLI's default then replaces), or a window cleared
  // that the block was overriding anyway, which changes nothing a session does.
  const [savedNow, setSavedNow] = useState<"saved" | "cleared-overridden" | null>(null);
  const locked = compactWindowSetByBlock(account);
  const text = locked ? (saved === null ? "" : formatCompactWindow(saved)) : (draft ?? (saved === null ? "" : formatCompactWindow(saved)));
  const typed = parseCompactWindow(text);
  const invalid = !locked && "issue" in typed;
  const invalidReason =
    invalid && "issue" in typed
      ? typed.issue === "range"
        ? t("from 100k to 1M tokens")
        : t("a number of tokens, such as 500k or 500000")
      : null;

  const save = useMutation({
    mutationFn: async (autoCompactWindow: number | null) => {
      const res = await api.PATCH("/api/accounts/{id}", {
        params: { path: { id: account.id } },
        body: { autoCompactWindow },
      });
      if (res.error) throw new Error(res.error.error);
      // A device whose Droppen predates the setting ignores it, and answers
      // with the account as it was.
      if ((res.data?.autoCompactWindow ?? null) !== autoCompactWindow) {
        throw new Error(t("Droppen on this device is too old for this setting; update it first"));
      }
      return res.data;
    },
    onSuccess: (updated, autoCompactWindow) => {
      setDraft(null);
      setSavedNow(locked && autoCompactWindow === null ? "cleared-overridden" : "saved");
      if (updated) {
        queryClient.setQueryData<AccountList>(accountsKey(machine), (list) => (list ? withAccount(list, updated) : list));
      } else {
        void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      }
    },
  });

  // Nothing is sent for a box that says nothing new, or nothing usable (the
  // line beside it says why), or while the last save is still on its way.
  const commit = () => {
    if (draft === null || "issue" in typed || save.isPending) return;
    if (typed.tokens === saved) {
      setDraft(null);
      return;
    }
    save.mutate(typed.tokens);
  };

  const savedNoteText =
    savedNow !== null && draft === null && !save.isError
      ? savedNow === "cleared-overridden"
        ? t("cleared: this account has no window of its own; {{name}} in its environment block still applies", { name: AUTO_COMPACT_WINDOW_ENV })
        : t("saved: new sessions use it at once; a running session restarts with its next message to use it, one with background tasks once they finish")
      : null;

  const clearSaved = useCallback(() => setSavedNow(null), []);

  return {
    saved,
    locked,
    draft,
    text,
    typed,
    invalid,
    invalidReason,
    savedNow,
    savedNoteText,
    isPending: save.isPending,
    error: save.isError ? save.error.message : null,
    onDraftChange: (value: string) => {
      if (save.isPending) return;
      setDraft(value);
      setSavedNow(null);
      save.reset();
    },
    onRevert: () => {
      if (save.isPending) return;
      setDraft(null);
      save.reset();
    },
    clearSaved,
    commit,
    clearOverridden: () => {
      if (!save.isPending) save.mutate(null);
    },
  };
}

type CompactWindowEditor = ReturnType<typeof useCompactWindowEditor>;

/**
 * Concise single-line summary for an account's auto-compact window on the
 * collapsed row; clicking toggles the full inline editor below the row so the
 * long estimate / env explanation never repeats across every account.
 */
function CompactWindowToggle({
  account,
  open,
  controlsId,
  editor,
  onToggle,
}: {
  account: Account;
  open: boolean;
  controlsId: string;
  editor: CompactWindowEditor;
  onToggle: () => void;
}) {
  const { t } = useTranslation();
  const saved = account.autoCompactWindow ?? null;
  const locked = compactWindowSetByBlock(account);
  const capped = !locked && saved !== null && compactWindowCappedByBlock(account);
  const state = locked ? "block" : saved === null ? "default" : "set";

  return (
    <button
      type="button"
      data-compact-toggle={state}
      aria-expanded={open}
      aria-controls={controlsId}
      onClick={onToggle}
      title={t("the context size Claude Code measures automatic compaction against, for this account's sessions")}
      className="inline-flex max-w-full min-w-0 items-center gap-1 text-xs leading-5 text-muted hover:text-fg pointer-coarse:min-h-9 pointer-coarse:py-1.5"
    >
      <CaretRightIcon className={cn("size-3 shrink-0 text-faint transition-transform", open && "rotate-90")} />
      <span className="shrink-0">{t("auto-compact window")}</span>
      <span className="text-faint" aria-hidden="true">·</span>
      {locked ? (
        <span className={cn("inline-flex min-w-0 items-center gap-1 truncate font-mono text-2xs", saved !== null ? "text-muted" : "text-faint")}>
          <LockSimpleIcon className="size-3 shrink-0" />
          <span className="truncate">
            {saved !== null
              ? `${t("env block")} · ${t("{{window}} unused", { window: formatCompactWindow(saved) })}`
              : t("env block")}
          </span>
        </span>
      ) : saved !== null ? (
        <span className="inline-flex min-w-0 items-center gap-1 truncate">
          <span className="font-mono text-2xs font-medium tabular-nums text-fg">{formatCompactWindow(saved)}</span>
          {capped && <span className="text-xs text-faint">· {t("may be capped")}</span>}
        </span>
      ) : (
        <span className="truncate text-xs text-faint">{t("CLI default")}</span>
      )}
      {!open &&
        (editor.isPending ? (
          <span className="inline-flex shrink-0 items-center gap-1 text-xs text-muted">
            <CircleNotchIcon className="size-3 shrink-0 animate-spin" />
            {t("saving…")}
          </span>
        ) : editor.error ? (
          <span data-signal="failed" className="inline-flex shrink-0 items-center gap-1 text-xs text-danger" title={editor.error}>
            <WarningIcon className="size-3 shrink-0" />
            {t("save failed")}
          </span>
        ) : editor.invalidReason ? (
          <span data-signal="warn" className="inline-flex shrink-0 items-center gap-1 text-xs text-warn-fg" title={editor.invalidReason}>
            <WarningIcon className="size-3 shrink-0" />
            {t("unsaved")}
          </span>
        ) : editor.savedNoteText ? (
          <span data-signal="ok" className="inline-flex shrink-0 items-center gap-1 text-xs text-ok" title={editor.savedNoteText}>
            <CheckIcon className="size-3 shrink-0" />
            {t("saved")}
          </span>
        ) : null)}
    </button>
  );
}

/**
 * A Claude account's auto-compact window: the context size, in tokens, the CLI
 * measures its automatic compaction against (its own
 * `CLAUDE_CODE_AUTO_COMPACT_WINDOW`). Typed as `500k` or `500000`, saved on
 * Enter or when the box loses focus; an empty box is no window of the
 * account's own, which leaves the CLI to its default. Beside it, about where
 * the CLI then compacts: an estimate of the CLI's own rule, never sent.
 *
 * Greyed out when the env block sets the variable itself, because that is the
 * value the CLI reads; a window saved before that is still shown, as not in
 * use, and can be cleared. A block that declares the model's context window
 * caps the setting, which is said rather than worked out here.
 *
 * The box stays focusable while a save is in flight (read-only, not
 * disabled) and says when what is typed is not a window. Only what a screen
 * reader should hear is in a live region: a warning, a failed save, the
 * saved note. The estimate changes with every key and is read with the box
 * instead (`aria-describedby`). Clearing an overridden window leaves focus
 * on the line that says what still applies.
 */
function CompactWindowField({ account, editor }: { account: Account; editor: CompactWindowEditor }) {
  const { t } = useTranslation();
  const hintRef = useRef<HTMLSpanElement>(null);
  const { saved, locked, text, typed, invalid, invalidReason, savedNow, savedNoteText, isPending, error } = editor;
  const id = `compact-window-${account.id}`;

  // The clear button goes once its window does: focus goes to the line that
  // says what applies now, rather than to the page.
  const wasClearedRef = useRef(savedNow === "cleared-overridden");
  useEffect(() => {
    const isCleared = savedNow === "cleared-overridden";
    if (isCleared && !wasClearedRef.current) hintRef.current?.focus();
    wasClearedRef.current = isCleared;
  }, [savedNow]);

  let hint: ReactNode = null;
  if (locked) {
    hint =
      saved === null ? (
        <SettingsNote mono={false} tone="muted" className="text-xs leading-5">
          {t("set by {{name}} in this account's environment block; change it there", { name: AUTO_COMPACT_WINDOW_ENV })}
        </SettingsNote>
      ) : (
        <SettingsNote mono={false} tone="muted" className="text-xs leading-5">
          {t("{{window}} is saved but not used: {{name}} in this account's environment block overrides it", {
            window: formatCompactWindow(saved),
            name: AUTO_COMPACT_WINDOW_ENV,
          })}
        </SettingsNote>
      );
  } else if ("issue" in typed) {
    // Said in the live region below instead.
  } else if (typed.tokens === null) {
    hint = (
      <SettingsNote mono={false} tone="muted" className="text-xs leading-5">
        {t("empty: the CLI's own default")}
      </SettingsNote>
    );
  } else {
    const onLarge = compactTriggerAt(typed.tokens).toLocaleString("en-US");
    hint = (
      <SettingsNote mono={false} tone="muted" className="text-xs leading-5 tabular-nums">
        {typed.tokens > SMALL_CONTEXT_WINDOW
          ? t("compacts at about {{tokens}} tokens on a 1M-context model, about {{small}} on a 200k one (an estimate: the CLI decides)", {
              tokens: onLarge,
              small: compactTriggerAt(SMALL_CONTEXT_WINDOW).toLocaleString("en-US"),
            })
          : t("compacts at about {{tokens}} tokens (an estimate: the CLI decides)", { tokens: onLarge })}
        {compactWindowCappedByBlock(account) && (
          <>
            {" · "}
            {t("{{name}} in the environment block caps it when smaller", { name: MAX_CONTEXT_TOKENS_ENV })}
          </>
        )}
      </SettingsNote>
    );
  }
  const problem = error ? (
    <SettingsNote mono={false} tone="danger" className="text-xs leading-5">
      {error}
    </SettingsNote>
  ) : invalidReason ? (
    <SettingsNote mono={false} tone="warn" className="text-xs leading-5">
      {invalidReason}
    </SettingsNote>
  ) : null;

  return (
    <div data-compact-window={locked ? "block" : saved === null ? "default" : "set"} className="flex w-full flex-col gap-1.5">
      <div className="flex flex-wrap items-center gap-2">
        <label
          htmlFor={id}
          className="text-xs font-medium text-fg"
          title={t("the context size Claude Code measures automatic compaction against, for this account's sessions")}
        >
          {t("auto-compact window")}
        </label>
        <Input
          id={id}
          value={text}
          disabled={locked}
          readOnly={isPending}
          aria-busy={isPending || undefined}
          aria-invalid={invalid || undefined}
          inputMode="text"
          autoComplete="off"
          spellCheck={false}
          placeholder={locked ? t("env block") : t("CLI default")}
          aria-describedby={`${id}-hint ${id}-problem`}
          onChange={(e) => editor.onDraftChange(e.target.value)}
          onBlur={editor.commit}
          onKeyDown={(e) => {
            if (isImeKeydown(e)) return;
            if (e.key === "Enter") {
              e.preventDefault();
              editor.commit();
            } else if (e.key === "Escape") {
              e.preventDefault();
              editor.onRevert();
            }
          }}
          className="w-28 font-mono disabled:cursor-not-allowed disabled:bg-raised disabled:text-faint"
        />
        {locked && saved !== null && (
          <Button
            variant="secondary"
            aria-disabled={isPending || undefined}
            onClick={editor.clearOverridden}
            title={t("clear the saved window")}
          >
            {t("clear")}
          </Button>
        )}
      </div>
      <span id={`${id}-hint`} ref={hintRef} tabIndex={-1} className="block min-w-0 max-w-3xl">
        {!problem && hint}
      </span>
      <span id={`${id}-problem`} role="status" className={problem ? "block min-w-0 max-w-3xl" : "sr-only"}>
        {problem}
      </span>
      <span role="status" className={savedNoteText ? "block min-w-0 max-w-3xl" : "sr-only"}>
        {savedNoteText && (
          <SettingsNote mono={false} tone="ok" className="text-xs leading-5">
            {savedNoteText}
          </SettingsNote>
        )}
      </span>
    </div>
  );
}

export function AccountRow({
  account,
  provider,
  radioName,
  isDefault,
  usage,
  notice,
  onMakeDefault,
  onEnableUsage,
  onReauth,
}: {
  account: Account;
  /** The group this row is in, which is also the account's own CLI. */
  provider: AccountProvider;
  /** One radio group per CLI: each keeps its own default. */
  radioName: string;
  isDefault: boolean;
  /**
   * `usageEnabled` is the verified login (accounts start false and flip only
   * after usage-verify); the quota probe adds `not_logged_in` for a login that
   * has since expired, and `probe_failed` for a probe that broke, which says
   * nothing about the login and must not send the user back to the wizard.
   */
  usage: AccountUsageState;
  /**
   * The same state weighed against how fresh the account's reading is: an
   * expired /usage login behind numbers its sessions keep current is only the
   * idle-time fallback lost, and reads faint rather than as an alarm.
   */
  notice: UsageNotice;
  onMakeDefault: () => void;
  onEnableUsage: () => void;
  onReauth: () => void;
}) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [confirming, setConfirming] = useState(false);
  const [compactOpen, setCompactOpen] = useState(false);
  const compactEditor = useCompactWindowEditor(account);
  const envKeys = accountEnvKeys(account);
  const rests = activeRests(account);
  const hasCompact = compactWindowShown(account);
  const hasRotation = accountRotationToggleShown(account);
  const compactPanelId = `compact-panel-${account.id}`;
  const confirmId = `delete-confirm-${account.id}`;

  // Briefly surface `saved` on the collapsed summary, then clear it so it does
  // not linger until refresh; while expanded, the saved note stays visible
  // until the next edit (matching the original always-expanded behavior).
  useEffect(() => {
    if (compactOpen || compactEditor.savedNow === null) return;
    const timer = setTimeout(() => compactEditor.clearSaved(), COMPACT_SAVED_SUMMARY_MS);
    return () => clearTimeout(timer);
  }, [compactOpen, compactEditor.savedNow, compactEditor.clearSaved]);

  // Clears one rest by its scope; the reply is the whole list, rests and all.
  const clearRest = useMutation({
    mutationFn: async (scope: string) => {
      const res = await api.DELETE("/api/accounts/{id}/rest", {
        params: { path: { id: account.id }, query: { scope } },
      });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: (list) => {
      if (list) queryClient.setQueryData<AccountList>(accountsKey(machine), list);
      else void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      void queryClient.invalidateQueries({ queryKey: limitEventsKey(machine) });
    },
  });

  // In or out of the rotation pool; the reply is this account alone, which
  // replaces its entry in the cached list.
  const rotate = useMutation({
    mutationFn: async (rotation: boolean) => {
      const res = await api.PATCH("/api/accounts/{id}", {
        params: { path: { id: account.id } },
        body: { rotation },
      });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: (updated) => {
      if (updated) {
        queryClient.setQueryData<AccountList>(accountsKey(machine), (list) => (list ? withAccount(list, updated) : list));
      } else {
        void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      }
    },
  });
  // The pick shows while it is in flight, so the switch does not flick back first.
  const rotating = rotate.isPending ? rotate.variables : account.rotation;

  const remove = useMutation({
    mutationFn: async () => {
      const res = await api.DELETE("/api/accounts/{id}", { params: { path: { id: account.id } } });
      if (res.error) throw new Error(res.error.error);
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      void queryClient.invalidateQueries({ queryKey: quotaKey(machine) });
    },
  });

  const hasUsageLine = usage !== "not_applicable";
  const hasMetaStrip = hasUsageLine || hasCompact;

  return (
    <div data-account-row={account.id} data-provider={provider} className="@container/account px-3 py-3">
      <div className="flex flex-col gap-2.5 @min-[42rem]/account:flex-row @min-[42rem]/account:items-start @min-[42rem]/account:justify-between @min-[42rem]/account:gap-4">
        <div className="flex min-w-0 flex-1 items-start gap-3">
          <label
            className="-m-1 mt-0.5 flex shrink-0 cursor-pointer items-center p-1"
            title={t("new sessions use this account by default")}
          >
            <input
              type="radio"
              name={radioName}
              checked={isDefault}
              onChange={onMakeDefault}
              aria-label={t("use {{label}} as default", { label: account.label })}
              className="size-3.5 accent-accent"
            />
          </label>
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-2">
              <AccountLabel account={account} />
              <Badge variant="default" className="shrink-0">
                {accountKindLabel(account.kind)}
              </Badge>
              {isDefault && (
                <Badge variant="outline" className="shrink-0">
                  {t("default")}
                </Badge>
              )}
            </div>
            {account.email && (
              <div className="mt-0.5 truncate font-mono text-2xs leading-4 text-muted" title={account.email}>
                {account.email}
              </div>
            )}
            {envKeys.length > 0 && (
              <div className="mt-0.5 truncate font-mono text-2xs leading-4 text-faint" title={envKeys.join(", ")}>
                {envKeys.join(", ")}
              </div>
            )}
            {hasMetaStrip && (
              <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1">
                {usage === "ready" && (
                  <span data-signal="ok" className="inline-flex items-center gap-1 text-xs leading-5 text-ok">
                    <CheckIcon className="size-3 shrink-0" />
                    {t("usage enabled")}
                  </span>
                )}
                {usage === "unavailable" && (
                  <span className="text-xs leading-5 text-faint" title={t("the last quota probe failed; it will be retried")}>
                    {t("usage unavailable")}
                  </span>
                )}
                {usage === "login_expired" &&
                  (notice === "login_expired_idle" ? (
                    <span className="text-xs leading-5 text-faint">
                      {t("usage login expired · only affects the idle-time fallback")}
                    </span>
                  ) : (
                    <span data-signal="warn" className="inline-flex items-center gap-1 text-xs leading-5 text-warn-fg">
                      <WarningIcon className="size-3 shrink-0" />
                      {t("usage login expired")}
                    </span>
                  ))}
                {(usage === "login_needed" || usage === "login_expired") && (
                  <button
                    type="button"
                    onClick={onEnableUsage}
                    title={t("Optional: log this account in to /usage so Droppen can still refresh its quota while idle")}
                    className="inline-flex items-center text-xs font-medium leading-5 text-fg underline decoration-border-strong underline-offset-2 hover:decoration-fg pointer-coarse:min-h-9 pointer-coarse:py-1.5"
                  >
                    {usage === "login_expired" ? t("log in to usage again") : t("enable usage")}
                  </button>
                )}
                {hasCompact && (
                  <>
                    <CompactWindowToggle
                      account={account}
                      open={compactOpen}
                      controlsId={compactPanelId}
                      editor={compactEditor}
                      onToggle={() => {
                        if (!compactOpen) compactEditor.clearSaved();
                        setCompactOpen((v) => !v);
                      }}
                    />
                    {!compactOpen && (
                      <span data-compact-status="" role="status" className="sr-only">
                        {compactEditor.error ?? compactEditor.invalidReason ?? compactEditor.savedNoteText ?? ""}
                      </span>
                    )}
                  </>
                )}
              </div>
            )}
            {rests.length > 0 && (
              <div className="mt-2 flex flex-wrap items-center gap-1.5">
                {rests.map((rest) => (
                  <RestChip
                    key={`${rest.scope} ${rest.class}`}
                    rest={rest}
                    size="md"
                    warning={restSignal(rest.class) !== undefined}
                    clearing={clearRest.isPending && clearRest.variables === rest.scope}
                    onClear={() => clearRest.mutate(rest.scope)}
                  />
                ))}
              </div>
            )}
          </div>
        </div>

        <div
          data-account-actions=""
          className="flex shrink-0 flex-wrap items-center justify-between gap-2 pl-6.5 @min-[42rem]/account:flex-nowrap @min-[42rem]/account:justify-end @min-[42rem]/account:gap-3 @min-[42rem]/account:pl-0"
        >
          {hasRotation && (
            /* Keep the label visible on phones too (a bare switch says nothing there): clicking the label toggles it. */
            <label
              className={cn(
                "flex shrink-0 cursor-pointer items-center gap-1.5 text-xs",
                rotate.isPending ? "cursor-not-allowed text-faint" : "text-muted hover:text-fg",
              )}
              title={t(
                "in the pool, a session moves to another pool account when its account hits a limit, and sessions from other pool accounts may move here; off keeps this account out in both directions",
              )}
            >
              <Switch
                on={rotating ?? false}
                blocked={rotate.isPending}
                label={t("auto-rotation")}
                labelHidden
                onChange={(checked) => rotate.mutate(checked)}
                className="px-0"
              />
              <span className="whitespace-nowrap">{t("auto-rotation")}</span>
            </label>
          )}
          <div className="ml-auto flex shrink-0 items-center justify-end gap-1 @min-[42rem]/account:ml-0 @min-[42rem]/account:min-w-[7.5rem]">
            {/*
              An env account's block is editable in place; an OAuth one has a
              credential to replace, not fields to correct.
            */}
            <Button
              variant="ghost"
              onClick={onReauth}
              title={
                account.kind === "env"
                  ? t("edit this account's environment variables")
                  : t("replace this account's credential, keeping its sessions")
              }
              className="px-2"
            >
              {account.kind === "env" ? <PencilSimpleIcon className="size-3.5" /> : <ArrowsClockwiseIcon className="size-3.5" />}
              {account.kind === "env" ? t("edit") : t("re-auth")}
            </Button>
            <Button
              variant="ghost"
              title={t("delete account")}
              aria-label={t("delete account")}
              aria-expanded={confirming}
              aria-controls={confirmId}
              onClick={() => setConfirming((v) => !v)}
              data-signal="failed"
              className="size-7 p-0 text-muted hover:text-danger"
            >
              <TrashIcon className="size-3.5" />
            </Button>
          </div>
        </div>
      </div>

      {confirming && (
        <div
          id={confirmId}
          className="mt-2.5 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2.5 pl-6.5"
        >
          <SettingsNote mono={false} tone="warn" className="text-xs">
            {t("remove this account?")}
          </SettingsNote>
          <div className="flex items-center gap-1.5">
            <Button
              variant="danger"
              disabled={remove.isPending}
              onClick={() => remove.mutate()}
              data-signal="failed"
            >
              {remove.isPending ? t("removing…") : t("remove")}
            </Button>
            <Button variant="ghost" onClick={() => setConfirming(false)}>
              {t("cancel")}
            </Button>
          </div>
        </div>
      )}

      {hasCompact && compactOpen && (
        <div id={compactPanelId} className="mt-3 border-t border-border pt-3 pl-6.5">
          <CompactWindowField account={account} editor={compactEditor} />
        </div>
      )}

      {(remove.isError || clearRest.isError || rotate.isError) && (
        <div className="mt-2 flex flex-col gap-1 pl-6.5">
          {remove.isError && (
            <SettingsNote mono={false} tone="danger" className="text-xs">
              {remove.error.message}
            </SettingsNote>
          )}
          {clearRest.isError && (
            <SettingsNote mono={false} tone="danger" className="text-xs">
              {clearRest.error.message}
            </SettingsNote>
          )}
          {rotate.isError && (
            <SettingsNote mono={false} tone="danger" className="text-xs">
              {rotate.error.message}
            </SettingsNote>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * How a credential gets here, which is the first thing the form asks after the
 * CLI. The wizard is not a kind — it is the OAuth mode driven from this app
 * instead of from a token the user minted elsewhere.
 */
type AddMode = "oauth_wizard" | "oauth_paste" | "env";

const MODE_KEY: Record<AddMode, string> = {
  oauth_wizard: "OAuth authorization (setup-token wizard)",
  oauth_paste: "paste an OAuth token",
  env: "local token (env)",
};

/**
 * CLI, then mode, then the credential itself. The secret is write-only: it is
 * sent to the server and never read back.
 */
function AddAccountForm({
  provider,
  onProviderChange,
  onRunWizard,
  onDone,
}: {
  provider: AccountProvider;
  onProviderChange: (provider: AccountProvider) => void;
  /** The OAuth mode hands over to the setup-token dialog. */
  onRunWizard: () => void;
  onDone: () => void;
}) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [label, setLabel] = useState("");
  const [mode, setMode] = useState<AddMode>("oauth_wizard");
  const [secret, setSecret] = useState("");
  const [env, setEnv] = useState("");
  const [unverified, setUnverified] = useState<string | null>(null);

  // Codex has no OAuth flow here, so its form has no mode question to ask.
  const effectiveMode: AddMode = provider === "codex" ? "env" : mode;
  const kind: AccountKind = effectiveMode === "oauth_paste" ? "oauth_token" : "env";
  // Parsed on every keystroke: the server applies the same rules, and a line
  // number is only useful while the line is still on screen.
  const block = parseEnvBlock(env, provider);

  const add = useMutation({
    mutationFn: async () => {
      const res = await api.POST("/api/accounts", {
        body: {
          label: label.trim(),
          provider,
          kind,
          // One or the other, never both: the block is the credential for an
          // env account, the token is for an OAuth one.
          ...(kind === "env" ? { env } : { secret: secret.trim() }),
        },
      });
      if (res.error) {
        if (res.response.status === 409) {
          throw new DuplicateAccountError((res.error as AccountConflict).existingLabel);
        }
        throw new Error(res.error.error);
      }
      return res.data;
    },
    onSuccess: (data) => {
      // Never keep the secret around once the server has it.
      setSecret("");
      setEnv("");
      setLabel("");
      void queryClient.invalidateQueries({ queryKey: accountsKey(machine) });
      void queryClient.invalidateQueries({ queryKey: quotaKey(machine) });
      // The account is in the list above either way; the form stays open only
      // to say that nothing proved the credential works.
      if (data?.unverified) {
        setUnverified(data.unverified);
        return;
      }
      onDone();
    },
  });

  const credentialReady = kind === "env" ? block.issue === null : secret.trim() !== "";
  const ready = label.trim() !== "" && credentialReady && !add.isPending;

  return (
    <SettingsColumn className="mb-3 flex flex-col gap-2.5 border border-border bg-panel p-3">
      <div className="flex flex-col gap-1">
        <span className="text-xs text-muted">{t("cli")}</span>
        <Tabs
          value={provider}
          onValueChange={(value) => {
            onProviderChange(value as AccountProvider);
            setUnverified(null);
          }}
        >
          <TabsList className="w-full">
            <TabsTab value="claude">claude</TabsTab>
            <TabsTab value="codex">codex</TabsTab>
          </TabsList>
        </Tabs>
      </div>
      <SettingField label={t("how it authenticates")}>
        {provider === "claude" ? (
          <SelectField<AddMode>
            value={mode}
            onValueChange={setMode}
            options={(["oauth_wizard", "oauth_paste", "env"] as AddMode[]).map((m) => ({ value: m, label: t(MODE_KEY[m]) }))}
          />
        ) : (
          <span className="text-xs text-muted">{t(MODE_KEY.env)}</span>
        )}
      </SettingField>

      {effectiveMode === "oauth_wizard" ? (
        <>
          <SettingsHint>
            {t(
              "Runs `claude setup-token` in a terminal here. Nothing opens a browser: copy the URL it prints, authorize it yourself, and paste the code back — the token is then stored as a new account.",
            )}
          </SettingsHint>
          <div className="flex items-center gap-1.5">
            <Button variant="primary" onClick={onRunWizard}>
              {t("run setup-token wizard")}
            </Button>
            <Button onClick={onDone}>{t("cancel")}</Button>
          </div>
        </>
      ) : (
        <>
          <SettingField label={t("label")}>
            <Input
              autoFocus
              value={label}
              onChange={(e) => setLabel(e.target.value)}
              placeholder={t("work account")}
            />
          </SettingField>
          {kind === "env" ? (
            <EnvBlockField
              provider={provider}
              value={env}
              onChange={setEnv}
              issue={block.issue}
              warning={block.warning}
            />
          ) : (
            <SettingField label={t("oauth token")} hint={<>· {t("stored on the server, never shown again")}</>}>
              <Input
                type="password"
                autoComplete="off"
                value={secret}
                onChange={(e) => setSecret(e.target.value)}
                placeholder="sk-ant-oat…"
              />
            </SettingField>
          )}
          {unverified && (
            <SettingsNote mono={false} tone="warn" className="text-xs">
              {t("saved, but it could not be checked: {{why}}", { why: unverified })}
            </SettingsNote>
          )}
          {add.isError && (
            <SettingsNote mono={false} tone="danger" className="text-xs">
              {add.error instanceof DuplicateAccountError
                ? t("Already registered as {{label}}", { label: add.error.existingLabel })
                : add.error.message}
            </SettingsNote>
          )}
          <div className="flex items-center gap-1.5">
            <Button variant="primary" disabled={!ready} onClick={() => add.mutate()}>
              {add.isPending && <CircleNotchIcon className="size-3 animate-spin" />}
              {t("add account")}
            </Button>
            <Button onClick={onDone}>{t("cancel")}</Button>
          </div>
        </>
      )}
    </SettingsColumn>
  );
}

/**
 * One CLI's accounts and the one its new sessions start under.
 *
 * Each CLI keeps its own default, so each group carries its own radio set:
 * automatic (when offered), the local-login row, and one row per account, all
 * named after the provider so the browser treats them as one radio group.
 */
function ProviderGroup({
  provider,
  accounts,
  defaultId,
  local,
  localDir,
  usageFor,
  onMakeDefault,
  onEnableUsage,
  onReauth,
  addAction,
  addForm,
  defaultError,
  showCount = true,
}: {
  provider: AccountProvider;
  accounts: Account[];
  defaultId: string | null;
  /** The CLI's own login: whether it is signed out, and whether somebody chose it as the default. */
  local: LocalLogin | null;
  /** The CLI's own config dir, when the server reported one. */
  localDir: string | undefined;
  /** Reads an account's usage state, and the line it earns, from the shared quota cache. */
  usageFor: (account: Account) => { usage: AccountUsageState; notice: UsageNotice };
  /** `null` with `automatic` clears the default; `null` alone chooses the local login. */
  onMakeDefault: (accountId: string | null, automatic?: boolean) => void;
  onEnableUsage: (account: Account) => void;
  onReauth: (account: Account) => void;
  addAction: ReactNode;
  addForm: ReactNode;
  defaultError: ReactNode;
  /** Omit the redundant numeric count next to `ACCOUNTS` when the parent provider section header already shows it. */
  showCount?: boolean;
}) {
  const { t } = useTranslation();
  const radioName = `rh-default-account-${provider}`;
  const signedOut = localLoginSignedOut(local);
  // Three answers to "where do new sessions start", on a server that tells a
  // chosen local login from no choice (`isDefault`) and with accounts to stand
  // in: an account; always the local login; or automatic — the local login,
  // and while it is signed out an account in the auto-rotation pool. With no
  // accounts, or on an older server, the last two are the same thing.
  const automaticOffered = typeof local?.isDefault === "boolean" && accounts.length > 0;
  const automatic = automaticOffered && defaultId === null && !local?.isDefault;
  const localChosen = defaultId === null && !automatic;
  // Where a new composer of this CLI would start now: what the note names.
  const { start } = useComposerStart(provider);
  const standIn = automatic && start?.reason === "fallback" ? accounts.find((a) => a.id === start.accountId) : undefined;
  const noStandIn = automatic && start?.reason === "local_signed_out";

  return (
    <fieldset className={cn("min-w-0 border-0 p-0", provider === "claude" ? "mt-4" : "mt-0")}>
      <legend className="sr-only">{t("{{provider}} accounts", { provider: PROVIDER_NAME[provider] })}</legend>

      <div data-default-section="">
        <div className="mb-2 flex items-center gap-2">
          <span data-label="" className="label-caps text-2xs text-muted">
            {t("default for new sessions")}
          </span>
        </div>
        <div className="divide-y divide-border border border-border">
          {automaticOffered && (
            <div>
              <label className="flex cursor-pointer items-start gap-3 px-3 py-2.5 transition-colors hover:bg-hover">
                <input
                  type="radio"
                  name={radioName}
                  data-default-choice="automatic"
                  checked={automatic}
                  onChange={() => onMakeDefault(null, true)}
                  className="mt-0.5 size-3.5 shrink-0 accent-accent"
                />
                <span className="min-w-0 flex-1">
                  <span className="flex flex-wrap items-center gap-2">
                    <span className={SETTING_LABEL_CLASS}>{t("automatic")}</span>
                    {automatic && <Badge variant="outline">{t("default")}</Badge>}
                  </span>
                  <span className="mt-0.5 block text-xs leading-4 text-muted">
                    {t("your own login; an account in auto-rotation while it is signed out")}
                  </span>
                </span>
              </label>
              {automatic && signedOut && (
                <div
                  data-signal="warn"
                  data-local-signed-out=""
                  className="flex items-start gap-2 border-t border-border border-l-2 border-l-warn px-3 py-2 text-xs leading-5 text-warn-fg"
                >
                  <WarningIcon className="mt-0.5 size-3.5 shrink-0" />
                  <p className="min-w-0 flex-1">
                    {standIn ? (
                      provider === "codex"
                        ? t(
                            "your own codex login on this device was refused, so new sessions that name no account start on {{label}}; after `codex login`, run one chat or session on the local login to switch back",
                            { label: standIn.label },
                          )
                        : t(
                            "your own claude login on this device is signed out, so new sessions that name no account start on {{label}} until you sign in again",
                            { label: standIn.label },
                          )
                    ) : (
                      <>
                        {localLoginHint(provider, t)}
                        {noStandIn && (
                          <>
                            {" — "}
                            {t("and no account in auto-rotation is free to take its place")}
                          </>
                        )}
                      </>
                    )}
                  </p>
                </div>
              )}
            </div>
          )}

          <div>
            <label className="flex cursor-pointer items-start gap-3 px-3 py-2.5 transition-colors hover:bg-hover">
              <input
                type="radio"
                name={radioName}
                data-default-choice="local"
                checked={localChosen}
                onChange={() => onMakeDefault(null)}
                className="mt-0.5 size-3.5 shrink-0 accent-accent"
              />
              <span className="min-w-0 flex-1">
                <span className="flex flex-wrap items-center gap-2">
                  <span className={SETTING_LABEL_CLASS}>{t("local login")}</span>
                  {signedOut && (
                    <span data-signal="warn" className="inline-flex items-center gap-1 text-xs font-medium leading-4 text-warn-fg">
                      <WarningIcon className="size-3 shrink-0" />
                      {t("signed out")}
                    </span>
                  )}
                  {localChosen && <Badge variant="outline">{t("default")}</Badge>}
                </span>
                {localDir ? (
                  <span className="mt-0.5 block truncate font-mono text-2xs leading-4 text-faint" title={localDir}>
                    {localDir}
                  </span>
                ) : (
                  <span className="mt-0.5 block text-xs leading-4 text-muted">
                    {provider === "codex" ? t("your own codex login") : t("your own claude login")}
                  </span>
                )}
              </span>
            </label>
            {localChosen && signedOut && (
              <div
                data-signal="warn"
                data-local-signed-out=""
                className="flex items-start gap-2 border-t border-border border-l-2 border-l-warn px-3 py-2 text-xs leading-5 text-warn-fg"
              >
                <WarningIcon className="mt-0.5 size-3.5 shrink-0" />
                <p className="min-w-0 flex-1">{localLoginHint(provider, t)}</p>
              </div>
            )}
          </div>
        </div>
        {defaultError}
      </div>

      <div data-accounts-section="" className="mt-6">
        <div className="mb-2">
          <div className="flex min-h-7 items-center justify-between gap-2">
            <div className="flex items-baseline gap-2">
              <span data-label="" className="label-caps text-2xs text-muted">
                {t("accounts")}
              </span>
              {showCount && <span className="font-mono text-2xs tabular-nums text-faint">{accounts.length}</span>}
            </div>
            {addAction}
          </div>
          {accounts.length > 0 && (
            <p className="mt-1 text-xs leading-4 text-faint">{t("select one as the default for new sessions")}</p>
          )}
        </div>
        {addForm}
        {accounts.length > 0 ? (
          <div className="divide-y divide-border border border-border">
            {accounts.map((account) => (
              <AccountRow
                key={account.id}
                account={account}
                provider={provider}
                radioName={radioName}
                {...usageFor(account)}
                isDefault={defaultId === account.id}
                onMakeDefault={() => onMakeDefault(account.id)}
                onEnableUsage={() => onEnableUsage(account)}
                onReauth={() => onReauth(account)}
              />
            ))}
          </div>
        ) : (
          <p className="border border-border px-3 py-4 text-xs text-muted">{t("no accounts yet")}</p>
        )}
      </div>
    </fieldset>
  );
}

/**
 * One CLI's accounts remote-hand can run sessions under — the Claude Code or
 * the Codex section of Settings › Agents & accounts.
 * Secrets are write-only: they go to the server on add and are never read
 * back into the browser.
 */
export function AccountsSection({
  provider,
  embedded = false,
  showLimitLog = true,
  adding: controlledAdding,
  onAddingChange,
}: {
  provider: AccountProvider;
  /** True when mounted inside a provider section on the unified Agents & accounts page. */
  embedded?: boolean;
  /** Render the shared CLI limit log beneath this section (true by default for standalone mounts). */
  showLimitLog?: boolean;
  /** Optional controlled add-form state so sibling provider sections keep at most one open form (V10). */
  adding?: boolean;
  onAddingChange?: (open: boolean) => void;
}) {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { data, isPending, isError, error } = useAccounts();
  const { data: settings } = useQuery({
    queryKey: mq(machine, "settings"),
    queryFn: async () => (await api.GET("/api/settings")).data,
    staleTime: 5 * 60_000,
  });
  // Shares the composer's cache; it is the only place that knows whether an
  // account's /usage login actually works.
  const { data: quota } = useQuota();
  const [localAdding, setLocalAdding] = useState(false);
  const adding = controlledAdding ?? localAdding;
  // Which CLI the open form is about: this section's, unless switched in the form.
  const [addProvider, setAddProvider] = useState<AccountProvider>(provider);
  const setAdding = (next: boolean) => {
    if (next) setAddProvider(provider);
    if (onAddingChange) onAddingChange(next);
    else setLocalAdding(next);
  };
  const [wizardOpen, setWizardOpen] = useState(false);
  const [usageFor, setUsageFor] = useState<Account | null>(null);
  const [reauthFor, setReauthFor] = useState<Account | null>(null);

  const setDefault = useMutation({
    mutationFn: async ({ accountId, provider, automatic }: { accountId: string | null; provider: AccountProvider; automatic?: boolean }) => {
      const res = await api.PUT("/api/accounts/default", { body: { accountId, provider, ...(automatic ? { automatic } : {}) } });
      if (res.error) throw new Error(res.error.error);
      return res.data;
    },
    onSuccess: (list) => {
      if (list) queryClient.setQueryData<AccountList>(accountsKey(machine), list);
    },
  });

  const localDir: Record<AccountProvider, string | undefined> = {
    claude: settings?.claudeDir,
    codex: settings?.codexDir,
  };

  const addButton = !adding ? (
    <Button
      variant="secondary"
      data-add-account={provider}
      className="shrink-0"
      onClick={() => setAdding(true)}
    >
      <PlusIcon className="size-3.5" />
      {t("add account")}
    </Button>
  ) : null;

  const addForm = adding ? (
    <AddAccountForm
      provider={addProvider}
      onProviderChange={setAddProvider}
      onRunWizard={() => setWizardOpen(true)}
      onDone={() => setAdding(false)}
    />
  ) : null;

  return (
    <div data-provider-panel={provider} className={cn(embedded ? "px-3 pt-3 pb-6" : "p-3")}>
      {provider === "claude" && (
        <SettingsColumn>
          <SettingsHint>
            {t(
              "Sessions started under an account use Droppen's own Claude config dir, so they never touch your local login. Sessions you start from a terminal keep using the local login.",
            )}
          </SettingsHint>
          <SettingsHint className="mt-1">
            {t("A local token is handed to the CLI through its environment instead, for the session it starts.")}
          </SettingsHint>
          {settings?.claudeManagedDir && (
            <p className="mt-1.5 flex flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs text-faint">
              <span>{t("managed config dir")}</span>
              <span className="font-mono text-2xs break-all text-muted">{settings.claudeManagedDir}</span>
            </p>
          )}
        </SettingsColumn>
      )}

      <div>
        {data ? (
          <ProviderGroup
            provider={provider}
            accounts={accountsForProvider(data.accounts, provider)}
            defaultId={
              // `?? null` for the refresh where a new web build is talking
              // to a server that has no Codex default yet.
              provider === "codex" ? (data.defaultCodexAccountId ?? null) : data.defaultAccountId
            }
            local={localLoginOf(data, provider)}
            localDir={localDir[provider]}
            usageFor={(account) => {
              const q = quota?.accounts.find((a) => a.id === account.id);
              const usage = accountUsageState(account.kind, account.usageEnabled, q?.error);
              return { usage, notice: usageNotice(usage, q?.updatedAt, activeWindows(q?.windows).length > 0) };
            }}
            onMakeDefault={(accountId, automatic) => setDefault.mutate({ accountId, provider, automatic })}
            onEnableUsage={setUsageFor}
            onReauth={setReauthFor}
            addAction={addButton}
            addForm={addForm}
            showCount={!embedded}
            defaultError={
              setDefault.isError ? (
                <SettingsNote as="p" mono={false} tone="danger" className="mt-2 text-xs">
                  {setDefault.error.message}
                </SettingsNote>
              ) : null
            }
          />
        ) : (
          <div data-accounts-section="" className={cn(provider === "claude" ? "mt-4" : "mt-0")}>
            <div className="mb-2 flex min-h-7 flex-wrap items-center justify-between gap-2">
              <span data-label="" className="label-caps text-2xs text-muted">
                {t("accounts")}
              </span>
              {addButton}
            </div>
            {addForm}
            {isPending && (
              <div className="border border-border px-3 py-4">
                <Spinner />
              </div>
            )}
            {isError && (
              <SettingsNote as="p" mono={false} tone="danger" className="border border-border px-3 py-3 text-xs">
                {error instanceof Error && error.message ? error.message : t("failed to load accounts")}
              </SettingsNote>
            )}
          </div>
        )}
      </div>

      {/* The raw limit messages the server recorded, for whoever wants the CLIs' exact wording. */}
      {showLimitLog && data && <LimitEventsPanel accounts={data.accounts} />}

      <SetupTokenDialog
        open={wizardOpen}
        onOpenChange={(open) => {
          setWizardOpen(open);
          // The wizard stores the account itself, so the form behind it has
          // nothing left to ask once it closes.
          if (!open) setAdding(false);
        }}
      />
      <UsageLoginDialog account={usageFor} onOpenChange={(open) => !open && setUsageFor(null)} />
      <ReauthDialog account={reauthFor} onOpenChange={(open) => !open && setReauthFor(null)} />
    </div>
  );
}
