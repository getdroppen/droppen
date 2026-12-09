import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ArrowsClockwiseIcon,
  CaretRightIcon,
  CheckIcon,
  CircleNotchIcon,
  DotsSixVerticalIcon,
  LockSimpleIcon,
  PencilSimpleIcon,
  PlusIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { SourceIcon } from "@/components/source-icon";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { RowMenu, type RowMenuItem } from "@/components/ui/row-menu";
import { SelectField } from "@/components/ui/select";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { useAccountOrder } from "@/features/accounts/account-order";
import { localLoginHint } from "@/features/accounts/account-picker";
import { activeRests, limitEventsKey, restSignal } from "@/features/accounts/account-rest";
import { AccountQuotaBars } from "@/features/accounts/quota-bits";
import { RestChip } from "@/features/accounts/rest-chip";
import {
  accountsForProvider,
  accountsKey,
  accountEnvKeys,
  accountKindLabel,
  accountProvider,
  accountRotationToggleShown,
  accountUsageState,
  activeWindows,
  AUTO_COMPACT_WINDOW_ENV,
  compactTriggerAt,
  compactWindowCappedByBlock,
  compactWindowSetByBlock,
  compactWindowShown,
  formatCompactWindow,
  localLoginOf,
  localLoginSignedOut,
  MAX_CONTEXT_TOKENS_ENV,
  parseCompactWindow,
  quotaKey,
  SMALL_CONTEXT_WINDOW,
  useAccounts,
  usageNotice,
  useQuota,
  withAccount,
  type Account,
  type AccountList,
  type AccountProvider,
  type AccountQuota,
  type AccountUsageState,
  type LocalLogin,
  type UsageNotice,
} from "@/features/accounts/use-accounts";
import { useComposerStart } from "@/features/sessions/composer-controls";
import { ReauthDialog, UsageLoginDialog } from "@/features/settings/account-wizards";
import { AddAccountModal } from "@/features/settings/add-account-modal";
import { InlineEdit } from "@/features/settings/inline-edit";
import { SETTING_LABEL_CLASS, SettingsNote } from "@/features/settings/layout";
import { LimitEventsPanel } from "@/features/settings/limit-events-panel";
import { useSortableList } from "@/features/settings/use-sortable-list";
import { cn } from "@/lib/cn";
import { isImeKeydown } from "@/lib/ime";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { PROVIDER_NAME } from "@/lib/provider-name";

const DEFAULT_AUTOMATIC = "__automatic__";
const DEFAULT_LOCAL = "__local__";
const CLI_PROVIDERS: readonly AccountProvider[] = ["claude", "codex", "agy"];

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
      // Never reset an in-flight mutation on Escape, or saving/error feedback disappears.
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

/**
 * One managed account row in the unified list (and reused by `web/ui-audit/quota.tsx`).
 *
 * Desktop (`>= 44rem`): 5-column aligned grid:
 *   [drag handle] | [type: provider + kind] | [name, email/env, usage/compact, rest] | [rotation] | [re-auth/edit + ⋯]
 * Mobile (`< 44rem`): compact header row `[handle] [provider · kind] [re-auth/edit + ⋯]`
 *   above the account details and rotation toggle.
 */
