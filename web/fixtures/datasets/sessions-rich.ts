/**
 * Rich synthetic session scenario datasets covering streaming, full tool
 * matrices, approvals & queues, cross-session receipts & subagents, 840-item
 * paginated history with search jump, and error / opening / offline-copy states.
 */
import type { components } from "@/api/schema";
import type { PaneNode } from "@/app/pane-tree";
import {
  type Clock,
  createClock,
  OFFLINE_COPY_SEND_BLOCK_REASON,
  OFFLINE_NO_COPY_SEND_BLOCK_REASON,
  SYNTHETIC_HOST,
  SYNTHETIC_PROJECTS,
} from "./common";
import { UNCHECKED_ERROR, UNCHECKED_SESSION } from "./schedules";
import {
  createCoreSessions,
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionPermission,
  type SessionQuestion,
  type SessionRecord,
  type SessionSummary,
  type TranscriptItem,
} from "./sessions";

export const SYNTHETIC_CHART_PNG_PATH = `${SYNTHETIC_HOST.homeDir}/.droppen/uploads/preview-chart.png`;

/** Valid 64×40 four-bar synthetic PNG (155 bytes) for HostImage previews. */
export const SYNTHETIC_CHART_PNG_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAEAAAAAoCAIAAADBrGu+AAAAYklEQVR42u3PoQ2AMBCG0dpaJKKGNdiCrViDFZitGgYgDakoufC+/KcvLx3BS/fVsAEAAAD8CzCXpTEAAACAvqZ9bQwAAKAHcG75cQAA4wDvnwEAAAAAAAAAAAAAAHwHCN0FO8YiDeawcEsAAAAASUVORK5CYII=";

export function decodeBase64Bytes(base64: string): ArrayBuffer {
  const raw = atob(base64);
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i += 1) {
    bytes[i] = raw.charCodeAt(i);
  }
  return bytes.buffer;
}

/** Add an external read-only session to the core workspace list. */
export function createWorkspaceSessions(clock: Clock = createClock()): SessionRecord[] {
  const core = createCoreSessions(clock);
  const externalSummary = createSessionSummary(
    {
      id: "sess-external-audit",
      source: "claude",
      scope: "external",
      title: "External CLI session (read-only terminal trace)",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "main",
      updatedAt: clock.hoursAgo(3),
      createdAt: clock.hoursAgo(4),
      sizeBytes: 6_420,
    },
    clock,
  );
  const externalItems: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Check migration ordering in `migrations/` before tagging release.",
      timestamp: clock.hoursAgo(3),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "All 12 migrations have monotonic timestamps and clean down scripts.",
      timestamp: clock.hoursAgo(3),
    }),
  ];
  return [
    ...core,
    createSessionRecord(externalSummary, externalItems, {
      canSend: false,
      sendBlockReason: "Started outside Droppen — read-only transcript.",
      claudeRoot: "local",
    }),
  ];
}

/** One directory with overlapping activity, unread messages and background tasks. */
export function createBackgroundSessions(clock: Clock): SessionRecord[] {
  const rows: (Partial<SessionSummary> & Pick<SessionSummary, "id" | "title">)[] = [
    {
      id: "sess-bench",
      title: "Run benchmarks",
      status: "waiting",
      activity: "background",
      resident: createResident({ background: 3 }),
    },
    {
      id: "sess-retries",
      title: "Test retries for checkout webhooks after a gateway timeout",
      status: "running",
      activity: "working",
      unread: true,
      unreadCount: 2,
      resident: createResident({ phase: "working", background: 2, turnStartedAt: clock.minutesAgo(3) }),
    },
    {
      id: "sess-checks",
      title: "Check webhooks",
      status: "running",
      activity: "queued",
      resident: createResident({
        background: 1,
        queued: 1,
        queuedMessages: [{ id: "q-check", text: "Check the response headers.", steered: false }],
      }),
    },
    {
      id: "sess-timeout",
      title: "Choose a timeout",
      status: "running",
      activity: "working",
      asking: true,
      resident: createResident({ phase: "working", asking: true, background: 4 }),
    },
    { id: "sess-docs", title: "Update API docs" },
  ];
  return rows.map((row) => createSessionRecord(createSessionSummary({ source: "claude", ...row }, clock), []));
}

/**
 * Active streaming session with live `draft` thinking block and rich Markdown:
 * code diff, wide table, KaTeX math, Mermaid flowchart, inline host PNG, and
 * file attachment chip.
 */
