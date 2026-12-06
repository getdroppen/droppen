/**
 * Lightweight preview scenario metadata without app imports so the preview
 * entrypoint can parse URL params and resolve routes before loading the app.
 */

export type PreviewScenarioId =
  | "workspace-default"
  | "session-new"
  | "settings-general"
  | "settings-accounts"
  | "empty-fresh";

export type PreviewScenarioGroup = "workspace" | "settings" | "states";

export interface PreviewScenarioMeta {
  readonly id: PreviewScenarioId;
  readonly label: string;
  readonly group: PreviewScenarioGroup;
  readonly description: string;
  readonly defaultRoute: string;
}

export const DEFAULT_SCENARIO_ID: PreviewScenarioId = "workspace-default";

export const PREVIEW_SCENARIO_META: readonly PreviewScenarioMeta[] = [
  {
    id: "workspace-default",
    label: "Default workspace",
    group: "workspace",
    description: "Multi-project sessions across Claude Code, Codex, and ACP",
    defaultRoute: "/sessions/claude/sess-checkout-retry",
  },
  {
    id: "session-new",
    label: "New session",
    group: "workspace",
    description: "Composer with recent directories, models, accounts, and ACP agents",
    defaultRoute: "/sessions/new",
  },
  {
    id: "settings-general",
    label: "Settings · General",
    group: "settings",
    description: "Full settings shell opened on General preferences",
    defaultRoute: "/settings",
  },
  {
    id: "settings-accounts",
    label: "Settings · Agents & accounts",
    group: "settings",
    description: "Synthetic Claude, Codex, quota readings, and ACP agent config",
    defaultRoute: "/settings?section=accounts",
  },
  {
    id: "empty-fresh",
    label: "Empty workspace",
    group: "states",
    description: "Fresh instance with zero sessions, zero chats, and empty states",
    defaultRoute: "/sessions",
  },
];

const BY_ID = new Map<string, PreviewScenarioMeta>(
  PREVIEW_SCENARIO_META.map((entry) => [entry.id, entry]),
);

export function isScenarioId(value: string | null | undefined): value is PreviewScenarioId {
  return typeof value === "string" && BY_ID.has(value);
}

export function getScenarioMeta(id: string | null | undefined): PreviewScenarioMeta {
  return (id ? BY_ID.get(id) : undefined) ?? BY_ID.get(DEFAULT_SCENARIO_ID)!;
}
