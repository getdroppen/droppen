import { useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "@/api/errors";
import type { components } from "@/api/schema";
import { useFeedSettings } from "@/app/global-feed";
import { CLI_PROVIDERS, PROVIDER_SPEC } from "@/features/accounts/providers";
import { agyModelFamily, CLAUDE_FAMILIES } from "./account-rest";
import { useApi, useMachine } from "@/lib/machines/context";
import type { MachineKey, SessionRef } from "@/lib/machines/key";
import { apiFor } from "@/lib/machines/registry";
import { mq } from "@/lib/machines/query";
import { usePaneVisible } from "@/lib/pane-visibility";

export type Account = components["schemas"]["Account"];
export type AccountKind = components["schemas"]["AccountKind"];
export type AccountList = components["schemas"]["AccountList"];
/** Which CLI an account's credential is for. */
export type AccountProvider = components["schemas"]["AccountProvider"];
/** Which CLI a session belongs to, spelled the way the session routes spell it. */
export type SessionSource = components["schemas"]["Source"];
export type Quota = components["schemas"]["Quota"];
export type ClaudeQuota = NonNullable<Quota["claude"]>;
export type AccountQuota = components["schemas"]["AccountQuota"];
export type QuotaWindow = components["schemas"]["QuotaWindow"];
export type CodexQuota = NonNullable<Quota["codex"]>;
export type AgyQuota = NonNullable<Quota["agy"]>;
/** Whether a Codex reading is the app server's live answer or a log scrape. */
export type CodexQuotaSource = CodexQuota["source"];
/** Why an account has no live windows, as the quota probe reports it. */
export type AccountQuotaError = NonNullable<components["schemas"]["AccountQuota"]["error"]>;
/**
 * Where a Claude reading came from: a live session's rate-limit events, or the
 * `/usage` probe the server only falls back to once sessions have gone quiet.
 */
export type QuotaReadingSource = components["schemas"]["QuotaReadingSource"];
/** The machine's own login for one CLI: whether it can start a session, and its rests. */
export type LocalLogin = components["schemas"]["LocalLogin"];
/** The new session `continueOnAccount` made. */
export type ContinuedSession = components["schemas"]["ContinuedSession"];
/** Where a start that names no account runs, and why (`GET /api/accounts/start`). */
export type AccountStart = components["schemas"]["AccountStart"];
/** Why a start that names no account runs where it does. */
export type StartReason = components["schemas"]["StartReason"];

/** Shared query key so every mutation can invalidate a machine's one account list. */
export const accountsKey = (machine: MachineKey) => mq(machine, "accounts");

/** Shared query key for a machine's quota poll, which the composer and settings both read. */
export const quotaKey = (machine: MachineKey) => mq(machine, "quota");

import { useRefreshIfStartNamesUnlistedAccount } from "./watch-empty-accounts";
export { EMPTY_ACCOUNTS_POLL_MS, useWatchEmptyAccounts, withAddedAccount } from "./watch-empty-accounts";

/**
 * Stored accounts for both CLIs, plus the one each defaults to. Cached briefly:
 * the list changes only from the settings page, but several composers read it.
 */
export function useAccounts() {
  const machine = useMachine();
  const api = useApi();
  return useQuery({
    queryKey: accountsKey(machine),
    queryFn: async () => (await api.GET("/api/accounts")).data,
    staleTime: 30_000,
  });
}

/**
 * Where a start of this CLI that names no account runs, and why — the
 * server's own answer (`GET /api/accounts/start`, the rule a chat, a scheduled
 * task and a session started without `accountId` follow), so a page never
 * shows one login while the run goes to another.
 *
 * `model` is the one the start will send; the server reads nothing of it but
 * its family (a rest scoped to one family stands in the way of that family
 * only), so the family is what is asked and what keys the answer. No model is
 * a start that names none (the CLI's default). `chooseModel` is a start that
 * will send whichever model the answer names — a composer with nothing
 * stored, whose default is the head of the login's own list: then the server
 * chooses the login and the model together (the answer's `model`), because
 * asked apart they can chase each other.
 *
 * The key also carries what of the cached list the answer depends on, so a
 * mutation that writes the list into the cache asks again at once. The
 * previous answer stays (for the same CLI) while the next is asked, and
 * `ready` says whether the answer is the one for what is asked now — a start
 * that leaves the account to the server waits for it. Before any answer, and
 * on a server too old to give one, the list's own reading of the rule stands
 * in ([`startAccountFor`]).
 */
export function useStartAccount(
  provider: AccountProvider,
  model?: string | null,
  chooseModel = false,
  /** False for a start that runs on no account at all (an ACP agent): nothing is asked, and there is no start. */
  enabled = true,
): { start: AccountStart | null; serverStart: AccountStart | null; ready: boolean; notFound: boolean; confirm: () => Promise<boolean> } {
  const machine = useMachine();
  const api = useApi();
  const { data: list } = useAccounts();
  const serverVersion = useMachineServerVersion();
  const family = chooseModel || (provider !== "claude" && provider !== "agy") ? null : modelFamily(model, provider);
  const query = useQuery({
    enabled,
    queryKey: mq(machine, "accounts", "start", provider, chooseModel ? "choose" : family, startInputs(list, provider)),
    queryFn: async (): Promise<{ start: AccountStart } | { notFound: true }> => {
      const res = await api.GET("/api/accounts/start", {
        params: { query: { provider, ...(chooseModel ? { chooseModel: true } : family ? { model: family } : {}) } },
      });
      // A server too old to have the route: no answer, and the list's rule
      // is its rule. Anything else that fails is worth the query's retry.
      if (res.response.status === 404) return { notFound: true };
      if (!res.data) throw new ApiError(res.error);
      return { start: res.data };
    },
    // The previous answer while the next is asked — for the same CLI only: the
    // other CLI's account is never where this one starts.
    placeholderData: (previous, previousQuery) => (previousQuery?.queryKey[4] === provider ? previous : undefined),
  });
  const notFound = query.data !== undefined && "notFound" in query.data;
  const serverStart = enabled && query.data && "start" in query.data ? query.data.start : null;
  const localSupported = supportsLocalAccounts({ list, start: serverStart, startNotFound: notFound, serverVersion });
  const fallback = list
    ? localSupported
      ? startAccountFor(list, provider, family)
      : legacyStartAccountFor(list, provider, family)
    : null;
  const start = !enabled ? null : (serverStart ?? fallback);
  useRefreshIfStartNamesUnlistedAccount(
    Boolean(enabled && serverStart?.accountId && list && !list.accounts.some((account) => account.id === serverStart.accountId)),
  );
  // The answer at the moment of sending, not as it was asked: the list is cached
  // and readings are not in the key, so the rule may have moved on. `confirm`
  // asks again and says whether the answer shown still stands; when it does not,
  // the fresh one is in the cache and on screen at the next render, and the
  // caller sends on that.
  const latest = useRef(query);
  latest.current = query;
  const asking = useRef(enabled);
  asking.current = enabled;
  const confirm = useCallback(async () => {
    // Nothing was asked, so nothing can have moved.
    if (!asking.current) return true;
    const unwrap = (d: { start: AccountStart } | { notFound: true } | undefined) => (d && "start" in d ? d.start : null);
    const shown = JSON.stringify(unwrap(latest.current.data));
    const fresh = await latest.current.refetch();
    // Nothing to check against: the spawn places it by the same rule anyway.
    if (fresh.isError) return true;
    return JSON.stringify(unwrap(fresh.data)) === shown;
  }, []);
  return { start, serverStart, ready: query.isFetched && !query.isPlaceholderData, notFound, confirm };
}

/** At most this many re-asks of the start answer for one send… */
export const START_RECHECKS = 3;
/** …and at most this long held for it: then the start goes out with no account, and the server places it. */
export const START_RECHECK_MS = 8_000;

/** What a held start does now ([`useStartRecheck`]). */
export type StartVerdict = "send" | "unplaced" | "wait";

/**
 * The hold a start left to the server is under once it is pressed: it goes
 * out on the answer asked again at that moment ([`useStartAccount`]'s
 * `confirm`), and a different answer is shown first and asked once more.
 *
 * `check()` says what to do now: `"send"` — the answer on screen was just
 * asked again and stands; `"unplaced"` — it has been asked
 * [`START_RECHECKS`] times without settling, or the send has been held
 * [`START_RECHECK_MS`] (an answer that does not come): send it with no
 * account and let the server place it at the spawn; `"wait"` — an answer is
 * being asked, and the caller re-renders when it lands (or at the deadline).
 * A verdict other than `"wait"` ends the hold. `cancel()` drops it: the CLI
 * the start was for changed under it.
 */
export function useStartRecheck(start: { start: AccountStart | null; ready: boolean; confirm: () => Promise<boolean> }) {
  const confirmed = useRef<string | null>(null);
  const confirming = useRef(false);
  const asks = useRef(0);
  const since = useRef<number | null>(null);
  const deadline = useRef<ReturnType<typeof setTimeout> | null>(null);
  // A hold ended (or cancelled) while an answer was being asked is not woken by it.
  const hold = useRef(0);
  const [, wake] = useState(0);
  const cancel = useCallback(() => {
    hold.current++;
    confirmed.current = null;
    confirming.current = false;
    asks.current = 0;
    since.current = null;
    if (deadline.current) clearTimeout(deadline.current);
    deadline.current = null;
  }, []);
  useEffect(() => cancel, [cancel]);
  const check = (): StartVerdict => {
    if (since.current === null) {
      since.current = Date.now();
      deadline.current = setTimeout(() => wake((n) => n + 1), START_RECHECK_MS);
    }
    const shown = JSON.stringify(start.start);
    if (start.ready && confirmed.current === shown) {
      cancel();
      return "send";
    }
    if (Date.now() - since.current >= START_RECHECK_MS) {
      cancel();
      return "unplaced";
    }
    // An answer being asked is awaited — the last one allowed included.
    if (confirming.current) return "wait";
    if (asks.current >= START_RECHECKS) {
      cancel();
      return "unplaced";
    }
    if (start.ready) {
      confirming.current = true;
      asks.current++;
      const mine = hold.current;
      void start.confirm().then((same) => {
        if (mine !== hold.current) return;
        confirming.current = false;
        if (same) confirmed.current = shown;
        wake((n) => n + 1);
      });
    }
    return "wait";
  };
  return { check, cancel };
}

/** A start request with no account in it: the server's to place. */
export function withoutAccount<T extends { accountId?: string | null; accountFrom?: "start" }>(request: T): T {
  const rest = { ...request };
  delete rest.accountId;
  delete rest.accountFrom;
  return rest;
}

/** What of the list a start's answer depends on, as one string for a query key. */
function startInputs(list: AccountList | undefined, provider: AccountProvider): string {
  if (!list) return "";
  return JSON.stringify([
    defaultAccountIdFor(list, provider),
    accountsForProvider(list.accounts, provider).map((a) => [a.id, a.kind, a.rotation, (a.rest ?? []).map((r) => [r.scope, r.untilAt])]),
  ]);
}

/**
 * The provider an account belongs to.
 *
 * `provider` is always sent by a current server; the fallback is for the window
 * where a new web build talks to an older one, in which every stored account is
 * a Claude account and must not vanish out of the settings page.
 */
export function accountProvider(account: Pick<Account, "provider">): AccountProvider {
  return account.provider ?? "claude";
}

/** The accounts one CLI can run under, in the order the server lists them. */
export function accountsForProvider(accounts: readonly Account[], provider: AccountProvider): Account[] {
  return accounts.filter((account) => accountProvider(account) === provider);
}

/** The stored `kind === "local"` account for `provider`, if the user has added one. */
export function localAccountFor(accounts: readonly Account[], provider: AccountProvider): Account | null {
  return accounts.find((account) => accountProvider(account) === provider && account.kind === "local") ?? null;
}

/** Whether `provider` already has a stored `kind === "local"` account. */
export function hasLocalAccount(accounts: readonly Account[], provider: AccountProvider): boolean {
  return localAccountFor(accounts, provider) !== null;
}

/**
 * Whether a stored `kind === "local"` account is known to be signed out:
 * either an active `auth` rest (a turn was refused for its credential) or an
 * unhealed `not_logged_in` quota probe verdict.
 */
export function isLocalAccountSignedOut(
  account: Pick<Account, "kind" | "rest"> | null | undefined,
  quota?: Pick<AccountQuota, "error"> | null,
  now = Date.now(),
): boolean {
  if (!account || account.kind !== "local") return false;
  const authRest = (account.rest ?? []).some(
    (rest) => rest.class === "auth" && (rest.untilAt === null || Date.parse(rest.untilAt) > now),
  );
  return authRest || quota?.error === "not_logged_in";
}

/**
 * Which stored account a new session of this CLI starts under, or `null` for
 * the CLI's own local login.
 *
 * Each CLI keeps its own default, so a Claude default must never decide what a
 * Codex session runs under. A default that has since been deleted — or that
 * belongs to the other CLI — is no default: the list is the authority on which
 * ids still exist and what they are for.
 */
export function defaultAccountIdFor(
  list: AccountList | undefined,
  provider: AccountProvider,
): string | null {
  if (!list) return null;
  const id = PROVIDER_SPEC[provider].defaultId(list);
  if (!id) return null;
  return list.accounts.some((account) => account.id === id && accountProvider(account) === provider)
    ? id
    : null;
}

/**
 * The machine's own login for one CLI, or `null` from a server too old to say.
 *
 * The local login is the one a session with no account runs on — the user's own
 * `~/.claude` (or `~/.codex`) — and it can be signed out without anything here
 * having done it: an OAuth session that expired, a `/logout` in a terminal.
 */
export function localLoginOf(list: AccountList | undefined, provider: AccountProvider): LocalLogin | null {
  return PROVIDER_SPEC[provider].localLogin(list);
}

/**
 * Whether the local login is known not to work: a turn on it was refused for
 * its credential, or the usage probe found nobody signed in, and nothing has
 * worked on it since. `unknown` is not this — a login nobody has asked about
 * yet is offered as it always was.
 */
export function localLoginSignedOut(login: LocalLogin | null | undefined): boolean {
  return login?.state === "signed_out";
}

/** The local login's name in a picker, saying so when it is signed out. */
export function localLoginLabel(login: LocalLogin | null | undefined, t: (key: string) => string): string {
  return localLoginSignedOut(login) ? t("local login (not signed in)") : t("local login");
}

/** The family a model id or alias belongs to (`claude-opus-4-1`, `gemini-2.5-pro`), or `null`. */
export function modelFamily(model: string | null | undefined, provider?: AccountProvider): string | null {
  const lower = model?.toLowerCase();
  if (!lower) return null;
  if (provider === "agy") return agyModelFamily(lower);
  return CLAUDE_FAMILIES.find((family) => lower.includes(family)) ?? null;
}

/**
 * Whether one of an account's active rests stands in the way of a session of
 * `family`: a whole-account rest always, a family's own only for that family —
 * and, for a session whose family is unknown, any rest at all, since the model
 * it ends up on may be the resting one. The server's `rest_covers`.
 */
export function restingFor(account: Pick<Account, "rest">, family: string | null, now: number = Date.now()): boolean {
  return (account.rest ?? []).some(
    (rest) =>
      (rest.untilAt === null || Date.parse(rest.untilAt) > now) &&
      (rest.scope === "all" || family === null || rest.scope === family),
  );
}

/**
 * Where a start of this CLI that names no account runs, read off the list —
 * the server's `start_choice`, without what only the server knows (the quota
 * readings that rank the pool, a window about to run out). What a page shows
 * until the server's own answer ([`useStartAccount`]) is in:
 *
 * Local-login accounts (`kind === "local"`) live in the provider's account
 * list alongside every other account — there is no special local-first path:
 *
 * 1. Empty provider account list: `no_account` (`accountId: null`, `placed: false`).
 * 2. Configured default ([`defaultAccountIdFor`]): kept directly when the CLI
 *    does not rotate or the account is out of the pool or not resting;
 *    otherwise moved to another free account in the rotation pool (`rotated`).
 * 3. No default (automatic rotation): first free account in the rotation pool,
 *    else first account in the pool, else first non-resting account, else first
 *    account (`auto`).
 */
export function startAccountFor(
  list: AccountList,
  provider: AccountProvider,
  model?: string | null,
  now: number = Date.now(),
): AccountStart {
  const on = (accountId: string | null, reason: StartReason, placed = true): AccountStart => ({
    accountId,
    reason,
    model: null,
    placed,
  });
  const pool = accountsForProvider(list.accounts, provider);
  if (pool.length === 0) return on(null, "no_account", false);

  const family = provider === "claude" || provider === "agy" ? modelFamily(model, provider) : null;
  const rotates = PROVIDER_SPEC[provider].hasRotation;
  const configured = defaultAccountIdFor(list, provider);
  if (configured) {
    const def = pool.find((account) => account.id === configured);
    if (!def || !rotates || !def.rotation || !restingFor(def, family, now)) {
      return on(configured, "default");
    }
    const standIn = pool.find((account) => account.id !== configured && account.rotation && !restingFor(account, family, now));
    return standIn ? on(standIn.id, "rotated") : on(configured, "default");
  }

  const freePool = pool.find((account) => account.rotation && !restingFor(account, family, now));
  if (freePool) return on(freePool.id, "auto");
  const anyPool = pool.find((account) => account.rotation);
  if (anyPool) return on(anyPool.id, "auto");
  const freeAny = pool.find((account) => !restingFor(account, family, now));
  return on((freeAny ?? pool[0]!).id, "auto");
}

/**
 * Legacy (`<= v0.2.155`) start-account rule used before local logins were
 * flattened into regular `kind === "local"` accounts: configured default ->
 * chosen local login -> healthy local login -> rotation pool fallback ->
 * signed-out local login.
 */
export function legacyStartAccountFor(
  list: AccountList,
  provider: AccountProvider,
  model?: string | null,
  now: number = Date.now(),
): AccountStart {
  const on = (accountId: string | null, reason: StartReason): AccountStart => ({ accountId, reason, model: null, placed: true });
  const configured = defaultAccountIdFor(list, provider);
  if (configured) return on(configured, "default");
  const local = localLoginOf(list, provider);
  if (!local || !knowsStartRule(list, provider)) return on(null, "local");
  if (local.isDefault) return on(null, "local_chosen");
  if (!localLoginSignedOut(local)) return on(null, "local");
  const family = provider === "claude" || provider === "agy" ? modelFamily(model, provider) : null;
  const standIn = accountsForProvider(list.accounts, provider).find(
    (account) => account.rotation && !restingFor(account, family, now),
  );
  return standIn ? on(standIn.id, "fallback") : on(null, "local_signed_out");
}

/** Legacy `GET /api/accounts/start` reasons only emitted by servers `<= v0.2.155`. */
const LEGACY_START_REASONS = new Set<StartReason>(["local", "local_chosen", "fallback", "local_signed_out"]);
/** Flattened `GET /api/accounts/start` reasons only emitted by servers with `kind: "local"` support. */
const FLATTENED_START_REASONS = new Set<StartReason>(["auto", "no_account"]);
/** First release version that ships flattened `kind: "local"` accounts (`0.2.156`). */
const FIRST_LOCAL_ACCOUNTS_VERSION: readonly [number, number, number] = [0, 2, 156];

/**
 * Whether `serverVersion` is known to predate flattened `kind: "local"`
 * accounts (`<= v0.2.155`), or `null` when the version is absent, unparseable,
 * or a web preview mock (`+preview`).
 */
export function isLegacyServerVersion(serverVersion: string | null | undefined): boolean | null {
  const trimmed = serverVersion?.trim();
  if (!trimmed || /\+preview\b/i.test(trimmed)) return null;
  const match = /^v?(\d+)\.(\d+)\.(\d+)/.exec(trimmed);
  if (!match) return null;
  const parsed: readonly [number, number, number] = [Number(match[1]), Number(match[2]), Number(match[3])];
  for (let i = 0; i < 3; i++) {
    if (parsed[i]! !== FIRST_LOCAL_ACCOUNTS_VERSION[i]!) {
      return parsed[i]! < FIRST_LOCAL_ACCOUNTS_VERSION[i]!;
    }
  }
  return false;
}

export interface LocalAccountSupportInput {
  list?: AccountList;
  /** Single `GET /api/accounts/start` answer from the server (never a client-side fallback). */
  start?: AccountStart | null;
  /** Multiple `GET /api/accounts/start` answers (e.g. probed across claude, codex, and agy). */
  starts?: ReadonlyArray<AccountStart | null | undefined>;
  /** True when `GET /api/accounts/start` returned 404 (pre-start-rule server). */
  startNotFound?: boolean;
  /** Server version string from `/api/settings` or global feed (`settings.serverVersion`). */
  serverVersion?: string | null;
}

export type LocalAccountSupportVerdict = "flattened" | "legacy" | "unknown";

/**
 * Classifies whether the connected server supports flattened `kind: "local"`
 * accounts (`"flattened"`), predates it (`"legacy"`), or cannot be determined
 * yet (`"unknown"`).
 *
 * Protocol signals always take precedence over `serverVersion` so `main` /
 * nightly / PR builds still stamped `0.2.155+g<rev>` (and preview mocks) are
 * never misclassified as legacy, while released `<= v0.2.155` devices stay on
 * legacy rendering.
 */
export function classifyLocalAccountSupport({
  list,
  start,
  starts,
  startNotFound,
  serverVersion,
}: LocalAccountSupportInput): LocalAccountSupportVerdict {
  const allStarts: AccountStart[] = [];
  if (start) allStarts.push(start);
  if (starts) {
    for (const s of starts) if (s) allStarts.push(s);
  }

  // 1. Definite flattened-server protocol signals.
  if (list?.accounts.some((account) => account.kind === "local")) return "flattened";
  if (allStarts.some((s) => FLATTENED_START_REASONS.has(s.reason))) return "flattened";

  // 2. Definite legacy-server protocol signals.
  if (startNotFound) return "legacy";
  if (allStarts.some((s) => LEGACY_START_REASONS.has(s.reason))) return "legacy";
  if (list?.local) {
    for (const provider of CLI_PROVIDERS) {
      const login = localLoginOf(list, provider);
      if (login?.isDefault === true && defaultAccountIdFor(list, provider) === null) return "legacy";
    }
    if (list.local.claude && typeof list.local.claude.isDefault !== "boolean") return "legacy";
  }

  // 3. Version fallback when protocol signals are inconclusive (e.g. all three
  //    providers have pinned non-local defaults returning "default"/"rotated").
  const legacyVersion = isLegacyServerVersion(serverVersion);
  if (legacyVersion !== null) return legacyVersion ? "legacy" : "flattened";

  return "unknown";
}

/**
 * Whether the connected device's server supports flattened `kind: "local"`
 * accounts (defaults to `true` when inconclusive).
 */
export function supportsLocalAccounts(input: LocalAccountSupportInput): boolean {
  return classifyLocalAccountSupport(input) !== "legacy";
}

/** Latest known `serverVersion` for the active machine from the feed or cached `/api/settings`. */
function useMachineServerVersion(explicit?: string | null): string | null {
  const feedSettings = useFeedSettings();
  const queryClient = useQueryClient();
  const machine = useMachine();
  const cachedSettings = queryClient.getQueryData<{ serverVersion?: string }>(mq(machine, "settings"));
  return explicit ?? feedSettings?.serverVersion ?? cachedSettings?.serverVersion ?? null;
}

export interface UseLocalAccountSupportOptions {
  /** Active provider when the caller already owns `useStartAccount()` for it. */
  provider?: AccountProvider;
  /** Live server answer from `useStartAccount().serverStart` (never client fallback). */
  start?: AccountStart | null;
  /** True when the caller's `useStartAccount()` received 404. */
  startNotFound?: boolean;
  /** Whether the caller's own `useStartAccount()` has settled (when one is active). */
  startReady?: boolean;
  serverVersion?: string | null;
}

export interface LocalAccountSupportState {
  supported: boolean;
  ready: boolean;
}

/**
 * Reactive flattened-vs-legacy server detector shared across Settings, Add
 * modal, Stats, ComposerQuota, NewSession, ChatHome, and ScheduleSection.
 *
 * When `GET /api/accounts` (and any active `useStartAccount()`) does not prove
 * the server's capabilities, probes `GET /api/accounts/start` across providers
 * through React Query's shared cache so `0.2.155+g<rev>` dev/main builds are
 * accurately identified as flattened. Reports `ready: false` only before the
 * first settled verdict for this machine/build, keeping the last settled mode
 * across transient refetches (such as model switches) so the picker never
 * flashes.
 */
export function useLocalAccountSupport(options?: UseLocalAccountSupportOptions): LocalAccountSupportState {
  const machine = useMachine();
  const api = useApi();
  const { data: list, isPending: accountsPending } = useAccounts();
  const serverVersion = useMachineServerVersion(options?.serverVersion);

  const scope = `${machine}::${serverVersion ?? ""}`;
  const settledRef = useRef<{ scope: string; supported: boolean } | null>(null);
  if (settledRef.current && settledRef.current.scope !== scope) {
    settledRef.current = null;
  }

  const directProtocol = classifyLocalAccountSupport({
    list,
    start: options?.start,
    startNotFound: options?.startNotFound,
  });
  const callerOwnsStart = options?.startReady !== undefined;
  const shouldProbe =
    list !== undefined &&
    directProtocol === "unknown" &&
    (!callerOwnsStart || (options.startReady && isLegacyServerVersion(serverVersion) === true));

  const probes = useQueries({
    queries: CLI_PROVIDERS.map((provider) => ({
      enabled: shouldProbe && (!callerOwnsStart || provider !== options?.provider),
      staleTime: 30_000,
      queryKey: mq(machine, "accounts", "start-probe", provider, startInputs(list, provider)),
      queryFn: async (): Promise<{ start: AccountStart } | { notFound: true }> => {
        const res = await api.GET("/api/accounts/start", { params: { query: { provider } } });
        if (res.response.status === 404) return { notFound: true };
        if (!res.data) throw new ApiError(res.error);
        return { start: res.data };
      },
    })),
  });

  const probeStarts = probes.map((q) => (q.data && "start" in q.data ? q.data.start : null));
  const anyNotFound = Boolean(options?.startNotFound) || probes.some((q) => q.data !== undefined && "notFound" in q.data);

  const protocolVerdict = classifyLocalAccountSupport({
    list,
    start: options?.start,
    starts: probeStarts,
    startNotFound: anyNotFound,
  });
  if (protocolVerdict !== "unknown") {
    const supported = protocolVerdict === "flattened";
    settledRef.current = { scope, supported };
    return { supported, ready: true };
  }

  const callerPending = options?.startReady === false;
  const probesPending =
    shouldProbe && probes.some((q, i) => (!callerOwnsStart || CLI_PROVIDERS[i] !== options?.provider) && q.isPending);
  if (accountsPending || callerPending || probesPending) {
    if (settledRef.current) return { supported: settledRef.current.supported, ready: true };
    return { supported: true, ready: false };
  }

  const fullVerdict = classifyLocalAccountSupport({
    list,
    start: options?.start,
    starts: probeStarts,
    startNotFound: anyNotFound,
    serverVersion,
  });
  const supported = fullVerdict !== "legacy";
  settledRef.current = { scope, supported };
  return { supported, ready: true };
}

/** Boolean convenience wrapper around [`useLocalAccountSupport`]. */
export function useSupportsLocalAccounts(options?: UseLocalAccountSupportOptions): boolean {
  return useLocalAccountSupport(options).supported;
}

/**
 * Whether the device's server has the start rule at all — it tells a chosen
 * local login from no choice (`isDefault`). An older one starts an unnamed
 * session on the default, else the local login, and a chat there takes no
 * `accountId`.
 */
export function knowsStartRule(list: AccountList | undefined, provider: AccountProvider): boolean {
  return typeof localLoginOf(list, provider)?.isDefault === "boolean";
}

/**
 * Carry a claude session stuck on the local login onto a stored account: the
 * server copies the conversation into a new session bound to the account and
 * answers with it. The session it came from is left exactly as it was.
 */
export async function continueOnAccount(
  session: SessionRef & { source: SessionSource },
  accountId: string,
): Promise<ContinuedSession> {
  const res = await apiFor(session.machine).POST("/api/sessions/{source}/{id}/continue", {
    params: { path: { source: session.source, id: session.id } },
    body: { accountId },
  });
  if (res.error || !res.data) throw new ApiError(res.error);
  return res.data;
}

/** Short chip text for an account's credential kind. */
export function accountKindLabel(kind: AccountKind): string {
  if (kind === "env") return "env";
  if (kind === "native_login") return "login";
  if (kind === "local") return "local";
  return "OAuth";
}

/** The variable names an env account sets, for a row that lists them. */
export function accountEnvKeys(account: Pick<Account, "envKeys">): string[] {
  return account.envKeys ?? [];
}

/**
 * Whether an account row offers the auto-rotation toggle.
 *
 * Codex accounts never rotate in this phase, so they have nothing to toggle. A
 * Claude env account does get one — off by default, but a relay can still be a
 * deliberate fallback. An account with no `rotation` field is one from a server
 * too old to rotate at all, and a toggle there would change nothing.
 */
export function accountRotationToggleShown(account: Pick<Account, "provider" | "rotation">): boolean {
  return PROVIDER_SPEC[accountProvider(account)].hasRotation && typeof account.rotation === "boolean";
}

/** The auto-compact windows the server takes, in tokens: the range Claude Code itself accepts. */
export const AUTO_COMPACT_WINDOW_MIN = 100_000;
export const AUTO_COMPACT_WINDOW_MAX = 1_000_000;
/** The variable Claude Code reads the window from, which an env block may set itself. */
export const AUTO_COMPACT_WINDOW_ENV = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/** The variable an env block declares its model's real context window in, which caps the window. */
export const MAX_CONTEXT_TOKENS_ENV = "CLAUDE_CODE_MAX_CONTEXT_TOKENS";

/**
 * What a typed auto-compact window is: `null` for an empty box (no window of
 * the account's own: the CLI's default), a number of tokens, or why it is
 * neither. `500k`, `500000`, `500,000` and `0.5M` are all 500000 tokens; a
 * bare number is always tokens, never thousands.
 */
export type CompactWindowInput = { tokens: number | null } | { issue: "format" | "range" };

export function parseCompactWindow(text: string): CompactWindowInput {
  const typed = text.trim().replace(/[,_\s]/g, "");
  if (typed === "") return { tokens: null };
  const match = /^(\d+(?:\.\d+)?)([km])?$/i.exec(typed);
  if (!match) return { issue: "format" };
  const scale = match[2] === undefined ? 1 : match[2].toLowerCase() === "k" ? 1_000 : 1_000_000;
  const exact = Number(match[1]) * scale;
  const tokens = Math.round(exact);
  // A fraction of a token is a typo, not a window.
  if (Math.abs(exact - tokens) > 1e-6) return { issue: "format" };
  if (tokens < AUTO_COMPACT_WINDOW_MIN || tokens > AUTO_COMPACT_WINDOW_MAX) return { issue: "range" };
  return { tokens };
}

/** A window as the box shows it: `500k`, `1M`, or the plain number when it is neither. */
export function formatCompactWindow(tokens: number): string {
  if (tokens % 1_000_000 === 0) return `${tokens / 1_000_000}M`;
  if (tokens % 1_000 === 0) return `${tokens / 1_000}k`;
  return String(tokens);
}

/**
 * About where the CLI compacts with this window: the window, less the output
 * it keeps room for (the model's maximum output, never more than 20k; 20k
 * when it is not known here), less a 13k summary buffer. An estimate of the
 * CLI's own rule, which the CLI may change; what is sent is the window.
 */
export function compactTriggerAt(window: number, maxOutputTokens = 20_000): number {
  return window - Math.min(maxOutputTokens, 20_000) - 13_000;
}

/** The context window of a model without the long-context option, which the estimate also names. */
export const SMALL_CONTEXT_WINDOW = 200_000;

/** Whether an account's sessions can be given an auto-compact window at all: a Claude account's. */
export function compactWindowShown(account: Pick<Account, "provider">): boolean {
  return PROVIDER_SPEC[accountProvider(account)].hasAutoCompact;
}

/** Whether an env account's block sets the window itself, which then wins over the setting. */
export function compactWindowSetByBlock(account: Pick<Account, "envKeys">): boolean {
  return accountEnvKeys(account).includes(AUTO_COMPACT_WINDOW_ENV);
}

/** Whether an env account's block declares a context window, which caps the setting when smaller. */
export function compactWindowCappedByBlock(account: Pick<Account, "envKeys">): boolean {
  return accountEnvKeys(account).includes(MAX_CONTEXT_TOKENS_ENV);
}

/**
 * The list with one account replaced by the server's fresh copy of it, for a
 * mutation that answers with the account rather than the whole list. An id the
 * list does not hold leaves it as it was: the next fetch is the authority on
 * which accounts exist.
 */
export function withAccount(list: AccountList, account: Account): AccountList {
  if (!list.accounts.some((a) => a.id === account.id)) return list;
  return { ...list, accounts: list.accounts.map((a) => (a.id === account.id ? account : a)) };
}

/** Pin a session of either CLI to an account, or unbind it. */
export async function bindSessionAccount(
  session: SessionRef & { source: SessionSource },
  accountId: string | null,
): Promise<void> {
  const res = await apiFor(session.machine).PUT("/api/sessions/{source}/{id}/account", {
    params: { path: { source: session.source, id: session.id } },
    body: { accountId },
  });
  if (res.error) throw new ApiError(res.error);
}

/**
 * What an account's /usage login is worth right now.
 *
 * `usageEnabled` is the verified state of `claude auth login`: the server
 * stores false until a usage-verify succeeds. The quota probe then reports
 * `not_logged_in` when that login has since expired. Both mean "run the
 * wizard", but they read differently: `login_needed` was never set up,
 * `login_expired` was and stopped working. `probe_failed` is the probe itself
 * breaking (a CLI hiccup, a timeout); it is transient and must never be shown
 * as a missing login.
 */
export type AccountUsageState = "ready" | "login_needed" | "login_expired" | "unavailable" | "not_applicable";

export function accountUsageState(
  kind: AccountKind,
  usageEnabled: boolean,
  error: AccountQuotaError | undefined,
): AccountUsageState {
  // Only OAuth, native_login, and local logins have quota probes. A pasted env
  // block — Claude's or Codex's — never gets one, so it is not a login waiting
  // to be fixed.
  if (kind === "env") return "not_applicable";
  if (error === "probe_failed") return "unavailable";
  // A local-login account uses the device's own CLI login directly; there is
  // no separate `/usage` wizard to enable.
  if (kind === "local") return error === "not_logged_in" ? "login_expired" : "ready";
  if (!usageEnabled) return "login_needed";
  // Enabled once, and the probe now finds nobody logged in: the login expired.
  // The server still hands back the last good windows in this state, so the
  // caller can show them as old numbers instead of pretending there are none.
  return error === "not_logged_in" ? "login_expired" : "ready";
}

/**
 * Whether a quota window is still active at `now`: a window whose `resetsAt`
 * has already passed describes a finished interval and must never be rendered
 * or ranked as live headroom. Windows with no `resetsAt` stay active.
 */
export function isWindowActive(w: Pick<QuotaWindow, "resetsAt">, now = Date.now()): boolean {
  if (!w.resetsAt) return true;
  const at = Date.parse(w.resetsAt);
  return Number.isNaN(at) || at > now;
}

/** Only the reported windows whose reset instant has not yet passed. */
export function activeWindows(windows: readonly QuotaWindow[] | null | undefined, now = Date.now()): QuotaWindow[] {
  return (windows ?? []).filter((w) => isWindowActive(w, now));
}

/**
 * The active window closest to running out, which is the one a one-line summary
 * must show: an account with 80% of its week left but 4% of its five hours is
 * out of fuel right now. Past-reset windows are ignored; ties prefer a window
 * that carries a reset timestamp and otherwise keep the server's order.
 */
export function tightestWindow(windows: readonly QuotaWindow[], now = Date.now()): QuotaWindow | null {
  let tightest: QuotaWindow | null = null;
  for (const w of activeWindows(windows, now)) {
    if (
      !tightest ||
      w.remainingPercent < tightest.remainingPercent ||
      (w.remainingPercent === tightest.remainingPercent && !tightest.resetsAt && Boolean(w.resetsAt))
    ) {
      tightest = w;
    }
  }
  return tightest;
}

/**
 * How old a reading may be before it is worth saying so. The server re-probes
 * on its own budget, so a number older than this is a stale number, not a
 * current one, and the UI must not present it as live.
 */
export const QUOTA_STALE_MS = 10 * 60_000;

/**
 * How much a reading's age is worth saying, in three values rather than two.
 *
 * `unknown` is a percentage with no timestamp: not a fresh percentage, it is
 * one nobody can date, and drawing it exactly like a reading taken a second
 * ago is how a panel came to show a three-day-old Codex window as the current
 * one. Every place that prints a number prints this beside it.
 *
 * A never-probed *account* is a different thing and stays `unknown` here on
 * purpose: its row already says "warming up" through its usage state, and the
 * callers that have that state show it instead.
 */
export type QuotaAge = "fresh" | "stale" | "unknown";

export function quotaAge(updatedAt: string | null | undefined, now = Date.now()): QuotaAge {
  if (!updatedAt) return "unknown";
  const at = new Date(updatedAt).getTime();
  if (Number.isNaN(at)) return "unknown";
  return now - at >= QUOTA_STALE_MS ? "stale" : "fresh";
}

/**
 * The line an account's usage state earns beside its readings.
 *
 * Session readings from the account's 1-year OAuth token are primary, and the
 * `/usage` probe is an optional idle-time fallback. Windows are drawn whenever
 * there are any, in every usage state, and this line is a note about the
 * fallback alone:
 *
 * - `login_needed` behind a fresh reading becomes `none`: an active account
 *   does not need `/usage` login; once readings age, it becomes
 *   `login_needed_idle` (or `login_needed` with no windows yet);
 * - `login_expired` behind a fresh reading becomes `login_expired_idle`: shown
 *   faintly in Settings, and hidden on the composer card until readings age;
 * - `unavailable` behind a fresh reading becomes `none`: a transient probe
 *   failure behind numbers sessions keep current says nothing worth a line.
 *
 * An aged reading keeps the old lines — then the fallback was what should
 * have kept it current — and with no windows every state reads as before.
 * `not_applicable` never has a line.
 */
export type UsageNotice =
  | "none"
  | "unavailable"
  | "login_needed"
  | "login_needed_idle"
  | "login_expired"
  | "login_expired_idle";

export function usageNotice(
  usage: AccountUsageState,
  updatedAt: string | null | undefined,
  hasWindows: boolean,
  now = Date.now(),
): UsageNotice {
  const current = hasWindows && quotaAge(updatedAt, now) === "fresh";
  switch (usage) {
    case "ready":
    case "not_applicable":
      return "none";
    case "login_needed":
      return current ? "none" : hasWindows ? "login_needed_idle" : "login_needed";
    case "unavailable":
      return current ? "none" : "unavailable";
    case "login_expired":
      return current ? "login_expired_idle" : "login_expired";
  }
}

/**
 * Why a gauge's numbers deserve the toolbar's `~`, or `null` when they do not.
 *
 * A fresh reading draws no doubt, whatever the probe last said: the numbers are
 * current because sessions keep them so. Only once the reading has aged does a
 * failed probe or an expired /usage login explain *why* it aged, and it is
 * named ahead of the bare age because it is the more useful thing to know.
 */
export type QuotaDoubt = "login_expired" | "unavailable" | "stale" | "unknown";

export function quotaDoubt(
  usage: AccountUsageState,
  updatedAt: string | null | undefined,
  now = Date.now(),
): QuotaDoubt | null {
  const age = quotaAge(updatedAt, now);
  if (age === "fresh") return null;
  if (usage === "login_expired" || usage === "unavailable") return usage;
  return age;
}

/** Shared doubt state for the active quota reading (account, legacy codex, or legacy local). */
export function activeQuotaDoubt(
  reading: {
    active?: Pick<AccountQuota, "kind" | "usageEnabled" | "error" | "updatedAt"> | null;
    legacyCodex?: { updatedAt?: string | null } | null;
    legacyLocal?: { updatedAt?: string | null } | null;
  },
  now = Date.now(),
): QuotaDoubt | null {
  if (reading.legacyCodex) {
    const age = quotaAge(reading.legacyCodex.updatedAt, now);
    return age === "stale" || age === "unknown" ? age : null;
  }
  const usage = reading.active
    ? accountUsageState(reading.active.kind, reading.active.usageEnabled, reading.active.error)
    : "ready";
  return quotaDoubt(usage, reading.active ? reading.active.updatedAt : (reading.legacyLocal?.updatedAt ?? null), now);
}

/** An enabled account the server has not finished probing yet. */
function quotaIsWarmingUp(data: Quota | undefined): boolean {
  return (data?.accounts ?? []).some((a) => a.usageEnabled && a.updatedAt === null && !a.error);
}

/**
 * Rolling-window quota for both CLIs and every account. A cold server answers
 * with empty accounts and fills them in the background, so polling stays fast
 * until each enabled account has reported once.
 */
export function useQuota(options?: { enabled?: boolean }) {
  const machine = useMachine();
  const api = useApi();
  const visible = usePaneVisible();
  const enabled = options?.enabled ?? true;
  return useQuery({
    queryKey: quotaKey(machine),
    queryFn: async () => (await api.GET("/api/stats/quota")).data,
    enabled,
    staleTime: 60_000,
    refetchInterval: enabled && visible ? (query) => (quotaIsWarmingUp(query.state.data) ? 5_000 : 120_000) : false,
  });
}