export function createStreamingSessions(clock: Clock = createClock()): SessionRecord[] {
  const summary = createSessionSummary(
    {
      id: "sess-streaming-live",
      source: "claude",
      title: "Live streaming reply with KaTeX, Mermaid, diff, and attachments",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/retry-telemetry",
      accountId: "acct-claude-work",
      activity: "working",
      status: "running",
      pinned: true,
      resident: createResident({
        phase: "working",
        turnStartedAt: clock.minutesAgo(1),
      }),
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.minutesAgo(25),
      sizeBytes: 34_800,
    },
    clock,
  );

  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Summarize the jittered backoff formula, diagram the retry loop, include the diff and benchmark table, and attach the latency chart.",
      images: [SYNTHETIC_CHART_PNG_PATH],
      files: [{ name: "README.md", path: `${SYNTHETIC_PROJECTS.shopApi}/README.md` }],
      timestamp: clock.minutesAgo(4),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: [
        "### Bounded Half-Jitter Backoff",
        "",
        "For attempt $k \\ge 1$, base delay $b$, and cap $T_{\\max}$, the delay is sampled uniformly in the upper half:",
        "",
        "$$\\text{delay}(k) = \\min\\left(b \\cdot 2^{k-1},\\; T_{\\max}\\right) \\cdot \\left(\\frac{1}{2} + \\frac{u}{2}\\right), \\quad u \\sim \\mathcal{U}(0, 1)$$",
        "",
        "```mermaid",
        "flowchart LR",
        "  A[Webhook Request] --> B{HTTP Status}",
        "  B -->|2xx| C[Mark Delivered]",
        "  B -->|429 / 5xx| D[Compute Jitter Delay]",
        "  D -->|attempts < max| A",
        "  D -->|exhausted| E[Dead Letter Queue]",
        "```",
        "",
        "```diff",
        "- return Math.min(policy.baseDelayMs * 2 ** (attempt - 1), 15_000);",
        "+ const ceiling = Math.min(policy.baseDelayMs * 2 ** Math.max(0, attempt - 1), cap);",
        "+ return Math.round(ceiling * (0.5 + random() * 0.5));",
        "```",
        "",
        "| Attempt | Base (ms) | Ceiling (ms) | Min Jitter (ms) | Max Jitter (ms) | p50 Observed | p99 Observed |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
        "| 1 | 500 | 500 | 250 | 500 | 372 ms | 494 ms |",
        "| 2 | 500 | 1,000 | 500 | 1,000 | 748 ms | 988 ms |",
        "| 3 | 500 | 2,000 | 1,000 | 2,000 | 1,504 ms | 1,976 ms |",
        "| 4 | 500 | 4,000 | 2,000 | 4,000 | 3,012 ms | 3,960 ms |",
        "| 6 | 500 | 15,000 | 7,500 | 15,000 | 11,220 ms | 14,910 ms |",
        "",
        "Streaming the tail latency comparison and writing the final telemetry helper…",
      ].join("\n"),
      images: [SYNTHETIC_CHART_PNG_PATH],
      files: [{ name: "retry.ts", path: `${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts` }],
      timestamp: clock.minutesAgo(1),
    }),
  ];

  const streamingRecord = createSessionRecord(summary, items, {
    contextTokens: 54_100,
    initialDraft: [{ index: 0, kind: "thinking", thinkingTokens: 248 }],
  });

  return [streamingRecord, ...createCoreSessions(clock)];
}

/**
 * Tool matrix session covering Claude, MCP, Codex, and ACP tools across every
 * status (succeeded, failed, rejected, running, background), collapsed
 * StepGroup, structuredPatch diff, and 35-line collapsible output.
 */
