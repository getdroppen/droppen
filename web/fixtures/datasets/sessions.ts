import type { components } from "@/api/schema";
import type { SessionDraftBlock } from "@/features/sessions/session-feed-state";
import { createClock, SYNTHETIC_PROJECTS, type Clock } from "./common";

export type Source = components["schemas"]["Source"];
export type SessionSummary = components["schemas"]["SessionSummary"];
export type SessionDetail = components["schemas"]["SessionDetail"];
export type TranscriptItem = components["schemas"]["TranscriptItem"];
export type ResidentInfo = components["schemas"]["ResidentInfo"];
export type CliChoice = components["schemas"]["CliChoice"];
export type SessionQuestion = components["schemas"]["SessionQuestion"];
export type SessionPermission = components["schemas"]["SessionPermission"];
export type MessageReceipt = components["schemas"]["MessageReceipt"];
export type SessionAccount = components["schemas"]["AccountRef"];
export type SessionRotation = components["schemas"]["SessionRotation"];
export type Checklist = components["schemas"]["Checklist"];
export type SessionPeek = components["schemas"]["SessionPeek"];

export interface SessionRecord {
  summary: SessionSummary;
  items: TranscriptItem[];
  canSend: boolean;
  sendBlockReason: string | null;
  cliChoice: CliChoice;
  contextTokens: number | null;
  contextWindow: number;
  claudeRoot: components["schemas"]["ClaudeRoot"];
  account: SessionAccount | null;
  rotation?: SessionRotation;
  receipts: MessageReceipt[];
  questions: SessionQuestion[];
  permissions: SessionPermission[];
  notices: components["schemas"]["SessionDetail"]["notices"];
  injection: components["schemas"]["Injection"];
  checklist: Checklist;
  peek: SessionPeek;
  sigSeq: number;
  fromCopy?: boolean;
  initialDraft?: readonly SessionDraftBlock[];
  openingProgress?: { stage: "copy" | "read"; done: number; total: number };
  agentTranscripts?: Record<string, components["schemas"]["AgentTranscript"]>;
  agentMeta?: components["schemas"]["SessionAgent"][];
}

export function createResident(over: Partial<ResidentInfo> = {}): ResidentInfo {
  return {
    phase: "idle",
    queued: 0,
    queuedMessages: [],
    background: 0,
    tasks: [],
    awaitingBackground: false,
    stalled: false,
    turnStartedAt: null,
    ...over,
  };
}

export function createTranscriptItem(over: Partial<TranscriptItem> = {}): TranscriptItem {
  return {
    detail: null,
    isError: false,
    kind: "text",
    meta: null,
    question: null,
    role: "assistant",
    text: "",
    timestamp: null,
    toolName: null,
    truncated: false,
    ...over,
  };
}

export function createSessionSummary(
  over: Partial<SessionSummary> & Pick<SessionSummary, "id" | "source" | "title">,
  clock: Clock = createClock(),
): SessionSummary {
  const cwd = over.cwd !== undefined ? over.cwd : SYNTHETIC_PROJECTS.shopApi;
  return {
    activity: "idle",
    attentionAt: null,
    createdAt: clock.hoursAgo(2),
    cwd,
    filePath: `/Users/alex/.droppen/sessions/${over.source}/${over.id}.jsonl`,
    gitBranch: "main",
    pinned: false,
    repoKey: cwd,
    resident: createResident(),
    scope: "owned",
    sizeBytes: 12_480,
    status: "idle",
    unread: false,
    unreadCount: 0,
    updatedAt: clock.minutesAgo(5),
    ...over,
  };
}

const ACCOUNT_LABELS: Record<string, string> = {
  "acct-claude-work": "Work Pro",
  "acct-claude-default": "Personal Pro",
  "acct-claude-capped": "Capped Gateway",
  "acct-claude-env-override": "Env Compact",
  "acct-claude-stale-saved": "Stale Compact",
  "acct-claude-team": "Team Gateway",
  "acct-codex-main": "Codex Workspace",
};

