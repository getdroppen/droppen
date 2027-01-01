import { useMutation, useQueryClient } from "@tanstack/react-query";
import { PlusIcon, WarningIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { BreakablePath } from "@/components/breakable-path";
import { SourceIcon } from "@/components/source-icon";
import { Button } from "@/components/ui/button";
import { List, ListState } from "@/components/ui/list";
import { SelectField } from "@/components/ui/select";
import { LocalLoginHint } from "@/features/accounts/account-picker";
import { useAccountOrder } from "@/features/accounts/account-order";
import { CLI_PROVIDERS, PROVIDER_SPEC } from "@/features/accounts/providers";
import {
  accountsForProvider,
  accountsKey,
  accountProvider,
  accountUsageState,
  activeWindows,
  compactWindowShown,
  localLoginOf,
  localLoginSignedOut,
  useAccounts,
  useLocalAccountSupport,
  usageNotice,
  useQuota,
  type Account,
  type AccountList,
  type AccountProvider,
  type AccountQuota,
  type AccountUsageState,
  type LocalLogin,
  type UsageNotice,
} from "@/features/accounts/use-accounts";
import { AccountAdvancedDialog } from "@/features/settings/account-advanced-dialog";
import { AccountRow } from "@/features/settings/account-row";
import { ReauthDialog, UsageLoginDialog } from "@/features/settings/account-wizards";
import { AddAccountModal, type AddAccountStep } from "@/features/settings/add-account-modal";
import {
  SETTINGS_GROUP_BOX_CLASS,
  SETTINGS_PROSE_MAX_WIDTH,
  SETTING_LABEL_CLASS,
  SettingsHeading,
  SettingsNote,
} from "@/features/settings/layout";
import { LimitEventsPanel } from "@/features/settings/limit-events-panel";
import { useSortableList } from "@/features/settings/use-sortable-list";
import { cn } from "@/lib/cn";
import { useApi, useMachine } from "@/lib/machines/context";
import { useMachineSettings } from "@/lib/machines/queries";
import { PROVIDER_NAME } from "@/lib/provider-name";

export { AccountRow } from "@/features/settings/account-row";

const DEFAULT_AUTOMATIC = "__automatic__";
const DEFAULT_LOCAL = "__local__";

/**
 * One CLI's row inside the streamlined "Default for new sessions" bar.
 *
 * On flattened servers (`>= v0.2.156` / `#873`), options are strictly:
 * "automatic rotation" (`{ accountId: null, automatic: true }`) plus each
 * stored account (including `kind === "local"`). On legacy servers
 * (`<= v0.2.155`), falls back to the pre-flattening local-login selector so
 * cloud pages talking to older devices never show a false 0-account warning or
 * mislabel a chosen local login as automatic rotation.
 */
function DefaultProviderRow({
  provider,
  accounts,
  defaultId,
  local,
  legacy,
  supportReady,
  highlighted,
  onMakeDefault,
  onAddAccount,
  onAddEnv,
}: {
  provider: AccountProvider;
  accounts: Account[];
  defaultId: string | null;
  local: LocalLogin | null;
  legacy: boolean;
  supportReady: boolean;
  highlighted: boolean;
  onMakeDefault: (accountId: string | null, automatic?: boolean) => void;
  onAddAccount: () => void;
  onAddEnv?: () => void;
}) {
  const { t } = useTranslation();
  const legacySignedOut = legacy && localLoginSignedOut(local);
  const legacyAutoOffered = legacy && typeof local?.isDefault === "boolean" && accounts.length > 0;
  const legacyAutomatic = legacyAutoOffered && defaultId === null && !local?.isDefault;
  const legacyLocalChosen = legacy && defaultId === null && !legacyAutomatic;

  const selectedValue = legacy
    ? legacyAutomatic
      ? DEFAULT_AUTOMATIC
      : legacyLocalChosen
        ? DEFAULT_LOCAL
        : (defaultId ?? DEFAULT_LOCAL)
    : (defaultId ?? DEFAULT_AUTOMATIC);
  const options = legacy
    ? [
        ...(legacyAutoOffered ? [{ value: DEFAULT_AUTOMATIC, label: t("automatic (local, pool fallback)") }] : []),
        {
          value: DEFAULT_LOCAL,
          label: legacySignedOut ? `${t("local login")} (${t("signed out")})` : t("local login"),
        },
        ...accounts.map((a) => ({ value: a.id, label: a.label })),
      ]
    : [
        { value: DEFAULT_AUTOMATIC, label: t("automatic rotation") },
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
            {legacySignedOut && (
              <span data-signal="warn" className="inline-flex items-center gap-1 text-xs font-medium leading-4 text-warn-fg">
                <WarningIcon className="size-3 shrink-0" />
                {t("signed out")}
              </span>
            )}
          </div>
        </div>
        {legacy || accounts.length > 0 ? (
          <div data-default-select={provider} className="w-full shrink-0 @min-[36rem]/settings:w-64">
            <SelectField
              id={`default-select-${provider}`}
              value={selectedValue}
              options={options}
              onValueChange={handleSelect}
              aria-label={t("default account for {{provider}}", { provider: PROVIDER_NAME[provider] })}
            />
          </div>
        ) : supportReady ? (
          <div
            data-no-accounts={provider}
            className="flex flex-wrap items-center gap-2 text-xs text-muted @min-[36rem]/settings:justify-end"
          >
            <span>{t("No accounts yet — add an account (including local login) to start sessions.")}</span>
            <Button variant="ghost" onClick={onAddAccount} className="h-7 shrink-0 px-2 text-xs">
              <PlusIcon className="size-3" />
              {t("add account")}
            </Button>
          </div>
        ) : null}
      </div>
      {legacySignedOut && (legacyAutomatic || legacyLocalChosen) && (
        <div
          data-signal="warn"
          data-local-signed-out={provider}
          className="flex items-start gap-2 border-t border-border border-l-2 border-l-warn px-3 py-2 text-xs leading-5 text-warn-fg"
        >
          <WarningIcon className="mt-0.5 size-3.5 shrink-0" />
          <p className={cn("min-w-0 flex-1", SETTINGS_PROSE_MAX_WIDTH)}>
            <LocalLoginHint provider={provider} onAddEnv={onAddEnv} />
          </p>
        </div>
      )}
    </div>
  );
}

/**
 * Unified accounts view for Settings › Agents & accounts: streamlined
 * "Default for new sessions" bar above a single sortable list of all
 * Claude Code, Codex, and Antigravity accounts (including local login), with a
 * two-step `+ add` modal.
 */
export function AccountsSection({
  embedded = false,
  showLimitLog = true,
  highlightedProvider = null,
  addModalOpen: controlledAddOpen,
  addModalInitialStep,
  onAddModalOpenChange,
  onSelectAcp,
}: {
  /** True when mounted inside AgentsSection (which renders the page header + `+ add` button and shared limit log). */
  embedded?: boolean;
  /** Render the shared CLI limit log beneath this section (true by default for standalone mounts). */
  showLimitLog?: boolean;
  /** Provider highlighted by a deep link (`?provider=claude|codex|agy` or legacy `?tab=`). */
  highlightedProvider?: AccountProvider | null;
  /** Controlled open state for the two-step `+ add` modal when triggered from the page header. */
  addModalOpen?: boolean;
  /** Optional initial step when opened from a deep link or direct action. */
  addModalInitialStep?: AddAccountStep;
  onAddModalOpenChange?: (open: boolean) => void;
  /** Hand off to ACP's add-agent flow when "ACP agent" is chosen in the modal. */
  onSelectAcp?: () => void;
}) {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { data, isPending, isFetching, isError, error } = useAccounts();
  const { data: settings } = useMachineSettings();
  const { supported: localAccountsSupported, ready: localSupportReady } = useLocalAccountSupport({
    serverVersion: settings?.serverVersion,
  });
  const legacyAccounts = localSupportReady && !localAccountsSupported;
  // Shares the composer's cache; it is the only place that knows whether an
  // account's /usage login actually works.
  const { data: quota } = useQuota();

  const [localAddOpen, setLocalAddOpen] = useState(false);
  const [localAddStep, setLocalAddStep] = useState<AddAccountStep | null>(null);
  const addOpen = controlledAddOpen ?? localAddOpen;
  const setAddOpen = (next: boolean) => {
    if (!next) setLocalAddStep(null);
    if (onAddModalOpenChange) onAddModalOpenChange(next);
    else setLocalAddOpen(next);
  };
  const openAddStep = (step: AddAccountStep) => {
    setLocalAddStep(step);
    if (onAddModalOpenChange) onAddModalOpenChange(true);
    else setLocalAddOpen(true);
  };
  const addStep: AddAccountStep = localAddStep ?? addModalInitialStep ?? "pick";
  const [recentAddedId, setRecentAddedId] = useState<string | null>(null);
  const [usageFor, setUsageFor] = useState<Account | null>(null);
  const [reauthFor, setReauthFor] = useState<Account | null>(null);
  const [advancedForId, setAdvancedForId] = useState<string | null>(null);
  const listRef = useRef<HTMLUListElement>(null);

  const rawAccounts = data?.accounts ?? [];
  const advancedFor = advancedForId ? (rawAccounts.find((a) => a.id === advancedForId) ?? null) : null;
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

  const localDir = (provider: AccountProvider): string | undefined => PROVIDER_SPEC[provider].localDir(settings);
  const defaultIdFor = (provider: AccountProvider): string | null => PROVIDER_SPEC[provider].defaultId(data);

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
    <div data-provider-panel="accounts" className={cn(embedded ? "flex flex-col gap-6" : "p-3")}>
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
            <SettingsHeading data-label="" className="mb-0 px-0">
              {t("default for new sessions")}
            </SettingsHeading>
          </div>
          <div className="divide-y divide-border overflow-hidden rounded-md border border-border bg-card">
            {CLI_PROVIDERS.map((provider) => (
              <DefaultProviderRow
                key={provider}
                provider={provider}
                accounts={accountsForProvider(orderedAccounts, provider)}
                defaultId={defaultIdFor(provider)}
                local={localLoginOf(data, provider)}
                legacy={legacyAccounts}
                supportReady={localSupportReady}
                highlighted={highlightedProvider === provider}
                onMakeDefault={(accountId, automatic) => setDefault.mutate({ accountId, provider, automatic })}
                onAddAccount={() => openAddStep("pick")}
                onAddEnv={
                  provider === "claude" || provider === "codex"
                    ? () => openAddStep(provider === "codex" ? "codex-env" : "claude-env")
                    : undefined
                }
              />
            ))}
          </div>
          <div data-managed-dir-note="" className="mt-2 flex flex-col gap-1">
            <p className={cn("text-xs leading-5 text-faint", SETTINGS_PROSE_MAX_WIDTH)}>
              {t(
                "OAuth and env accounts use Droppen's managed Claude config dir; local login accounts use your own CLI directory on this device.",
              )}
            </p>
            {settings?.claudeManagedDir && (
              <p data-managed-dir-line="" className="text-xs leading-5 text-faint">
                <span data-managed-dir-label="">{t("managed config dir")}</span>{" "}
                <BreakablePath
                  data-managed-dir-path=""
                  path={settings.claudeManagedDir}
                  className="font-mono text-2xs text-muted"
                />
              </p>
            )}
          </div>
          {setDefault.isError && (
            <SettingsNote as="p" mono={false} tone="danger" className="mt-2 text-xs">
              {setDefault.error.message}
            </SettingsNote>
          )}
        </div>
      )}

      <div data-accounts-section="" className={cn(embedded ? "mt-0" : data ? "mt-6" : "mt-0")}>
        <div className="mb-2 flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
          <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
            <SettingsHeading data-label="" className="mb-0 px-0">
              {t("accounts")}
            </SettingsHeading>
            {orderedAccounts.length > 1 && (
              <span className="text-xs leading-4 text-faint">{t("drag the handle or use the menu to reorder")}</span>
            )}
          </div>
        </div>

        <div role="status" aria-live="assertive" data-reorder-status="" className="sr-only">
          {announcement}
        </div>

        {(data || isPending || isError) && (
          <div data-settings-group-box="" className={SETTINGS_GROUP_BOX_CLASS}>
            <List
              listRef={listRef}
              data-account-list=""
              label={t("accounts")}
              density="relaxed"
              state={
                data ? (
                  orderedAccounts.length === 0 ? (
                    <ListState kind="empty">{t("no accounts yet")}</ListState>
                  ) : null
                ) : isPending ? (
                  <ListState kind="loading">{t("loading…")}</ListState>
                ) : (
                  <ListState kind="error">
                    {error instanceof Error && error.message ? error.message : t("failed to load accounts")}
                  </ListState>
                )
              }
            >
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
                    account={account}
                    provider={provider}
                    isDefault={defaultIdFor(provider) === account.id}
                    {...usageForAccount(account)}
                    localDir={account.kind === "local" ? localDir(provider) : undefined}
                    onMakeDefault={() => setDefault.mutate({ accountId: account.id, provider })}
                    onEnableUsage={() => setUsageFor(account)}
                    onReauth={() => setReauthFor(account)}
                    onAddEnv={
                      provider === "claude" || provider === "codex"
                        ? () => openAddStep(provider === "codex" ? "codex-env" : "claude-env")
                        : undefined
                    }
                    onOpenAdvanced={compactWindowShown(account) ? () => setAdvancedForId(account.id) : undefined}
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
            </List>
          </div>
        )}
      </div>

      {showLimitLog && data && <LimitEventsPanel accounts={data.accounts} />}

      <AddAccountModal
        open={addOpen}
        onOpenChange={setAddOpen}
        initialStep={addStep}
        allowBack
        onSelectAcp={onSelectAcp}
        supportsLocalAccounts={localSupportReady ? localAccountsSupported : undefined}
        onAdded={(id) => {
          if (id) setRecentAddedId(id);
        }}
        onStartAgyLogin={(account) => setUsageFor(account)}
      />
      <UsageLoginDialog account={usageFor} onOpenChange={(open) => !open && setUsageFor(null)} />
      <ReauthDialog account={reauthFor} onOpenChange={(open) => !open && setReauthFor(null)} />
      <AccountAdvancedDialog account={advancedFor} onOpenChange={(open) => !open && setAdvancedForId(null)} />
    </div>
  );
}