export function createToolShowcaseSessions(clock: Clock = createClock()): SessionRecord[] {
  const longLines = Array.from(
    { length: 35 },
    (_, i) =>
      `[${String(i + 1).padStart(2, "0")}/35] PASS src/retry/case-${String(i + 1).padStart(2, "0")}.test.ts (${12 + (i % 9)}ms)`,
  ).join("\n");

  const summary = createSessionSummary(
    {
      id: "sess-tool-matrix",
      source: "claude",
      title: "Full tool status matrix (Claude, MCP, Codex, ACP, background)",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/tool-matrix",
      accountId: "acct-claude-work",
      activity: "working",
      status: "running",
      pinned: true,
      resident: createResident({
        phase: "working",
        turnStartedAt: clock.minutesAgo(2),
        background: 1,
        tasks: [
          {
            id: "task-bg-bench",
            description: "Run synthetic webhook load benchmark",
            taskType: "bash",
            toolUseId: "tu-bg-bench",
            startedAt: clock.minutesAgo(2),
            lastToolName: "Bash",
            toolUses: 1,
            durationMs: 120_000,
          },
        ],
      }),
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.minutesAgo(30),
      sizeBytes: 42_600,
    },
    clock,
  );

  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Verify all tool integrations: read, edit with patch, MCP docs lookup, Codex shell check, ACP write guard, long test logs, and background benchmark.",
      timestamp: clock.minutesAgo(12),
    }),
    // Consecutive 4-step sequence folds into a collapsed StepGroup (>= 3 steps)
    createTranscriptItem({
      role: "assistant",
      kind: "thinking",
      text: "Inspect retry.ts, search for callers, apply the patch, and run unit tests before launching the benchmark.",
      timestamp: clock.minutesAgo(11),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Read",
      toolUseId: "tu-grp-read",
      text: "src/retry.ts",
      detail: JSON.stringify({ file_path: `${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts` }, null, 2),
      timestamp: clock.minutesAgo(11),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Read",
      resultOf: "tu-grp-read",
      text: "Read 10 lines",
      detail: "1: export interface RetryPolicy {\n2:   maxAttempts: number;\n3:   baseDelayMs: number;\n4: }",
      timestamp: clock.minutesAgo(11),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Grep",
      toolUseId: "tu-grp-grep",
      text: "nextBackoffMs",
      meta: "src/",
      timestamp: clock.minutesAgo(10),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Grep",
      resultOf: "tu-grp-grep",
      text: "3 matches in 2 files",
      detail: "src/retry.ts:6\nsrc/webhook.ts:44\nsrc/retry.test.ts:12",
      timestamp: clock.minutesAgo(10),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Edit",
      toolUseId: "tu-grp-edit",
      text: "src/retry.ts",
      detail: JSON.stringify({ file_path: `${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts` }, null, 2),
      timestamp: clock.minutesAgo(9),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Edit",
      resultOf: "tu-grp-edit",
      text: "Updated src/retry.ts",
      structuredPatch: [
        {
          oldStart: 1,
          oldLines: 4,
          newStart: 1,
          newLines: 5,
          lines: [
            " export interface RetryPolicy {",
            "   maxAttempts: number;",
            "   baseDelayMs: number;",
            "+  jitterRatio?: number;",
            " }",
          ],
        },
      ],
      timestamp: clock.minutesAgo(9),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Core edit is complete (collapsed in the step group above). Running cross-provider tool checks and the background benchmark now:",
      timestamp: clock.minutesAgo(8),
    }),
    // MCP tool (succeeded)
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "docs-mcp:search_symbols",
      toolUseId: "tu-mcp-search",
      text: "RetryPolicy",
      detail: JSON.stringify({ query: "RetryPolicy", repo: "shop-api" }, null, 2),
      timestamp: clock.minutesAgo(7),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "docs-mcp:search_symbols",
      resultOf: "tu-mcp-search",
      text: "2 symbol definitions returned",
      detail: "RetryPolicy (src/retry.ts:1)\nnextBackoffMs (src/retry.ts:6)",
      timestamp: clock.minutesAgo(7),
    }),
    // Codex shell tool (failed with exit code 1)
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "exec_command",
      toolUseId: "tu-codex-fail",
      text: "pnpm --filter shop-api test -- --grep timeout",
      detail: "pnpm --filter shop-api test -- --grep timeout",
      timestamp: clock.minutesAgo(6),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "exec_command",
      resultOf: "tu-codex-fail",
      isError: true,
      meta: "exit 1",
      text: "AssertionError: expected 15000 to be <= 10000",
      detail: "FAIL src/webhook.test.ts\n  × clamps retry ceiling to custom timeout\n    AssertionError: expected 15000 to be <= 10000",
      timestamp: clock.minutesAgo(6),
    }),
    // Text break so each status card stays visually ungrouped
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "One test failed on ceiling clamp and the write guard rejected writing outside the repo; checking long test output and background tasks next.",
      timestamp: clock.minutesAgo(5),
    }),
    // ACP tool (rejected by user — amber data-signal="rejected")
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "fs_write",
      toolUseId: "tu-acp-reject",
      text: "/etc/hosts.preview",
      detail: JSON.stringify({ path: "/etc/hosts.preview", content: "# blocked" }, null, 2),
      timestamp: clock.minutesAgo(5),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "fs_write",
      resultOf: "tu-acp-reject",
      isError: true,
      text: "Permission denied by user",
      detail: "User rejected tool use outside workspace root.",
      timestamp: clock.minutesAgo(5),
    }),
    // Claude tool denied via Droppen permission prompt (amber data-signal="rejected")
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Bash",
      toolUseId: "tu-claude-deny",
      text: "rm -rf ./dist-old",
      detail: "rm -rf ./dist-old",
      timestamp: clock.minutesAgo(5),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Bash",
      resultOf: "tu-claude-deny",
      isError: true,
      text: "The user denied permission to use Bash.",
      detail: "The user denied permission to use Bash.",
      timestamp: clock.minutesAgo(5),
    }),
    // Text break so the long-output tool card below stays visually ungrouped
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Understood — skipped cleanup and running the verbose test log next.",
      timestamp: clock.minutesAgo(4),
    }),
    // Long collapsible output (35 lines > COLLAPSE_LINE_LIMIT = 20)
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Bash",
      toolUseId: "tu-long-out",
      text: "pnpm test --verbose",
      detail: "pnpm test --verbose",
      timestamp: clock.minutesAgo(4),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Bash",
      resultOf: "tu-long-out",
      text: "35 tests passed",
      detail: longLines,
      timestamp: clock.minutesAgo(4),
    }),
    // Completed background task notice
    createTranscriptItem({
      role: "system",
      kind: "text",
      background: true,
      taskStatus: "completed",
      text: "Background lint check finished",
      detail: "Checked **588** files across `web/src`, `web/fixtures`, and `web/preview` with `0` warnings.",
      timestamp: clock.minutesAgo(3),
    }),
    // Running background task (appears in BackgroundTaskPanel with Stop button)
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Bash",
      toolUseId: "tu-bg-bench",
      background: true,
      taskId: "task-bg-bench",
      text: "pnpm bench:webhooks --duration 60s",
      detail: "pnpm bench:webhooks --duration 60s",
      timestamp: clock.minutesAgo(2),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Bash",
      resultOf: "tu-bg-bench",
      text: "command running in background (task-bg-bench)",
      detail: "command running in background",
      timestamp: clock.minutesAgo(2),
    }),
    // Active in-flight tool call (no result yet while live)
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Bash",
      toolUseId: "tu-live-running",
      text: "pnpm typecheck && pnpm build:preview",
      detail: "pnpm typecheck && pnpm build:preview",
      timestamp: clock.minutesAgo(1),
    }),
  ];

  return [
    createSessionRecord(summary, items, { contextTokens: 71_800 }),
    ...createCoreSessions(clock),
  ];
}

/**
 * Multi-turn working session where an earlier interrupted turn left an
 * unanswered tool call behind while the current turn has its own call in
 * flight. Uses strictly synthetic names and "Model A" throughout.
 */
