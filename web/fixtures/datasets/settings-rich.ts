/**
 * Rich synthetic datasets for Settings (all 6 sections), Accounts & Quota
 * matrices, ACP agents, Instant Chat SSE, split Screens, Terminals, Files,
 * Usage Stats (7/30/90d), and local alerts (VersionBanner + CLI tool alerts).
 */
import type { components } from "@/api/schema";
import type { PaneNode } from "@/app/pane-tree";
import { createClock, SYNTHETIC_HOST, SYNTHETIC_PROJECTS, SYNTHETIC_USER, type Clock } from "./common";
import { SYNTHETIC_CHART_PNG_PATH } from "./sessions-rich";
import { createSyntheticFs, createTerminals, createToolsReport, type SyntheticFs } from "./settings";

type AccountList = components["schemas"]["AccountList"];
type AccountLimitEventList = components["schemas"]["AccountLimitEventList"];
type AcpAgentList = components["schemas"]["AcpAgentList"];
type AcpCheck = components["schemas"]["AcpCheck"];
type ApiChat = components["schemas"]["ApiChat"];
type AuthSessionList = components["schemas"]["AuthSessionList"];
type ChatList = components["schemas"]["ChatList"];
type ChatProviderInfo = components["schemas"]["ChatProviderInfo"];
type CloudStatus = components["schemas"]["CloudStatus"];
type NotifyConfigInfo = components["schemas"]["NotifyConfigInfo"];
type PluginList = components["schemas"]["PluginList"];
type Quota = components["schemas"]["Quota"];
type ScreenList = components["schemas"]["ScreenList"];
type TerminalList = components["schemas"]["TerminalList"];
type ToolsReport = components["schemas"]["ToolsReport"];
type UsageStats = components["schemas"]["UsageStats"];

/**
 * Full accounts matrix showcasing all 5 Claude `autoCompactWindow` visual
 * states (default, set, capped, env-override greyed, stale-saved with clear)
 * plus a Codex env account.
 */
export function createFullAccounts(clock: Clock = createClock()): AccountList {
  return {
    accounts: [
      {
        id: "acct-claude-work",
        label: "Work Pro",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.primaryEmail,
        rotation: true,
        usageEnabled: true,
        autoCompactWindow: 500_000,
        rest: [],
        createdAt: clock.daysAgo(45),
        updatedAt: clock.hoursAgo(2),
      },
      {
        id: "acct-claude-default",
        label: "Personal Pro",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.backupEmail,
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(30),
        updatedAt: clock.hoursAgo(4),
      },
      {
        id: "acct-claude-team",
        label: "Team Gateway",
        provider: "claude",
        kind: "env",
        envKeys: ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"],
        rotation: true,
        usageEnabled: false,
        rest: [],
        createdAt: clock.daysAgo(25),
        updatedAt: clock.daysAgo(1),
      },
      {
        id: "acct-claude-capped",
        label: "Capped Gateway",
        provider: "claude",
        kind: "env",
        envKeys: ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"],
        rotation: true,
        usageEnabled: false,
        autoCompactWindow: 500_000,
        rest: [],
        createdAt: clock.daysAgo(21),
        updatedAt: clock.daysAgo(1),
      },
      {
        id: "acct-claude-env-override",
        label: "Env Compact",
        provider: "claude",
        kind: "env",
        envKeys: ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"],
        rotation: false,
        usageEnabled: false,
        rest: [],
        createdAt: clock.daysAgo(14),
        updatedAt: clock.daysAgo(2),
      },
      {
        id: "acct-claude-stale-saved",
        label: "Stale Compact",
        provider: "claude",
        kind: "env",
        envKeys: ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"],
        rotation: false,
        usageEnabled: false,
        autoCompactWindow: 300_000,
        rest: [],
        createdAt: clock.daysAgo(12),
        updatedAt: clock.daysAgo(3),
      },
      {
        id: "acct-codex-main",
        label: "Codex Workspace",
        provider: "codex",
        kind: "env",
        envKeys: ["OPENAI_BASE_URL", "OPENAI_API_KEY"],
        rotation: true,
        usageEnabled: false,
        rest: [],
        createdAt: clock.daysAgo(20),
        updatedAt: clock.daysAgo(2),
      },
      {
        id: "acct-agy-work",
        label: "Antigravity Work",
        provider: "agy",
        kind: "native_login",
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(14),
        updatedAt: clock.hoursAgo(1),
      },
      {
        id: "acct-agy-backup",
        label: "Antigravity Spare",
        provider: "agy",
        kind: "native_login",
        rotation: true,
        usageEnabled: true,
        rest: [
          {
            class: "session",
            scope: "gemini",
            untilAt: clock.hoursFromNow(2),
            reason: "5h Gemini quota exhausted (auto-rotated to Antigravity Work)",
            sessionId: "sess-agy-refactor",
            source: "agy",
            observedAt: clock.minutesAgo(25),
          },
        ],
        createdAt: clock.daysAgo(9),
        updatedAt: clock.minutesAgo(25),
      },
    ],
    defaultAccountId: "acct-claude-work",
    defaultCodexAccountId: "acct-codex-main",
    defaultAgyAccountId: "acct-agy-work",
    local: {
      claude: { state: "signed_in", rest: [], isDefault: false },
      codex: { state: "signed_in", rest: [], isDefault: false },
      agy: { state: "signed_in", rest: [], isDefault: false },
    },
  };
}

