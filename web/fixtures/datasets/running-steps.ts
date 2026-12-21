/**
 * Synthetic preview fixtures for trailing thinking rows, mixed running step
 * capsules, and unfinished calls followed by assistant prose.
 * 100% synthetic data; every model/brand name is strictly "Model A".
 */
import type { MockServerState } from "../mock-transport";
import { type Clock, createClock, SYNTHETIC_PROJECTS } from "./common";
import {
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionRecord,
  type TranscriptItem,
} from "./sessions";

const MODEL_A = "Model A";

function modelARecord(
  summary: ReturnType<typeof createSessionSummary>,
  items: TranscriptItem[],
): SessionRecord {
  return createSessionRecord(summary, items, {
    account: null,
    claudeRoot: null,
    cliChoice: {
      model: MODEL_A,
      effort: "medium",
      permission: "auto",
      at: summary.updatedAt,
    },
    peek: {
      model: MODEL_A,
      effort: "medium",
    },
    contextTokens: 28_400,
  });
}

/**
 * Working ACP session whose trailing item is a thinking row (preceded by a
 * 3-step collapsed group with N=0 running and a completed shell call).
 */
export function createThinkingTailSession(clock: Clock = createClock()): SessionRecord {
  const summary = createSessionSummary(
    {
      id: "sess-thinking-tail",
      source: "acp",
      acpAgent: "model-a",
      title: "Verify retry backoff and timeout bounds",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/retry-bounds",
      activity: "working",
      status: "running",
      pinned: true,
      resident: createResident({
        phase: "working",
        turnStartedAt: clock.isoOffset(-42_000),
      }),
      updatedAt: clock.isoOffset(-2_000),
      createdAt: clock.minutesAgo(8),
    },
    clock,
  );
  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Check the backoff ceiling in src/retry.ts and confirm the max retry delay stays within 15 seconds.",
      timestamp: clock.isoOffset(-45_000),
    }),
    // 3 completed steps -> folded into a collapsed StepGroup (N=0 running, live=true)
    createTranscriptItem({
      role: "assistant",
      kind: "thinking",
      model: MODEL_A,
      text: "Read the retry policy definition first and search every call site before checking the boundary tests.",
      timestamp: clock.isoOffset(-40_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "read",
      toolUseId: "tu-think-read",
      text: "src/retry.ts",
      timestamp: clock.isoOffset(-36_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "read",
      resultOf: "tu-think-read",
      text: "Read 24 lines",
      timestamp: clock.isoOffset(-35_780),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "grep",
      toolUseId: "tu-think-grep",
      text: "maxDelayMs",
      meta: "src/",
      timestamp: clock.isoOffset(-30_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "grep",
      resultOf: "tu-think-grep",
      text: "4 matches in 2 files",
      timestamp: clock.isoOffset(-22_000),
    }),
    // Latest completed tool_use -> kept outside fold by liveTailCut
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-think-shell",
      text: "pnpm --filter shop-api test src/retry.test.ts",
      detail: "pnpm --filter shop-api test src/retry.test.ts",
      timestamp: clock.isoOffset(-16_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "shell",
      resultOf: "tu-think-shell",
      meta: "exit 0",
      text: "4 tests passed",
      timestamp: clock.isoOffset(-15_320),
    }),
    // Trailing in-progress thinking row (last item in window)
    createTranscriptItem({
      role: "assistant",
      kind: "thinking",
      model: MODEL_A,
      text: "Verifying the webhook retry schedule and timeout boundary so the capped delay and jitter window stay inside limits before writing the summary.",
      timestamp: clock.isoOffset(-12_000),
    }),
  ];
  return modelARecord(summary, items);
}

/**
 * Working ACP session with a collapsed StepGroup containing unfinished tool
 * calls followed by assistant prose (the group is no longer live, yet still
 * reports its active in-turn running calls).
 */
