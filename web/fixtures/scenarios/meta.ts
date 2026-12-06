/**
 * Lightweight preview scenario metadata without app imports so the preview
 * entrypoint can parse URL params and resolve routes before loading the app.
 */

export type PreviewScenarioId =
  | "workspace-default"
  | "session-streaming"
  | "session-tools"
  | "session-approvals"
  | "session-cross-agent"
  | "session-long-history"
  | "session-errors"
  | "session-new"
  | "instant-chat"
  | "workspace-split"
  | "settings-general"
  | "settings-accounts"
  | "accounts-quota-alerts"
  | "accounts-empty"
  | "settings-access"
  | "settings-schedules"
  | "desktop-updates"
  | "alerts-local"
  | "empty-fresh"
  | "error-offline"
  | "error-boundary";

export type PreviewScenarioGroup = "sessions" | "workspace" | "settings" | "states";

export type PreviewDesktopUpdatePreset =
  | "ready"
  | "downloading"
  | "idle"
  | "translocated"
  | "package"
  | "problem-signature";

export interface PreviewScenarioMeta {
  readonly id: PreviewScenarioId;
  readonly label: string;
  readonly group: PreviewScenarioGroup;
  readonly description: string;
  readonly defaultRoute: string;
  readonly desktop?: boolean;
  readonly desktopUpdatePreset?: PreviewDesktopUpdatePreset;
  readonly crashMessage?: string;
}

export const DEFAULT_SCENARIO_ID: PreviewScenarioId = "workspace-default";

export const PREVIEW_SCENARIO_META: readonly PreviewScenarioMeta[] = [
  // --- Sessions ---
  {
    id: "workspace-default",
    label: "Default workspace",
    group: "sessions",
    description: "Multi-project sessions across Claude Code, Codex, ACP, and external read-only",
    defaultRoute: "/sessions/claude/sess-checkout-retry",
  },
  {
    id: "session-streaming",
    label: "Session · Streaming & Markdown",
    group: "sessions",
    description: "Live draft thinking tokens, KaTeX math, Mermaid diagram, diff, wide table, and attachments",
    defaultRoute: "/sessions/claude/sess-streaming-live",
  },
  {
    id: "session-tools",
    label: "Session · All tool states",
    group: "sessions",
    description: "Collapsed StepGroup, Claude/MCP/Codex/ACP tools, failed/rejected/running/background, 35-line fold",
    defaultRoute: "/sessions/claude/sess-tool-matrix",
  },
  {
    id: "session-approvals",
    label: "Session · Approvals & queue",
    group: "sessions",
    description: "Claude + ACP permission cards, single/multi-select questions, server queue, Turbo/fallback/rotation",
    defaultRoute: "/sessions/claude/sess-approvals-live",
  },
  {
    id: "session-cross-agent",
    label: "Session · Cross-agent & subagents",
    group: "sessions",
    description: "Cross-session messages, Droppen turn_end/waiting receipts, and Claude/Codex subagent lineage",
    defaultRoute: "/sessions/claude/sess-coordinator",
  },
  {
    id: "session-long-history",
    label: "Session · Long history (840)",
    group: "sessions",
    description: "840 items with bidirectional pagination, CompactDivider, CommandChip, search jump, and interrupt",
    defaultRoute: "/sessions/claude/sess-long-history",
  },
  {
    id: "session-errors",
    label: "Session · Errors, opening & copy",
    group: "sessions",
    description: "CLI failure banner, opening progress bar, offline read-only copy, and missing-copy states",
    defaultRoute: "/sessions/claude/sess-cli-error",
  },
  {
    id: "session-new",
    label: "New session composer",
    group: "sessions",
    description: "Composer with recent directories, models, efforts, permissions, accounts, and ACP agents",
    defaultRoute: "/sessions/new",
  },

  // --- Workspace & Chat ---
  {
    id: "instant-chat",
    label: "Instant chat (SSE)",
    group: "workspace",
    description: "Multi-turn API chat with live text/event-stream token replies",
    defaultRoute: "/chat/api/chat-api-release",
  },
  {
    id: "workspace-split",
    label: "Workspace · Split, Term, Files, Stats",
    group: "workspace",
    description: "3-pane split screen (session + interactive terminal + files) plus 7/30/90d usage stats",
    defaultRoute: "/screens/scr-dev-workspace",
  },

  // --- Settings & Accounts ---
  {
    id: "settings-general",
    label: "Settings · General (all 6 tabs)",
    group: "settings",
    description: "General preferences, retention, Bark notifications, and populated Access/Plugins/Schedules tabs",
    defaultRoute: "/settings",
  },
  {
    id: "settings-accounts",
    label: "Settings · Accounts, compact & ACP",
    group: "settings",
    description: "All 5 auto-compact states, Codex env, ACP ready/missing/unchecked, and shared limit log",
    defaultRoute: "/settings?section=accounts",
  },
  {
    id: "accounts-quota-alerts",
    label: "Accounts · Quota & alert states",
    group: "settings",
    description: "5h+weekly, weekly-only, no-data, 3d stale probe, expired /usage, 7d local, rest chips, signed-out local",
    defaultRoute: "/settings?section=accounts",
  },
  {
    id: "accounts-empty",
    label: "Accounts · Empty",
    group: "settings",
    description: "Zero configured Claude/Codex accounts and empty ACP presets",
    defaultRoute: "/settings?section=accounts",
  },
  {
    id: "settings-access",
    label: "Settings · Access & Cloud link",
    group: "settings",
    description: "Password auth, active sessions revocation, linked cloud status, remote access, and plugins",
    defaultRoute: "/settings?section=access",
  },
  {
    id: "settings-schedules",
    label: "Settings · Scheduled tasks",
    group: "settings",
    description: "Cron tasks across ok, skippedBusy, failed, and paused states with interactive CRUD",
    defaultRoute: "/settings?section=scheduled%20tasks",
  },
  {
    id: "desktop-updates",
    label: "Desktop · Updates & app settings",
    group: "settings",
    description: "Desktop bridge on /updates (ready/downloading/place/problem) + Settings → Desktop app",
    defaultRoute: "/updates",
    desktop: true,
    desktopUpdatePreset: "ready",
  },

  // --- States & Alerts ---
  {
    id: "alerts-local",
    label: "Alerts · Version drift & CLI tools",
    group: "states",
    description: "VersionBanner drift, archive retention, and missing/outdated CLI tool alerts (Desktop mode)",
    defaultRoute: "/sessions",
    desktop: true,
    desktopUpdatePreset: "idle",
  },
  {
    id: "empty-fresh",
    label: "Empty workspace",
    group: "states",
    description: "Fresh instance with zero sessions, folders, chats, terminals, plugins, or schedules",
    defaultRoute: "/sessions",
  },
  {
    id: "error-offline",
    label: "Offline read-only copy (503)",
    group: "states",
    description: "Offline machine read-only copy state where write requests return 503 machine_offline",
    defaultRoute: "/sessions/claude/sess-offline-copy",
  },
  {
    id: "error-boundary",
    label: "Error boundary crash recovery",
    group: "states",
    description: "Renders AppErrorBoundary fallback while keeping the preview switcher interactive outside it",
    defaultRoute: "/sessions",
    crashMessage: "Preview simulated render exception (AppErrorBoundary recovery test).",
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