export function createTurnRunningSessions(clock: Clock = createClock()): SessionRecord[] {
  const summary = createSessionSummary(
    {
      id: "sess-turn-running",
      source: "acp",
      title: "Verify webhook retry queue",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "fix/retry-queue",
      activity: "working",
      status: "running",
      pinned: true,
      resident: createResident({
        phase: "working",
        turnStartedAt: clock.minutesAgo(1),
      }),
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.minutesAgo(18),
      sizeBytes: 14_200,
    },
    clock,
  );

  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Check the config parser and run the full config suite.",
      timestamp: clock.minutesAgo(8),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "read",
      toolUseId: "tu-prev-read",
      text: "src/config.ts",
      detail: JSON.stringify({ Path: `${SYNTHETIC_PROJECTS.shopApi}/src/config.ts` }, null, 2),
      timestamp: clock.minutesAgo(8),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "read",
      resultOf: "tu-prev-read",
      text: "Read 48 lines",
      detail: "1: export interface QueueConfig {\n2:   maxRetries: number;\n3: }",
      timestamp: clock.minutesAgo(8),
    }),
    // Orphaned call from the previous turn: interrupted before a result arrived.
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "shell",
      toolUseId: "tu-prev-orphan",
      text: "pnpm --filter shop-api test -- --grep config",
      detail: JSON.stringify({ CommandLine: "pnpm --filter shop-api test -- --grep config" }, null, 2),
      timestamp: clock.minutesAgo(7),
    }),
    createTranscriptItem({
      role: "system",
      kind: "text",
      text: "Interrupted",
      timestamp: clock.minutesAgo(6),
    }),
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Skip the config suite and run the webhook retry checks instead.",
      timestamp: clock.minutesAgo(2),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "read",
      toolUseId: "tu-curr-read",
      text: "src/retry.ts",
      detail: JSON.stringify({ Path: `${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts` }, null, 2),
      timestamp: clock.minutesAgo(2),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "read",
      resultOf: "tu-curr-read",
      text: "Read 36 lines",
      detail: "1: export function nextDelayMs(attempt: number): number {\n2:   return Math.min(1000 * 2 ** attempt, 30000);\n3: }",
      timestamp: clock.minutesAgo(2),
    }),
    // Active in-flight call in the current turn.
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "shell",
      toolUseId: "tu-curr-running",
      text: "pnpm --filter shop-api test -- --grep retry",
      detail: JSON.stringify({ CommandLine: "pnpm --filter shop-api test -- --grep retry" }, null, 2),
      timestamp: clock.minutesAgo(1),
    }),
  ];

  const sibling = createSessionSummary(
    {
      id: "sess-retry-notes",
      source: "acp",
      title: "Review retry backoff schedule",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "main",
      updatedAt: clock.hoursAgo(2),
      createdAt: clock.hoursAgo(3),
      sizeBytes: 5_100,
    },
    clock,
  );

  const modelA = {
    cliChoice: { model: "Model A", effort: "medium", permission: "auto", at: clock.minutesAgo(1) },
    peek: { model: "Model A", effort: "medium" },
    account: null,
  };

  return [
    createSessionRecord(summary, items, { ...modelA, contextTokens: 24_600 }),
    createSessionRecord(
      sibling,
      [
        createTranscriptItem({
          role: "user",
          kind: "text",
          text: "Summarize the retry ceiling across queues.",
          timestamp: clock.hoursAgo(2),
        }),
        createTranscriptItem({
          role: "assistant",
          kind: "text",
          text: "All webhook queues cap exponential backoff at 30 seconds.",
          timestamp: clock.hoursAgo(2),
        }),
      ],
      modelA,
    ),
  ];
}

/**
 * Approvals, queues, and notices session: live Claude + ACP permission cards,
 * AskUserQuestion with single & multi-select, server message queue (steer /
 * drop), TurboNotice, ModelFallbackNotice, RotationNotice, and session notice.
 */
export function createApprovalSessions(clock: Clock = createClock()): SessionRecord[] {
  const claudePerm: SessionPermission = {
    requestId: "req-perm-claude",
    state: "pending",
    title: "Bash: pnpm --filter shop-api db:migrate --preview",
    toolName: "Bash",
    toolCallId: "tu-perm-migrate",
    reason: "This command requires approval",
    input: JSON.stringify({ command: "pnpm --filter shop-api db:migrate --preview" }, null, 2),
    options: [
      { id: "allow", kind: "allow_once", name: "Allow" },
      { id: "allow_always", kind: "allow_always", name: "Always allow" },
      { id: "deny", kind: "reject_once", name: "Deny" },
    ],
    selectedOptionId: null,
    createdAt: clock.minutesAgo(2),
    answeredAt: null,
    answeredBy: null,
  };

  const acpPerm: SessionPermission = {
    requestId: "req-perm-acp",
    state: "pending",
    title: "Publish static preview snapshot",
    toolName: "acp:deploy_preview",
    toolCallId: "tu-perm-acp",
    reason: "External ACP tool requested write access",
    input: JSON.stringify({ target: "preview-sandbox", dryRun: true }, null, 2),
    options: [
      { id: "allow_once", kind: "allow_once", name: "Allow once" },
      { id: "reject_once", kind: "reject_once", name: "Reject" },
    ],
    selectedOptionId: null,
    createdAt: clock.minutesAgo(1),
    answeredAt: null,
    answeredBy: null,
  };

  const multiQuestion: SessionQuestion = {
    requestId: "req-q-approvals",
    toolUseId: "tu-ask-approvals",
    state: "pending",
    createdAt: clock.minutesAgo(3),
    answeredAt: null,
    answeredBy: null,
    answers: null,
    response: null,
    questions: [
      {
        header: "Rollout mode",
        question: "Which rollout strategy should we apply to the checkout webhook worker?",
        multiSelect: false,
        options: [
          { label: "Canary 10%", description: "Route 10% of webhooks first and watch error budget" },
          { label: "Immediate 100%", description: "Switch all traffic at once with automatic rollback" },
        ],
      },
      {
        header: "Checks to run",
        question: "Which verification checks should run before deployment?",
        multiSelect: true,
        options: [
          { label: "Unit tests", description: "Retry backoff and idempotency suite" },
          { label: "Contract tests", description: "OpenAPI schema and WS consumer checks" },
          { label: "Visual audit", description: "Desktop and mobile geometry invariants" },
        ],
      },
    ],
  };

  const summary = createSessionSummary(
    {
      id: "sess-approvals-live",
      source: "claude",
      title: "Pending permissions, multi-select question, queue, and notices",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/approvals-flow",
      accountId: "acct-claude-team",
      asking: true,
      attentionAt: clock.minutesAgo(2),
      activity: "working",
      status: "waiting",
      pinned: true,
      resident: createResident({
        phase: "working",
        asking: true,
        queued: 2,
        queuedMessages: [
          { id: "q-approve-1", text: "After migration succeeds, run pnpm test:contract", steered: false },
          { id: "q-approve-2", text: "Summarize latency delta in release notes", steered: false },
        ],
        turnStartedAt: clock.minutesAgo(3),
      }),
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.minutesAgo(40),
      sizeBytes: 26_400,
    },
    clock,
  );

  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Prepare the checkout migration, verify rollout options, and keep my follow-up tasks queued.",
      timestamp: clock.minutesAgo(8),
    }),
    createTranscriptItem({
      role: "system",
      kind: "text",
      text: "Turbo enabled for this session",
      turbo: { flag: "--dangerously-skip-permissions", mode: "bypassPermissions", on: true },
      timestamp: clock.minutesAgo(7),
    }),
    createTranscriptItem({
      role: "system",
      kind: "text",
      text: "model fallback: claude-opus-4-6 → claude-sonnet-4-6",
      timestamp: clock.minutesAgo(6),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "AskUserQuestion",
      toolUseId: "tu-ask-approvals",
      text: "Confirm rollout strategy and verification checks",
      question: multiQuestion.questions,
      timestamp: clock.minutesAgo(3),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Waiting for your permission decisions and question answers below — your 2 follow-up messages remain safely queued.",
      timestamp: clock.minutesAgo(1),
    }),
  ];

  const record = createSessionRecord(summary, items, {
    contextTokens: 82_400,
    permissions: [claudePerm, acpPerm],
    questions: [multiQuestion],
    notices: ["Saved permission preset 'acceptEdits' was overridden by active preview policy."],
    rotation: {
      at: clock.minutesAgo(5),
      class: "session",
      from: { id: "acct-claude-work", label: "Work Pro" },
      to: { id: "acct-claude-team", label: "Team Gateway" },
      outcome: "switched",
      trigger: "limit",
      scope: "all",
      untilAt: clock.hoursFromNow(2),
      interruptedTasks: 0,
      usedPercent: 100,
    },
  });

  return [record, ...createCoreSessions(clock)];
}