export function createAccountEnvBlocks(): Map<string, string> {
  return new Map<string, string>([
    [
      "acct-claude-team",
      "ANTHROPIC_BASE_URL=https://gateway.example.test/v1\nANTHROPIC_AUTH_TOKEN=preview-placeholder-team",
    ],
    [
      "acct-claude-capped",
      "ANTHROPIC_BASE_URL=https://gateway.example.test/v1\nANTHROPIC_AUTH_TOKEN=preview-placeholder-capped\nCLAUDE_CODE_MAX_CONTEXT_TOKENS=200000",
    ],
    [
      "acct-claude-env-override",
      "ANTHROPIC_BASE_URL=https://gateway.example.test/v1\nANTHROPIC_AUTH_TOKEN=preview-placeholder-env\nCLAUDE_CODE_AUTO_COMPACT_WINDOW=400000",
    ],
    [
      "acct-claude-stale-saved",
      "ANTHROPIC_BASE_URL=https://gateway.example.test/v1\nANTHROPIC_AUTH_TOKEN=preview-placeholder-stale\nCLAUDE_CODE_AUTO_COMPACT_WINDOW=350000",
    ],
    [
      "acct-codex-main",
      "OPENAI_BASE_URL=https://codex.example.test/v1\nOPENAI_API_KEY=preview-placeholder-codex",
    ],
  ]);
}

