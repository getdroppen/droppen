/*
 * Settings › Agents & accounts (`?fixture=accounts`, `&provider=claude|codex|acp`,
 * legacy `&tab=claude|codex|acp`, `&agent=<id>`, `&acp=empty`, `&lang=en|zh-CN`,
 * `&theme=light|dark`, `&default=auto|local|account`, `&view=settings|session-header`):
 * the real unified AgentsSection (Claude Code, Codex, shared limit log, ACP,
 * and instant chat) against a device that answers with synthetic data only.
 *
 * Claude accounts (6):
 * 1. Platform Engineering Primary Production Workspace — OAuth, long name &
 *    email, usage enabled, in auto-rotation, no auto-compact window (default).
 * 2. Team Shared — OAuth, usage enabled, in auto-rotation, 500k auto-compact
 *    window, active weekly limit rest with clear action.
 * 3. Staging Relay Gateway — env block that sets
 *    `CLAUDE_CODE_AUTO_COMPACT_WINDOW` itself (greyed out), out of rotation.
 * 4. Long-Context Proxy — env block that declares
 *    `CLAUDE_CODE_MAX_CONTEXT_TOKENS` and an 800k window it caps, out of rotation.
 * 5. Spare Fallback Relay — env block that sets the variable itself over a
 *    saved 500k window (not in use, clearable), out of rotation.
 * 6. Personal Sandbox & Evaluations — OAuth, long email, usage not enabled,
 *    out of auto-rotation, no auto-compact window.
 *
 * Local Claude login is signed out, and the shared limit log holds three
 * synthetic entries (weekly, session, auth). Two synthetic Codex accounts and
 * three synthetic ACP agents (ready, command not found, unchecked) complete
 * the unified single page.
 *
 * 100% synthetic data.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { createRoot } from "react-dom/client";
import { useState } from "react";
import { AccountPicker } from "@/features/accounts/account-picker";
import {
  accountsForProvider,
  startAccountFor,
  useAccounts,
  type AccountList,
  type AccountProvider,
  type Quota,
} from "@/features/accounts/use-accounts";
import type { AcpAgentInfo } from "@/features/sessions/acp-agent";
import type { AcpAgentPreset } from "@/features/sessions/acp-agent-presets";
import { SessionAccountBadge } from "@/features/sessions/session-account-badge";
import { AgentsSection } from "@/features/settings/agents/agents-section";
import type { AcpCheck } from "@/features/settings/agents/agents-tabs";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { ICON_CONTEXT } from "@/lib/icon";
import { MachineProvider } from "@/lib/machines/context";
import { LOCAL } from "@/lib/machines/key";
import { openMachine, setShell } from "@/lib/machines/registry";
import { constantStore } from "@/lib/machines/store";
import type { Transport } from "@/lib/transport/types";

const CREATED = "2026-10-01T00:00:00Z";
const OBSERVED = "2026-10-19T05:11:15Z";
const RESUMES_WEEKLY = "2099-12-10T08:00:00Z";
const RESUMES_SESSION = "2099-12-06T20:00:00Z";
const minutesAgo = (n: number) => new Date(Date.now() - n * 60_000).toISOString();

const AUTH_REST = {
  scope: "all",
  class: "auth" as const,
  untilAt: null,
  reason: "Failed to authenticate: OAuth session expired and could not be refreshed. Run /login.",
  observedAt: OBSERVED,
  sessionId: "sess-local-auth",
  source: "claude:result",
};

const WEEKLY_REST = {
  scope: "all",
  class: "weekly" as const,
  untilAt: RESUMES_WEEKLY,
  reason: "You've hit your weekly limit · resets Dec 10, 8am (UTC)",
  observedAt: OBSERVED,
  sessionId: "sess-weekly-01",
  source: "claude:result",
};

const READY_CHECK: AcpCheck = {
  checkedAt: minutesAgo(2),
  state: "ready",
  resolvedPath: "/home/studio/.local/bin/bub",
  protocolVersion: 1,
  agentInfo: { name: "bub-acp-server", version: "0.1.0" },
  capabilities: { loadSession: true, image: true, audio: false, embeddedContext: true, mcpHttp: false, mcpSse: false },
};

const FAILED_CHECK: AcpCheck = {
  checkedAt: minutesAgo(5),
  state: "not_found",
  error: "lab-agent: no such executable\nPATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/home/studio/.cargo/bin",
};

const ACP_AGENTS: AcpAgentInfo[] = [
  { id: "bub", name: "Bub", command: "bub", args: ["acp"], envNames: ["OPENROUTER_API_KEY"], lastCheck: READY_CHECK, homepage: "https://bub.build/" },
  {
    id: "lab-agent",
    name: "Lab agent",
    command: "lab-agent",
    args: ["--acp", "--stdio"],
    envNames: ["LAB_API_TOKEN"],
    lastCheck: { checkedAt: FAILED_CHECK.checkedAt, state: FAILED_CHECK.state },
  },
  { id: "opencode", name: "OpenCode", command: "opencode", args: ["acp"], envNames: [] },
];

const ACP_PRESETS: AcpAgentPreset[] = [
  { id: "bub", name: "Bub", command: "bub", args: ["acp"], onPath: false, note: "Needs Bub's ACP server: bub install bub-acp-server@main" },
  { id: "opencode", name: "OpenCode", command: "opencode", args: ["acp"], onPath: true },
];

const account = (id: string, label: string, extra: Record<string, unknown> = {}) => ({
  id,
  label,
  kind: "oauth_token" as const,
  provider: "claude" as const,
  usageEnabled: false,
  rotation: true,
  rest: [],
  createdAt: CREATED,
  updatedAt: CREATED,
  ...extra,
});

const envBlock = (keys: string[]) => ({
  kind: "env" as const,
  rotation: false,
  envKeys: ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", ...keys],
});

function initialAccounts(defaultMode: string): AccountList {
  const defaultAccountId = defaultMode === "account" ? "a0000000-0000-4000-8000-000000000001" : null;
  const localIsDefault = defaultMode === "local";
  return {
    defaultAccountId,
    defaultCodexAccountId: null,
    local: {
      claude: { state: "signed_out", rest: [AUTH_REST], isDefault: localIsDefault },
      codex: { state: "signed_in", rest: [], isDefault: false },
    },
    accounts: [
      account("a0000000-0000-4000-8000-000000000001", "Platform Engineering Primary Production Workspace", {
        email: "alexandra.ellington-montgomery@platform-engineering.example.com",
        usageEnabled: true,
        rotation: true,
      }),
      account("a0000000-0000-4000-8000-000000000002", "Team Shared", {
        email: "team-ops@example.com",
        usageEnabled: true,
        rotation: true,
        autoCompactWindow: 500_000,
        rest: [WEEKLY_REST],
      }),
      account(
        "a0000000-0000-4000-8000-000000000003",
        "Staging Relay Gateway",
        envBlock(["CLAUDE_CODE_AUTO_COMPACT_WINDOW", "ANTHROPIC_DEFAULT_SONNET_MODEL"]),
      ),
      account("a0000000-0000-4000-8000-000000000004", "Long-Context Proxy", {
        ...envBlock(["CLAUDE_CODE_MAX_CONTEXT_TOKENS"]),
        autoCompactWindow: 800_000,
      }),
      account("a0000000-0000-4000-8000-000000000005", "Spare Fallback Relay", {
        ...envBlock(["CLAUDE_CODE_AUTO_COMPACT_WINDOW"]),
        autoCompactWindow: 500_000,
      }),
      account("a0000000-0000-4000-8000-000000000006", "Personal Sandbox & Evaluations", {
        email: "personal.sandbox-evaluations@research-lab.example.com",
        usageEnabled: false,
        rotation: false,
      }),
      account("c0000000-0000-4000-8000-000000000001", "Codex Primary Production Key — Batch Pipelines", {
        provider: "codex" as const,
        kind: "env" as const,
        rotation: false,
        envKeys: ["OPENAI_API_KEY", "OPENAI_BASE_URL"],
      }),
      account("c0000000-0000-4000-8000-000000000002", "Codex Staging Key", {
        provider: "codex" as const,
        kind: "env" as const,
        rotation: false,
        envKeys: ["CODEX_API_KEY"],
      }),
    ],
  } as AccountList;
}

const LIMIT_EVENTS = {
  events: [
    {
      id: 303,
      accountId: "a0000000-0000-4000-8000-000000000002",
      source: "claude:result",
      model: "claude-opus-4-1",
      scope: "all",
      class: "weekly" as const,
      untilAt: RESUMES_WEEKLY,
      observedAt: OBSERVED,
      sessionId: "sess-weekly-01",
      raw: "You've hit your weekly limit · resets Dec 10, 8am (UTC)",
    },
    {
      id: 302,
      accountId: "a0000000-0000-4000-8000-000000000001",
      source: "claude:result",
      model: "claude-sonnet-4-5",
      scope: "all",
      class: "session" as const,
      untilAt: RESUMES_SESSION,
      observedAt: "2026-10-19T02:40:00Z",
      sessionId: "sess-hourly-09",
      raw: "You've hit your 5-hour session limit · resets 8pm (UTC)",
    },
    {
      id: 301,
      accountId: null,
      source: "claude:result",
      model: null,
      scope: "all",
      class: "auth" as const,
      untilAt: null,
      observedAt: "2026-10-18T19:05:12Z",
      sessionId: "sess-local-auth",
      raw: "Failed to authenticate: OAuth session expired and could not be refreshed. Run /login.",
    },
  ],
};

const QUOTA: Quota = {
  accounts: [
    {
      id: "a0000000-0000-4000-8000-000000000001",
      label: "Platform Engineering Primary Production Workspace",
      kind: "oauth_token",
      email: "alexandra.ellington-montgomery@platform-engineering.example.com",
      usageEnabled: true,
      updatedAt: new Date().toISOString(),
      windows: [
        { label: "5h", windowMinutes: 300, usedPercent: 24, remainingPercent: 76, resetsAt: RESUMES_SESSION },
        { label: "weekly", windowMinutes: 10080, usedPercent: 38, remainingPercent: 62, resetsAt: RESUMES_WEEKLY },
      ],
    },
    {
      id: "a0000000-0000-4000-8000-000000000002",
      label: "Team Shared",
      kind: "oauth_token",
      email: "team-ops@example.com",
      usageEnabled: true,
      updatedAt: new Date().toISOString(),
      windows: [
        { label: "weekly", windowMinutes: 10080, usedPercent: 100, remainingPercent: 0, resetsAt: RESUMES_WEEKLY },
      ],
    },
  ],
  claude: null,
  codex: null,
};

function accountsDevice(state: AccountList, serverMode: string | null, acpMode: string | null): Transport {
  const acpAgents = acpMode === "empty" ? [] : ACP_AGENTS;
  const answers: Record<string, unknown> = {
    "/api/accounts/limit-events": LIMIT_EVENTS,
    "/api/stats/quota": QUOTA,
    "/api/acp/agents": { agents: acpAgents, presets: ACP_PRESETS },
    "/api/chat-provider": { baseUrl: "https://openrouter.ai/api/v1", hasKey: true, model: "openai/gpt-5.4" },
    "/api/settings": {
      claudeDir: "/home/studio/.claude",
      codexDir: "/home/studio/.codex",
      claudeManagedDir: "/home/studio/.local/share/remote-hand/instances/default/claude",
    },
    "/api/models": { models: [{ id: "fable", label: null, efforts: ["low", "high"], defaultEffort: "high" }], source: "cache" },
    "/api/composer-prefs": { defaults: {}, sessions: {} },
  };
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const path = url.pathname;
      if (path === "/api/accounts" && request.method === "GET") {
        return Response.json(state);
      }
      if (path === "/api/accounts/start" && request.method === "GET") {
        const provider = (url.searchParams.get("provider") as AccountProvider | null) ?? "claude";
        return Response.json(startAccountFor(state, provider));
      }
      if (path === "/api/accounts/default" && request.method === "PUT") {
        const body = (await request.json()) as { accountId: string | null; provider: AccountProvider; automatic?: boolean };
        if (body.provider === "codex") {
          state.defaultCodexAccountId = body.accountId;
          if (state.local?.codex) state.local.codex.isDefault = body.accountId === null && !body.automatic;
        } else {
          state.defaultAccountId = body.accountId;
          if (state.local?.claude) state.local.claude.isDefault = body.accountId === null && !body.automatic;
        }
        return Response.json(state);
      }
      if (request.method === "GET" && path === "/api/acp/agents/lab-agent/check") {
        return Response.json(FAILED_CHECK);
      }
      if (request.method === "DELETE" && path.startsWith("/api/accounts/") && path.endsWith("/rest")) {
        const id = path.slice("/api/accounts/".length, -"/rest".length);
        const scope = url.searchParams.get("scope");
        const index = state.accounts.findIndex((a) => a.id === id);
        if (index < 0) return Response.json({ error: "account not found" }, { status: 404 });
        const acc = state.accounts[index]!;
        state.accounts[index] = { ...acc, rest: (acc.rest ?? []).filter((r) => r.scope !== scope) };
        return Response.json(state);
      }
      if (request.method === "PATCH" && path.startsWith("/api/accounts/")) {
        const body = (await request.json()) as { autoCompactWindow?: number | null; rotation?: boolean; label?: string };
        const index = state.accounts.findIndex((a) => a.id === path.slice("/api/accounts/".length));
        if (index < 0) return Response.json({ error: "account not found" }, { status: 404 });
        if (serverMode === "hang" && "autoCompactWindow" in body) return new Promise(() => undefined);
        if (serverMode === "old" && "autoCompactWindow" in body) return Response.json(state.accounts[index]);
        const current = { ...(state.accounts[index] as Record<string, unknown>) };
        if ("autoCompactWindow" in body) {
          if (body.autoCompactWindow == null) delete current.autoCompactWindow;
          else current.autoCompactWindow = body.autoCompactWindow;
        }
        if (typeof body.rotation === "boolean") current.rotation = body.rotation;
        if (typeof body.label === "string") current.label = body.label;
        state.accounts[index] = current as (typeof state.accounts)[number];
        return Response.json(state.accounts[index]);
      }
      const answer = answers[path];
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path: string) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
}

function AccountPickerAudit() {
  const { data } = useAccounts();
  const claudeAccounts = accountsForProvider(data?.accounts ?? [], "claude");
  const [selected, setSelected] = useState<string | null>("a0000000-0000-4000-8000-000000000001");
  return (
    <div
      data-fixture-root=""
      data-account-picker-audit=""
      className="mx-auto flex min-h-[420px] w-full flex-col gap-3 bg-bg p-4"
      style={{ maxWidth: 640 }}
    >
      <div className="flex items-center gap-2 border border-border bg-bg px-3 py-2">
        <span className="font-mono text-2xs text-faint">new session · Claude Code</span>
        <AccountPicker
          accounts={claudeAccounts}
          value={selected}
          onSelect={setSelected}
          allowLocal
          provider="claude"
        />
      </div>
    </div>
  );
}

export async function mountAccounts(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const view = query.get("view") ?? "settings";
  const defaultMode = query.get("default") ?? "auto";
  const state = initialAccounts(defaultMode);
  setShell("local", LOCAL);
  openMachine(LOCAL, accountsDevice(state, query.get("server"), query.get("acp")), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const search = new URLSearchParams({ section: "accounts" });
  const providerParam = query.get("provider");
  const tabParam = query.get("tab");
  const agentParam = query.get("agent");
  if (providerParam) search.set("provider", providerParam);
  if (tabParam) search.set("tab", tabParam);
  if (agentParam) search.set("agent", agentParam);

  const rootRoute = createRootRoute({ component: () => <Outlet /> });
  const settingsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "settings",
    component: () =>
      view === "session-header" ? (
        <div
          data-fixture-root=""
          data-session-header-audit=""
          className="mx-auto flex w-full flex-col gap-3 bg-bg p-3"
          style={{ maxWidth: 1000 }}
        >
          <div
            data-session-header-row="bound"
            className="flex min-h-8 flex-wrap items-center gap-1.5 border border-border bg-bg px-3 py-1"
          >
            <span className="truncate text-xs font-medium text-fg">Refactor billing webhook retries</span>
            <SessionAccountBadge
              source="claude"
              id="sess-weekly-01"
              claudeRoot="managed"
              account={{ id: "a0000000-0000-4000-8000-000000000002", label: "Team Shared" }}
              scope="owned"
              model="claude-opus-4-1"
            />
          </div>
          <div
            data-session-header-row="local"
            className="flex min-h-8 flex-wrap items-center gap-1.5 border border-border bg-bg px-3 py-1"
          >
            <span className="truncate text-xs font-medium text-fg">Inspect local staging logs</span>
            <SessionAccountBadge
              source="claude"
              id="sess-local-auth"
              claudeRoot="local"
              account={undefined}
              scope="owned"
            />
          </div>
        </div>
      ) : view === "account-picker" ? (
        <AccountPickerAudit />
      ) : (
        <div data-fixture-root="" className="@container/settings flex h-full w-full flex-col bg-bg">
          <AgentsSection />
        </div>
      ),
  });

  const router = createRouter({
    routeTree: rootRoute.addChildren([settingsRoute]),
    history: createMemoryHistory({ initialEntries: [`/settings?${search.toString()}`] }),
  });
  await router.load();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  createRoot(document.getElementById("root")!).render(
    <QueryClientProvider client={queryClient}>
      <IconContext.Provider value={ICON_CONTEXT}>
        <MachineProvider machine={LOCAL}>
          <RouterProvider router={router} />
        </MachineProvider>
      </IconContext.Provider>
    </QueryClientProvider>,
  );
}
