import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef } from "react";
import type { components } from "@/api/schema";
import { useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { usePaneVisible } from "@/lib/pane-visibility";

type Account = components["schemas"]["Account"];
type AccountList = components["schemas"]["AccountList"];

/** How often a visible view blocked on having zero accounts checks for newly added ones. */
export const EMPTY_ACCOUNTS_POLL_MS = 5_000;

/**
 * The list with a newly created account inserted (or updated in place if
 * already present), so returning to a start screen after adding an account in
 * Settings clears the zero-accounts banner on the first render.
 */
export function withAddedAccount(list: AccountList, account: Account): AccountList {
  if (list.accounts.some((a) => a.id === account.id)) {
    return { ...list, accounts: list.accounts.map((a) => (a.id === account.id ? account : a)) };
  }
  return { ...list, accounts: [...list.accounts, account] };
}

/**
 * While a visible view is showing the zero-accounts banner (`active`), polls
 * `GET /api/accounts` every 5 s so an account added on another device clears
 * the banner, reveals the picker, and enables send together. Does nothing while
 * hidden or once an account exists, and refreshes once right away when becoming
 * visible again while still empty.
 */
export function useWatchEmptyAccounts(active: boolean) {
  const machine = useMachine();
  const queryClient = useQueryClient();
  const visible = usePaneVisible();
  const wasVisibleRef = useRef(visible);

  useEffect(() => {
    const becameVisible = visible && !wasVisibleRef.current;
    wasVisibleRef.current = visible;
    if (!active || !visible) return;
    if (becameVisible) {
      void queryClient.refetchQueries({ queryKey: mq(machine, "accounts"), exact: true }, { cancelRefetch: false });
    }
    const timer = setInterval(() => {
      void queryClient.refetchQueries({ queryKey: mq(machine, "accounts"), exact: true }, { cancelRefetch: false });
    }, EMPTY_ACCOUNTS_POLL_MS);
    return () => clearInterval(timer);
  }, [active, visible, machine, queryClient]);
}

/**
 * When `/api/accounts/start` already names an account missing from the cached
 * account list, refreshes `GET /api/accounts` so banner, picker, and send stay
 * in sync.
 */
export function useRefreshIfStartNamesUnlistedAccount(unlisted: boolean) {
  const machine = useMachine();
  const queryClient = useQueryClient();
  useEffect(() => {
    if (!unlisted) return;
    void queryClient.refetchQueries({ queryKey: mq(machine, "accounts"), exact: true });
  }, [unlisted, machine, queryClient]);
}
