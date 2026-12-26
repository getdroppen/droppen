/*
 * Whose login a session about to start runs on: the one picked, or the one the
 * server's start rule gives, and what stands in the way of either. The
 * new-session view and a scheduled task read it the same way.
 */
import {
  accountsForProvider,
  isLocalAccountSignedOut,
  localLoginOf,
  localLoginSignedOut,
  useAccounts,
  useLocalAccountSupport,
  useQuota,
  useWatchEmptyAccounts,
  type useStartAccount,
} from "@/features/accounts/use-accounts";
import type { SessionSource } from "./new-session-flow";

/**
 * Untouched, the picker shows automatic rotation (or configured default,
 * using `GET /api/accounts/start`) and sends no `accountId` so the server's
 * start rule decides. Picking any stored account (including a `local`
 * account) sends its UUID explicitly. On legacy `<= v0.2.155` servers, local
 * login stays a first-class picker option and 0 stored accounts is valid.
 */
export function useAccountChoice({
  source,
  value,
  onChange,
  startQuery,
}: {
  source: SessionSource;
  /** null while untouched (automatic rotation); an account UUID when explicitly picked. */
  value: string | null;
  onChange: (next: string | null) => void;
  /** Where a start that names no account would land. */
  startQuery: ReturnType<typeof useStartAccount>;
}) {
  const acp = source === "acp";
  const { data: accountList, isPending: accountsPending } = useAccounts();
  const { data: quota } = useQuota();
  const accounts = acp ? [] : accountsForProvider(accountList?.accounts ?? [], source);
  const { start: startAccount } = startQuery;
  const { supported: localAccountsSupported, ready: localSupportReady } = useLocalAccountSupport({
    provider: acp ? undefined : source,
    start: acp ? null : startQuery.serverStart,
    startNotFound: acp ? false : startQuery.notFound,
    startReady: acp ? true : startQuery.ready,
  });
  const legacyMode = localSupportReady && !localAccountsSupported;
  const noAccounts = !acp && localSupportReady && localAccountsSupported && accountList !== undefined && accounts.length === 0;
  useWatchEmptyAccounts(noAccounts);
  const pickedLegacyLocal = legacyMode && value === "__legacy_local__";
  const picked = value && accounts.some((a) => a.id === value) ? value : null;
  const resolvedAccount =
    !acp && startAccount?.accountId ? (accounts.find((a) => a.id === startAccount.accountId) ?? null) : null;
  const effectiveAccountId = pickedLegacyLocal ? null : (picked ?? startAccount?.accountId ?? null);
  const effectiveAccount = effectiveAccountId ? (accounts.find((a) => a.id === effectiveAccountId) ?? null) : null;
  const effectiveQuota = effectiveAccount ? quota?.accounts.find((a) => a.id === effectiveAccount.id) : undefined;
  const legacyLocal = !acp && legacyMode ? localLoginOf(accountList, source) : null;
  const localSignedOut = !acp && (
    !legacyMode
      ? isLocalAccountSignedOut(effectiveAccount, effectiveQuota)
      : effectiveAccountId === null && localLoginSignedOut(legacyLocal)
  );
  /** The picker's props, but for `disabled`; none where there is nothing to pick. */
  const picker =
    !acp && accounts.length > 0
      ? {
          accounts,
          value: !legacyMode ? picked : effectiveAccountId,
          autoAccount: !legacyMode ? resolvedAccount : null,
          autoReason: !legacyMode ? (startAccount?.reason ?? null) : null,
          legacyLocal: !legacyMode ? undefined : legacyLocal,
          onSelect: (id: string | null) => onChange(legacyMode && id === null ? "__legacy_local__" : id),
          allowAuto: !legacyMode,
          provider: source,
        }
      : undefined;
  const accountReady = acp || (accountList !== undefined && (picked !== null || pickedLegacyLocal || startQuery.ready || accounts.length === 0));
  const effectiveAccountKind = effectiveAccount?.kind ?? null;
  const waitingForAccount = !acp && accountsPending && value !== null;
  return {
    accounts,
    quota,
    picked,
    pickedLegacyLocal,
    effectiveAccountId,
    effectiveAccountKind,
    waitingForAccount,
    noAccounts,
    localSignedOut,
    picker,
    accountReady,
  };
}