/**
 * Approval-only session: pending Claude tool permission with no pending
 * question, so the session header shows "needs approval" while the sidebar
 * shows the list-level waiting badge.
 */
export function createApprovalOnlySessions(clock: Clock = createClock()): SessionRecord[] {
  const claudePerm: SessionPermission = {
    requestId: "req-perm-only-claude",
    state: "pending",
    title: "Bash: pnpm --filter shop-api db:migrate --preview",
    toolName: "Bash",
    toolCallId: "tu-perm-only-migrate",
    reason: "This command requires approval",
    input: JSON.stringify({ command: "pnpm --filter shop-api db:migrate --preview" }, null, 2),
    options: [
      { id: "allow", kind: "allow_once", name: "Allow" },
      { id: "allow_always", kind: "allow_always", name: "Always allow" },
      { id: "deny", kind: "reject_once", name: "Deny" },
    ],
    selectedOptionId: null,
    createdAt: clock.minutesAgo(2),
    answeredAt: null,
    answeredBy: null,
  };

  const summary = createSessionSummary(
    {
      id: "sess-approval-only",
      source: "claude",
      title: "Run preview database migration",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/approvals-flow",
      accountId: "acct-claude-team",
      asking: true,
      attentionAt: clock.minutesAgo(2),
      activity: "working",
      status: "waiting",
      pinned: true,
      resident: createResident({
        phase: "working",
        asking: true,
        turnStartedAt: clock.minutesAgo(3),
      }),
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.minutesAgo(20),
      sizeBytes: 12_400,
    },
    clock,
  );

  const items: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Run the preview database migration and verify the schema diff.",
      timestamp: clock.minutesAgo(4),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "I am ready to apply the preview migration; please approve the shell command below.",
      model: "claude-sonnet-4-6",
      timestamp: clock.minutesAgo(2),
    }),
  ];

  const record = createSessionRecord(summary, items, {
    contextTokens: 24_800,
    permissions: [claudePerm],
    questions: [],
  });

  return [record, ...createCoreSessions(clock)];
}

/**
 * Cross-session messaging, structured Droppen status receipts (`turn_end` &
 * `waiting`), and navigable subagents (Claude `agent` + Codex `thread`).
 */
