/**
 * Pure synthetic multi-device dataset for settings previews and UI audits.
 * - Neutral account names (`work`, `personal`, `team-shared`, `spare`)
 * - Neutral MCP server names (`files`, `search`, `tracker`)
 * - Neutral model labels (`Model A`, `Model B`)
 * - Long synthetic hostname (`build-runner-eu-west-02.local`) for multi-device picker testing
 */
import type { components } from "@/api/schema";
import { createClock, SYNTHETIC_USER, type Clock } from "./common";
import {
  createFullAuthSessions,
  createFullNotifyConfig,
  createFullPlugins,
  createLinkedCloudStatus,
  createRichSyntheticFs,
} from "./settings-rich";
import { createScheduleFixture } from "./schedules";
import { createDefaultMockState, type MockServerState } from "../mock-transport";
import { createVoiceProviders } from "../voice";

type AccountList = components["schemas"]["AccountList"];
type AccountLimitEventList = components["schemas"]["AccountLimitEventList"];
type AcpAgentList = components["schemas"]["AcpAgentList"];
type AcpCheck = components["schemas"]["AcpCheck"];
type McpServerCheck = components["schemas"]["McpServerCheck"];
type McpServerInfo = components["schemas"]["McpServerInfo"];
type Quota = components["schemas"]["Quota"];

export const MULTI_DEVICE_TARGETS = {
  primary: {
    key: "dev-eu-west-02",
    name: "build-runner-eu-west-02.local",
  },
  secondary: {
    key: "dev-studio-01",
    name: "studio-workstation.local",
  },
} as const;

export function createMultiDeviceAccounts(clock: Clock = createClock()): AccountList {
  return {
    accounts: [
      {
        id: "acct-work",
        label: "work",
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
        id: "acct-personal",
        label: "personal",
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
        id: "acct-team-shared",
        label: "team-shared",
        provider: "codex",
        kind: "env",
        envKeys: ["API_BASE_URL", "API_TOKEN"],
        rotation: true,
        usageEnabled: false,
        rest: [],
        createdAt: clock.daysAgo(20),
        updatedAt: clock.daysAgo(2),
      },
      {
        id: "acct-spare",
        label: "spare",
        provider: "agy",
        kind: "native_login",
        rotation: true,
        usageEnabled: true,
        rest: [
          {
            class: "session",
            scope: "model-a",
            untilAt: clock.hoursFromNow(2),
            reason: "5h Model A quota exhausted (auto-rotated to work)",
            sessionId: "sess-multi-1",
            source: "agy",
            observedAt: clock.minutesAgo(25),
          },
        ],
        createdAt: clock.daysAgo(9),
        updatedAt: clock.minutesAgo(25),
      },
    ],
    defaultAccountId: "acct-work",
    defaultCodexAccountId: "acct-team-shared",
    defaultAgyAccountId: "acct-spare",
    local: {
      claude: { state: "signed_in", rest: [], isDefault: false },
      codex: { state: "signed_in", rest: [], isDefault: false },
      agy: { state: "signed_in", rest: [], isDefault: false },
    },
  };
}

export function createMultiDeviceQuota(clock: Clock = createClock()): Quota {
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
        { label: "5h (Model A)", usedPercent: 22, remainingPercent: 78, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        { label: "weekly (Model A)", usedPercent: 36, remainingPercent: 64, resetsAt: clock.hoursFromNow(96), windowMinutes: 10_080 },
      ],
    },
    accounts: [
      {
        id: "acct-work",
        label: "work",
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
        id: "acct-personal",
        label: "personal",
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
        id: "acct-spare",
        label: "spare",
        provider: "agy",
        kind: "native_login",
        usageEnabled: true,
        source: "probe",
        updatedAt: clock.minutesAgo(25),
        windows: [
          { label: "5h · A", usedPercent: 100, remainingPercent: 0, resetsAt: clock.hoursFromNow(2), windowMinutes: 300 },
          { label: "7d · A", usedPercent: 52, remainingPercent: 48, resetsAt: clock.hoursFromNow(90), windowMinutes: 10_080 },
          { label: "5h · B", usedPercent: 18, remainingPercent: 82, resetsAt: clock.hoursFromNow(4), windowMinutes: 300 },
        ],
      },
    ],
  };
}

