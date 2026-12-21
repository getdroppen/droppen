import { useMutation, useQueryClient } from "@tanstack/react-query";
import {
  ArrowsClockwiseIcon,
  DotsSixVerticalIcon,
  PencilSimpleIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { useState, type KeyboardEvent, type PointerEvent } from "react";
import { useTranslation } from "react-i18next";
import { SourceIcon } from "@/components/source-icon";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { RowMenu, type RowMenuItem } from "@/components/ui/row-menu";
import { Switch } from "@/components/ui/switch";
import { localLoginHint } from "@/features/accounts/account-picker";
import { activeRests, limitEventsKey, restSignal } from "@/features/accounts/account-rest";
import { AccountQuotaBars } from "@/features/accounts/quota-bits";
import { RestChip } from "@/features/accounts/rest-chip";
import {
  accountsKey,
  accountKindLabel,
  accountProvider,
  accountRotationToggleShown,
  activeWindows,
  compactWindowCappedByBlock,
  compactWindowSetByBlock,
  compactWindowShown,
  formatCompactWindow,
  isLocalAccountSignedOut,
  quotaKey,
  withAccount,
  type Account,
  type AccountList,
  type AccountProvider,
  type AccountQuota,
  type AccountUsageState,
  type UsageNotice,
} from "@/features/accounts/use-accounts";
import { InlineEdit } from "@/features/settings/inline-edit";
import { SETTING_LABEL_CLASS, SettingsNote } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { useApi, useMachine } from "@/lib/machines/context";
import { PROVIDER_NAME } from "@/lib/provider-name";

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

/**
 * One account row in the unified list (and reused by `web/ui-audit/quota.tsx`).
 *
 * Desktop (`>= 44rem`): 5-column aligned grid:
 *   [drag handle] | [type: provider + kind] | [name, email/localDir, usage/quota, rest] | [rotation] | [re-auth/edit + ⋯]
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
  localDir,
  onMakeDefault,
  onEnableUsage,
  onReauth,
  onOpenAdvanced,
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
  /** The CLI's own local config dir on this device, displayed for `kind === "local"` accounts. */
  localDir?: string;
  onMakeDefault: () => void;
  onEnableUsage: () => void;
  onReauth: () => void;
  onOpenAdvanced?: () => void;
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
  const isLocal = account.kind === "local";
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [confirming, setConfirming] = useState(false);
  const rests = activeRests(account);
  const localSignedOut = isLocalAccountSignedOut(account, accountQuota);
  const hasCompact = compactWindowShown(account);
  const compactSaved = account.autoCompactWindow ?? null;
  const compactLocked = hasCompact && compactWindowSetByBlock(account);
  const compactCapped = hasCompact && !compactLocked && compactSaved !== null && compactWindowCappedByBlock(account);
  const hasRotation = accountRotationToggleShown(account);
  const confirmId = `delete-confirm-${account.id}`;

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
  const showEmptyQuotaHint = usage === "ready" && !hasQuotaBars && !localSignedOut;
  const hasUsageLine =
    localSignedOut ||
    usage === "unavailable" ||
    (!isLocal && (usage === "login_needed" || usage === "login_expired")) ||
    showEmptyQuotaHint;
  const isFirst = index === 0;
  const isLast = index !== undefined && total !== undefined && index >= total - 1;

  const menuItems: RowMenuItem[] = [
    {
      id: `set-default-${account.id}`,
      label: t("set as {{provider}} default", { provider: PROVIDER_NAME[provider] }),
      blocked: isDefault ? t("already default") : null,
      onSelect: onMakeDefault,
    },
    ...(hasCompact && onOpenAdvanced
      ? [
          {
            id: `advanced-${account.id}`,
            label: t("advanced settings"),
            blocked: null,
            hint: compactLocked
              ? compactSaved !== null
                ? `${t("auto-compact window")} · ${t("env block")} · ${t("{{window}} unused", { window: formatCompactWindow(compactSaved) })}`
                : `${t("auto-compact window")} · ${t("env block")}`
              : compactSaved !== null
                ? compactCapped
                  ? `${t("auto-compact window")} · ${formatCompactWindow(compactSaved)} · ${t("may be capped")}`
                  : `${t("auto-compact window")} · ${formatCompactWindow(compactSaved)}`
                : undefined,
            onSelect: onOpenAdvanced,
          },
        ]
      : []),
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
        "@container/account relative bg-card px-3 py-3",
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
          "grid items-center gap-x-2 gap-y-1.5 @min-[44rem]/account:gap-x-3 @min-[44rem]/account:gap-y-0",
          sortable
            ? "grid-cols-[auto_minmax(0,1fr)_auto] @min-[44rem]/account:grid-cols-[1.5rem_8.5rem_minmax(0,1fr)_7.25rem_7.25rem]"
            : "grid-cols-[minmax(0,1fr)_auto] @min-[44rem]/account:grid-cols-[8.5rem_minmax(0,1fr)_7.25rem_7.25rem]",
        )}
      >
        {sortable && (
          <div className="col-start-1 row-start-1 flex items-center">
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
                "flex size-6 shrink-0 touch-none items-center justify-center rounded-sm text-faint hover:text-fg pointer-coarse:size-9 disabled:cursor-default disabled:opacity-30",
                isKeyboardGrabbed ? "bg-hover text-fg" : "cursor-grab active:cursor-grabbing",
              )}
            >
              <DotsSixVerticalIcon className="size-4" />
            </button>
          </div>
        )}

        {/* Type column: provider icon + name and auth kind (local / OAuth / login / env). */}
        <div
          data-account-type={`${provider}:${account.kind}`}
          className={cn(
            "row-start-1 min-w-0",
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

        {/* Main info column: editable label, default badge, plan/email/localDir, quota bars, rest chips. */}
        <div
          data-account-main=""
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
            {accountQuota?.plan && (
              <span className="shrink-0 font-mono text-2xs text-faint">{accountQuota.plan}</span>
            )}
            {accountQuota?.blocked === true && (
              <span
                data-signal="failed"
                className="shrink-0 rounded-sm bg-danger/15 px-1 py-0.5 font-mono text-[10px] leading-none text-danger"
                title={t("Codex is refusing ordinary usage on this account until the window resets.")}
              >
                {t("blocked")}
              </span>
            )}
          </div>
          {account.email && (
            <div className="mt-0.5 truncate font-mono text-2xs leading-4 text-muted" title={account.email}>
              {account.email}
            </div>
          )}
          {isLocal && localDir && (
            <div className="mt-0.5 truncate font-mono text-2xs leading-4 text-faint" title={localDir}>
              {localDir}
            </div>
          )}
          {hasQuotaBars && (
            <AccountQuotaBars
              windows={accountQuota?.windows}
              updatedAt={accountQuota?.updatedAt}
              dimmed={usage === "login_expired" && notice !== "login_expired_idle"}
              className="mt-1.5"
            />
          )}
          {hasUsageLine && (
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
              {isLocal && localSignedOut && (
                <span
                  data-signal="warn"
                  data-local-signed-out={provider}
                  className="inline-flex items-start gap-1 text-xs leading-5 text-warn-fg"
                >
                  <WarningIcon className="mt-1 size-3 shrink-0" />
                  <span>{localLoginHint(provider, t)}</span>
                </span>
              )}
              {!isLocal && usage === "login_expired" &&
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
              {!isLocal && (usage === "login_needed" || usage === "login_expired") && (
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

        {/* Auto-rotation column: Switch for Claude & Antigravity (including local), quiet dash on desktop for Codex. */}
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

        {/* Actions column: primary row action (re-auth / edit; omitted for local) + ⋯ menu (set default, move up/down, delete). */}
        <div
          data-account-actions=""
          className={cn(
            "row-start-1 flex shrink-0 items-center justify-end gap-1 @min-[44rem]/account:row-start-1",
            sortable ? "col-start-3 @min-[44rem]/account:col-start-5" : "col-start-2 @min-[44rem]/account:col-start-4",
          )}
        >
          {!isLocal && (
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
          )}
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
            {isLocal
              ? t("Remove this local login from Droppen? Your local CLI credentials on this device will not be touched.")
              : t("remove this account?")}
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
