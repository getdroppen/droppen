/*
 * Settings › Agents & accounts (`?fixture=accounts`, `&provider=claude|codex|acp`,
 * legacy `&tab=claude|codex|acp`, `&agent=<id>`, `&acp=empty`, `&lang=en|zh-CN`,
 * `&theme=light|dark`, `&default=auto|local|account`, `&view=settings|session-header`):
 * the real unified AgentsSection (Claude Code, Codex, shared limit log, ACP,
 * and instant chat) against the shared `web/fixtures/` mock server.
 *
 * 100% synthetic data.
 */
import "@/index.css";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { useState } from "react";
import { AccountPicker } from "@/features/accounts/account-picker";
import {
  accountsForProvider,
  useAccounts,
  type AccountList,
  type Quota,
} from "@/features/accounts/use-accounts";
import { SessionAccountBadge } from "@/features/sessions/session-account-badge";
import { AgentsSection } from "@/features/settings/agents/agents-section";
import { applyLanguage, type LanguagePref } from "@/i18n";
import type { Clock } from "../fixtures/datasets/common";
import { createAccount, createQuotaWindow } from "../fixtures/datasets/settings";
import { createAuditAcpData, mountMockMachine, renderAuditApp } from "./harness";

const OBSERVED = "2026-10-19T05:11:15Z";
const RESUMES_WEEKLY = "2099-12-10T08:00:00Z";
const RESUMES_SESSION = "2099-12-06T20:00:00Z";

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

const envBlock = (keys: string[]) => ({
  kind: "env" as const,
  rotation: false,
  envKeys: ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", ...keys],
});