export function createMultiDeviceLimitEvents(clock: Clock = createClock()): AccountLimitEventList {
  return {
    events: [
      {
        id: 201,
        accountId: "acct-spare",
        source: "agy",
        model: "Model A",
        class: "session",
        scope: "model-a",
        sessionId: "sess-multi-1",
        observedAt: clock.minutesAgo(25),
        untilAt: clock.hoursFromNow(2),
        raw: "5-hour Model A quota exhausted · rotated to work",
      },
      {
        id: 202,
        accountId: "acct-work",
        source: "claude",
        model: "Model B",
        class: "session",
        scope: "all",
        sessionId: "sess-multi-2",
        observedAt: clock.hoursAgo(3),
        untilAt: clock.hoursFromNow(1),
        raw: "5-hour usage limit reached · resets in 1h (rotated to personal)",
      },
    ],
  };
}

export function createMultiDeviceAcpAgents(clock: Clock = createClock()): {
  list: AcpAgentList;
  checkDetails: Map<string, AcpCheck>;
} {
  const readyCheck: AcpCheck = {
    state: "ready",
    checkedAt: clock.minutesAgo(10),
    resolvedPath: "/usr/local/bin/agent-alpha",
    protocolVersion: 1,
    agentInfo: { name: "agent-alpha", title: "Agent Alpha", version: "1.4.0" },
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
    error: "Executable 'agent-beta' was not found on PATH.",
  };

  return {
    list: {
      agents: [
        {
          id: "agent-alpha",
          name: "Agent Alpha",
          command: "agent-alpha",
          args: ["--stdio"],
          envNames: ["ALPHA_MODE"],
          note: "Ready synthetic ACP agent",
          lastCheck: readyCheck,
        },
        {
          id: "agent-beta",
          name: "Agent Beta",
          command: "agent-beta",
          args: ["--stdio"],
          envNames: [],
          note: "Command missing on PATH",
          lastCheck: { state: "not_found", checkedAt: notFoundCheck.checkedAt },
        },
        {
          id: "agent-gamma",
          name: "Agent Gamma",
          command: "agent-gamma",
          args: ["serve"],
          envNames: ["GAMMA_ENDPOINT"],
          note: "Not checked yet",
        },
      ],
      presets: [
        {
          id: "agent-alpha",
          name: "Agent Alpha",
          command: "agent-alpha",
          args: ["--stdio"],
          onPath: true,
          note: "Pre-configured synthetic ACP agent",
        },
      ],
    },
    checkDetails: new Map<string, AcpCheck>([
      ["agent-alpha", readyCheck],
      ["agent-beta", notFoundCheck],
    ]),
  };
}

