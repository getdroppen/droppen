import type { components } from "@/api/schema";
import type { ServerInfo } from "@/app/global-feed";
import { createClock, SYNTHETIC_HOST, SYNTHETIC_PROJECTS, SYNTHETIC_USER, type Clock } from "./common";

type AuthStatus = components["schemas"]["AuthStatus"];
type Settings = components["schemas"]["Settings"];
type Prefs = components["schemas"]["Prefs"];
type ComposerPrefs = components["schemas"]["ComposerPrefs"];
type ModelList = components["schemas"]["ModelList"];
type Account = components["schemas"]["Account"];
type AccountList = components["schemas"]["AccountList"];
type Quota = components["schemas"]["Quota"];
type QuotaWindow = components["schemas"]["QuotaWindow"];
type AccountLimitEventList = components["schemas"]["AccountLimitEventList"];
type AcpAgentList = components["schemas"]["AcpAgentList"];
type CloudStatus = components["schemas"]["CloudStatus"];
type PluginList = components["schemas"]["PluginList"];
type ScheduledTaskList = components["schemas"]["ScheduledTaskList"];
type NotifyConfigInfo = components["schemas"]["NotifyConfigInfo"];
type UsageStats = components["schemas"]["UsageStats"];
type FsList = components["schemas"]["FsList"];
type FsRead = components["schemas"]["FsRead"];
type TerminalList = components["schemas"]["TerminalList"];
type ChatList = components["schemas"]["ChatList"];
type ChatProviderInfo = components["schemas"]["ChatProviderInfo"];
type ScreenList = components["schemas"]["ScreenList"];
type AppList = components["schemas"]["AppList"];
type SetupProgress = components["schemas"]["SetupProgress"];
type ToolsReport = components["schemas"]["ToolsReport"];
type RecentFolders = components["schemas"]["RecentFolders"];
type SetupCommandList = components["schemas"]["SetupCommandList"];

export function createAuthStatus(over: Partial<AuthStatus> = {}): AuthStatus {
  return {
    authOff: true,
    authRequired: false,
    desktopApp: false,
    droppenEnv: [],
    droppenPath: "/usr/local/bin/droppen",
    platform: SYNTHETIC_HOST.platform,
    setupRequired: false,
    user: SYNTHETIC_USER.username,
    ...over,
  };
}

export function createSettings(clock: Clock = createClock(), over: Partial<Settings> = {}): Settings {
  return {
    claudeDir: SYNTHETIC_HOST.claudeDir,
    claudeManagedDir: SYNTHETIC_HOST.claudeManagedDir,
    claudeSessionCount: 4,
    codexDir: SYNTHETIC_HOST.codexDir,
    codexSessionCount: 2,
    homeDir: SYNTHETIC_HOST.homeDir,
    hostname: SYNTHETIC_HOST.hostname,
    instance: SYNTHETIC_HOST.instance,
    nodeVersion: SYNTHETIC_HOST.nodeVersion,
    platform: SYNTHETIC_HOST.platform,
    plugins: [],
    serverId: SYNTHETIC_HOST.serverId,
    serverStartedAt: clock.hoursAgo(6),
    serverVersion: SYNTHETIC_HOST.serverVersion,
    tempDirs: [...SYNTHETIC_HOST.tempDirs],
    ...over,
  };
}

export function createServerInfo(settings: Settings): ServerInfo {
  return {
    hostname: settings.hostname,
    platform: settings.platform,
    nodeVersion: settings.nodeVersion,
    serverVersion: settings.serverVersion,
    homeDir: settings.homeDir,
    tempDirs: settings.tempDirs,
    claudeDir: settings.claudeDir,
    codexDir: settings.codexDir,
    serverStartedAt: settings.serverStartedAt,
    plugins: settings.plugins,
  };
}

export function createPrefs(over: Partial<Prefs> = {}): Prefs {
  return {
    archivedRetention: "7d",
    composerSend: "enter",
    diagrams: "rendered",
    fontSize: "default",
    idleExitSeconds: 900,
    keepPinnedAlive: "on",
    language: "auto",
    math: "rendered",
    sessionGrouping: "directory",
    subagentTree: "on",
    transcriptStyle: "flat",
    ...over,
  };
}

