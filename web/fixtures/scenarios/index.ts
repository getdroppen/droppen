import {
  createCloudAccountPreset,
  createCloudDevicesPreset,
  createCloudEmptyDevicesPreset,
  createCloudHubOfflinePreset,
  createCloudOutdatedPreset,
  createCloudPairingFailedPreset,
  createCloudPairingPreset,
  createCloudPasskeyOnlyPreset,
  createCloudSecondComputerOfflinePreset,
  createCloudSecondComputerPreset,
  createCloudSecurityAlertsPreset,
  createCloudEmailSignInPreset,
  createCloudEmailSignInUsedPreset,
  createCloudSignInPreset,
  type CloudScenarioPreset,
} from "../datasets/cloud-rich";
import { createClock, type Clock } from "../datasets/common";
import {
  applyModelABranding,
  createRunningStepsSessions,
  createStepsOnlyBubbleSessions,
  createStepsOnlySplitScreens,
} from "../datasets/running-steps";
import { createResident, type SessionRecord } from "../datasets/sessions";
import {
  createApprovalOnlySessions,
  createApprovalSessions,
  createBackgroundSessions,
  createCrossAgentSessions,
  createErrorSessions,
  createLongHistorySessions,
  createManyInputsScreens,
  createManyInputsSessions,
  createStreamingSessions,
  createToolShowcaseSessions,
  createTurnRunningSessions,
  createUncheckedSession,
  createWorkspaceSessions,
} from "../datasets/sessions-rich";
import {
  createFullAccountLimitEvents,
  createFullAccounts,
  createFullAcpAgents,
  createFullAuthSessions,
  createFullNotifyConfig,
  createFullPlugins,
  createFullQuota,
  createInstantChatData,
  createLinkedCloudStatus,
  createOutdatedToolsReport,
  createQuotaAlertsData,
  createQuotaLayoutData,
  createRichSyntheticFs,
  createSplitWorkspaceData,
} from "../datasets/settings-rich";
import { createScheduleFixture, RUNNING_SESSION, type ScheduleFixture } from "../datasets/schedules";
import { createMultiDeviceSettingsState } from "../datasets/settings-multi-device";
import { createMcpData, type McpMode } from "../mcp";
import { createDefaultMockState, sessionRecordKey, type MockServerState } from "../mock-transport";
import { createTourAppState, createTourDevicesPreset, createTourPairPreset, createTourPhonePreset } from "../tour/state";
import {
  createEmptyVoiceProviders,
  createFullVoiceProviders,
  createVoiceProviders,
  createVoiceSplitScreens,
  type VoiceTranscribeMock,
} from "../voice";
import {
  DEFAULT_SCENARIO_ID,
  getScenarioMeta,
  isScenarioId,
  PREVIEW_SCENARIO_META,
  type PreviewDesktopUpdatePreset,
  type PreviewScenarioGroup,
  type PreviewScenarioId,
  type PreviewScenarioMeta,
  type PreviewVoicePreset,
} from "./meta";

export {
  DEFAULT_SCENARIO_ID,
  getScenarioMeta,
  isScenarioId,
  PREVIEW_SCENARIO_META,
  type PreviewDesktopUpdatePreset,
  type PreviewScenarioGroup,
  type PreviewScenarioId,
  type PreviewScenarioMeta,
  type PreviewVoicePreset,
};

export interface PreviewScenario extends PreviewScenarioMeta {
  createState(clock?: Clock): MockServerState;
  createCloudPreset?(): CloudScenarioPreset;
}

function replaceSessions(state: MockServerState, records: readonly SessionRecord[]): MockServerState {
  state.sessions.clear();
  for (const record of records) {
    state.sessions.set(sessionRecordKey(record.summary.source, record.summary.id), record);
  }
  const claudeCount = records.filter((r) => r.summary.source === "claude").length;
  const codexCount = records.filter((r) => r.summary.source === "codex").length;
  state.settings = { ...state.settings, claudeSessionCount: claudeCount, codexSessionCount: codexCount };
  return state;
}

function setSchedules(state: MockServerState, fixture: ScheduleFixture): MockServerState {
  state.schedules = fixture.list;
  state.scheduleRuns = fixture.runs;
  return state;
}