export function createSessionRecord(
  summary: SessionSummary,
  items: TranscriptItem[],
  over: Partial<Omit<SessionRecord, "summary" | "items">> = {},
): SessionRecord {
  return {
    summary,
    items,
    canSend: true,
    sendBlockReason: null,
    cliChoice: {
      model: summary.source === "codex" ? "gpt-5.4" : summary.source === "acp" ? "demo-fast" : "claude-sonnet-4-6",
      effort: "medium",
      permission: "auto",
      at: summary.updatedAt,
    },
    contextTokens: 38_400,
    contextWindow: 200_000,
    claudeRoot: summary.source === "claude" ? "managed" : null,
    account: summary.accountId
      ? { id: summary.accountId, label: ACCOUNT_LABELS[summary.accountId] ?? summary.accountId }
      : null,
    receipts: [],
    questions: [],
    permissions: [],
    notices: [],
    injection: null,
    checklist: { done: 0, total: 0, items: [] },
    peek: {
      model: summary.source === "codex" ? "gpt-5.4" : summary.source === "acp" ? "demo-fast" : "claude-sonnet-4-6",
      effort: "medium",
    },
    sigSeq: 1,
    ...over,
  };
}

/**
 * Core synthetic local workspace dataset used by PR 1's `workspace-default`
 * scenario: 6 multi-project sessions across Claude Code, Codex, and ACP.
 */
