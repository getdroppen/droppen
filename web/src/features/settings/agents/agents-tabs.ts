/*
 * Settings › Agents & accounts: provider sections, deep-link targeting, and
 * what each provider's section header says about what needs attention. Plain
 * functions, so the rules are tested without a page.
 */
import type { components } from "@/api/schema";
import { activeRests } from "@/features/accounts/account-rest";
import {
  accountsForProvider,
  accountUsageState,
  activeWindows,
  hasLocalAccount,
  localLoginOf,
  localLoginSignedOut,
  usageNotice,
  type AccountList,
  type AccountProvider,
  type Quota,
} from "@/features/accounts/use-accounts";
import type { AcpAgentInfo } from "@/features/sessions/acp-agent";

export type AcpCheck = components["schemas"]["AcpCheck"];

/** The page's provider sections, in order: the three CLIs, ACP agents, and instant-chat API. */
export const AGENTS_PROVIDERS = ["claude", "codex", "agy", "acp", "chat"] as const;
export type AgentsProvider = (typeof AGENTS_PROVIDERS)[number];

export function isAgentsProvider(value: unknown): value is AgentsProvider {
  return AGENTS_PROVIDERS.includes(value as AgentsProvider);
}

/** What each session provider is called: the provider's own name, never translated. */
export const TAB_NAME: Record<Exclude<AgentsProvider, "chat">, string> = {
  claude: "Claude Code",
  codex: "Codex",
  agy: "Antigravity",
  acp: "ACP",
};

/**
 * Which provider section the address asks to scroll and focus, if any.
 * Accepts the current `provider` param (`claude`, `codex`, `agy`, `acp`, `chat`),
 * the legacy `tab` param (`claude`, `codex`, `agy`, `acp`), or an `agent` id (which always
 * lives under ACP). Returns `null` when the address names none so opening the
 * page naturally stays at the top.
 */
export function targetProvider(search: { provider?: unknown; tab?: unknown; agent?: unknown }): AgentsProvider | null {
  if (isAgentsProvider(search.provider)) return search.provider;
  if (search.tab === "claude" || search.tab === "codex" || search.tab === "agy" || search.tab === "acp") return search.tab;
  if (typeof search.agent === "string" && search.agent.length > 0) return "acp";
  return null;
}

/** The page's deep link to a provider section, and optionally to one ACP agent's details. */
export function agentsSearch(
  provider: AgentsProvider,
  agent?: string | null,
): { section: "accounts"; provider: AgentsProvider; agent?: string } {
  return { section: "accounts", provider, ...(agent ? { agent } : {}) };
}

/** Deep link that opens Settings › Agents & accounts directly on the provider's `env` add form. */
export function addEnvSearch(
  provider: "claude" | "codex",
): { section: "accounts"; provider: "claude" | "codex"; add: "claude-env" | "codex-env" } {
  return {
    section: "accounts",
    provider,
    add: provider === "codex" ? "codex-env" : "claude-env",
  };
}

/** What a provider header says: how many things need the person, and how many cannot run. */
export interface TabSignal {
  /** Amber: a signed-out local login, a usage login that expired behind old numbers. */
  warn: number;
  /** Red: a credential the provider refused, an ACP agent whose last check failed. */
  danger: number;
}

export const NO_SIGNAL: TabSignal = { warn: 0, danger: 0 };

/** Combine status signals across providers for the page-level summary header. */
export function combineSignals(...signals: readonly TabSignal[]): TabSignal {
  let warn = 0;
  let danger = 0;
  for (const s of signals) {
    warn += s.warn;
    danger += s.danger;
  }
  return { warn, danger };
}

/**
 * A CLI section's signal. Not counted: a limit rest (it ends by itself), usage
 * that was never enabled, an expiry that only affects the idle-time fallback,
 * and numbers that are only old.
 */
export function accountsSignal(
  list: AccountList | undefined,
  quota: Quota | undefined,
  provider: AccountProvider,
  now = Date.now(),
  legacy = false,
): TabSignal {
  if (!list) return NO_SIGNAL;
  let warn = 0;
  let danger = 0;
  if (legacy && !hasLocalAccount(list.accounts, provider) && localLoginSignedOut(localLoginOf(list, provider))) {
    warn++;
  }
  for (const account of accountsForProvider(list.accounts, provider)) {
    if (activeRests(account, now).some((rest) => rest.class === "auth")) {
      danger++;
      continue;
    }
    const q = quota?.accounts.find((a) => a.id === account.id);
    const usage = accountUsageState(account.kind, account.usageEnabled, q?.error);
    if (usageNotice(usage, q?.updatedAt, activeWindows(q?.windows, now).length > 0, now) === "login_expired") warn++;
  }
  return { warn, danger };
}

/** The ACP section's signal: every agent whose last check found it cannot start. */
export function acpSignal(agents: readonly AcpAgentInfo[] | undefined): TabSignal {
  return { warn: 0, danger: (agents ?? []).filter((agent) => checkFailed(agent.lastCheck)).length };
}

/** Whether a check found the agent cannot start. */
export function checkFailed(check: AcpCheck | null | undefined): boolean {
  return !!check && check.state !== "ready";
}

/** What an agent's card and the picker say about it: its last check, or one under way. */
export type AcpStatus = { kind: "unchecked" } | { kind: "checking" } | { kind: "ready" | "not_found" | "failed"; check: AcpCheck };

export function acpStatus(check: AcpCheck | null | undefined, checking = false): AcpStatus {
  if (checking) return { kind: "checking" };
  if (!check) return { kind: "unchecked" };
  return { kind: check.state, check };
}

/** How long ago `iso` was, as the words a check's time is said in. */
export function agoKey(iso: string, now = Date.now()): { key: string; n?: number } {
  const minutes = Math.floor((now - new Date(iso).getTime()) / 60_000);
  if (!(minutes >= 1)) return { key: "just now" };
  if (minutes < 60) return { key: "{{n}} min ago", n: minutes };
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return { key: "{{n}} h ago", n: hours };
  return { key: "{{n}} d ago", n: Math.floor(hours / 24) };
}