function populateRichSettings(state: MockServerState, clock: Clock): MockServerState {
  const acp = createFullAcpAgents(clock);
  const plugins = createFullPlugins();
  const chat = createInstantChatData(clock);
  state.accounts = createFullAccounts(clock);
  state.quota = createFullQuota(clock);
  state.accountLimitEvents = createFullAccountLimitEvents(clock);
  state.acpAgents = acp.list;
  state.acpCheckDetails = acp.checkDetails;
  state.plugins = plugins;
  state.settings = { ...state.settings, plugins: plugins.plugins };
  state.serverInfo = { ...state.serverInfo, plugins: plugins.plugins };
  setSchedules(state, createScheduleFixture(clock));
  state.notifyConfig = createFullNotifyConfig();
  state.chatProvider = chat.provider;
  state.chats = chat.chats;
  state.apiChats = chat.apiChats;
  state.fs = createRichSyntheticFs(clock);
  state.voiceProviders = createVoiceProviders(clock);
  return state;
}

/** The default workspace with its composer's transcription route answering as `transcribe` says. */
function voiceWorkspace(clock: Clock, transcribe: Partial<VoiceTranscribeMock> = {}): MockServerState {
  const state = replaceSessions(populateRichSettings(createDefaultMockState(clock), clock), createWorkspaceSessions(clock));
  state.voiceTranscribe = { ...state.voiceTranscribe, ...transcribe };
  return state;
}

function mcpSettings(clock: Clock, mode: McpMode) {
  return Object.assign(populateRichSettings(createDefaultMockState(clock), clock), createMcpData(clock, mode));
}

/** The settings with the workspace's sessions behind them, so the tasks that name a session find it. */
function schedulesSettings(clock: Clock): MockServerState {
  const sessions = [createUncheckedSession(clock), ...createWorkspaceSessions(clock)];
  const state = replaceSessions(populateRichSettings(createDefaultMockState(clock), clock), sessions);
  // One run's session is still in the turn the run started.
  const working = state.sessions.get(RUNNING_SESSION)!;
  working.summary = {
    ...working.summary,
    asking: false,
    activity: "working",
    resident: createResident({ phase: "working", turnStartedAt: clock.minutesAgo(6) }),
  };
  return state;
}