export function createMultiDeviceMcpData(clock: Clock = createClock()) {
  const checkedAt = clock.minutesAgo(3);
  const ready: McpServerCheck = {
    checkedAt,
    state: "ready",
    protocolVersion: "2025-03-26",
    serverName: "files-mcp",
    serverVersion: "1.2.0",
    toolCount: 4,
    toolNames: ["list_files", "read_file", "search_tree", "stat_path"],
  };
  const failed: McpServerCheck = {
    checkedAt,
    state: "auth_error",
    error: "HTTP 401 Unauthorized: bearer token expired or revoked",
  };
  const common = {
    headerNames: [],
    envNames: [],
    agents: [],
    createdAt: clock.isoOffset(-7 * 86_400_000),
    updatedAt: clock.isoOffset(-3_600_000),
  };
  const servers: McpServerInfo[] = [
    {
      ...common,
      id: "files",
      name: "files",
      transport: "http",
      enabled: true,
      url: "https://mcp.example.test/v1/files?tenant=[redacted]",
      headerNames: ["Authorization", "X-Workspace-Id"],
      timeoutSecs: 45,
      lastCheck: ready,
    },
    {
      ...common,
      id: "search",
      name: "search",
      transport: "stdio",
      enabled: true,
      command: "npx",
      args: ["-y", "@example/mcp-search", "--readonly"],
      argsCount: 3,
      envNames: ["SEARCH_API_TOKEN"],
      agents: ["claude", "codex"],
      lastCheck: failed,
    },
    {
      ...common,
      id: "tracker",
      name: "tracker",
      transport: "stdio",
      enabled: false,
      command: "example-tracker",
      argsCount: 2,
      agents: ["agent-alpha"],
    },
  ];
  const mcpCheckDetails = new Map<string, McpServerCheck>();
  for (const server of servers) {
    if (!server.lastCheck) continue;
    mcpCheckDetails.set(server.id, server.lastCheck);
    server.lastCheck = { ...server.lastCheck };
    delete server.lastCheck.error;
  }
  return {
    mcpServers: { servers },
    mcpCheckDetails,
  };
}

export function createMultiDeviceSettingsState(
  clock: Clock = createClock(),
  hostname: string = MULTI_DEVICE_TARGETS.primary.name,
): MockServerState {
  const state = createDefaultMockState(clock);
  const acp = createMultiDeviceAcpAgents(clock);
  const plugins = createFullPlugins();
  const mcp = createMultiDeviceMcpData(clock);

  state.accounts = createMultiDeviceAccounts(clock);
  state.quota = createMultiDeviceQuota(clock);
  state.accountLimitEvents = createMultiDeviceLimitEvents(clock);
  state.acpAgents = acp.list;
  state.acpCheckDetails = acp.checkDetails;
  state.mcpServers = mcp.mcpServers;
  state.mcpCheckDetails = mcp.mcpCheckDetails;
  state.plugins = plugins;
  const schedules = createScheduleFixture(clock);
  state.schedules = schedules.list;
  state.scheduleRuns = schedules.runs;
  state.notifyConfig = createFullNotifyConfig();
  state.authStatus = {
    ...state.authStatus,
    authOff: false,
    authRequired: true,
  };
  state.authSessions = createFullAuthSessions(clock);
  state.cloudStatus = createLinkedCloudStatus(clock);
  state.chatProvider = {
    baseUrl: "https://api.example.test/v1",
    hasKey: true,
    model: "Model A",
  };
  state.fs = createRichSyntheticFs(clock);
  state.voiceProviders = createVoiceProviders(clock);
  state.prefs = {
    ...state.prefs,
    sessionGrouping: "directory",
    transcriptStyle: "bubble",
    fontSize: "default",
    composerSend: "enter",
    archivedRetention: "never",
    idleExitSeconds: 60,
    keepPinnedAlive: "off",
    math: "rendered",
    diagrams: "rendered",
  };
  state.settings = {
    ...state.settings,
    hostname,
    platform: "linux",
    nodeVersion: "v22.23.3",
    serverVersion: "0.2.159+preview",
    homeDir: "/home/alex",
    claudeDir: "/home/alex/.config/cli-a",
    claudeManagedDir: "/home/alex/.config/droppen/managed",
    codexDir: "/home/alex/.config/cli-b",
    plugins: plugins.plugins,
  };
  state.serverInfo = {
    ...state.serverInfo,
    hostname,
    platform: "linux",
    nodeVersion: "v22.23.3",
    serverVersion: "0.2.159+preview",
    homeDir: "/home/alex",
    claudeDir: "/home/alex/.config/cli-a",
    codexDir: "/home/alex/.config/cli-b",
    plugins: plugins.plugins,
  };
  return state;
}
