import { useMutation, useQueryClient } from "@tanstack/react-query";
import { CheckIcon, CircleNotchIcon, LockSimpleIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { SourceIcon } from "@/components/source-icon";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import {
  accountsKey,
  accountKindLabel,
  accountProvider,
  AUTO_COMPACT_WINDOW_ENV,
  compactTriggerAt,
  compactWindowCappedByBlock,
  compactWindowSetByBlock,
  formatCompactWindow,
  MAX_CONTEXT_TOKENS_ENV,
  parseCompactWindow,
  SMALL_CONTEXT_WINDOW,
  withAccount,
  type Account,
  type AccountList,
} from "@/features/accounts/use-accounts";
import { SETTING_LABEL_CLASS, SettingsNote } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { isImeKeydown } from "@/lib/ime";
import { useApi, useMachine } from "@/lib/machines/context";
import { PROVIDER_NAME } from "@/lib/provider-name";

const COMPACT_PRESETS: readonly { value: string; tokens: number | null; label?: string }[] = [
  { value: "", tokens: null },
  { value: "200k", tokens: 200_000, label: "200k" },
  { value: "500k", tokens: 500_000, label: "500k" },
  { value: "1M", tokens: 1_000_000, label: "1M" },
];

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
  const dirty = !locked && "tokens" in typed && draft !== null && typed.tokens !== saved;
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
  // line below it says why), or while the last save is still on its way.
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

  return {
    saved,
    locked,
    draft,
    text,
    typed,
    invalid,
    dirty,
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
    commit,
    clearOverridden: () => {
      if (!save.isPending) save.mutate(null);
    },
  };
}