const BUILDERS: Record<PreviewScenarioId, (clock: Clock) => MockServerState> = {
  "workspace-default": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    return replaceSessions(state, createWorkspaceSessions(clock));
  },

  "session-streaming": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    return replaceSessions(state, createStreamingSessions(clock));
  },

  "session-tools": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    return replaceSessions(state, createToolShowcaseSessions(clock));
  },

  "session-turn-running": (clock) => {
    const state = createDefaultMockState(clock);
    state.modelsBySource = {
      ...state.modelsBySource,
      acp: {
        source: "cache",
        defaultPermission: "auto",
        models: [{ id: "Model A", label: "Model A", efforts: ["low", "medium", "high"], defaultEffort: "medium" }],
        permissions: [
          { id: "auto", label: "Auto", description: "Prompt on sensitive tool calls" },
          { id: "plan", label: "Plan", description: "No file writes" },
        ],
      },
    };
    return replaceSessions(state, createTurnRunningSessions(clock));
  },

  "session-thinking-tail": (clock) =>
    applyModelABranding(replaceSessions(createDefaultMockState(clock), createRunningStepsSessions(clock))),

  "session-prose-after-running": (clock) =>
    applyModelABranding(replaceSessions(createDefaultMockState(clock), createRunningStepsSessions(clock))),

  "session-capsule-mixed": (clock) =>
    applyModelABranding(replaceSessions(createDefaultMockState(clock), createRunningStepsSessions(clock))),

  "session-steps-only-bubble": (clock) => {
    const state = applyModelABranding(
      replaceSessions(createDefaultMockState(clock), createStepsOnlyBubbleSessions(clock)),
    );
    state.prefs = { ...state.prefs, transcriptStyle: "bubble" };
    state.screens = createStepsOnlySplitScreens(clock);
    return state;
  },

  "session-background": (clock) => replaceSessions(createDefaultMockState(clock), createBackgroundSessions(clock)),

  "session-approvals": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    return replaceSessions(state, createApprovalSessions(clock));
  },

  "session-approval-only": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    return replaceSessions(state, createApprovalOnlySessions(clock));
  },

  "session-cross-agent": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    return replaceSessions(state, createCrossAgentSessions(clock));
  },

  "session-long-history": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    return replaceSessions(state, createLongHistorySessions(clock));
  },

  "session-many-inputs": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    state.screens = createManyInputsScreens(clock);
    return replaceSessions(state, createManyInputsSessions(clock));
  },

  "session-errors": (clock) => {
    const state = createDefaultMockState(clock);
    return replaceSessions(state, createErrorSessions(clock));
  },

  "session-schedules": schedulesSettings,

  "session-auto-mode": schedulesSettings,

  "session-new": (clock) => populateRichSettings(createDefaultMockState(clock), clock),

  "session-new-fallback": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    const gateway = state.accounts.accounts.find((a) => a.id === "acct-claude-team");
    if (gateway) {
      state.accounts = {
        ...state.accounts,
        accounts: [gateway],
        defaultAccountId: gateway.id,
      };
    }
    state.composerPrefs = { defaults: {}, sessions: {} };
    state.modelsBySource = {
      ...state.modelsBySource,
      claude: {
        source: "fallback",
        models: [
          { id: "fable", label: "fable (latest)", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
          { id: "opus", label: "opus (latest)", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
          { id: "sonnet", label: "sonnet (latest)", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
          { id: "haiku", label: "haiku (latest)", efforts: [], defaultEffort: null },
        ],
        hidden: 0,
      },
    };
    return state;
  },

  "voice-idle": (clock) => voiceWorkspace(clock),
  "voice-recording": (clock) => voiceWorkspace(clock),
  "voice-transcribing": (clock) => voiceWorkspace(clock, { holdMs: Number.POSITIVE_INFINITY }),
  "voice-error": (clock) => voiceWorkspace(clock, { answer: "invalid_key", holdMs: 300 }),
  "voice-error-no-key": (clock) => voiceWorkspace(clock, { answer: "missing_key", holdMs: 300 }),
  "voice-error-credit": (clock) => voiceWorkspace(clock, { answer: "out_of_credit", holdMs: 300 }),
  "voice-error-network": (clock) => voiceWorkspace(clock, { answer: "network", holdMs: 300 }),
  "voice-too-short": (clock) => voiceWorkspace(clock),
  "voice-mic-denied": (clock) => voiceWorkspace(clock),
  "voice-recorder-unloaded": (clock) => voiceWorkspace(clock),
  "voice-insecure": (clock) => voiceWorkspace(clock),
  "voice-no-provider": (clock) => {
    const state = voiceWorkspace(clock);
    state.voiceProviders = createEmptyVoiceProviders();
    return state;
  },
  "voice-split": (clock) => {
    // Held long enough for a spec to move to the other composer while it transcribes.
    const state = voiceWorkspace(clock, { holdMs: 2_500 });
    state.screens = createVoiceSplitScreens(clock);
    return state;
  },
  "voice-unreachable": (clock) => {
    const state = voiceWorkspace(clock);
    state.voiceProvidersDown = true;
    return state;
  },
  "voice-reloaded": (clock) => voiceWorkspace(clock),

  "instant-chat": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    return state;
  },

  "workspace-split": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    const split = createSplitWorkspaceData(clock);
    state.screens = split.screens;
    state.terminals = split.terminals;
    state.fs = split.fs;
    return state;
  },

  "list-showcase": (clock) => createDefaultMockState(clock),

  "settings-general": (clock) => populateRichSettings(createDefaultMockState(clock), clock),

  "settings-multi-device": (clock) => createMultiDeviceSettingsState(clock),

  "settings-accounts": (clock) => populateRichSettings(createDefaultMockState(clock), clock),

  "accounts-quota-alerts": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    const alerts = createQuotaAlertsData(clock);
    state.accounts = alerts.accounts;
    state.quota = alerts.quota;
    state.accountLimitEvents = alerts.limitEvents;
    return state;
  },

  "accounts-quota-layout": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    const layout = createQuotaLayoutData(clock);
    state.accounts = layout.accounts;
    state.quota = layout.quota;
    state.accountLimitEvents = layout.limitEvents;
    return state;
  },

  "accounts-empty": (clock) => {
    const state = createDefaultMockState(clock);
    state.accounts = {
      accounts: [],
      defaultAccountId: null,
      defaultCodexAccountId: null,
      defaultAgyAccountId: null,
      local: {
        claude: { state: "signed_in", rest: [], isDefault: true },
        codex: { state: "signed_in", rest: [], isDefault: true },
        agy: { state: "signed_in", rest: [], isDefault: true },
      },
    };
    state.quota = { claude: null, codex: null, agy: null, accounts: [] };
    state.accountLimitEvents = { events: [] };
    state.acpAgents = { agents: [], presets: [] };
    return state;
  },

  "settings-mcp-empty": (clock) => mcpSettings(clock, "empty"),
  "settings-mcp": (clock) => mcpSettings(clock, "mixed"),
  "settings-mcp-checking": (clock) => mcpSettings(clock, "checking"),
  "settings-mcp-error": (clock) => mcpSettings(clock, "error"),
  "settings-mcp-long": (clock) => mcpSettings(clock, "long"),

  "settings-voice": (clock) => populateRichSettings(createDefaultMockState(clock), clock),

  "settings-voice-empty": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    state.voiceProviders = createEmptyVoiceProviders();
    return state;
  },

  "settings-voice-edit": (clock) => populateRichSettings(createDefaultMockState(clock), clock),

  "settings-voice-full": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    state.voiceProviders = createFullVoiceProviders(clock);
    return state;
  },

  "settings-access": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    state.authStatus = {
      ...state.authStatus,
      authOff: false,
      authRequired: true,
    };
    state.authSessions = createFullAuthSessions(clock);
    state.cloudStatus = createLinkedCloudStatus(clock);
    return state;
  },

  "settings-access-single": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    state.authStatus = {
      ...state.authStatus,
      authOff: false,
      authRequired: true,
    };
    state.authSessions = {
      sessions: createFullAuthSessions(clock).sessions.filter((session) => session.current),
    };
    state.cloudStatus = createLinkedCloudStatus(clock);
    return state;
  },

  "settings-schedules": schedulesSettings,

  "settings-schedules-old-device": (clock) => {
    const state = schedulesSettings(clock);
    state.schedulesRoute = "absent";
    return state;
  },

  "settings-schedules-error": (clock) => {
    const state = schedulesSettings(clock);
    state.schedulesRoute = "error";
    return state;
  },

  "settings-schedules-many": (clock) => {
    const state = schedulesSettings(clock);
    const { schedules } = state.schedules;
    // Fifty and more: every task again, under new names, until the list is long.
    const more = Array.from({ length: 50 }, (_, i) => {
      const from = schedules[i % schedules.length]!;
      return { ...from, id: `${from.id}-${i}`, name: `${from.name} ${i + 2}` };
    });
    state.schedules = { ...state.schedules, schedules: [...schedules, ...more], total: schedules.length + more.length };
    return state;
  },

  "settings-schedules-other-clock": (clock) =>
    setSchedules(schedulesSettings(clock), createScheduleFixture({ ...clock, deviceAheadMinutes: -3 * 60 })),

  "settings-schedules-empty": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    state.schedules = { schedules: [], total: 0, unsupported: [] };
    return state;
  },

  "desktop-updates": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    state.authStatus = { ...state.authStatus, desktopApp: true };
    return state;
  },

  "alerts-local": (clock) => {
    const state = populateRichSettings(createDefaultMockState(clock), clock);
    state.authStatus = { ...state.authStatus, desktopApp: true };
    state.toolsReport = createOutdatedToolsReport();
    state.setupProgress = {
      ...state.setupProgress,
      dismissed: false,
      startedAt: null,
      finishedAt: null,
      steps: { first: "pending", tools: "pending", where: "pending", wrap: "pending" },
    };
    state.prefs = { ...state.prefs, archivedRetention: "7d" };
    state.versionDriftTo = "0.2.154+preview";
    return state;
  },

  "empty-fresh": (clock) => {
    const state = createDefaultMockState(clock);
    state.sessions.clear();
    state.recentCwds = [];
    state.recentFolders = { folders: [] };
    state.terminals = { terminals: [] };
    state.chats = { chats: [] };
    state.apiChats.clear();
    state.plugins = { plugins: [] };
    state.schedules = { schedules: [], total: 0, unsupported: [] };
    state.screens = { listRevision: 1, screens: [] };
    state.settings = { ...state.settings, claudeSessionCount: 0, codexSessionCount: 0, plugins: [] };
    state.serverInfo = { ...state.serverInfo, plugins: [] };
    return state;
  },

  "error-offline": (clock) => {
    const state = createDefaultMockState(clock);
    replaceSessions(state, createErrorSessions(clock));
    state.connectionMode = "offline-copy";
    return state;
  },

  "error-boundary": (clock) => createDefaultMockState(clock),

  "cloud-devices": (clock) => createDefaultMockState(clock),
  "cloud-empty-devices": (clock) => createDefaultMockState(clock),
  "cloud-outdated": (clock) => createDefaultMockState(clock),
  "cloud-security-alerts": (clock) => createDefaultMockState(clock),
  "cloud-account": (clock) => createDefaultMockState(clock),
  "cloud-pairing": (clock) => createDefaultMockState(clock),
  "cloud-pairing-failed": (clock) => createDefaultMockState(clock),
  "cloud-hub-offline": (clock) => createDefaultMockState(clock),
  "cloud-second-computer": (clock) => createDefaultMockState(clock),
  "cloud-second-computer-offline": (clock) => createDefaultMockState(clock),
  "cloud-passkey-only": (clock) => createDefaultMockState(clock),
  "cloud-link-done": (clock) => createDefaultMockState(clock),
  "cloud-sign-in": (clock) => createDefaultMockState(clock),
  "cloud-email-sign-in": (clock) => createDefaultMockState(clock),
  "cloud-email-sign-in-used": (clock) => createDefaultMockState(clock),

  "tour-app": createTourAppState,
  "tour-devices": createTourAppState,
  "tour-phone": createTourAppState,
  "tour-pair": createTourAppState,
};