export function createProseAfterRunningSession(clock: Clock = createClock()): SessionRecord {
  const summary = createSessionSummary(
    {
      id: "sess-prose-after-running",
      source: "acp",
      acpAgent: "model-a",
      title: "Run integration checks alongside summary",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/retry-bounds",
      activity: "working",
      status: "running",
      pinned: true,
      resident: createResident({
        phase: "working",
        turnStartedAt: clock.isoOffset(-48_000),
      }),
      updatedAt: clock.isoOffset(-1_000),
      createdAt: clock.minutesAgo(9),
    },
    clock,
  );
  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Run the integration tests and typecheck in parallel, and explain which modules this change affects.",
      timestamp: clock.isoOffset(-50_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "read",
      toolUseId: "tu-prose-read",
      text: "src/webhook.ts",
      timestamp: clock.isoOffset(-46_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "read",
      resultOf: "tu-prose-read",
      text: "Read 40 lines",
      timestamp: clock.isoOffset(-45_700),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "edit",
      toolUseId: "tu-prose-edit",
      text: "src/webhook.ts",
      timestamp: clock.isoOffset(-40_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "edit",
      resultOf: "tu-prose-edit",
      text: "Updated src/webhook.ts",
      timestamp: clock.isoOffset(-39_500),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-prose-run-1",
      text: "pnpm --filter shop-api test:integration",
      detail: "pnpm --filter shop-api test:integration",
      timestamp: clock.isoOffset(-28_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-prose-run-2",
      text: "pnpm --filter shop-api typecheck",
      detail: "pnpm --filter shop-api typecheck",
      timestamp: clock.isoOffset(-16_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      model: MODEL_A,
      text: "This change only touches webhook retry scheduling and its boundary unit tests. The integration suite and typecheck in the step group above are still running; I will report once they finish.",
      timestamp: clock.isoOffset(-8_000),
    }),
  ];
  return modelARecord(summary, items);
}

/**
 * Working ACP session with a collapsed StepGroup holding failed, rejected, and
 * running calls together, followed by a trailing active running tool row.
 */
export function createCapsuleMixedSession(clock: Clock = createClock()): SessionRecord {
  const summary = createSessionSummary(
    {
      id: "sess-capsule-mixed",
      source: "acp",
      acpAgent: "model-a",
      title: "Run full shop-api verification suite",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/retry-bounds",
      activity: "working",
      status: "running",
      pinned: true,
      resident: createResident({
        phase: "working",
        turnStartedAt: clock.isoOffset(-60_000),
      }),
      updatedAt: clock.isoOffset(-1_000),
      createdAt: clock.minutesAgo(12),
    },
    clock,
  );
  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Run the full shop-api verification: inspect timeout cases, check permission boundaries, and run integration checks in parallel.",
      timestamp: clock.isoOffset(-64_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "read",
      toolUseId: "tu-mix-read",
      text: "src/retry.ts",
      timestamp: clock.isoOffset(-60_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "read",
      resultOf: "tu-mix-read",
      text: "Read 24 lines",
      timestamp: clock.isoOffset(-59_800),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "edit",
      toolUseId: "tu-mix-edit",
      text: "src/retry.ts",
      timestamp: clock.isoOffset(-52_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "edit",
      resultOf: "tu-mix-edit",
      text: "Updated src/retry.ts",
      timestamp: clock.isoOffset(-51_600),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-mix-fail",
      text: "pnpm --filter shop-api test -- --grep timeout",
      detail: "pnpm --filter shop-api test -- --grep timeout",
      timestamp: clock.isoOffset(-44_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "shell",
      resultOf: "tu-mix-fail",
      isError: true,
      meta: "exit 1",
      text: "AssertionError: expected 15000 to be <= 10000",
      timestamp: clock.isoOffset(-41_200),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "write",
      toolUseId: "tu-mix-reject",
      text: "/etc/hosts.preview",
      timestamp: clock.isoOffset(-35_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "write",
      resultOf: "tu-mix-reject",
      isError: true,
      text: "Permission denied by user",
      timestamp: clock.isoOffset(-34_500),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-mix-run-1",
      text: "pnpm --filter shop-api test:integration",
      detail: "pnpm --filter shop-api test:integration",
      timestamp: clock.isoOffset(-22_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-mix-run-2",
      text: "pnpm --filter shop-api lint",
      detail: "pnpm --filter shop-api lint",
      timestamp: clock.isoOffset(-12_000),
    }),
    // Trailing active running shell call kept outside the fold by liveTailCut (12s elapsed)
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-mix-tail",
      text: "pnpm --filter shop-api test:integration -- --grep retry",
      detail: "pnpm --filter shop-api test:integration -- --grep retry",
      timestamp: clock.isoOffset(-12_000),
    }),
  ];
  return modelARecord(summary, items);
}

/**
 * Completed counterpart (idle session) of the mixed capsule, shell row, and
 * thinking row so screenshots can compare active vs settled states cleanly.
 */
export function createCompletedStepsSession(clock: Clock = createClock()): SessionRecord {
  const summary = createSessionSummary(
    {
      id: "sess-steps-completed",
      source: "acp",
      acpAgent: "model-a",
      title: "Full shop-api verification (completed)",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/retry-bounds",
      activity: "idle",
      status: "idle",
      pinned: true,
      resident: createResident({ phase: "idle" }),
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.minutesAgo(15),
    },
    clock,
  );
  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Run the full shop-api verification: inspect timeout cases, check permission boundaries, and run integration checks in parallel.",
      timestamp: clock.isoOffset(-120_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "read",
      toolUseId: "tu-done-read",
      text: "src/retry.ts",
      timestamp: clock.isoOffset(-114_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "read",
      resultOf: "tu-done-read",
      text: "Read 24 lines",
      timestamp: clock.isoOffset(-113_800),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "edit",
      toolUseId: "tu-done-edit",
      text: "src/retry.ts",
      timestamp: clock.isoOffset(-106_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "edit",
      resultOf: "tu-done-edit",
      text: "Updated src/retry.ts",
      timestamp: clock.isoOffset(-105_600),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-done-fail",
      text: "pnpm --filter shop-api test -- --grep timeout",
      detail: "pnpm --filter shop-api test -- --grep timeout",
      timestamp: clock.isoOffset(-98_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "shell",
      resultOf: "tu-done-fail",
      isError: true,
      meta: "exit 1",
      text: "AssertionError: expected 15000 to be <= 10000",
      timestamp: clock.isoOffset(-95_200),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "write",
      toolUseId: "tu-done-reject",
      text: "/etc/hosts.preview",
      timestamp: clock.isoOffset(-89_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "write",
      resultOf: "tu-done-reject",
      isError: true,
      text: "Permission denied by user",
      timestamp: clock.isoOffset(-88_500),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-done-run-1",
      text: "pnpm --filter shop-api test:integration",
      detail: "pnpm --filter shop-api test:integration",
      timestamp: clock.isoOffset(-78_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "shell",
      resultOf: "tu-done-run-1",
      meta: "exit 0",
      text: "18 integration tests passed",
      timestamp: clock.isoOffset(-70_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-done-run-2",
      text: "pnpm --filter shop-api lint",
      detail: "pnpm --filter shop-api lint",
      timestamp: clock.isoOffset(-68_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "shell",
      resultOf: "tu-done-run-2",
      meta: "exit 0",
      text: "0 lint warnings",
      timestamp: clock.isoOffset(-66_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      model: MODEL_A,
      text: "All verification checks are complete. Final build and reasoning notes follow below.",
      timestamp: clock.isoOffset(-60_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      model: MODEL_A,
      toolName: "shell",
      toolUseId: "tu-done-tail",
      text: "pnpm --filter shop-api test:integration -- --grep retry",
      detail: "pnpm --filter shop-api test:integration -- --grep retry",
      timestamp: clock.isoOffset(-50_000),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "shell",
      resultOf: "tu-done-tail",
      meta: "exit 0",
      text: "All retry checks passed",
      timestamp: clock.isoOffset(-38_000),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "thinking",
      model: MODEL_A,
      text: "Verified the webhook retry schedule and timeout boundary; capped delay and jitter stay inside limits.",
      timestamp: clock.isoOffset(-32_000),
    }),
  ];
  return modelARecord(summary, items);
}

/** Scrub model and agent names in mock state so only "Model A" appears. */
export function applyModelABranding(state: MockServerState): MockServerState {
  const modelEntry = {
    id: MODEL_A,
    label: MODEL_A,
    efforts: ["low", "medium", "high"],
    defaultEffort: "medium",
  };
  state.modelsBySource = {
    claude: { source: "cache", defaultPermission: "auto", models: [modelEntry] },
    codex: { source: "cache", defaultPermission: "auto", models: [modelEntry] },
    agy: { source: "cache", defaultPermission: "auto", models: [modelEntry] },
    acp: { source: "cache", defaultPermission: "auto", models: [modelEntry] },
    "acp:model-a": { source: "cache", defaultPermission: "auto", models: [modelEntry] },
  };
  state.composerPrefs = {
    defaults: {
      claude: { model: MODEL_A, effort: "medium", permission: "auto" },
      codex: { model: MODEL_A, effort: "medium", permission: "auto" },
      "acp:model-a": { model: MODEL_A, effort: "medium", permission: "auto" },
    },
    sessions: {},
  };
  state.acpAgents = {
    agents: [
      {
        id: "model-a",
        name: MODEL_A,
        command: "model-a-cli",
        args: ["--stdio"],
        envNames: [],
        note: "Synthetic Model A agent",
      },
    ],
    presets: [],
  };
  return state;
}

export function createRunningStepsSessions(clock: Clock = createClock()): SessionRecord[] {
  return [
    createThinkingTailSession(clock),
    createProseAfterRunningSession(clock),
    createCapsuleMixedSession(clock),
    createCompletedStepsSession(clock),
  ];
}