function AccountAdvancedBody({ account, onClose }: { account: Account; onClose: () => void }) {
  const { t } = useTranslation();
  const provider = accountProvider(account);
  const editor = useCompactWindowEditor(account);
  const { saved, locked, text, typed, invalid, dirty, invalidReason, savedNow, savedNoteText, isPending, error } = editor;
  const tokens = !locked && !invalid && "tokens" in typed ? typed.tokens : null;
  const capped = !locked && tokens !== null && compactWindowCappedByBlock(account);

  const hintRef = useRef<HTMLParagraphElement>(null);
  const prevSavedRef = useRef(saved);
  useEffect(() => {
    if (prevSavedRef.current !== null && saved === null && locked && savedNow === "cleared-overridden") {
      hintRef.current?.focus();
    }
    prevSavedRef.current = saved;
  }, [saved, locked, savedNow]);

  const inputId = `compact-window-${account.id}`;
  const hintId = `${inputId}-hint`;
  const problemId = `${inputId}-problem`;
  const state = locked ? "block" : saved === null ? "default" : "set";

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (isImeKeydown(e)) return;
    if (e.key === "Enter") {
      e.preventDefault();
      editor.commit();
    } else if (e.key === "Escape") {
      if (isPending) {
        e.preventDefault();
        e.stopPropagation();
        return;
      }
      if (editor.draft !== null || error !== null) {
        e.preventDefault();
        e.stopPropagation();
        editor.onRevert();
      }
    }
  };

  let estimateText: string | null = null;
  if (locked && saved !== null) {
    estimateText = t("{{window}} is saved but not used: {{name}} in this account's environment block overrides it", {
      window: formatCompactWindow(saved),
      name: AUTO_COMPACT_WINDOW_ENV,
    });
  } else if (locked) {
    estimateText = t("set by {{name}} in this account's environment block; change it there", { name: AUTO_COMPACT_WINDOW_ENV });
  } else if (!invalid && tokens === null) {
    estimateText = t("empty: the CLI's own default");
  } else if (!invalid && tokens !== null) {
    const fmt = (n: number) => n.toLocaleString("en-US");
    const base =
      tokens > SMALL_CONTEXT_WINDOW
        ? t("compacts at about {{tokens}} tokens on a 1M-context model, about {{small}} on a 200k one (an estimate: the CLI decides)", {
            tokens: fmt(compactTriggerAt(tokens)),
            small: fmt(compactTriggerAt(SMALL_CONTEXT_WINDOW)),
          })
        : t("compacts at about {{tokens}} tokens (an estimate: the CLI decides)", {
            tokens: fmt(compactTriggerAt(tokens)),
          });
    estimateText = capped
      ? `${base} · ${t("{{name}} in the environment block caps it when smaller", { name: MAX_CONTEXT_TOKENS_ENV })}`
      : base;
  }

  return (
    <div data-account-advanced={account.id} className="flex flex-col gap-3">
      {/* Account context bar */}
      <div className="flex items-center justify-between gap-2 rounded-sm border border-border bg-raised px-2.5 py-2">
        <div className="flex min-w-0 items-center gap-2">
          <SourceIcon source={provider} className="size-3.5 shrink-0 text-fg" />
          <span className="truncate text-xs font-medium text-fg">{account.label}</span>
          {account.email && (
            <span className="hidden truncate font-mono text-2xs text-faint sm:inline" title={account.email}>
              {account.email}
            </span>
          )}
        </div>
        <Badge variant="outline" className="shrink-0 font-mono">
          {PROVIDER_NAME[provider]} · {accountKindLabel(account.kind)}
        </Badge>
      </div>

      {/* Auto-compact window section */}
      <div data-compact-window={state} className="flex flex-col gap-2">
        <div className="flex items-center justify-between gap-2">
          <label htmlFor={inputId} className={SETTING_LABEL_CLASS}>
            {t("auto-compact window")}
          </label>
          {locked ? (
            <span className="inline-flex items-center gap-1 font-mono text-2xs text-muted">
              <LockSimpleIcon className="size-3 shrink-0" />
              {t("env block")}
            </span>
          ) : (
            <span className="font-mono text-2xs text-faint">
              {saved === null ? t("CLI default") : formatCompactWindow(saved)}
            </span>
          )}
        </div>

        <p className="text-xs leading-5 text-muted">
          {t("the context size Claude Code measures automatic compaction against, for this account's sessions")}
        </p>

        <div className="flex items-center gap-2">
          <Input
            id={inputId}
            value={text}
            disabled={locked}
            readOnly={isPending}
            aria-busy={isPending || undefined}
            aria-invalid={invalid || undefined}
            aria-describedby={`${hintId} ${problemId}`}
            autoComplete="off"
            spellCheck={false}
            placeholder={locked ? t("env block") : t("CLI default")}
            onChange={(e) => editor.onDraftChange(e.target.value)}
            onKeyDown={onKeyDown}
            className="flex-1 font-mono"
          />
          {locked && saved !== null && (
            <Button
              variant="ghost"
              aria-disabled={isPending || undefined}
              aria-label={t("clear the saved window")}
              onClick={editor.clearOverridden}
              className="shrink-0"
            >
              {isPending ? t("saving…") : t("clear")}
            </Button>
          )}
        </div>

        {!locked && (
          <div data-compact-presets="" className="flex flex-wrap items-center gap-1.5">
            {COMPACT_PRESETS.map((preset) => {
              const active = !invalid && "tokens" in typed && typed.tokens === preset.tokens;
              return (
                <button
                  key={preset.value || "default"}
                  type="button"
                  data-compact-preset={preset.value || "default"}
                  aria-pressed={active}
                  disabled={isPending}
                  onClick={() => editor.onDraftChange(preset.value)}
                  className={cn(
                    "h-6 rounded-sm border px-2 font-mono text-2xs transition-colors disabled:cursor-not-allowed disabled:opacity-50 pointer-coarse:h-8 pointer-coarse:px-2.5",
                    active
                      ? "border-border-strong bg-hover font-medium text-fg"
                      : "border-border bg-bg text-muted hover:border-border-strong hover:text-fg",
                  )}
                >
                  {preset.label ?? t("CLI default")}
                </button>
              );
            })}
          </div>
        )}

        <p
          ref={hintRef}
          id={hintId}
          tabIndex={-1}
          className={cn(
            "outline-none",
            estimateText && !error ? "rounded-sm border border-border bg-raised px-2.5 py-2 text-xs leading-5 tabular-nums text-muted" : "sr-only",
          )}
        >
          {!error ? estimateText : null}
        </p>

        <div id={problemId} role="status" className="empty:hidden">
          {invalidReason && (
            <SettingsNote as="p" mono={false} tone="warn" className="text-xs leading-5">
              {invalidReason}
            </SettingsNote>
          )}
          {error && (
            <SettingsNote as="p" mono={false} tone="danger" className="text-xs leading-5">
              {error}
            </SettingsNote>
          )}
        </div>

        <div role="status" className="empty:hidden">
          {savedNoteText && (
            <SettingsNote as="p" mono={false} tone="ok" className="flex items-start gap-1.5 text-xs leading-5">
              <CheckIcon className="mt-1 size-3 shrink-0" />
              <span>{savedNoteText}</span>
            </SettingsNote>
          )}
        </div>
      </div>

      {/* Footer */}
      <div className="mt-1 flex items-center justify-end gap-2 border-t border-border pt-3">
        <Button variant="ghost" onClick={onClose}>
          {dirty ? t("cancel") : t("close")}
        </Button>
        {!locked && (
          <Button
            variant="primary"
            disabled={!dirty || isPending}
            onClick={editor.commit}
          >
            {isPending && <CircleNotchIcon className="size-3 animate-spin" />}
            {isPending ? t("saving…") : t("save")}
          </Button>
        )}
      </div>
    </div>
  );
}

/** Modal for per-account advanced settings (currently Claude's auto-compact window). */
export function AccountAdvancedDialog({
  account,
  onOpenChange,
}: {
  account: Account | null;
  onOpenChange: (open: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={account !== null} onOpenChange={onOpenChange}>
      <DialogContent title={t("advanced settings")} className="w-[min(30rem,calc(100vw-2rem))]">
        {account && <AccountAdvancedBody key={account.id} account={account} onClose={() => onOpenChange(false)} />}
      </DialogContent>
    </Dialog>
  );
}