export function createCoreSessions(clock: Clock = createClock()): SessionRecord[] {
  const checkoutSummary = createSessionSummary(
    {
      id: "sess-checkout-retry",
      source: "claude",
      title: "Add jittered retry backoff to checkout webhook",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/webhook-retry",
      accountId: "acct-claude-work",
      pinned: true,
      updatedAt: clock.minutesAgo(4),
      createdAt: clock.hoursAgo(2),
      sizeBytes: 28_640,
    },
    clock,
  );
  const checkoutItems: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Inspect `src/retry.ts` in `shop-api` and add bounded full-jitter backoff so webhook retries don't synchronize after a gateway timeout.",
      timestamp: clock.minutesAgo(18),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "thinking",
      text: "Check the current exponential backoff implementation in `src/retry.ts`, verify whether callers expect deterministic seeds in unit tests, and keep the cap at 15s.",
      timestamp: clock.minutesAgo(17),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Read",
      toolUseId: "tu-read-retry",
      text: "src/retry.ts",
      detail: JSON.stringify({ file_path: `${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts` }, null, 2),
      timestamp: clock.minutesAgo(17),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Read",
      resultOf: "tu-read-retry",
      text: "Read 8 lines from src/retry.ts",
      detail: [
        "1: export interface RetryPolicy {",
        "2:   maxAttempts: number;",
        "3:   baseDelayMs: number;",
        "4: }",
        "5: export function nextBackoffMs(attempt: number, policy: RetryPolicy): number {",
        "6:   return Math.min(policy.baseDelayMs * 2 ** Math.max(0, attempt - 1), 15_000);",
        "7: }",
      ].join("\n"),
      timestamp: clock.minutesAgo(17),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Edit",
      toolUseId: "tu-edit-retry",
      text: "src/retry.ts",
      detail: JSON.stringify({ file_path: `${SYNTHETIC_PROJECTS.shopApi}/src/retry.ts` }, null, 2),
      timestamp: clock.minutesAgo(15),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Edit",
      resultOf: "tu-edit-retry",
      text: "Updated src/retry.ts",
      structuredPatch: [
        {
          oldStart: 1,
          oldLines: 7,
          newStart: 1,
          newLines: 10,
          lines: [
            " export interface RetryPolicy {",
            "   maxAttempts: number;",
            "   baseDelayMs: number;",
            "+  maxDelayMs?: number;",
            " }",
            "-export function nextBackoffMs(attempt: number, policy: RetryPolicy): number {",
            "-  return Math.min(policy.baseDelayMs * 2 ** Math.max(0, attempt - 1), 15_000);",
            "+export function nextBackoffMs(attempt: number, policy: RetryPolicy, random = Math.random): number {",
            "+  const cap = policy.maxDelayMs ?? 15_000;",
            "+  const ceiling = Math.min(policy.baseDelayMs * 2 ** Math.max(0, attempt - 1), cap);",
            "+  return Math.round(ceiling * (0.5 + random() * 0.5));",
            " }",
          ],
        },
      ],
      timestamp: clock.minutesAgo(15),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "Bash",
      toolUseId: "tu-test-retry",
      text: "pnpm test src/retry.test.ts",
      detail: "pnpm test src/retry.test.ts",
      timestamp: clock.minutesAgo(12),
    }),
    createTranscriptItem({
      role: "user",
      kind: "tool_result",
      toolName: "Bash",
      resultOf: "tu-test-retry",
      text: "4 tests passed in 118ms",
      detail: "PASS src/retry.test.ts\n  ✓ stays within [50%, 100%] of exponential ceiling (3ms)\n  ✓ respects custom maxDelayMs cap (1ms)\n  ✓ handles attempt <= 1 safely (1ms)\n  ✓ deterministic when random seed injected (1ms)",
      timestamp: clock.minutesAgo(12),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: [
        "Added bounded half-jitter backoff in `src/retry.ts` with an injectable `random` parameter for deterministic tests.",
        "",
        "| Attempt | Ceiling (`base = 500ms`) | Jittered Range |",
        "| --- | --- | --- |",
        "| 1 | 500 ms | 250–500 ms |",
        "| 2 | 1,000 ms | 500–1,000 ms |",
        "| 4 | 4,000 ms | 2,000–4,000 ms |",
        "| 6+ | 15,000 ms (cap) | 7,500–15,000 ms |",
        "",
        "All 4 retry tests pass. Send another message here to test interactive mock replies.",
      ].join("\n"),
      timestamp: clock.minutesAgo(4),
    }),
  ];

  const searchSummary = createSessionSummary(
    {
      id: "sess-search-index",
      source: "codex",
      title: "Review compound index for order lookup queries",
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "perf/order-index",
      accountId: "acct-codex-main",
      unread: true,
      unreadCount: 2,
      updatedAt: clock.minutesAgo(9),
      createdAt: clock.hoursAgo(3),
      sizeBytes: 19_200,
    },
    clock,
  );
  const searchItems: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Check whether `(merchant_id, created_at DESC)` covers the pending-orders pagination query without a filesort.",
      timestamp: clock.minutesAgo(14),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Yes — moving `status` to a partial index predicate (`WHERE status = 'pending'`) keeps the index ~68% smaller while eliminating the sort step on `created_at DESC`.",
      timestamp: clock.minutesAgo(9),
    }),
  ];

  const tokensSummary = createSessionSummary(
    {
      id: "sess-design-tokens",
      source: "claude",
      title: "Audit dark-mode hairline border contrast across panels",
      cwd: SYNTHETIC_PROJECTS.webApp,
      gitBranch: "ui/contrast-audit",
      accountId: "acct-claude-work",
      activity: "working",
      status: "running",
      pinned: true,
      resident: createResident({
        phase: "working",
        turnStartedAt: clock.minutesAgo(1),
      }),
      children: [
        {
          id: "sub-token-scan",
          kind: "agent",
          name: "Inspect button & chip contrast",
          role: "explorer",
          status: "working",
          unread: false,
          updatedAt: clock.minutesAgo(1),
          children: [],
        },
      ],
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.minutesAgo(35),
      sizeBytes: 22_100,
    },
    clock,
  );
  const tokensItems: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Verify that faint labels and secondary badges clear WCAG AA (4.5:1) on both light and dark drafting-sheet surfaces.",
      timestamp: clock.minutesAgo(3),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Scanning surface tokens and checking computed contrast ratios across primary, raised, and hover wells now.",
      timestamp: clock.minutesAgo(1),
    }),
  ];

  const releaseQuestion: SessionQuestion = {
    requestId: "req-q-release-channel",
    toolUseId: "tu-ask-release",
    state: "pending",
    createdAt: clock.minutesAgo(6),
    answeredAt: null,
    answeredBy: null,
    answers: null,
    response: null,
    questions: [
      {
        header: "Target channel",
        question: "Which release notes layout should we publish for the preview guide?",
        multiSelect: false,
        options: [
          { label: "Compact changelog", description: "Single bulleted list grouped by area" },
          { label: "Detailed walkthrough", description: "Include migration notes and screenshots" },
        ],
      },
    ],
  };

  const releaseSummary = createSessionSummary(
    {
      id: "sess-release-notes",
      source: "acp",
      acpAgent: "demo-agent",
      title: "Draft docs guide for standalone frontend preview",
      cwd: SYNTHETIC_PROJECTS.docsSite,
      gitBranch: "docs/preview-guide",
      asking: true,
      attentionAt: clock.minutesAgo(6),
      status: "waiting",
      resident: createResident({
        phase: "idle",
        asking: true,
      }),
      updatedAt: clock.minutesAgo(6),
      createdAt: clock.hoursAgo(1),
      sizeBytes: 11_300,
    },
    clock,
  );
  const releaseItems: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Draft a concise contributor guide explaining how to run the standalone frontend preview.",
      timestamp: clock.minutesAgo(10),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName: "AskUserQuestion",
      toolUseId: "tu-ask-release",
      text: "Which release notes layout should we publish for the preview guide?",
      question: releaseQuestion.questions,
      timestamp: clock.minutesAgo(6),
    }),
  ];

  const cacheSummary = createSessionSummary(
    {
      id: "sess-cache-eviction",
      source: "claude",
      title: "Fix LRU eviction race when reopening cached views",
      cwd: SYNTHETIC_PROJECTS.webApp,
      gitBranch: "fix/lru-evict",
      accountId: "acct-claude-work",
      updatedAt: clock.hoursAgo(5),
      createdAt: clock.daysAgo(1),
      sizeBytes: 15_900,
    },
    clock,
  );
  const cacheItems: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Promote the accessed entry before checking capacity so a hit at capacity never evicts the key we just read.",
      timestamp: clock.hoursAgo(5),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Reordered the touch-before-evict step and added a regression test at `capacity = 1`.",
      timestamp: clock.hoursAgo(5),
    }),
  ];

  const ciSummary = createSessionSummary(
    {
      id: "sess-ci-matrix",
      source: "codex",
      title: "Trim duplicate Node install step in docs check",
      cwd: SYNTHETIC_PROJECTS.docsSite,
      gitBranch: "chore/ci-cache",
      accountId: "acct-codex-main",
      updatedAt: clock.daysAgo(1),
      createdAt: clock.daysAgo(2),
      sizeBytes: 8_400,
    },
    clock,
  );
  const ciItems: TranscriptItem[] = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Deduplicate the docs link-check setup step so it shares the pnpm store cache.",
      timestamp: clock.daysAgo(1),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Done — the job now reuses the pnpm cache and finishes in ~22s.",
      timestamp: clock.daysAgo(1),
    }),
  ];

  return [
    createSessionRecord(checkoutSummary, checkoutItems, {
      contextTokens: 46_200,
      checklist: {
        done: 2,
        total: 3,
        items: [
          { id: "chk-1", title: "Add bounded jitter to nextBackoffMs", status: "completed" },
          { id: "chk-2", title: "Run retry unit tests", status: "completed" },
          { id: "chk-3", title: "Document maxDelayMs option in README", status: "pending" },
        ],
      },
    }),
    createSessionRecord(searchSummary, searchItems, { contextTokens: 18_900 }),
    createSessionRecord(tokensSummary, tokensItems, { contextTokens: 64_500 }),
    createSessionRecord(releaseSummary, releaseItems, {
      contextTokens: 12_100,
      questions: [releaseQuestion],
    }),
    createSessionRecord(cacheSummary, cacheItems, { contextTokens: 29_400 }),
    createSessionRecord(ciSummary, ciItems, { contextTokens: 9_800 }),
  ];
}