export function createCrossAgentSessions(clock: Clock = createClock()): SessionRecord[] {
  const core = createCoreSessions(clock);

  const subagentTranscript: components["schemas"]["AgentTranscript"] = {
    agentType: "explorer",
    description: "Audit dark-mode hairline contrast across preview panels",
    omittedItems: 0,
    totalItems: 3,
    items: [
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: "Audit computed text contrast on secondary badges across light and dark themes.",
        timestamp: clock.minutesAgo(6),
      }),
      createTranscriptItem({
        role: "assistant",
        kind: "tool_use",
        toolName: "Grep",
        toolUseId: "tu-sub-grep",
        text: "text-faint",
        meta: "web/src/",
        timestamp: clock.minutesAgo(5),
      }),
      createTranscriptItem({
        role: "user",
        kind: "tool_result",
        toolName: "Grep",
        resultOf: "tu-sub-grep",
        text: "14 occurrences checked — all >= 4.6:1 contrast",
        detail: "Primary surfaces: 12.8:1\nMuted labels: 5.4:1\nFaint captions: 4.6:1",
        timestamp: clock.minutesAgo(5),
      }),
    ],
  };

  const childThreadSummary = createSessionSummary(
    {
      id: "sess-child-thread",
      source: "codex",
      parentId: "sess-coordinator",
      title: "Codex sub-thread: verify SQL index plan",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/coordinator",
      accountId: "acct-codex-main",
      updatedAt: clock.minutesAgo(4),
      createdAt: clock.minutesAgo(18),
      sizeBytes: 9_200,
    },
    clock,
  );
  const childThreadRecord = createSessionRecord(childThreadSummary, [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Check `EXPLAIN ANALYZE` for the compound index on pending orders.",
      timestamp: clock.minutesAgo(6),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Index Only Scan confirmed (`0.42 ms` on 50k synthetic rows).",
      timestamp: clock.minutesAgo(4),
    }),
  ]);

  const queuedPeerMsg = [
    '<cross-session-message from="claude/sess-checkout-retry" from-name="Checkout Worker" hop="1">',
    "",
    "Retry backoff patch is green (4/4 tests) and staging checks finished cleanly; ready for final merge check.",
    "</cross-session-message>",
  ].join("\n");

  const queuedAnonPeerMsg = [
    '<cross-session-message from="codex/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d" hop="1">',
    "",
    "Fuzz corpus finished against nested escapes with zero regressions.",
    "</cross-session-message>",
  ].join("\n");

  const queuedWaitingReceipt = [
    '<cross-session-message from="droppen" from-name="Droppen" kind="status" event="waiting" subject="acp/sess-release-notes" subject-name="Docs Agent" status="waiting_question">',
    "",
    "<status-receipt>",
    '<session ref="acp/sess-release-notes" name="Docs Agent"/>',
    '<state event="waiting" status="waiting_question" for="6m"/>',
    '<waiting-on kind="question" request-id="req-q-release-channel">Which release notes layout should we publish for the preview guide?</waiting-on>',
    "</status-receipt>",
    "</cross-session-message>",
  ].join("\n");

  const coordSummary = createSessionSummary(
    {
      id: "sess-coordinator",
      source: "claude",
      title: "Coordinator: cross-session messages, receipts & subagents",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/coordinator",
      accountId: "acct-claude-work",
      status: "running",
      activity: "working",
      pinned: true,
      resident: createResident({
        phase: "working",
        queued: 5,
        queuedMessages: [
          { id: "q-coord-1", text: "Verify the retry backoff summary before cutting the release notes.", steered: false },
          { id: "q-coord-2", text: queuedPeerMsg, steered: false },
          { id: "q-coord-3", text: queuedAnonPeerMsg, steered: false },
          { id: "q-coord-4", text: queuedWaitingReceipt, steered: false },
          { id: "q-coord-5", text: "[Droppen] This session switched from account primary to standby after a quota window.", steered: false },
        ],
        turnStartedAt: clock.minutesAgo(2),
      }),
      children: [
        {
          id: "agent-audit-1",
          kind: "agent",
          name: "Contrast Audit Subagent",
          role: "explorer",
          status: "done",
          unread: false,
          updatedAt: clock.minutesAgo(5),
          children: [],
        },
        {
          id: "sess-child-thread",
          kind: "thread",
          name: "Codex SQL Index Thread",
          role: "reviewer",
          status: "done",
          unread: true,
          updatedAt: clock.minutesAgo(4),
          children: [],
        },
      ],
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.minutesAgo(45),
      sizeBytes: 31_500,
    },
    clock,
  );

  const peerMsg = [
    '<cross-session-message from="claude/sess-checkout-retry" from-name="Checkout Worker">',
    "Retry backoff patch is green (`4/4` tests). Ready for coordinator merge check.",
    "</cross-session-message>",
  ].join("\n");

  const turnEndReceipt = [
    '<cross-session-message from="droppen" kind="status" event="turn_end" subject="claude/sess-checkout-retry" subject-name="Checkout Worker">',
    "<status-receipt>",
    '<session ref="claude/sess-checkout-retry" name="Checkout Worker"/>',
    '<state event="turn_end" status="idle"/>',
    "<last-line>All 4 retry tests pass. Send another message here to test interactive mock replies.</last-line>",
    "</status-receipt>",
    "</cross-session-message>",
  ].join("\n");

  const waitingReceipt = [
    '<cross-session-message from="droppen" kind="status" event="waiting" subject="acp/sess-release-notes" subject-name="Docs Agent">',
    "<status-receipt>",
    '<session ref="acp/sess-release-notes" name="Docs Agent"/>',
    '<state event="waiting" status="waiting_question" for="6m"/>',
    '<waiting-on kind="question" request-id="req-q-release-channel">Which release notes layout should we publish for the preview guide?</waiting-on>',
    "</status-receipt>",
    "</cross-session-message>",
  ].join("\n");

  const coordItems: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Coordinate the checkout worker, contrast audit subagent, and docs agent; report status receipts here.",
      timestamp: clock.minutesAgo(20),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Agent",
      toolUseId: "tu-subagent-1",
      agent: "agent-audit-1",
      text: "Audit dark-mode hairline contrast across preview panels",
      timestamp: clock.minutesAgo(8),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Agent",
      resultOf: "tu-subagent-1",
      text: "Contrast audit passed (all surfaces >= 4.6:1)",
      timestamp: clock.minutesAgo(5),
    }),
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: peerMsg,
      timestamp: clock.minutesAgo(4),
    }),
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: turnEndReceipt,
      timestamp: clock.minutesAgo(3),
    }),
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: waitingReceipt,
      timestamp: clock.minutesAgo(2),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Checkout Worker and Contrast Audit Subagent both finished cleanly. Docs Agent is waiting on your layout choice.",
      timestamp: clock.minutesAgo(1),
    }),
  ];

  const coordRecord = createSessionRecord(coordSummary, coordItems, {
    contextTokens: 48_900,
    agentTranscripts: { "agent-audit-1": subagentTranscript },
    agentMeta: [
      {
        agentId: "agent-audit-1",
        agentType: "explorer",
        anchored: true,
        bytes: 1_840,
        description: "Audit dark-mode hairline contrast across preview panels",
        model: "claude-sonnet-4-6",
        parentAgentId: null,
        spawnDepth: 1,
        toolUseId: "tu-subagent-1",
        updatedAt: clock.minutesAgo(5),
      },
    ],
  });

  return [coordRecord, childThreadRecord, ...core];
}

/**
 * 840-item paginated long history with CompactDivider, CommandChip, searchable
 * canary far above the initial 200-item tail window, and an interrupted turn.
 */