const CLOUD_BUILDERS: Partial<Record<PreviewScenarioId, () => CloudScenarioPreset>> = {
  "cloud-devices": createCloudDevicesPreset,
  "cloud-empty-devices": createCloudEmptyDevicesPreset,
  "cloud-outdated": createCloudOutdatedPreset,
  "cloud-security-alerts": createCloudSecurityAlertsPreset,
  "cloud-account": createCloudAccountPreset,
  "cloud-pairing": createCloudPairingPreset,
  "cloud-pairing-failed": createCloudPairingFailedPreset,
  "cloud-hub-offline": createCloudHubOfflinePreset,
  "cloud-second-computer": createCloudSecondComputerPreset,
  "cloud-second-computer-offline": createCloudSecondComputerOfflinePreset,
  "cloud-passkey-only": createCloudPasskeyOnlyPreset,
  "cloud-link-done": createCloudPasskeyOnlyPreset,
  "cloud-sign-in": createCloudSignInPreset,
  "cloud-email-sign-in": createCloudEmailSignInPreset,
  "cloud-email-sign-in-used": createCloudEmailSignInUsedPreset,
  "tour-devices": createTourDevicesPreset,
  "tour-phone": createTourPhonePreset,
  "tour-pair": createTourPairPreset,
};

export const PREVIEW_SCENARIOS: readonly PreviewScenario[] = PREVIEW_SCENARIO_META.map((meta) => {
  const cloudBuilder = CLOUD_BUILDERS[meta.id];
  return {
    ...meta,
    createState: (clock: Clock = createClock()) => BUILDERS[meta.id](clock),
    ...(cloudBuilder ? { createCloudPreset: cloudBuilder } : {}),
  };
});

const SCENARIO_MAP = new Map<PreviewScenarioId, PreviewScenario>(
  PREVIEW_SCENARIOS.map((scenario) => [scenario.id, scenario]),
);

export function getScenario(id: string | null | undefined): PreviewScenario {
  const resolved = isScenarioId(id) ? id : DEFAULT_SCENARIO_ID;
  return SCENARIO_MAP.get(resolved)!;
}