function initialAccounts(defaultMode: string): AccountList {
  return {
    defaultAccountId:
      defaultMode === "account"
        ? "a0000000-0000-4000-8000-000000000001"
        : defaultMode === "local"
          ? "a0000000-0000-4000-8000-000000000000"
          : null,
    defaultCodexAccountId: null,
    defaultAgyAccountId: null,
    local: {
      claude: { state: "signed_in", rest: [], isDefault: defaultMode === "local" },
      codex: { state: "signed_in", rest: [], isDefault: false },
      agy: { state: "unknown", rest: [], isDefault: false },
    },
    accounts: [
      createAccount({
        id: "a0000000-0000-4000-8000-000000000000",
        label: "Local login",
        kind: "local",
        usageEnabled: true,
        rotation: true,
      }),
      createAccount({
        id: "a0000000-0000-4000-8000-000000000001",
        label: "Platform Engineering Primary Production Workspace",
        email: "alexandra.ellington-montgomery@platform-engineering.example.com",
        usageEnabled: true,
        rotation: true,
      }),
      createAccount({
        id: "a0000000-0000-4000-8000-000000000002",
        label: "Team Shared",
        email: "team-ops@example.com",
        usageEnabled: true,
        rotation: true,
        autoCompactWindow: 500_000,
        rest: [WEEKLY_REST],
      }),
      createAccount({
        id: "a0000000-0000-4000-8000-000000000003",
        label: "Staging Relay Gateway",
        ...envBlock(["CLAUDE_CODE_AUTO_COMPACT_WINDOW", "ANTHROPIC_DEFAULT_SONNET_MODEL"]),
      }),
      createAccount({
        id: "a0000000-0000-4000-8000-000000000004",
        label: "Long-Context Proxy",
        ...envBlock(["CLAUDE_CODE_MAX_CONTEXT_TOKENS"]),
        autoCompactWindow: 800_000,
      }),
      createAccount({
        id: "a0000000-0000-4000-8000-000000000005",
        label: "Spare Fallback Relay",
        ...envBlock(["CLAUDE_CODE_AUTO_COMPACT_WINDOW"]),
        autoCompactWindow: 500_000,
      }),
      createAccount({
        id: "a0000000-0000-4000-8000-000000000006",
        label: "Personal Sandbox & Evaluations",
        email: "personal.sandbox-evaluations@research-lab.example.com",
        usageEnabled: true,
        rotation: false,
      }),
      createAccount({
        id: "c0000000-0000-4000-8000-000000000000",
        label: "Codex Local",
        provider: "codex",
        kind: "local",
        usageEnabled: true,
        rotation: false,
      }),
      createAccount({
        id: "c0000000-0000-4000-8000-000000000001",
        label: "Codex Primary Production Key — Batch Pipelines",
        provider: "codex",
        kind: "env",
        rotation: false,
        envKeys: ["OPENAI_API_KEY", "OPENAI_BASE_URL"],
      }),
      createAccount({
        id: "c0000000-0000-4000-8000-000000000002",
        label: "Codex Staging Key",
        provider: "codex",
        kind: "env",
        rotation: false,
        envKeys: ["CODEX_API_KEY"],
      }),
      createAccount({
        id: "g0000000-0000-4000-8000-000000000001",
        label: "Antigravity Workspace",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        rotation: true,
      }),
    ],
  };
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

function createAuditQuota(clock: Clock): Quota {
  const updatedAt = clock.isoOffset(0);
  const resetFive = clock.minutesFromNow(190);
  const resetWeekly = clock.hoursFromNow(4 * 24 + 5);
  return {
    accounts: [
      {
        id: "a0000000-0000-4000-8000-000000000000",
        label: "Local login",
        provider: "claude",
        kind: "local",
        plan: "Max 20x",
        usageEnabled: true,
        updatedAt,
        windows: [
          createQuotaWindow("5h", 300, 18, resetFive),
          createQuotaWindow("weekly", 10080, 29, resetWeekly),
        ],
      },
      {
        id: "a0000000-0000-4000-8000-000000000001",
        label: "Platform Engineering Primary Production Workspace",
        kind: "oauth_token",
        email: "alexandra.ellington-montgomery@platform-engineering.example.com",
        usageEnabled: true,
        updatedAt,
        windows: [
          createQuotaWindow("5h", 300, 24, resetFive),
          createQuotaWindow("weekly", 10080, 38, resetWeekly),
        ],
      },
      {
        id: "a0000000-0000-4000-8000-000000000002",
        label: "Team Shared",
        kind: "oauth_token",
        email: "team-ops@example.com",
        usageEnabled: true,
        updatedAt,
        windows: [createQuotaWindow("weekly", 10080, 100, resetWeekly)],
      },
      {
        id: "a0000000-0000-4000-8000-000000000006",
        label: "Personal Sandbox & Evaluations",
        kind: "oauth_token",
        email: "personal.sandbox-evaluations@research-lab.example.com",
        usageEnabled: true,
        error: "not_logged_in",
        updatedAt: null,
        windows: [],
      },
      {
        id: "c0000000-0000-4000-8000-000000000000",
        label: "Codex Local",
        provider: "codex",
        kind: "local",
        plan: "pro",
        usageEnabled: true,
        updatedAt,
        windows: [
          createQuotaWindow("5h", 300, 15, resetFive),
          createQuotaWindow("weekly", 10080, 42, resetWeekly),
        ],
      },
      {
        id: "g0000000-0000-4000-8000-000000000001",
        label: "Antigravity Workspace",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        updatedAt,
        windows: [
          createQuotaWindow("5h (Claude & GPT)", 300, 0, null),
          createQuotaWindow("5h (Gemini)", 300, 48, resetFive),
          createQuotaWindow("weekly (Claude & GPT)", 10080, 0, null),
          createQuotaWindow("weekly (Gemini)", 10080, 51, resetWeekly),
        ],
      },
    ],
    claude: null,
    codex: null,
  };
}

function AccountPickerAudit({ defaultMode }: { defaultMode: string }) {
  const { data } = useAccounts();
  const claudeAccounts = accountsForProvider(data?.accounts ?? [], "claude");
  const [selected, setSelected] = useState<string | null>(null);
  const autoReason = defaultMode === "account" || defaultMode === "local" ? "default" : "auto";
  const autoAccount =
    defaultMode === "account"
      ? (claudeAccounts[1] ?? claudeAccounts[0] ?? null)
      : (claudeAccounts[0] ?? null);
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
          autoAccount={autoAccount}
          autoReason={autoReason}
          onSelect={setSelected}
          allowAuto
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
  const localState = query.get("local");
  const serverMode = query.get("server");
  const acpMode = query.get("acp");

  const server = mountMockMachine((state, clock) => {
    const acp = createAuditAcpData(clock, "/home/studio", false);
    state.accounts = initialAccounts(defaultMode);
    const quota = createAuditQuota(clock);
    if (view === "session-header" || localState === "signed-out") {
      state.accounts = {
        ...state.accounts,
        local: {
          ...state.accounts.local!,
          claude: { state: "signed_out", rest: [AUTH_REST], isDefault: false },
        },
        accounts: state.accounts.accounts.map((a) =>
          a.id === "a0000000-0000-4000-8000-000000000000" ? { ...a, rest: [AUTH_REST] } : a,
        ),
      };
      if (localState === "signed-out") {
        quota.accounts = quota.accounts.map((a) =>
          a.id === "a0000000-0000-4000-8000-000000000000"
            ? { ...a, error: "not_logged_in" as const, updatedAt: null, windows: [] }
            : a,
        );
      }
    }
    state.accountLimitEvents = LIMIT_EVENTS;
    state.quota = quota;
    state.acpAgents = { agents: acpMode === "empty" ? [] : acp.agents, presets: acp.presets };
    state.acpCheckDetails = acp.checkDetails;
    const mcpMode = query.get("mcp");
    if (mcpMode === "empty") {
      state.mcpServers = { servers: [] };
      state.mcpCheckDetails = new Map();
    } else {
      const checkedAt = clock.minutesAgo(3);
      const readyCheck = {
        checkedAt,
        state: "ready" as const,
        protocolVersion: "2025-03-26",
        serverName: "example-docs-mcp",
        serverVersion: "1.2.0",
        toolCount: 4,
        toolNames: ["search_docs", "read_page", "list_sections", "get_changelog"],
      };
      const authErrorCheck = {
        checkedAt,
        state: "auth_error" as const,
        error: "HTTP 401 Unauthorized: bearer token expired or revoked",
      };
      state.mcpServers = {
        servers: [
          {
            id: "example-docs",
            name: "Example Docs",
            enabled: true,
            transport: "http",
            url: "https://mcp.example.com/v1/mcp?tenant=[redacted]",
            headerNames: ["Authorization", "X-Workspace-Id"],
            envNames: [],
            agents: [],
            timeoutSecs: 45,
            lastCheck: readyCheck,
            createdAt: clock.isoOffset(-7 * 86_400_000),
            updatedAt: clock.isoOffset(-3_600_000),
          },
          {
            id: "local-repo-tools",
            name: "Local Repo Tools",
            enabled: true,
            transport: "stdio",
            command: "npx",
            args: ["-y", "@example/mcp-repo-tools", "--readonly"],
            argsCount: 3,
            headerNames: [],
            envNames: ["REPO_API_TOKEN"],
            agents: ["agy", "bub"],
            lastCheck: authErrorCheck,
            createdAt: clock.isoOffset(-5 * 86_400_000),
            updatedAt: clock.isoOffset(-1_800_000),
          },
        ],
      };
      state.mcpCheckDetails = new Map([
        ["example-docs", readyCheck],
        ["local-repo-tools", authErrorCheck],
      ]);
    }
    state.mcpImportCandidates = {
      sources: [
        { source: "local", status: "ok", serverCount: 3 },
        { source: "managed", status: "ok", serverCount: 1 },
      ],
      candidates: [
        {
          source: "local",
          rawName: "acme-knowledge",
          suggestedId: "acme-knowledge",
          suggestedEnabled: true,
          transport: "http",
          url: "https://mcp.acme.example/v1/mcp?workspace=[redacted]",
          headerNames: ["Authorization", "X-Org-Id"],
          envNames: [],
          alreadyExists: false,
          duplicateInOtherSource: false,
          warnings: [],
        },
        {
          source: "local",
          rawName: "synthetic-sqlite",
          suggestedId: "synthetic-sqlite",
          suggestedEnabled: true,
          transport: "stdio",
          command: "npx",
          argsCount: 2,
          headerNames: [],
          envNames: ["SQLITE_MODE"],
          alreadyExists: false,
          duplicateInOtherSource: false,
          warnings: ["stdio_exec"],
        },
        {
          source: "local",
          rawName: "example-docs",
          suggestedId: "example-docs",
          suggestedEnabled: true,
          transport: "http",
          url: "https://mcp.example.com/v1/mcp?tenant=[redacted]",
          headerNames: ["Authorization"],
          envNames: [],
          alreadyExists: mcpMode !== "empty",
          duplicateInOtherSource: false,
          warnings: [],
        },
        {
          source: "managed",
          rawName: "legacy-sse-bridge",
          suggestedId: "legacy-sse-bridge",
          suggestedEnabled: true,
          headerNames: [],
          envNames: [],
          alreadyExists: false,
          duplicateInOtherSource: false,
          warnings: [],
          unsupportedReason: "unsupported_transport",
        },
      ],
    };
    state.chatProvider = { baseUrl: "https://openrouter.ai/api/v1", hasKey: true, model: "openai/gpt-5.4" };
    state.settings = {
      ...state.settings,
      claudeDir: "/home/studio/.claude",
      codexDir: "/home/studio/.codex",
      claudeManagedDir: "/home/studio/.local/share/remote-hand/instances/default/claude",
    };
    state.modelsBySource = {
      ...state.modelsBySource,
      claude: { models: [{ id: "fable", label: null, efforts: ["low", "high"], defaultEffort: "high" }], source: "cache" },
    };
    state.composerPrefs = { defaults: {}, sessions: {} };
  }, { holdSockets: true });

  if (serverMode === "hang" || serverMode === "old") {
    server.setErrorInterceptor(async (request, url) => {
      if (request.method.toUpperCase() !== "PATCH" || !url.pathname.startsWith("/api/accounts/")) return null;
      const body = (await request.clone().json()) as { autoCompactWindow?: number | null };
      if (!("autoCompactWindow" in body)) return null;
      if (serverMode === "hang") return new Promise(() => undefined);
      const id = url.pathname.slice("/api/accounts/".length);
      const existing = server.state.accounts.accounts.find((a) => a.id === id);
      return existing ? Response.json(existing) : null;
    });
  }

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
        <AccountPickerAudit defaultMode={defaultMode} />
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
  renderAuditApp(<RouterProvider router={router} />, { icons: true });
}