export function createFullQuota(clock: Clock = createClock()): Quota {
  return {
    claude: {
      plan: "Pro",
      tier: "default",
      source: "session",
      updatedAt: clock.minutesAgo(4),
      windows: [
        { label: "5-hour", usedPercent: 28, remainingPercent: 72, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
        { label: "Weekly", usedPercent: 41, remainingPercent: 59, resetsAt: clock.hoursFromNow(72), windowMinutes: 10_080 },
      ],
    },
    codex: {
      blocked: false,
      plan: "Plus",
      source: "session_log",
      updatedAt: clock.minutesAgo(9),
      windows: [
        { label: "5-hour", usedPercent: 18, remainingPercent: 82, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        { label: "Weekly", usedPercent: 22, remainingPercent: 78, resetsAt: clock.hoursFromNow(96), windowMinutes: 10_080 },
      ],
    },
    agy: {
      source: "probe",
      updatedAt: clock.minutesAgo(4),
      windows: [
        { label: "5h (Gemini)", usedPercent: 22, remainingPercent: 78, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        { label: "weekly (Gemini)", usedPercent: 36, remainingPercent: 64, resetsAt: clock.hoursFromNow(96), windowMinutes: 10_080 },
        { label: "5h (Claude & GPT)", usedPercent: 14, remainingPercent: 86, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        { label: "weekly (Claude & GPT)", usedPercent: 20, remainingPercent: 80, resetsAt: clock.hoursFromNow(96), windowMinutes: 10_080 },
      ],
    },
    accounts: [
      {
        id: "acct-claude-work",
        label: "Work Pro",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.primaryEmail,
        usageEnabled: true,
        source: "session",
        updatedAt: clock.minutesAgo(3),
        windows: [
          { label: "5-hour", usedPercent: 34, remainingPercent: 66, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
          { label: "Weekly", usedPercent: 46, remainingPercent: 54, resetsAt: clock.hoursFromNow(80), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-claude-default",
        label: "Personal Pro",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.backupEmail,
        usageEnabled: true,
        source: "probe",
        updatedAt: clock.minutesAgo(6),
        windows: [
          { label: "5-hour", usedPercent: 12, remainingPercent: 88, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
          { label: "Weekly", usedPercent: 19, remainingPercent: 81, resetsAt: clock.hoursFromNow(120), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-claude-capped",
        label: "Capped Gateway",
        provider: "claude",
        kind: "env",
        usageEnabled: false,
        updatedAt: null,
        windows: [],
      },
      {
        id: "acct-claude-env-override",
        label: "Env Compact",
        provider: "claude",
        kind: "env",
        usageEnabled: false,
        updatedAt: null,
        windows: [],
      },
      {
        id: "acct-claude-stale-saved",
        label: "Stale Compact",
        provider: "claude",
        kind: "env",
        usageEnabled: false,
        updatedAt: null,
        windows: [],
      },
      {
        id: "acct-agy-work",
        label: "Antigravity Work",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        source: "probe",
        updatedAt: clock.minutesAgo(3),
        windows: [
          { label: "5h (Gemini)", usedPercent: 25, remainingPercent: 75, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
          { label: "weekly (Gemini)", usedPercent: 38, remainingPercent: 62, resetsAt: clock.hoursFromNow(104), windowMinutes: 10_080 },
          { label: "5h (Claude & GPT)", usedPercent: 42, remainingPercent: 58, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
          { label: "weekly (Claude & GPT)", usedPercent: 31, remainingPercent: 69, resetsAt: clock.hoursFromNow(104), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-agy-backup",
        label: "Antigravity Spare",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        source: "probe",
        updatedAt: clock.minutesAgo(25),
        windows: [
          { label: "5h (Gemini)", usedPercent: 100, remainingPercent: 0, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
          { label: "weekly (Gemini)", usedPercent: 52, remainingPercent: 48, resetsAt: clock.hoursFromNow(90), windowMinutes: 10_080 },
          { label: "5h (Claude & GPT)", usedPercent: 18, remainingPercent: 82, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
          { label: "weekly (Claude & GPT)", usedPercent: 22, remainingPercent: 78, resetsAt: clock.hoursFromNow(90), windowMinutes: 10_080 },
        ],
      },
    ],
  };
}

export function createFullAccountLimitEvents(clock: Clock = createClock()): AccountLimitEventList {
  return {
    events: [
      {
        id: 104,
        accountId: "acct-agy-backup",
        source: "agy",
        model: "gemini-2.5-pro",
        class: "session",
        scope: "gemini",
        sessionId: "sess-agy-refactor",
        observedAt: clock.minutesAgo(25),
        untilAt: clock.hoursFromNow(2),
        raw: "5-hour Gemini quota exhausted · rotated to Antigravity Work",
      },
      {
        id: 103,
        accountId: "acct-claude-work",
        source: "claude",
        model: "claude-opus-4-6",
        class: "session",
        scope: "all",
        sessionId: "sess-approvals-live",
        observedAt: clock.minutesAgo(18),
        untilAt: clock.hoursFromNow(2),
        raw: "5-hour usage limit reached · resets in 2h (rotated to Team Gateway)",
      },
      {
        id: 102,
        accountId: "acct-claude-default",
        source: "claude",
        model: "claude-sonnet-4-6",
        class: "weekly",
        scope: "sonnet",
        sessionId: "sess-checkout-retry",
        observedAt: clock.hoursAgo(6),
        untilAt: clock.hoursFromNow(36),
        raw: "Weekly Sonnet quota exhausted · automatic rest until reset window",
      },
      {
        id: 101,
        accountId: null,
        source: "codex",
        model: "gpt-5.4",
        class: "rate",
        scope: "all",
        sessionId: "sess-search-index",
        observedAt: clock.daysAgo(1),
        untilAt: null,
        raw: "HTTP 429 rate_limit_exceeded · backed off 60s on local login",
      },
    ],
  };
}

export function createFullAcpAgents(clock: Clock = createClock()): {
  list: AcpAgentList;
  checkDetails: Map<string, AcpCheck>;
} {
  const readyCheck: AcpCheck = {
    state: "ready",
    checkedAt: clock.minutesAgo(10),
    resolvedPath: "/usr/local/bin/demo-acp",
    protocolVersion: 1,
    agentInfo: { name: "demo-acp", title: "Demo ACP Agent", version: "1.4.0" },
    capabilities: {
      audio: false,
      embeddedContext: true,
      image: true,
      loadSession: true,
      mcpHttp: true,
      mcpSse: false,
    },
  };
  const notFoundCheck: AcpCheck = {
    state: "not_found",
    checkedAt: clock.hoursAgo(2),
    error: "Executable 'helper-acp' was not found on PATH.",
  };
  const failedCheck: AcpCheck = {
    state: "failed",
    checkedAt: clock.hoursAgo(1),
    resolvedPath: "/usr/local/bin/sandbox-acp",
    error: "Handshake timed out after 5s waiting for initialize response.",
  };

  return {
    list: {
      agents: [
        {
          id: "demo-agent",
          name: "Demo ACP Agent",
          command: "demo-acp",
          args: ["--stdio"],
          envNames: ["DEMO_ACP_MODE"],
          note: "Ready synthetic ACP agent",
          lastCheck: readyCheck,
        },
        {
          id: "missing-agent",
          name: "Helper ACP (missing)",
          command: "helper-acp",
          args: ["--stdio"],
          envNames: [],
          note: "Demonstrates not_found status",
          lastCheck: { state: "not_found", checkedAt: notFoundCheck.checkedAt },
        },
        {
          id: "unchecked-agent",
          name: "Sandbox ACP (unchecked)",
          command: "sandbox-acp",
          args: ["serve"],
          envNames: ["SANDBOX_ENDPOINT"],
          note: "Never checked yet — click Check to probe",
        },
      ],
      presets: [
        {
          id: "demo-agent",
          name: "Demo ACP Agent",
          command: "demo-acp",
          args: ["--stdio"],
          onPath: true,
          note: "Pre-configured synthetic ACP agent",
        },
        {
          id: "docs-agent",
          name: "Docs Writer ACP",
          command: "docs-acp",
          args: ["--stdio"],
          onPath: false,
          note: "Optional synthetic docs preset",
        },
      ],
    },
    checkDetails: new Map<string, AcpCheck>([
      ["demo-agent", readyCheck],
      ["missing-agent", notFoundCheck],
      ["unchecked-agent", failedCheck],
    ]),
  };
}

/**
 * Quota & alert edge-case matrix:
 * - 5h + weekly normal
 * - weekly-only window
 * - no current data
 * - 3-day stale probe reading
 * - expired `/usage` login (`error: "not_logged_in"`)
 * - 7-day stale local login
 * - rest chips (`weekly`, `session`, `auth`)
 * - signed-out local login alert
 */
export function createQuotaAlertsData(clock: Clock = createClock()): {
  accounts: AccountList;
  quota: Quota;
  limitEvents: AccountLimitEventList;
} {
  const accounts: AccountList = {
    accounts: [
      {
        id: "acct-q-normal",
        label: "Primary Pro (5h + Weekly)",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.primaryEmail,
        rotation: true,
        usageEnabled: true,
        rest: [
          {
            class: "session",
            scope: "all",
            untilAt: clock.hoursFromNow(2),
            reason: "5-hour window reached 100%",
            sessionId: "sess-checkout-retry",
            source: "claude",
            observedAt: clock.minutesAgo(15),
          },
        ],
        createdAt: clock.daysAgo(40),
        updatedAt: clock.minutesAgo(5),
      },
      {
        id: "acct-q-weekly",
        label: "Weekly-Only Pro",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.teamEmail,
        rotation: true,
        usageEnabled: true,
        rest: [
          {
            class: "weekly",
            scope: "opus",
            untilAt: clock.hoursFromNow(48),
            reason: "Weekly Opus allowance reached",
            sessionId: "sess-design-tokens",
            source: "claude",
            observedAt: clock.hoursAgo(2),
          },
        ],
        createdAt: clock.daysAgo(35),
        updatedAt: clock.minutesAgo(8),
      },
      {
        id: "acct-q-nodata",
        label: "Fresh Account (No Data)",
        provider: "claude",
        kind: "oauth_token",
        email: "fresh@example.test",
        rotation: false,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(2),
        updatedAt: clock.minutesAgo(3),
      },
      {
        id: "acct-q-stale-expired",
        label: "Stale Probe + Expired /usage",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.backupEmail,
        rotation: true,
        usageEnabled: true,
        rest: [
          {
            class: "auth",
            scope: "all",
            untilAt: null,
            reason: "OAuth token rejected (401 invalid_grant)",
            sessionId: "sess-cache-eviction",
            source: "claude",
            observedAt: clock.hoursAgo(5),
          },
        ],
        createdAt: clock.daysAgo(60),
        updatedAt: clock.daysAgo(3),
      },
      {
        id: "acct-codex-main",
        label: "Codex Workspace",
        provider: "codex",
        kind: "env",
        envKeys: ["OPENAI_BASE_URL", "OPENAI_API_KEY"],
        rotation: false,
        usageEnabled: false,
        rest: [],
        createdAt: clock.daysAgo(20),
        updatedAt: clock.daysAgo(1),
      },
      {
        id: "acct-agy-pool",
        label: "Antigravity Pool A",
        provider: "agy",
        kind: "native_login",
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(14),
        updatedAt: clock.minutesAgo(4),
      },
      {
        id: "acct-agy-resting",
        label: "Antigravity Pool B (Resting)",
        provider: "agy",
        kind: "native_login",
        rotation: true,
        usageEnabled: true,
        rest: [
          {
            class: "session",
            scope: "gemini",
            untilAt: clock.hoursFromNow(2),
            reason: "5h Gemini quota exhausted (rotated to Antigravity Pool A)",
            sessionId: "sess-agy-refactor",
            source: "agy",
            observedAt: clock.minutesAgo(25),
          },
        ],
        createdAt: clock.daysAgo(10),
        updatedAt: clock.minutesAgo(25),
      },
    ],
    defaultAccountId: null,
    defaultCodexAccountId: "acct-codex-main",
    defaultAgyAccountId: "acct-agy-pool",
    local: {
      claude: { state: "signed_out", rest: [], isDefault: true },
      codex: { state: "signed_in", rest: [], isDefault: false },
      agy: { state: "signed_in", rest: [], isDefault: false },
    },
  };

  const quota: Quota = {
    claude: {
      plan: "Pro",
      tier: "default",
      source: "probe",
      updatedAt: clock.daysAgo(7),
      windows: [
        { label: "5-hour", usedPercent: 62, remainingPercent: 38, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
        { label: "Weekly", usedPercent: 84, remainingPercent: 16, resetsAt: clock.hoursFromNow(24), windowMinutes: 10_080 },
      ],
    },
    codex: {
      blocked: true,
      plan: "Plus",
      source: "session_log",
      updatedAt: clock.daysAgo(3),
      windows: [
        { label: "Weekly", usedPercent: 98, remainingPercent: 2, resetsAt: clock.hoursFromNow(18), windowMinutes: 10_080 },
      ],
    },
    accounts: [
      {
        id: "acct-q-normal",
        label: "Primary Pro (5h + Weekly)",
        kind: "oauth_token",
        email: SYNTHETIC_USER.primaryEmail,
        usageEnabled: true,
        source: "session",
        updatedAt: clock.minutesAgo(2),
        windows: [
          { label: "5-hour", usedPercent: 48, remainingPercent: 52, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
          { label: "Weekly", usedPercent: 64, remainingPercent: 36, resetsAt: clock.hoursFromNow(60), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-q-weekly",
        label: "Weekly-Only Pro",
        kind: "oauth_token",
        email: SYNTHETIC_USER.teamEmail,
        usageEnabled: true,
        source: "probe",
        updatedAt: clock.minutesAgo(4),
        windows: [
          { label: "Weekly", usedPercent: 91, remainingPercent: 9, resetsAt: clock.hoursFromNow(48), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-q-nodata",
        label: "Fresh Account (No Data)",
        kind: "oauth_token",
        email: "fresh@example.test",
        usageEnabled: true,
        updatedAt: clock.minutesAgo(3),
        windows: [],
      },
      {
        id: "acct-q-stale-expired",
        label: "Stale Probe + Expired /usage",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.backupEmail,
        usageEnabled: true,
        error: "not_logged_in",
        source: "probe",
        updatedAt: clock.daysAgo(3),
        windows: [
          { label: "Weekly", usedPercent: 72, remainingPercent: 28, resetsAt: clock.hoursFromNow(30), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-agy-pool",
        label: "Antigravity Pool A",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        source: "probe",
        updatedAt: clock.minutesAgo(4),
        windows: [
          { label: "5h (Gemini)", usedPercent: 30, remainingPercent: 70, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
          { label: "weekly (Gemini)", usedPercent: 45, remainingPercent: 55, resetsAt: clock.hoursFromNow(80), windowMinutes: 10_080 },
          { label: "5h (Claude & GPT)", usedPercent: 20, remainingPercent: 80, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
        ],
      },
      {
        id: "acct-agy-resting",
        label: "Antigravity Pool B (Resting)",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        source: "probe",
        updatedAt: clock.minutesAgo(25),
        windows: [
          { label: "5h (Gemini)", usedPercent: 100, remainingPercent: 0, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
          { label: "5h (Claude & GPT)", usedPercent: 35, remainingPercent: 65, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
        ],
      },
    ],
  };

  return { accounts, quota, limitEvents: createFullAccountLimitEvents(clock) };
}

/**
 * Accounts list covering narrow-column quota bar layout cases:
 * - Claude Code `weekly` + `weekly (Fable)` with a >=7d long reset date
 * - Antigravity 4 windows all with reset times (including long dates, 0% and 100%)
 * - Single-window account at 100% with long reset date
 * - Antigravity 4 windows with mixed reset times (null + dated)
 * - Stale reading (3d old, dimmed) with low remaining % (8% danger, 25% warn)
 * - Codex local single-window account with long reset date
 */
export function createQuotaLayoutData(clock: Clock = createClock()): {
  accounts: AccountList;
  quota: Quota;
  limitEvents: AccountLimitEventList;
} {
  const fresh = clock.minutesAgo(2);
  const stale = clock.daysAgo(3);
  const accounts: AccountList = {
    accounts: [
      {
        id: "acct-claude-fable",
        label: "Work Pro",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.primaryEmail,
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(40),
        updatedAt: fresh,
      },
      {
        id: "acct-agy-full",
        label: "Antigravity Primary",
        provider: "agy",
        kind: "native_login",
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(14),
        updatedAt: fresh,
      },
      {
        id: "acct-claude-single",
        label: "Team Shared",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.teamEmail,
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(30),
        updatedAt: fresh,
      },
      {
        id: "acct-agy-partial",
        label: "Antigravity Spare",
        provider: "agy",
        kind: "native_login",
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(10),
        updatedAt: fresh,
      },
      {
        id: "acct-claude-stale",
        label: "Archive Account",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.backupEmail,
        rotation: false,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(60),
        updatedAt: stale,
      },
      {
        id: "acct-codex-local",
        label: "Codex Local",
        provider: "codex",
        kind: "local",
        rotation: false,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(20),
        updatedAt: fresh,
      },
      {
        id: "acct-claude-long-date",
        label: "Long-Horizon Pro",
        provider: "claude",
        kind: "oauth_token",
        email: "horizon@example.test",
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(30),
        updatedAt: fresh,
      },
      {
        id: "acct-agy-long-date",
        label: "Antigravity Long-Horizon",
        provider: "agy",
        kind: "native_login",
        rotation: true,
        usageEnabled: true,
        rest: [],
        createdAt: clock.daysAgo(14),
        updatedAt: fresh,
      },
    ],
    defaultAccountId: "acct-claude-fable",
    defaultCodexAccountId: "acct-codex-local",
    defaultAgyAccountId: "acct-agy-full",
    local: {
      claude: { state: "signed_in", rest: [], isDefault: false },
      codex: { state: "signed_in", rest: [], isDefault: true },
      agy: { state: "signed_in", rest: [], isDefault: false },
    },
  };

  const quota: Quota = {
    claude: {
      plan: "Pro",
      tier: "default",
      source: "session",
      updatedAt: fresh,
      windows: [
        { label: "weekly", usedPercent: 9, remainingPercent: 91, resetsAt: clock.hoursFromNow(5 * 24 + 4), windowMinutes: 10_080 },
        { label: "weekly (Fable)", usedPercent: 2, remainingPercent: 98, resetsAt: clock.hoursFromNow(8 * 24 + 4), windowMinutes: 10_080 },
      ],
    },
    codex: {
      blocked: false,
      plan: "pro",
      source: "app_server",
      updatedAt: fresh,
      windows: [
        { label: "weekly", usedPercent: 7, remainingPercent: 93, resetsAt: clock.hoursFromNow(8 * 24 + 6), windowMinutes: 10_080 },
      ],
    },
    agy: {
      source: "probe",
      updatedAt: fresh,
      windows: [
        { label: "5h (Claude & GPT)", usedPercent: 0, remainingPercent: 100, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        { label: "5h (Gemini)", usedPercent: 16, remainingPercent: 84, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
        { label: "weekly (Claude & GPT)", usedPercent: 100, remainingPercent: 0, resetsAt: clock.hoursFromNow(8 * 24 + 3), windowMinutes: 10_080 },
        { label: "weekly (Gemini)", usedPercent: 72, remainingPercent: 28, resetsAt: clock.hoursFromNow(8 * 24 + 5), windowMinutes: 10_080 },
      ],
    },
    accounts: [
      {
        id: "acct-claude-fable",
        label: "Work Pro",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.primaryEmail,
        usageEnabled: true,
        source: "session",
        updatedAt: fresh,
        windows: [
          { label: "weekly", usedPercent: 9, remainingPercent: 91, resetsAt: clock.hoursFromNow(5 * 24 + 4), windowMinutes: 10_080 },
          { label: "weekly (Fable)", usedPercent: 2, remainingPercent: 98, resetsAt: clock.hoursFromNow(8 * 24 + 4), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-agy-full",
        label: "Antigravity Primary",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        source: "probe",
        updatedAt: fresh,
        windows: [
          { label: "5h (Claude & GPT)", usedPercent: 0, remainingPercent: 100, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
          { label: "5h (Gemini)", usedPercent: 16, remainingPercent: 84, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
          { label: "weekly (Claude & GPT)", usedPercent: 100, remainingPercent: 0, resetsAt: clock.hoursFromNow(8 * 24 + 3), windowMinutes: 10_080 },
          { label: "weekly (Gemini)", usedPercent: 72, remainingPercent: 28, resetsAt: clock.hoursFromNow(8 * 24 + 5), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-claude-single",
        label: "Team Shared",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.teamEmail,
        usageEnabled: true,
        source: "session",
        updatedAt: fresh,
        windows: [
          { label: "weekly (Fable)", usedPercent: 0, remainingPercent: 100, resetsAt: clock.hoursFromNow(8 * 24 + 1), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-agy-partial",
        label: "Antigravity Spare",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        source: "probe",
        updatedAt: fresh,
        windows: [
          { label: "5h (Claude & GPT)", usedPercent: 0, remainingPercent: 100, resetsAt: null, windowMinutes: 300 },
          { label: "5h (Gemini)", usedPercent: 48, remainingPercent: 52, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
          { label: "weekly (Claude & GPT)", usedPercent: 0, remainingPercent: 100, resetsAt: null, windowMinutes: 10_080 },
          { label: "weekly (Gemini)", usedPercent: 68, remainingPercent: 32, resetsAt: clock.hoursFromNow(8 * 24 + 2), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-claude-stale",
        label: "Archive Account",
        provider: "claude",
        kind: "oauth_token",
        email: SYNTHETIC_USER.backupEmail,
        usageEnabled: true,
        source: "probe",
        updatedAt: stale,
        windows: [
          { label: "5h", usedPercent: 92, remainingPercent: 8, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
          { label: "weekly", usedPercent: 75, remainingPercent: 25, resetsAt: clock.hoursFromNow(5 * 24 + 2), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-codex-local",
        label: "Codex Local",
        provider: "codex",
        kind: "local",
        plan: "pro",
        usageEnabled: true,
        updatedAt: fresh,
        windows: [
          { label: "weekly", usedPercent: 7, remainingPercent: 93, resetsAt: clock.hoursFromNow(8 * 24 + 6), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-claude-long-date",
        label: "Long-Horizon Pro",
        provider: "claude",
        kind: "oauth_token",
        email: "horizon@example.test",
        usageEnabled: true,
        source: "session",
        updatedAt: fresh,
        windows: [
          { label: "weekly", usedPercent: 12, remainingPercent: 88, resetsAt: clock.hoursFromNow(5 * 24 + 4), windowMinutes: 10_080 },
          { label: "weekly (Fable)", usedPercent: 4, remainingPercent: 96, resetsAt: clock.hoursFromNow(10 * 24 + 4), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-agy-long-date",
        label: "Antigravity Long-Horizon",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        source: "probe",
        updatedAt: fresh,
        windows: [
          { label: "5h (Claude & GPT)", usedPercent: 10, remainingPercent: 90, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
          { label: "5h (Gemini)", usedPercent: 25, remainingPercent: 75, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
          { label: "weekly (Claude & GPT)", usedPercent: 45, remainingPercent: 55, resetsAt: clock.hoursFromNow(10 * 24 + 4), windowMinutes: 10_080 },
          { label: "weekly (Gemini)", usedPercent: 60, remainingPercent: 40, resetsAt: clock.hoursFromNow(10 * 24 + 4), windowMinutes: 10_080 },
        ],
      },
    ],
  };

  return { accounts, quota, limitEvents: { events: [] } };
}

export function createFullAuthSessions(clock: Clock = createClock()): AuthSessionList {
  return {
    sessions: [
      {
        id: "auth-sess-current",
        username: SYNTHETIC_USER.username,
        label: "Desktop Browser (studio-mac)",
        current: true,
        createdAt: clock.daysAgo(3),
        lastSeenAt: clock.minutesAgo(1),
        expiresAt: clock.hoursFromNow(24 * 27),
      },
      {
        id: "auth-sess-phone",
        username: SYNTHETIC_USER.username,
        label: "Mobile Safari",
        current: false,
        createdAt: clock.daysAgo(6),
        lastSeenAt: clock.hoursAgo(2),
        expiresAt: clock.hoursFromNow(24 * 24),
      },
      {
        id: "auth-sess-tablet",
        username: SYNTHETIC_USER.username,
        label: "Tablet Preview Browser",
        current: false,
        createdAt: clock.daysAgo(12),
        lastSeenAt: clock.daysAgo(1),
        expiresAt: clock.hoursFromNow(24 * 18),
      },
    ],
  };
}

export function createLinkedCloudStatus(clock: Clock = createClock()): CloudStatus {
  return {
    state: "linked",
    localAuth: true,
    canClaim: false,
    canManage: true,
    owner: SYNTHETIC_USER.username,
    hub: "wss://api.example.test",
    hubWeb: "https://my.example.test",
    seesOtherDevices: true,
    account: {
      id: "cloud-acct-preview",
      email: SYNTHETIC_USER.primaryEmail,
      fingerprint: "A1B2 C3D4 E5F6 0718 9A0B C1D2 E3F4 5678",
    },
    machine: {
      id: "m-studio-mac",
      hostname: SYNTHETIC_HOST.hostname,
      fingerprint: "1122 3344 5566 7788 99AA BBCC DDEE FF00",
    },
    link: {
      alarms: [],
      chainSeq: 12,
      changes: [],
      connected: true,
      devices: 3,
      error: null,
      machines: 2,
      refused: null,
      removedMs: null,
      rotation: { state: "idle" },
      running: true,
      sinceMs: clock.now - 3_600_000,
    },
    accounts: [
      { user: SYNTHETIC_USER.username, owner: true, remote: true },
      { user: "reviewer", owner: false, remote: false },
    ],
    remoteAccess: [
      { user: SYNTHETIC_USER.username, remote: true },
      { user: "reviewer", remote: false },
    ],
    aggregator: {
      enabled: true,
      signedIn: true,
      state: "running",
      hosts: [
        {
          id: "m-workstation-linux",
          epochs: [1, 2],
          latestEpoch: 2,
          policy: false,
        },
      ],
    },
  };
}

export function createFullPlugins(): PluginList {
  return {
    plugins: [
      {
        id: "preview-notes",
        name: { en: "Workspace Notes", "zh-CN": "工作区笔记" },
        version: "1.2.0",
        build: "build-preview-1",
        enabled: false,
        switchedOn: false,
        compatible: true,
        forced: false,
        cloud: false,
        entry: null,
        aliases: [],
        permissions: ["sessions:read"],
        reason: null,
        notice: "Synthetic preview plugin (no external module loaded).",
        notices: [],
      },
      {
        id: "legacy-metrics",
        name: "Legacy Metrics",
        version: "0.4.1",
        build: "build-legacy-1",
        enabled: false,
        switchedOn: true,
        compatible: false,
        forced: false,
        cloud: false,
        entry: null,
        aliases: [],
        permissions: [],
        reason: "Requires Plugin SDK v2.0 or later.",
        notice: null,
        notices: [],
      },
    ],
  };
}

export function createFullNotifyConfig(): NotifyConfigInfo {
  return {
    baseUrl: "https://notify.example.test",
    enabled: true,
    endpointMask: "https://notify.example.test/•••••9f2a",
    hasEndpoint: true,
  };
}

export function createInstantChatData(clock: Clock = createClock()): {
  provider: ChatProviderInfo;
  chats: ChatList;
  apiChats: Map<string, ApiChat>;
} {
  const releaseChat: ApiChat = {
    id: "chat-api-release",
    title: "Summarize checkout retry rollout checklist",
    model: "preview-balanced",
    createdAt: clock.hoursAgo(1),
    updatedAt: clock.minutesAgo(3),
    messages: [
      {
        role: "user",
        content: "Give me a concise checklist before rolling out the jittered webhook retry worker.",
        at: clock.minutesAgo(8),
      },
      {
        role: "assistant",
        content: [
          "Here is a concise rollout checklist for `shop-api`:",
          "",
          "1. **Verify cap & jitter bounds**: confirm `maxDelayMs = 15_000` and uniform `[50%, 100%]` jitter in `src/retry.ts`.",
          "2. **Canary 10% traffic**: monitor `webhook_retry_attempt_total` and p99 delivery latency for 15 minutes.",
          "3. **Dead-letter alert**: ensure exhausted retries emit an alert with synthetic correlation IDs.",
          "",
          "Type a follow-up below to test live **SSE token streaming** (`text/event-stream`).",
        ].join("\n"),
        at: clock.minutesAgo(7),
      },
    ],
  };

  const sqlChat: ApiChat = {
    id: "chat-api-sql",
    title: "Compare partial vs composite Postgres indexes",
    model: "preview-fast",
    createdAt: clock.hoursAgo(5),
    updatedAt: clock.hoursAgo(4),
    messages: [
      {
        role: "user",
        content: "When does a partial index beat a composite index on `(status, created_at)`?",
        at: clock.hoursAgo(5),
      },
      {
        role: "assistant",
        content:
          "When `status = 'pending'` represents < 5% of rows: a partial index stays small in shared buffers and avoids indexing historical completed orders.",
        at: clock.hoursAgo(4),
      },
    ],
  };

  return {
    provider: {
      baseUrl: "https://api.example.test/v1",
      hasKey: true,
      model: "preview-balanced",
    },
    chats: {
      chats: [
        {
          id: releaseChat.id,
          kind: "api",
          model: releaseChat.model,
          title: releaseChat.title,
          updatedAt: releaseChat.updatedAt,
        },
        {
          id: sqlChat.id,
          kind: "api",
          model: sqlChat.model,
          title: sqlChat.title,
          updatedAt: sqlChat.updatedAt,
        },
      ],
    },
    apiChats: new Map<string, ApiChat>([
      [releaseChat.id, releaseChat],
      [sqlChat.id, sqlChat],
    ]),
  };
}

function fsFile(path: string, content: string, mtime: string) {
  return { path, binary: false, content, sizeBytes: content.length, mtime, truncated: false };
}

export function createRichSyntheticFs(clock: Clock = createClock()): SyntheticFs {
  const base = createSyntheticFs(clock);
  const mtime = clock.hoursAgo(2);
  const retryTs = [
    "export interface RetryPolicy {",
    "  maxAttempts: number;",
    "  baseDelayMs: number;",
    "  maxDelayMs?: number;",
    "}",
    "",
    "export function nextBackoffMs(attempt: number, policy: RetryPolicy, random = Math.random): number {",
    "  const cap = policy.maxDelayMs ?? 15_000;",
    "  const ceiling = Math.min(policy.baseDelayMs * 2 ** Math.max(0, attempt - 1), cap);",
    "  return Math.round(ceiling * (0.5 + random() * 0.5));",
    "}",
  ].join("\n");
  const pkgJson = JSON.stringify(
    { name: "shop-api", version: "0.1.0", private: true, scripts: { test: "vitest run", build: "tsc" } },
    null,
    2,
  );
  const webReadme = "# web-app\n\nSynthetic frontend workspace fixture.\n";
  const docsReadme = "# docs-site\n\nSynthetic documentation site fixture.\n";
  const shopDir = base.dirs[SYNTHETIC_PROJECTS.shopApi]!;

  return {
    dirs: {
      ...base.dirs,
      [SYNTHETIC_PROJECTS.shopApi]: {
        ...shopDir,
        entries: [
          ...shopDir.entries,
          { name: "package.json", kind: "file", sizeBytes: pkgJson.length, mtime },
          { name: "preview-chart.png", kind: "file", sizeBytes: 155, mtime },
        ],
      },
      [`${SYNTHETIC_PROJECTS.shopApi}/src`]: {
        path: `${SYNTHETIC_PROJECTS.shopApi}/src`,
        parent: SYNTHETIC_PROJECTS.shopApi,
        entries: [{ name: "retry.ts", kind: "file", sizeBytes: retryTs.length, mtime }],
      },
      [SYNTHETIC_PROJECTS.webApp]: {
        path: SYNTHETIC_PROJECTS.webApp,
        parent: `${SYNTHETIC_HOST.homeDir}/code`,
        entries: [{ name: "README.md", kind: "file", sizeBytes: webReadme.length, mtime }],
      },
      [SYNTHETIC_PROJECTS.docsSite]: {
        path: SYNTHETIC_PROJECTS.docsSite,
        parent: `${SYNTHETIC_HOST.homeDir}/code`,
        entries: [{ name: "README.md", kind: "file", sizeBytes: docsReadme.length, mtime }],
      },
    },
    files: {
      ...base.files,
      [`${SYNTHETIC_PROJECTS.shopApi}/package.json`]: fsFile(`${SYNTHETIC_PROJECTS.shopApi}/package.json`, pkgJson, mtime),
      [`${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts`]: fsFile(`${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts`, retryTs, mtime),
      [`${SYNTHETIC_PROJECTS.webApp}/README.md`]: fsFile(`${SYNTHETIC_PROJECTS.webApp}/README.md`, webReadme, mtime),
      [`${SYNTHETIC_PROJECTS.docsSite}/README.md`]: fsFile(`${SYNTHETIC_PROJECTS.docsSite}/README.md`, docsReadme, mtime),
    },
  };
}

export function createSplitWorkspaceData(clock: Clock = createClock()): {
  screens: ScreenList;
  terminals: TerminalList;
  fs: SyntheticFs;
  chartFilePath: string;
} {
  const layout: PaneNode = {
    type: "split",
    id: "split-root",
    direction: "row",
    ratio: 0.54,
    children: [
      {
        type: "leaf",
        id: "pane-session",
        content: { kind: "session", source: "claude", id: "sess-checkout-retry" },
      },
      {
        type: "split",
        id: "split-right",
        direction: "column",
        ratio: 0.5,
        children: [
          {
            type: "leaf",
            id: "pane-terminal",
            content: { kind: "terminal", id: "term-shop-api" },
          },
          {
            type: "leaf",
            id: "pane-files",
            content: {
              kind: "files",
              path: SYNTHETIC_PROJECTS.shopApi,
              file: `${SYNTHETIC_PROJECTS.shopApi}/README.md`,
            },
          },
        ],
      },
    ],
  };

  return {
    screens: {
      listRevision: 2,
      screens: [
        {
          id: "scr-dev-workspace",
          title: "Shop API Split",
          emoji: "⚡",
          layout,
          revision: 1,
          createdAt: clock.hoursAgo(3),
          updatedAt: clock.minutesAgo(10),
        },
      ],
    },
    terminals: {
      terminals: [
        { ...createTerminals(clock).terminals[0]!, createdAt: clock.hoursAgo(2) },
        {
          id: "term-test-watch",
          title: "web-app · test watch",
          cwd: SYNTHETIC_PROJECTS.webApp,
          createdAt: clock.minutesAgo(35),
        },
      ],
    },
    fs: createRichSyntheticFs(clock),
    chartFilePath: SYNTHETIC_CHART_PNG_PATH,
  };
}

export function createUsageStatsForDays(clock: Clock = createClock(), days = 30): UsageStats {
  const clamped = Math.max(1, Math.min(365, Math.floor(days)));
  const daily = Array.from({ length: clamped }, (_, i) => {
    const d = new Date(clock.now - (clamped - 1 - i) * 86_400_000).toISOString().slice(0, 10);
    const wave = (i % 7) * 28_000;
    const input = 140_000 + wave;
    const output = 36_000 + (i % 5) * 8_200;
    const cacheRead = 540_000 + (i % 6) * 75_000;
    const cacheWrite = 42_000 + (i % 4) * 6_500;
    return { date: d, input, output, cacheRead, cacheWrite, total: input + output + cacheRead + cacheWrite };
  });
  const sum = daily.reduce(
    (acc, day) => ({
      input: acc.input + day.input,
      output: acc.output + day.output,
      cacheRead: acc.cacheRead + day.cacheRead,
      cacheWrite: acc.cacheWrite + day.cacheWrite,
      total: acc.total + day.total,
    }),
    { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
  );
  const costUSD = Number((sum.total / 1_000_000 * 1.95).toFixed(2));
  const sessions = Math.max(4, Math.round(clamped * 2.4));

  return {
    generatedAt: clock.isoOffset(0),
    since: daily[0]!.date,
    windowDays: clamped,
    totals: { ...sum, costUSD, sessions },
    daily,
    bySource: [
      { source: "claude", sessions: Math.round(sessions * 0.68), total: Math.round(sum.total * 0.72), cost: Number((costUSD * 0.74).toFixed(2)) },
      { source: "codex", sessions: Math.max(1, sessions - Math.round(sessions * 0.68)), total: Math.round(sum.total * 0.28), cost: Number((costUSD * 0.26).toFixed(2)) },
    ],
    byModel: [
      {
        source: "claude",
        model: "claude-sonnet-4-6",
        input: Math.round(sum.input * 0.55),
        output: Math.round(sum.output * 0.55),
        cacheRead: Math.round(sum.cacheRead * 0.6),
        cacheWrite: Math.round(sum.cacheWrite * 0.6),
        total: Math.round(sum.total * 0.58),
        cost: Number((costUSD * 0.52).toFixed(2)),
      },
      {
        source: "claude",
        model: "claude-opus-4-6",
        input: Math.round(sum.input * 0.14),
        output: Math.round(sum.output * 0.14),
        cacheRead: Math.round(sum.cacheRead * 0.14),
        cacheWrite: Math.round(sum.cacheWrite * 0.14),
        total: Math.round(sum.total * 0.14),
        cost: Number((costUSD * 0.22).toFixed(2)),
      },
      {
        source: "codex",
        model: "gpt-5.4",
        input: Math.round(sum.input * 0.31),
        output: Math.round(sum.output * 0.31),
        cacheRead: Math.round(sum.cacheRead * 0.26),
        cacheWrite: Math.round(sum.cacheWrite * 0.26),
        total: Math.round(sum.total * 0.28),
        cost: Number((costUSD * 0.26).toFixed(2)),
      },
    ],
    pricing: {
      overridePath: "/Users/alex/.config/droppen/pricing.json",
      unpricedModels: [],
    },
  };
}

export function createOutdatedToolsReport(): ToolsReport {
  const base = createToolsReport();
  const [claude, codex] = base.tools;
  return {
    ...base,
    canInstall: true,
    helpers: { ...base.helpers, git: "missing" },
    tools: [
      { ...claude!, version: "1.8.0", supported: false, ready: false, shellKey: true },
      {
        ...codex!,
        found: null,
        version: null,
        supported: false,
        ready: false,
        login: { state: "signed-out", method: null, plan: null, email: null, usable: null },
        droppenAccounts: { total: 0, defaultLabel: null },
      },
    ],
  };
}