export function createLongHistorySessions(clock: Clock = createClock()): SessionRecord[] {
  const items: TranscriptItem[] = [];
  const totalPairs = 418; // 836 items + 4 special markers = 840 total

  for (let i = 0; i < totalPairs; i += 1) {
    const minsAgo = Math.max(2, totalPairs - i + 2);
    if (i === 20) {
      items.push(
        createTranscriptItem({
          role: "user",
          kind: "command",
          toolName: "/review",
          text: "src/retry.ts --focus backoff",
          detail: "Loaded 14 files from ~/code/shop-api for static review.",
          timestamp: clock.minutesAgo(minsAgo),
        }),
      );
    }
    if (i === 210) {
      items.push(
        createTranscriptItem({
          role: "system",
          kind: "compact",
          text: "Context compacted",
          meta: "184k → 46k tokens",
          detail:
            "Compacted earlier turns 1–210 covering webhook backoff bounds, synthetic load scripts, and SQLite schema migration checks.",
          timestamp: clock.minutesAgo(minsAgo),
        }),
      );
    }
    if (i === 408) {
      items.push(
        createTranscriptItem({
          role: "user",
          kind: "command",
          toolName: "/compact",
          text: "preserve benchmark metrics",
          detail: "Compacted 390 intermediate verification messages.",
          timestamp: clock.minutesAgo(minsAgo),
        }),
      );
    }

    const canary =
      i === 40
        ? " (needle-canary-42: verified retry jitter bounds across 10,000 simulated webhook storms)"
        : "";

    items.push(
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: `Turn #${i + 1}: verify synthetic retry batch ${i + 1}${canary}.`,
        timestamp: clock.minutesAgo(minsAgo),
      }),
    );
    items.push(
      createTranscriptItem({
        role: "assistant",
        kind: "text",
        text: `Batch #${i + 1} verified — max jitter ${250 + (i % 5) * 125}ms, 0 dropped events.`,
        timestamp: clock.minutesAgo(minsAgo),
      }),
    );
  }

  // Final interrupted turn at tail
  items.push(
    createTranscriptItem({
      role: "system",
      kind: "text",
      text: "Interrupted",
      detail: null,
      timestamp: clock.minutesAgo(1),
    }),
  );

  const summary = createSessionSummary(
    {
      id: "sess-long-history",
      source: "claude",
      title: `Long history (${items.length} items) — pagination, compaction & search jump`,
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "perf/long-transcript",
      accountId: "acct-claude-work",
      pinned: true,
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.daysAgo(2),
      sizeBytes: 384_000,
    },
    clock,
  );

  const longRecord = createSessionRecord(summary, items, {
    contextTokens: 162_000,
    injection: {
      state: "failed",
      interrupted: true,
      error: null,
      startedAt: clock.minutesAgo(1),
      finishedAt: clock.minutesAgo(1),
    },
  });

  return [longRecord, ...createCoreSessions(clock)];
}

/**
 * A session with more than a thousand prompts, each answered: the input rail's
 * `▲ +N` above its dots passes a thousand and shows whole thousands (`+1K`).
 */
export function createManyInputsSessions(clock: Clock = createClock()): SessionRecord[] {
  const prompts = 1100;
  const items: TranscriptItem[] = [];
  for (let i = 0; i < prompts; i += 1) {
    const minsAgo = prompts - i + 1;
    items.push(
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: `Check ${i + 1}: re-run synthetic shard ${(i % 40) + 1} and report the slowest test.`,
        timestamp: clock.minutesAgo(minsAgo),
      }),
      createTranscriptItem({
        role: "assistant",
        kind: "text",
        text: `Shard ${(i % 40) + 1} passed; the slowest test took ${120 + (i % 7) * 35}ms.`,
        timestamp: clock.minutesAgo(minsAgo),
      }),
    );
  }

  const summary = createSessionSummary(
    {
      id: "sess-many-inputs",
      source: "claude",
      title: `Shard sweep (${prompts.toLocaleString("en-US")} prompts)`,
      cwd: SYNTHETIC_PROJECTS.webApp,
      gitBranch: "ci/shard-sweep",
      accountId: "acct-claude-work",
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.daysAgo(3),
      sizeBytes: 512_000,
    },
    clock,
  );

  return [createSessionRecord(summary, items), ...createCoreSessions(clock)];
}

/** A screen with the many-inputs session in its left pane: a rail with no list to its left. */
export const MANY_INPUTS_SCREEN = "scr-shard-sweep-split";

export function createManyInputsScreens(clock: Clock = createClock()): components["schemas"]["ScreenList"] {
  const layout: PaneNode = {
    type: "split",
    id: "shard-sweep-split",
    direction: "row",
    ratio: 0.5,
    children: [
      { type: "leaf", id: "pane-shard-sweep", content: { kind: "session", source: "claude", id: "sess-many-inputs" } },
      { type: "leaf", id: "pane-checkout-retry", content: { kind: "session", source: "claude", id: "sess-checkout-retry" } },
    ],
  };
  return {
    listRevision: 1,
    screens: [
      {
        id: MANY_INPUTS_SCREEN,
        title: "Shard sweep split",
        emoji: "🧪",
        layout,
        revision: 1,
        createdAt: clock.hoursAgo(1),
        updatedAt: clock.minutesAgo(5),
      },
    ],
  };
}

/**
 * Error, opening progress, offline read-only copy, and missing-copy session
 * states gathered into one workspace.
 */