export function createComposerPrefs(over: Partial<ComposerPrefs> = {}): ComposerPrefs {
  return {
    defaults: {
      claude: { model: "claude-sonnet-4-6", effort: "medium", permission: "auto" },
      codex: { model: "gpt-5.4", effort: "medium", permission: "auto" },
      "acp:demo-agent": { model: "demo-fast", permission: "auto" },
    },
    sessions: {},
    ...over,
  };
}

export function createModelsBySource(): Record<string, ModelList> {
  return {
    claude: {
      source: "cache",
      defaultPermission: "auto",
      models: [
        { id: "claude-opus-4-6", label: "Claude Opus 4.6", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
        { id: "claude-sonnet-4-6", label: "Claude Sonnet 4.6", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
        { id: "claude-haiku-4-5", label: "Claude Haiku 4.5", efforts: null, defaultEffort: null },
      ],
      permissions: [
        { id: "auto", label: "Auto", description: "Ask before destructive actions" },
        { id: "acceptEdits", label: "Accept edits", description: "Auto-approve file edits" },
        { id: "plan", label: "Plan only", description: "Read-only planning mode" },
      ],
    },
    codex: {
      source: "cache",
      defaultPermission: "auto",
      models: [
        { id: "gpt-5.4", label: "GPT-5.4", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "medium" },
        { id: "gpt-5.4-mini", label: "GPT-5.4 Mini", efforts: ["low", "medium", "high"], defaultEffort: "low" },
      ],
      permissions: [
        { id: "auto", label: "Auto", description: "Workspace write with approval on network" },
        { id: "read-only", label: "Read-only", description: "Inspect files without modifying them" },
      ],
    },
    acp: {
      source: "cache",
      defaultPermission: "auto",
      models: [
        { id: "demo-fast", label: "Demo Fast", efforts: ["low", "high"], defaultEffort: "low" },
        { id: "demo-deep", label: "Demo Deep", efforts: ["medium", "high"], defaultEffort: "high" },
      ],
      permissions: [
        { id: "auto", label: "Auto", description: "Prompt on sensitive tool calls" },
        { id: "plan", label: "Plan", description: "No file writes" },
      ],
    },
    agy: {
      source: "cache",
      defaultPermission: "auto",
      models: [
        { id: "gemini-2.5-pro", label: "Gemini 2.5 Pro", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
        { id: "claude-sonnet-4-6", label: "Claude Sonnet 4.6", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
        { id: "gpt-5.2", label: "GPT-5.2", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
      ],
      permissions: [
        { id: "auto", label: "Auto", description: "Ask before destructive actions" },
        { id: "plan", label: "Plan", description: "Read-only planning mode" },
        { id: "turbo", label: "Turbo", description: "Skip all tool permission prompts", dangerous: true },
      ],
    },
  };
}

export function createAccount(over: Partial<Account> & Pick<Account, "id" | "label">): Account {
  return {
    kind: "oauth_token",
    provider: "claude",
    usageEnabled: false,
    rotation: true,
    rest: [],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-01T00:00:00Z",
    ...over,
  };
}

export function createQuotaWindow(
  label: string,
  windowMinutes: number,
  usedPercent: number,
  resetsAt: string | null,
  updatedAt?: string,
): QuotaWindow {
  return {
    label,
    windowMinutes,
    usedPercent,
    remainingPercent: Math.max(0, 100 - usedPercent),
    resetsAt,
    ...(updatedAt ? { updatedAt } : {}),
  };
}

export function createAccounts(clock: Clock = createClock()): AccountList {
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
        createdAt: clock.daysAgo(30),
        updatedAt: clock.hoursAgo(2),
      },
      {
        id: "acct-claude-team",
        label: "Team Gateway",
        provider: "claude",
        kind: "env",
        envKeys: ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"],
        rotation: false,
        usageEnabled: false,
        rest: [],
        createdAt: clock.daysAgo(14),
        updatedAt: clock.daysAgo(1),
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
        createdAt: clock.daysAgo(10),
        updatedAt: clock.hoursAgo(1),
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

export function createQuota(clock: Clock = createClock()): Quota {
  return {
    claude: {
      plan: "Pro",
      tier: "default",
      source: "session",
      updatedAt: clock.minutesAgo(6),
      windows: [
        { label: "5-hour", usedPercent: 28, remainingPercent: 72, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
        { label: "Weekly", usedPercent: 41, remainingPercent: 59, resetsAt: clock.hoursFromNow(72), windowMinutes: 10_080 },
      ],
    },
    codex: {
      blocked: false,
      plan: "Plus",
      source: "session_log",
      updatedAt: clock.minutesAgo(12),
      windows: [
        { label: "5-hour", usedPercent: 18, remainingPercent: 82, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        { label: "Weekly", usedPercent: 22, remainingPercent: 78, resetsAt: clock.hoursFromNow(96), windowMinutes: 10_080 },
      ],
    },
    agy: {
      source: "probe",
      updatedAt: clock.minutesAgo(5),
      windows: [
        { label: "5h (Gemini)", usedPercent: 20, remainingPercent: 80, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        { label: "weekly (Gemini)", usedPercent: 32, remainingPercent: 68, resetsAt: clock.hoursFromNow(110), windowMinutes: 10_080 },
        { label: "5h (Claude & GPT)", usedPercent: 15, remainingPercent: 85, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        { label: "weekly (Claude & GPT)", usedPercent: 24, remainingPercent: 76, resetsAt: clock.hoursFromNow(110), windowMinutes: 10_080 },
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
        updatedAt: clock.minutesAgo(4),
        windows: [
          { label: "5-hour", usedPercent: 34, remainingPercent: 66, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
          { label: "Weekly", usedPercent: 46, remainingPercent: 54, resetsAt: clock.hoursFromNow(80), windowMinutes: 10_080 },
        ],
      },
      {
        id: "acct-claude-team",
        label: "Team Gateway",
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
          { label: "5h (Gemini)", usedPercent: 24, remainingPercent: 76, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
          { label: "weekly (Gemini)", usedPercent: 35, remainingPercent: 65, resetsAt: clock.hoursFromNow(100), windowMinutes: 10_080 },
          { label: "5h (Claude & GPT)", usedPercent: 40, remainingPercent: 60, resetsAt: clock.hoursFromNow(3), windowMinutes: 300 },
          { label: "weekly (Claude & GPT)", usedPercent: 28, remainingPercent: 72, resetsAt: clock.hoursFromNow(100), windowMinutes: 10_080 },
        ],
      },
    ],
  };
}

export function createAccountLimitEvents(): AccountLimitEventList {
  return { events: [] };
}

export function createAcpAgents(clock: Clock = createClock()): AcpAgentList {
  return {
    agents: [
      {
        id: "demo-agent",
        name: "Demo ACP Agent",
        command: "demo-acp",
        args: ["--stdio"],
        envNames: [],
        note: "Synthetic ACP agent for UI preview",
        lastCheck: {
          state: "ready",
          checkedAt: clock.minutesAgo(15),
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
        },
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
    ],
  };
}

export function createCloudStatus(): CloudStatus {
  return {
    accounts: [],
    aggregator: { enabled: false, hosts: [], signedIn: false, state: "off" },
    canClaim: false,
    canManage: true,
    hub: "wss://api.example.test",
    hubWeb: "https://my.example.test",
    localAuth: false,
    machine: { hostname: SYNTHETIC_HOST.hostname, id: null, fingerprint: null },
    owner: null,
    remoteAccess: [],
    seesOtherDevices: false,
    state: "unlinked",
  };
}

export function createPlugins(): PluginList {
  return { plugins: [] };
}

export function createScheduledTasks(): ScheduledTaskList {
  return { tasks: [] };
}

export function createNotifyConfig(): NotifyConfigInfo {
  return {
    baseUrl: "",
    enabled: false,
    endpointMask: "",
    hasEndpoint: false,
  };
}

export function createUsageStats(clock: Clock = createClock()): UsageStats {
  const days = Array.from({ length: 7 }, (_, i) => {
    const d = new Date(clock.now - (6 - i) * 86_400_000).toISOString().slice(0, 10);
    const input = 180_000 + i * 35_000;
    const output = 42_000 + i * 9_500;
    const cacheRead = 620_000 + i * 85_000;
    const cacheWrite = 48_000 + i * 7_000;
    return { date: d, input, output, cacheRead, cacheWrite, total: input + output + cacheRead + cacheWrite };
  });
  const totals = days.reduce(
    (acc, day) => ({
      input: acc.input + day.input,
      output: acc.output + day.output,
      cacheRead: acc.cacheRead + day.cacheRead,
      cacheWrite: acc.cacheWrite + day.cacheWrite,
      total: acc.total + day.total,
      costUSD: acc.costUSD,
      sessions: acc.sessions,
    }),
    { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0, costUSD: 14.82, sessions: 19 },
  );
  return {
    generatedAt: clock.isoOffset(0),
    since: days[0]!.date,
    windowDays: 7,
    totals,
    daily: days,
    bySource: [
      { source: "claude", sessions: 13, total: Math.round(totals.total * 0.72), cost: 10.94 },
      { source: "codex", sessions: 6, total: Math.round(totals.total * 0.28), cost: 3.88 },
    ],
    byModel: [
      {
        source: "claude",
        model: "claude-sonnet-4-6",
        input: Math.round(totals.input * 0.65),
        output: Math.round(totals.output * 0.65),
        cacheRead: Math.round(totals.cacheRead * 0.72),
        cacheWrite: Math.round(totals.cacheWrite * 0.72),
        total: Math.round(totals.total * 0.72),
        cost: 10.94,
      },
      {
        source: "codex",
        model: "gpt-5.4",
        input: Math.round(totals.input * 0.35),
        output: Math.round(totals.output * 0.35),
        cacheRead: Math.round(totals.cacheRead * 0.28),
        cacheWrite: Math.round(totals.cacheWrite * 0.28),
        total: Math.round(totals.total * 0.28),
        cost: 3.88,
      },
    ],
    pricing: {
      overridePath: "/Users/alex/.config/droppen/pricing.json",
      unpricedModels: [],
    },
  };
}

export interface SyntheticFs {
  dirs: Record<string, FsList>;
  files: Record<string, FsRead>;
}

export function createSyntheticFs(clock: Clock = createClock()): SyntheticFs {
  const mtime = clock.hoursAgo(2);
  const readme = [
    "# shop-api",
    "",
    "Synthetic example service used by the frontend preview environment.",
    "",
    "## Commands",
    "",
    "```bash",
    "pnpm test",
    "pnpm build",
    "```",
  ].join("\n");
  const retryTs = [
    "export interface RetryPolicy {",
    "  maxAttempts: number;",
    "  baseDelayMs: number;",
    "}",
    "",
    "export function nextBackoffMs(attempt: number, policy: RetryPolicy): number {",
    "  return Math.min(policy.baseDelayMs * 2 ** Math.max(0, attempt - 1), 15_000);",
    "}",
  ].join("\n");

  return {
    dirs: {
      [SYNTHETIC_HOST.homeDir]: {
        path: SYNTHETIC_HOST.homeDir,
        parent: "/Users",
        entries: [{ name: "code", kind: "dir", sizeBytes: null, mtime }],
      },
      [`${SYNTHETIC_HOST.homeDir}/code`]: {
        path: `${SYNTHETIC_HOST.homeDir}/code`,
        parent: SYNTHETIC_HOST.homeDir,
        entries: [
          { name: "shop-api", kind: "dir", sizeBytes: null, mtime },
          { name: "web-app", kind: "dir", sizeBytes: null, mtime },
          { name: "docs-site", kind: "dir", sizeBytes: null, mtime },
        ],
      },
      [SYNTHETIC_PROJECTS.shopApi]: {
        path: SYNTHETIC_PROJECTS.shopApi,
        parent: `${SYNTHETIC_HOST.homeDir}/code`,
        entries: [
          { name: "src", kind: "dir", sizeBytes: null, mtime },
          { name: "README.md", kind: "file", sizeBytes: readme.length, mtime },
        ],
      },
      [`${SYNTHETIC_PROJECTS.shopApi}/src`]: {
        path: `${SYNTHETIC_PROJECTS.shopApi}/src`,
        parent: SYNTHETIC_PROJECTS.shopApi,
        entries: [{ name: "retry.ts", kind: "file", sizeBytes: retryTs.length, mtime }],
      },
    },
    files: {
      [`${SYNTHETIC_PROJECTS.shopApi}/README.md`]: {
        path: `${SYNTHETIC_PROJECTS.shopApi}/README.md`,
        binary: false,
        content: readme,
        sizeBytes: readme.length,
        mtime,
        truncated: false,
      },
      [`${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts`]: {
        path: `${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts`,
        binary: false,
        content: retryTs,
        sizeBytes: retryTs.length,
        mtime,
        truncated: false,
      },
    },
  };
}

export function createTerminals(clock: Clock = createClock()): TerminalList {
  return {
    terminals: [
      {
        id: "term-shop-api",
        title: "shop-api · shell",
        cwd: SYNTHETIC_PROJECTS.shopApi,
        createdAt: clock.hoursAgo(1),
      },
    ],
  };
}

export function createChats(): ChatList {
  return { chats: [] };
}

export function createChatProvider(): ChatProviderInfo {
  return {
    baseUrl: "https://api.example.test/v1",
    hasKey: false,
    model: "preview-fast",
  };
}

export function createScreens(): ScreenList {
  return { listRevision: 1, screens: [] };
}

export function createApps(): AppList {
  return { apps: [] };
}

export function createSetupProgress(): SetupProgress {
  return {
    autoOpen: false,
    dismissed: true,
    finishedAt: null,
    first: { agent: "claude", cwd: SYNTHETIC_PROJECTS.shopApi, prompt: null },
    flow: 1,
    startedAt: null,
    stepFlow: { first: 1, tools: 1, where: 1, wrap: 1 },
    steps: { first: "done", tools: "done", where: "done", wrap: "done" },
    where: { choice: "local", lan: false },
    wrap: { startAtLogin: null },
  };
}

export function createToolsReport(): ToolsReport {
  return {
    canInstall: false,
    helpers: { brew: true, git: "ready", node: SYNTHETIC_HOST.nodeVersion },
    os: { arch: "arm64", macos: "15.4", platform: SYNTHETIC_HOST.platform },
    pathRead: "ok",
    tools: [
      {
        id: "claude",
        found: { method: "native", path: "/usr/local/bin/claude", via: "path" },
        version: "2.1.40",
        minVersion: "2.0.0",
        ready: true,
        supported: true,
        shellKey: false,
        login: {
          state: "signed-in",
          method: "claude.ai",
          plan: "Pro",
          email: SYNTHETIC_USER.primaryEmail,
          usable: true,
        },
        droppenAccounts: { total: 2, defaultLabel: "Work Pro" },
        task: null,
      },
      {
        id: "codex",
        found: { method: "native", path: "/usr/local/bin/codex", via: "path" },
        version: "0.42.0",
        minVersion: "0.30.0",
        ready: true,
        supported: true,
        shellKey: false,
        login: {
          state: "signed-in",
          method: "chatgpt",
          plan: "Plus",
          email: SYNTHETIC_USER.primaryEmail,
          usable: true,
        },
        droppenAccounts: { total: 1, defaultLabel: "Codex Workspace" },
        task: null,
      },
    ],
  };
}

export function createRecentFolders(clock: Clock = createClock()): RecentFolders {
  return {
    folders: [
      {
        name: "shop-api",
        path: SYNTHETIC_PROJECTS.shopApi,
        lastUsed: clock.minutesAgo(4),
        sessions: 2,
        tools: ["claude", "codex"],
      },
      {
        name: "web-app",
        path: SYNTHETIC_PROJECTS.webApp,
        lastUsed: clock.minutesAgo(22),
        sessions: 2,
        tools: ["claude"],
      },
      {
        name: "docs-site",
        path: SYNTHETIC_PROJECTS.docsSite,
        lastUsed: clock.hoursAgo(2),
        sessions: 2,
        tools: ["codex", "droppen"],
      },
    ],
  };
}

export function createSetupCommands(): SetupCommandList {
  return { commands: [] };
}
