import { createClock, type Clock } from "../datasets/common";
import { createDefaultMockState, type MockServerState } from "../mock-transport";
import {
  DEFAULT_SCENARIO_ID,
  getScenarioMeta,
  isScenarioId,
  PREVIEW_SCENARIO_META,
  type PreviewScenarioGroup,
  type PreviewScenarioId,
  type PreviewScenarioMeta,
} from "./meta";

export {
  DEFAULT_SCENARIO_ID,
  getScenarioMeta,
  isScenarioId,
  PREVIEW_SCENARIO_META,
  type PreviewScenarioGroup,
  type PreviewScenarioId,
  type PreviewScenarioMeta,
};

export interface PreviewScenario extends PreviewScenarioMeta {
  createState(clock?: Clock): MockServerState;
}

const BUILDERS: Record<PreviewScenarioId, (clock: Clock) => MockServerState> = {
  "workspace-default": (clock) => createDefaultMockState(clock),
  "session-new": (clock) => createDefaultMockState(clock),
  "settings-general": (clock) => createDefaultMockState(clock),
  "settings-accounts": (clock) => createDefaultMockState(clock),
  "empty-fresh": (clock) => {
    const state = createDefaultMockState(clock);
    state.sessions.clear();
    state.recentCwds = [];
    state.recentFolders = { folders: [] };
    state.terminals = { terminals: [] };
    state.chats = { chats: [] };
    state.settings = { ...state.settings, claudeSessionCount: 0, codexSessionCount: 0 };
    return state;
  },
};

export const PREVIEW_SCENARIOS: readonly PreviewScenario[] = PREVIEW_SCENARIO_META.map((meta) => ({
  ...meta,
  createState: (clock: Clock = createClock()) => BUILDERS[meta.id](clock),
}));

const SCENARIO_MAP = new Map<PreviewScenarioId, PreviewScenario>(
  PREVIEW_SCENARIOS.map((scenario) => [scenario.id, scenario]),
);

export function getScenario(id: string | null | undefined): PreviewScenario {
  const resolved = isScenarioId(id) ? id : DEFAULT_SCENARIO_ID;
  return SCENARIO_MAP.get(resolved)!;
}