export function createErrorSessions(clock: Clock = createClock()): SessionRecord[] {
  const cliErrorSummary = createSessionSummary(
    {
      id: "sess-cli-error",
      source: "claude",
      title: "CLI failure & 503 error recovery state",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "fix/cli-error",
      accountId: "acct-claude-work",
      status: "idle",
      pinned: true,
      updatedAt: clock.minutesAgo(2),
      createdAt: clock.minutesAgo(20),
      sizeBytes: 14_200,
    },
    clock,
  );
  const cliErrorRecord = createSessionRecord(
    cliErrorSummary,
    [
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: "Run full integration check against the synthetic staging harness.",
        timestamp: clock.minutesAgo(4),
      }),
      createTranscriptItem({
        role: "assistant",
        kind: "tool_use",
        toolName: "Bash",
        toolUseId: "tu-err-bash",
        text: "pnpm --filter shop-api test:integration",
        detail: "pnpm --filter shop-api test:integration",
        timestamp: clock.minutesAgo(3),
      }),
      createTranscriptItem({
        role: "user",
        kind: "tool_result",
        toolName: "Bash",
        resultOf: "tu-err-bash",
        isError: true,
        meta: "exit 1",
        text: "Error: upstream preview endpoint returned 503 Service Unavailable",
        detail: "HTTP 503 Service Unavailable (synthetic injected error for error-state preview)",
        timestamp: clock.minutesAgo(3),
      }),
      createTranscriptItem({
        role: "system",
        kind: "text",
        isError: true,
        text: "CLI exited unexpectedly with status 1 (rate_limit_exceeded).",
        timestamp: clock.minutesAgo(2),
      }),
    ],
    {
      injection: {
        state: "failed",
        interrupted: false,
        error: "CLI exited with status 1: upstream 503 Service Unavailable",
        startedAt: clock.minutesAgo(2),
        finishedAt: clock.minutesAgo(2),
      },
      notices: [
        "Previous attempt failed with 503 machine_offline — retry or switch accounts to continue.",
      ],
    },
  );

  const offlineSummary = createSessionSummary(
    {
      id: "sess-offline-copy",
      source: "claude",
      title: "Offline read-only copy (cached snapshot)",
      cwd: SYNTHETIC_PROJECTS.webApp,
      gitBranch: "feat/offline-copy",
      accountId: "acct-claude-work",
      updatedAt: clock.hoursAgo(2),
      createdAt: clock.hoursAgo(4),
      sizeBytes: 16_800,
    },
    clock,
  );
  const offlineRecord = createSessionRecord(
    offlineSummary,
    [
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: "Review the cached transcript layout when the host machine is offline.",
        timestamp: clock.hoursAgo(2),
      }),
      createTranscriptItem({
        role: "assistant",
        kind: "text",
        text: "This transcript is served from an offline read-only copy (`fromCopy: true`). Sending new messages is blocked until the device reconnects.",
        timestamp: clock.hoursAgo(2),
      }),
    ],
    {
      fromCopy: true,
      canSend: false,
      sendBlockReason: OFFLINE_COPY_SEND_BLOCK_REASON,
    },
  );

  const openingSummary = createSessionSummary(
    {
      id: "sess-opening",
      source: "claude",
      title: "Opening progress (copy download 3/7)",
      cwd: SYNTHETIC_PROJECTS.docsSite,
      gitBranch: "docs/opening",
      updatedAt: clock.minutesAgo(5),
      createdAt: clock.hoursAgo(1),
      sizeBytes: 10_400,
    },
    clock,
  );
  const openingRecord = createSessionRecord(openingSummary, [], {
    openingProgress: { stage: "copy", done: 3, total: 7 },
  });

  const noCopySummary = createSessionSummary(
    {
      id: "sess-no-copy",
      source: "codex",
      title: "Missing offline copy (no snapshot cached)",
      cwd: SYNTHETIC_PROJECTS.docsSite,
      gitBranch: "chore/no-copy",
      updatedAt: clock.hoursAgo(6),
      createdAt: clock.daysAgo(1),
      sizeBytes: 0,
    },
    clock,
  );
  const noCopyRecord = createSessionRecord(noCopySummary, [], {
    fromCopy: true,
    canSend: false,
    sendBlockReason: OFFLINE_NO_COPY_SEND_BLOCK_REASON,
  });

  return [cliErrorRecord, offlineRecord, openingRecord, noCopyRecord];
}

/**
 * A session a scheduled task started on a gateway that leaves auto mode's
 * safety check unanswered: its one command was refused, and the turn failed.
 */
export function createUncheckedSession(clock: Clock = createClock()): SessionRecord {
  const [, id] = UNCHECKED_SESSION.split("/") as [string, string];
  const refused =
    "Auto mode could not evaluate this action and is blocking it for safety — run with --debug for details. This is not a judgment that the action is unsafe.";
  return createSessionRecord(
    createSessionSummary(
      {
        id,
        source: "claude",
        title: "Changelog draft",
        cwd: SYNTHETIC_PROJECTS.docsSite,
        gitBranch: "main",
        accountId: "acct-claude-team",
        updatedAt: clock.minutesAgo(3),
        createdAt: clock.minutesAgo(4),
        sizeBytes: 9_600,
      },
      clock,
    ),
    [
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: "Collect yesterday's merged changes and draft the changelog entry.",
        timestamp: clock.minutesAgo(4),
      }),
      createTranscriptItem({
        role: "assistant",
        kind: "tool_use",
        toolName: "Bash",
        toolUseId: "tu-unchecked-bash",
        text: "git log --since=yesterday --merges --oneline",
        detail: "git log --since=yesterday --merges --oneline",
        timestamp: clock.minutesAgo(4),
      }),
      createTranscriptItem({
        role: "user",
        kind: "tool_result",
        toolName: "Bash",
        resultOf: "tu-unchecked-bash",
        isError: true,
        text: refused,
        detail: refused,
        timestamp: clock.minutesAgo(4),
      }),
      createTranscriptItem({
        role: "assistant",
        kind: "text",
        text: "I could not read the merge history, so there is no draft yet. Nothing was changed.",
        timestamp: clock.minutesAgo(3),
      }),
    ],
    {
      injection: {
        state: "failed",
        interrupted: false,
        error: UNCHECKED_ERROR,
        startedAt: clock.minutesAgo(4),
        finishedAt: clock.minutesAgo(3),
      },
    },
  );
}