export function AccountRow({
  account,
  provider: providerProp,
  isDefault,
  usage,
  notice,
  accountQuota,
  onMakeDefault,
  onEnableUsage,
  onReauth,
  as = "div",
  sortable = false,
  index,
  total,
  onMove,
  onHandlePointerDown,
  onHandleKeyDown,
  onHandleBlur,
  isDragging = false,
  isKeyboardGrabbed = false,
  dropBefore = false,
  dropAfter = false,
  highlighted = false,
}: {
  account: Account;
  /** The CLI this account belongs to (derived from `account` when omitted). */
  provider?: AccountProvider;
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
  /** Latest quota reading for this account, when available. */
  accountQuota?: AccountQuota;
  onMakeDefault: () => void;
  onEnableUsage: () => void;
  onReauth: () => void;
  as?: "div" | "li";
  sortable?: boolean;
  index?: number;
  total?: number;
  onMove?: (delta: -1 | 1) => void;
  onHandlePointerDown?: (event: PointerEvent<HTMLButtonElement>) => void;
  onHandleKeyDown?: (event: KeyboardEvent<HTMLButtonElement>) => void;
  onHandleBlur?: () => void;
  isDragging?: boolean;
  isKeyboardGrabbed?: boolean;
  dropBefore?: boolean;
  dropAfter?: boolean;
  highlighted?: boolean;
}) {
  const provider = providerProp ?? accountProvider(account);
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

  const liveWindows = activeWindows(accountQuota?.windows);
  const hasQuotaBars = liveWindows.length > 0;
  const showEmptyQuotaHint = usage === "ready" && !hasQuotaBars;
  const hasUsageLine =
    usage === "unavailable" ||
    usage === "login_needed" ||
    usage === "login_expired" ||
    showEmptyQuotaHint;
  const hasMetaStrip = hasUsageLine || hasCompact;
  const isFirst = index === 0;
  const isLast = index !== undefined && total !== undefined && index >= total - 1;

  const menuItems: RowMenuItem[] = [
    {
      id: `set-default-${account.id}`,
      label: t("set as {{provider}} default", { provider: PROVIDER_NAME[provider] }),
      blocked: isDefault ? t("already default") : null,
      onSelect: onMakeDefault,
    },
    ...(onMove
      ? [
          {
            id: `move-up-${account.id}`,
            label: t("move up"),
            blocked: null,
            busy: isFirst,
            onSelect: () => onMove(-1),
          },
          {
            id: `move-down-${account.id}`,
            label: t("move down"),
            blocked: null,
            busy: isLast,
            onSelect: () => onMove(1),
          },
        ]
      : []),
    {
      id: `remove-${account.id}`,
      label: t("delete account"),
      blocked: null,
      danger: true,
      onSelect: () => setConfirming(true),
    },
  ];

  const Tag = as;
  const subPanelIndent = sortable ? "pl-8 @min-[44rem]/account:pl-[11.5rem]" : "@min-[44rem]/account:pl-[9.25rem]";

  return (
    <Tag
      data-account-row={account.id}
      data-provider={provider}
      data-dragging={isDragging ? "true" : undefined}
      data-keyboard-grabbed={isKeyboardGrabbed ? "true" : undefined}
      data-deep-highlight={highlighted ? "true" : undefined}
      className={cn(
        "@container/account relative bg-bg px-3 py-3",
        isDragging && "bg-hover opacity-60",
        isKeyboardGrabbed && "bg-hover shadow-[inset_0_0_0_1px_var(--color-border-strong)]",
        highlighted && !isDragging && !isKeyboardGrabbed && "bg-hover shadow-[inset_2px_0_0_0_var(--color-fg)]",
      )}
    >
      {dropBefore && (
        <div
          aria-hidden="true"
          data-drop-indicator="before"
          className="pointer-events-none absolute inset-x-0 top-0 z-10 h-0.5 bg-fg"
        />
      )}
      {dropAfter && (
        <div
          aria-hidden="true"
          data-drop-indicator="after"
          className="pointer-events-none absolute inset-x-0 bottom-0 z-10 h-0.5 bg-fg"
        />
      )}

      <div
        className={cn(
          "grid gap-x-2 gap-y-2 @min-[44rem]/account:items-start @min-[44rem]/account:gap-x-3 @min-[44rem]/account:gap-y-0",
          sortable
            ? "grid-cols-[auto_minmax(0,1fr)_auto] @min-[44rem]/account:grid-cols-[1.5rem_8.5rem_minmax(0,1fr)_7.25rem_6.75rem]"
            : "grid-cols-[minmax(0,1fr)_auto] @min-[44rem]/account:grid-cols-[8.5rem_minmax(0,1fr)_7.25rem_6.75rem]",
        )}
      >
        {sortable && (
          <div className="col-start-1 row-start-1 flex items-center self-center @min-[44rem]/account:mt-0.5 @min-[44rem]/account:self-start">
            <button
              type="button"
              data-drag-handle={account.id}
              aria-roledescription={t("sortable")}
              aria-label={t("reorder {{label}}", { label: account.label })}
              aria-pressed={isKeyboardGrabbed || undefined}
              disabled={total !== undefined && total <= 1}
              title={t("drag or press Space and arrow keys to reorder")}
              onPointerDown={onHandlePointerDown}
              onKeyDown={onHandleKeyDown}
              onBlur={onHandleBlur}
              className={cn(
                "flex size-6 shrink-0 touch-none items-center justify-center text-faint hover:text-fg pointer-coarse:size-9 disabled:cursor-default disabled:opacity-30",
                isKeyboardGrabbed ? "bg-hover text-fg" : "cursor-grab active:cursor-grabbing",
              )}
            >
              <DotsSixVerticalIcon className="size-4" />
            </button>
          </div>
        )}

        {/* Type column: provider icon + name and auth kind (OAuth / env). */}
        <div
          data-account-type={`${provider}:${account.kind}`}
          className={cn(
            "row-start-1 min-w-0 self-center @min-[44rem]/account:self-start",
            sortable ? "col-start-2" : "col-start-1",
          )}
        >
          <div className="flex min-w-0 items-center gap-1.5 @min-[44rem]/account:flex-col @min-[44rem]/account:items-start @min-[44rem]/account:gap-0">
            <span className="flex min-w-0 items-center gap-1.5 text-xs font-medium leading-5 text-fg">
              <SourceIcon source={provider} className="size-3.5 shrink-0 text-fg" />
              <span className="truncate">{PROVIDER_NAME[provider]}</span>
            </span>
            <span aria-hidden="true" className="text-xs text-faint @min-[44rem]/account:hidden">
              ·
            </span>
            <span className="shrink-0 font-mono text-2xs leading-4 text-muted @min-[44rem]/account:mt-0.5 @min-[44rem]/account:pl-5">
              {accountKindLabel(account.kind)}
            </span>
          </div>
        </div>

        {/* Main info column: editable label, default badge, email/env keys, usage & compact, rest chips. */}
        <div
          className={cn(
            "row-start-2 min-w-0 @min-[44rem]/account:col-span-1 @min-[44rem]/account:row-start-1",
            sortable ? "col-start-2 col-span-2 @min-[44rem]/account:col-start-3" : "col-start-1 col-span-2 @min-[44rem]/account:col-start-2",
          )}
        >
          <div className="flex min-w-0 items-center gap-2">
            <AccountLabel account={account} />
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
          {hasQuotaBars && (
            <AccountQuotaBars
              windows={accountQuota?.windows}
              updatedAt={accountQuota?.updatedAt}
              dimmed={usage === "login_expired" && notice !== "login_expired_idle"}
              className="mt-2"
            />
          )}
          {hasMetaStrip && (
            <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1">
              {showEmptyQuotaHint && (
                <span className="font-mono text-2xs leading-5 text-faint">
                  {accountQuota?.updatedAt === null || accountQuota === undefined
                    ? t("checking quota…")
                    : t("no active quota windows")}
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
                    {provider === "agy" ? t("sign-in expired") : t("usage login expired")}
                  </span>
                ))}
              {(usage === "login_needed" || usage === "login_expired") && (
                <button
                  type="button"
                  onClick={onEnableUsage}
                  title={
                    provider === "agy"
                      ? t("Sign in to this Antigravity account via `agy acp --login` to run sessions and read quota")
                      : t("Optional: log this account in to /usage so Droppen can still refresh its quota while idle")
                  }
                  className="inline-flex items-center text-xs font-medium leading-5 text-fg underline decoration-border-strong underline-offset-2 hover:decoration-fg pointer-coarse:min-h-9 pointer-coarse:py-1.5"
                >
                  {provider === "agy"
                    ? usage === "login_expired"
                      ? t("sign in to Antigravity again")
                      : t("sign in")
                    : usage === "login_expired"
                      ? t("log in to usage again")
                      : t("enable usage")}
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

        {/* Auto-rotation column: Switch for Claude, quiet dash on desktop for Codex; older servers omitting Claude `rotation` stay blank so Claude rows never show a Codex tooltip. */}
        <div
          data-account-rotation=""
          className={cn(
            hasRotation ? "row-start-3 flex items-center" : "hidden @min-[44rem]/account:flex @min-[44rem]/account:items-center",
            sortable
              ? "col-start-2 col-span-2 @min-[44rem]/account:col-start-4 @min-[44rem]/account:col-span-1"
              : "col-start-1 col-span-2 @min-[44rem]/account:col-start-3 @min-[44rem]/account:col-span-1",
            "@min-[44rem]/account:row-start-1 @min-[44rem]/account:min-h-7",
          )}
        >
          {hasRotation ? (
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
          ) : provider === "codex" ? (
            <span
              className="font-mono text-xs text-faint"
              title={t("Codex does not support auto-rotation")}
              aria-label={t("Codex does not support auto-rotation")}
            >
              —
            </span>
          ) : null}
        </div>

        {/* Actions column: primary row action (re-auth / edit) + ⋯ menu (set default, move up/down, delete). */}
        <div
          data-account-actions=""
          className={cn(
            "row-start-1 flex shrink-0 items-center justify-end gap-1 @min-[44rem]/account:row-start-1",
            sortable ? "col-start-3 @min-[44rem]/account:col-start-5" : "col-start-2 @min-[44rem]/account:col-start-4",
          )}
        >
          <Button
            variant="ghost"
            onClick={account.kind === "native_login" ? onEnableUsage : onReauth}
            title={
              account.kind === "env"
                ? t("edit this account's environment variables")
                : account.kind === "native_login"
                  ? t("sign in to this Antigravity account in its isolated directory")
                  : t("replace this account's credential, keeping its sessions")
            }
            className="px-2"
          >
            {account.kind === "env" ? <PencilSimpleIcon className="size-3.5" /> : <ArrowsClockwiseIcon className="size-3.5" />}
            {account.kind === "env"
              ? t("edit")
              : account.kind === "native_login"
                ? account.usageEnabled
                  ? t("re-auth")
                  : t("sign in")
                : t("re-auth")}
          </Button>
          <RowMenu id={`account-${account.id}`} items={menuItems} />
        </div>
      </div>

      {confirming && (
        <div
          id={confirmId}
          data-account-delete-confirm={account.id}
          className={cn("mt-2.5 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2.5", subPanelIndent)}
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
        <div id={compactPanelId} className={cn("mt-3 border-t border-border pt-3", subPanelIndent)}>
          <CompactWindowField account={account} editor={compactEditor} />
        </div>
      )}

      {(remove.isError || clearRest.isError || rotate.isError) && (
        <div className={cn("mt-2 flex flex-col gap-1", subPanelIndent)}>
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
    </Tag>
  );
}

/** One CLI's row inside the compact "Default for new sessions" bar. */
function DefaultProviderRow({
  provider,
  accounts,
  defaultId,
  local,
  localDir,
  highlighted,
  onMakeDefault,
}: {
  provider: AccountProvider;
  accounts: Account[];
  defaultId: string | null;
  /** The CLI's own login: whether it is signed out, and whether somebody chose it as the default. */
  local: LocalLogin | null;
  /** The CLI's own config dir, when the server reported one. */
  localDir: string | undefined;
  highlighted: boolean;
  /** `null` with `automatic` clears the default; `null` alone chooses the local login. */
  onMakeDefault: (accountId: string | null, automatic?: boolean) => void;
}) {
  const { t } = useTranslation();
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

  const selectedValue = automatic ? DEFAULT_AUTOMATIC : localChosen ? DEFAULT_LOCAL : (defaultId ?? DEFAULT_LOCAL);
  const options = [
    ...(automaticOffered ? [{ value: DEFAULT_AUTOMATIC, label: t("automatic (local, pool fallback)") }] : []),
    {
      value: DEFAULT_LOCAL,
      label: signedOut ? `${t("local login")} (${t("signed out")})` : t("local login"),
    },
    ...accounts.map((a) => ({ value: a.id, label: a.label })),
  ];

  const handleSelect = (value: string) => {
    if (value === DEFAULT_AUTOMATIC) onMakeDefault(null, true);
    else if (value === DEFAULT_LOCAL) onMakeDefault(null);
    else onMakeDefault(value);
  };

  return (
    <div
      id={`default-row-${provider}`}
      data-default-row={provider}
      data-deep-highlight={highlighted ? "true" : undefined}
      tabIndex={-1}
      className={cn(
        "outline-offset-[-2px]",
        highlighted && "bg-hover shadow-[inset_2px_0_0_0_var(--color-fg)]",
      )}
    >
      <div className="flex flex-col gap-2 px-3 py-2.5 @min-[36rem]/settings:flex-row @min-[36rem]/settings:items-center @min-[36rem]/settings:justify-between @min-[36rem]/settings:gap-4">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <SourceIcon source={provider} className="size-3.5 shrink-0 text-fg" />
            <span data-default-label="" className={SETTING_LABEL_CLASS}>{PROVIDER_NAME[provider]}</span>
            {signedOut && (
              <span data-signal="warn" className="inline-flex items-center gap-1 text-xs font-medium leading-4 text-warn-fg">
                <WarningIcon className="size-3 shrink-0" />
                {t("signed out")}
              </span>
            )}
          </div>
          {localDir ? (
            <span className="mt-0.5 block truncate pl-5.5 font-mono text-2xs leading-4 text-faint" title={localDir}>
              {localDir}
            </span>
          ) : (
            <span className="mt-0.5 block pl-5.5 text-xs leading-4 text-muted">
              {provider === "codex" ? t("your own codex login") : t("your own claude login")}
            </span>
          )}
        </div>
        <div data-default-select={provider} className="w-full shrink-0 @min-[36rem]/settings:w-64">
          <SelectField
            id={`default-select-${provider}`}
            value={selectedValue}
            options={options}
            onValueChange={handleSelect}
            aria-label={t("default account for {{provider}}", { provider: PROVIDER_NAME[provider] })}
          />
        </div>
      </div>

      {automatic && signedOut && (
        <div
          data-signal="warn"
          data-local-signed-out={provider}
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

      {localChosen && signedOut && (
        <div
          data-signal="warn"
          data-local-signed-out={provider}
          className="flex items-start gap-2 border-t border-border border-l-2 border-l-warn px-3 py-2 text-xs leading-5 text-warn-fg"
        >
          <WarningIcon className="mt-0.5 size-3.5 shrink-0" />
          <p className="min-w-0 flex-1">{localLoginHint(provider, t)}</p>
        </div>
      )}
    </div>
  );
}

/**
 * Unified managed accounts view for Settings › Agents & accounts: compact
 * 2-row "Default for new sessions" bar above a single sortable list of all
 * Claude Code (OAuth / env) and Codex (env) accounts, with a two-step `+ add`
 * modal. OAuth tokens are write-only; for env accounts, the list and account
 * rows receive only variable names (`envKeys`) and never read values back —
 * only opening the env editor fetches the block via `GET /api/accounts/{id}/env`.
 */
export function AccountsSection({
  embedded = false,
  showLimitLog = true,
  highlightedProvider = null,
  addModalOpen: controlledAddOpen,
  onAddModalOpenChange,
  onSelectAcp,
}: {
  /** True when mounted inside AgentsSection (which renders the page header + `+ add` button and shared limit log). */
  embedded?: boolean;
  /** Render the shared CLI limit log beneath this section (true by default for standalone mounts). */
  showLimitLog?: boolean;
  /** Provider highlighted by a deep link (`?provider=claude|codex` or legacy `?tab=`). */
  highlightedProvider?: AccountProvider | null;
  /** Controlled open state for the two-step `+ add` modal when triggered from the page header. */
  addModalOpen?: boolean;
  onAddModalOpenChange?: (open: boolean) => void;
  /** Hand off to ACP's add-agent flow when "ACP agent" is chosen in the modal. */
  onSelectAcp?: () => void;
}) {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { data, isPending, isFetching, isError, error } = useAccounts();
  const { data: settings } = useQuery({
    queryKey: mq(machine, "settings"),
    queryFn: async () => (await api.GET("/api/settings")).data,
    staleTime: 5 * 60_000,
  });
  // Shares the composer's cache; it is the only place that knows whether an
  // account's /usage login actually works.
  const { data: quota } = useQuota();

  const [localAddOpen, setLocalAddOpen] = useState(false);
  const addOpen = controlledAddOpen ?? localAddOpen;
  const setAddOpen = (next: boolean) => {
    if (onAddModalOpenChange) onAddModalOpenChange(next);
    else setLocalAddOpen(next);
  };
  const [recentAddedId, setRecentAddedId] = useState<string | null>(null);
  const [usageFor, setUsageFor] = useState<Account | null>(null);
  const [reauthFor, setReauthFor] = useState<Account | null>(null);
  const listRef = useRef<HTMLUListElement>(null);

  const rawAccounts = data?.accounts ?? [];
  const { orderedAccounts, reorder, move, setOrder } = useAccountOrder(rawAccounts, data !== undefined, isFetching);

  const { dragState, announcement, announceMove, startPointerDrag, onHandleKeyDown, onHandleBlur } = useSortableList({
    items: orderedAccounts,
    listRef,
    onReorder: reorder,
    onSetOrder: setOrder,
  });

  useEffect(() => {
    if (!recentAddedId) return;
    const timer = setTimeout(() => setRecentAddedId(null), 4_000);
    return () => clearTimeout(timer);
  }, [recentAddedId]);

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
    agy: "~/.gemini/antigravity-cli",
  };

  // `?? null` for the refresh where a new web build is talking to a server
  // that has no Codex or Antigravity default yet.
  const defaultIdFor = (provider: AccountProvider): string | null =>
    provider === "codex"
      ? (data?.defaultCodexAccountId ?? null)
      : provider === "agy"
        ? (data?.defaultAgyAccountId ?? null)
        : (data?.defaultAccountId ?? null);

  const usageForAccount = (
    account: Account,
  ): { usage: AccountUsageState; notice: UsageNotice; accountQuota?: AccountQuota } => {
    const q = quota?.accounts.find((a) => a.id === account.id);
    const usage = accountUsageState(account.kind, account.usageEnabled, q?.error);
    return { usage, notice: usageNotice(usage, q?.updatedAt, activeWindows(q?.windows).length > 0), accountQuota: q };
  };

  // First account row matching a deep-linked provider gets the subtle left-edge highlight too.
  const firstHighlightedAccountId = highlightedProvider
    ? (orderedAccounts.find((a) => accountProvider(a) === highlightedProvider)?.id ?? null)
    : null;

  return (
    <div data-provider-panel="accounts" className={cn(embedded ? "px-3 pt-4 pb-6" : "p-3")}>
      {!embedded && (
        <div className="mb-4 flex min-h-8 flex-wrap items-center justify-between gap-2 border-b border-border pb-2.5">
          <div className="flex items-baseline gap-2">
            <h2 className="text-sm font-semibold leading-5 text-fg">{t("accounts")}</h2>
            {data && (
              <span className="font-mono text-2xs tabular-nums text-faint">
                {orderedAccounts.length === 0
                  ? t("no accounts yet")
                  : orderedAccounts.length === 1
                    ? t("1 account")
                    : t("{{n}} accounts", { n: orderedAccounts.length })}
              </span>
            )}
          </div>
          <Button variant="primary" data-add-entry="" onClick={() => setAddOpen(true)} className="shrink-0">
            <PlusIcon className="size-3.5" />
            {t("add")}
          </Button>
        </div>
      )}

      {data && (
        <div data-default-section="">
          <div className="mb-2 flex items-center gap-2">
            <span data-label="" className="label-caps text-2xs text-muted">
              {t("default for new sessions")}
            </span>
          </div>
          <div className="divide-y divide-border border border-border">
            {CLI_PROVIDERS.map((provider) => (
              <DefaultProviderRow
                key={provider}
                provider={provider}
                accounts={accountsForProvider(orderedAccounts, provider)}
                defaultId={defaultIdFor(provider)}
                local={localLoginOf(data, provider)}
                localDir={localDir[provider]}
                highlighted={highlightedProvider === provider}
                onMakeDefault={(accountId, automatic) => setDefault.mutate({ accountId, provider, automatic })}
              />
            ))}
          </div>
          <p className="mt-2 text-xs leading-5 text-faint">
            {t(
              "Sessions started under an account use Droppen's own Claude config dir, so they never touch your local login.",
            )}
            {settings?.claudeManagedDir && (
              <>
                {" · "}
                <span>{t("managed config dir")}</span>{" "}
                <span className="font-mono text-2xs break-all text-muted">{settings.claudeManagedDir}</span>
              </>
            )}
          </p>
          {setDefault.isError && (
            <SettingsNote as="p" mono={false} tone="danger" className="mt-2 text-xs">
              {setDefault.error.message}
            </SettingsNote>
          )}
        </div>
      )}

      <div data-accounts-section="" className={cn(data ? "mt-6" : "mt-0")}>
        <div className="mb-2 flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
          <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
            <span data-label="" className="label-caps text-2xs text-muted">
              {t("accounts")}
            </span>
            {orderedAccounts.length > 1 && (
              <span className="text-xs leading-4 text-faint">{t("drag the handle or use the menu to reorder")}</span>
            )}
          </div>
        </div>

        <div role="status" aria-live="assertive" data-reorder-status="" className="sr-only">
          {announcement}
        </div>

        {data ? (
          orderedAccounts.length > 0 ? (
            <ul ref={listRef} data-account-list="" className="divide-y divide-border border border-border">
              {orderedAccounts.map((account, index) => {
                const provider = accountProvider(account);
                const isPointerDrag = dragState?.mode === "pointer";
                const isDragging = isPointerDrag && dragState.draggingId === account.id;
                const isKeyboardGrabbed = dragState?.mode === "keyboard" && dragState.draggingId === account.id;
                const dropBefore = isPointerDrag && dragState.overIndex === index && dragState.fromIndex !== index;
                const dropAfter =
                  isPointerDrag &&
                  index === orderedAccounts.length - 1 &&
                  dragState.overIndex === orderedAccounts.length &&
                  dragState.fromIndex !== index;

                return (
                  <AccountRow
                    key={account.id}
                    as="li"
                    account={account}
                    provider={provider}
                    isDefault={defaultIdFor(provider) === account.id}
                    {...usageForAccount(account)}
                    onMakeDefault={() => setDefault.mutate({ accountId: account.id, provider })}
                    onEnableUsage={() => setUsageFor(account)}
                    onReauth={() => setReauthFor(account)}
                    sortable
                    index={index}
                    total={orderedAccounts.length}
                    onMove={(delta) => {
                      const moved = move(account.id, delta);
                      if (moved) announceMove(account.label, moved.to + 1, moved.total);
                    }}
                    onHandlePointerDown={startPointerDrag(account.id, account.label, index)}
                    onHandleKeyDown={onHandleKeyDown(account.id, account.label, index)}
                    onHandleBlur={onHandleBlur(account.id)}
                    isDragging={isDragging}
                    isKeyboardGrabbed={isKeyboardGrabbed}
                    dropBefore={dropBefore}
                    dropAfter={dropAfter}
                    highlighted={account.id === recentAddedId || account.id === firstHighlightedAccountId}
                  />
                );
              })}
            </ul>
          ) : (
            <p className="border border-border px-3 py-4 text-xs text-muted">{t("no accounts yet")}</p>
          )
        ) : isPending ? (
          <div className="border border-border px-3 py-4">
            <Spinner />
          </div>
        ) : isError ? (
          <SettingsNote as="p" mono={false} tone="danger" className="border border-border px-3 py-3 text-xs">
            {error instanceof Error && error.message ? error.message : t("failed to load accounts")}
          </SettingsNote>
        ) : null}
      </div>

      {showLimitLog && data && <LimitEventsPanel accounts={data.accounts} />}

      <AddAccountModal
        open={addOpen}
        onOpenChange={setAddOpen}
        onSelectAcp={onSelectAcp}
        onAdded={(id) => {
          if (id) setRecentAddedId(id);
        }}
        onStartAgyLogin={(account) => setUsageFor(account)}
      />
      <UsageLoginDialog account={usageFor} onOpenChange={(open) => !open && setUsageFor(null)} />
      <ReauthDialog account={reauthFor} onOpenChange={(open) => !open && setReauthFor(null)} />
    </div>
  );
}
