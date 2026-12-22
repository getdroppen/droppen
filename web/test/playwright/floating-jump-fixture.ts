/**
 * Synthetic, brand-neutral sessions for testing and capturing the floating
 * jump-to-newest and first-unread overlays (`floating-jump-button.spec.ts`).
 *
 * Every session uses `source: "acp"` with `acpAgent: "model-a"` and `Model A`
 * so no third-party agent or model brand names appear anywhere in the DOM.
 */
import type { PaneNode } from "@/app/pane-tree";
import { createClock, FIXED_NOW_MS, SYNTHETIC_PROJECTS } from "../../fixtures/datasets/common";
import { applyModelABranding } from "../../fixtures/datasets/running-steps";
import {
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionRecord,
  type TranscriptItem,
} from "../../fixtures/datasets/sessions";
import { createDefaultMockState, sessionRecordKey, type MockServerState } from "../../fixtures/mock-transport";

const MODEL_A = "Model A";
const isoAt = (minutes: number) => new Date(FIXED_NOW_MS - 6 * 3600_000 + minutes * 60_000).toISOString();

export const JUMP_SESSIONS = {
  main: { source: "acp", id: "sess-jump-main", title: "Audit retry timing across stream reconnects" },
  approvals: { source: "acp", id: "sess-jump-approvals", title: "Run database migration check and verify schema" },
  unread: { source: "acp", id: "sess-jump-unread", title: "Review pagination boundary assertions" },
  pane2: { source: "acp", id: "sess-jump-pane-2", title: "Inspect cache eviction metrics" },
  pane3: { source: "acp", id: "sess-jump-pane-3", title: "Verify structured log formatting" },
} as const;

export const SPLIT_SCREEN_ID = "scr-jump-split-3";

const USER_PROMPTS = [
  "Check whether reconnect backoff resets cleanly after the first stable frame.",
  "Confirm the scroll offset stays anchored when earlier history pages prepend.",
  "Summarize the remaining edge cases before we open the pull request.",
  "Verify that the layout keeps zero horizontal overflow at narrow widths.",
  "Inspect the snapshot serializer for deterministic key ordering.",
  "Check how queued messages drain once a pending approval is resolved.",
];

const ASSISTANT_REPLIES = [
  "Checked `src/transport/backoff.ts`: the retry delay resets to 250ms as soon as a keepalive frame lands, and the jitter ceiling stays bounded at 15 seconds.",
  "Verified the viewport anchor path: prepending older turns computes the delta from the topmost laid-out row so the visible line remains stationary.",
  "All unit checks and boundary assertions pass. The remaining item is confirming keyboard focus order when transient banners mount and unmount.",
  "Measured the container width across desktop and mobile breakpoints: every card, table, and code fence wraps or pans inside its own box without pushing the page sideways.",
  "The serializer sorts keys lexicographically before hashing, so repeated runs over the same fixture emit byte-identical output.",
  "Queued prompts stay in FIFO order while a permission prompt waits for confirmation, then drain automatically once the decision succeeds.",
];

function buildConversation(prefix: string, turns: number, startMinute = 0): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (let i = 0; i < turns; i++) {
    const tUser = isoAt(startMinute + i * 3);
    const tReply = isoAt(startMinute + i * 3 + 1);
    items.push(
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: `[${prefix} #${i + 1}] ${USER_PROMPTS[i % USER_PROMPTS.length]}`,
        timestamp: tUser,
      }),
      createTranscriptItem({
        role: "assistant",
        kind: "text",
        model: MODEL_A,
        text: `Turn ${i + 1}: ${ASSISTANT_REPLIES[i % ASSISTANT_REPLIES.length]}`,
        timestamp: tReply,
      }),
    );
  }
  return items;
}

function makeModelARecord(
  summary: ReturnType<typeof createSessionSummary>,
  items: TranscriptItem[],
  over: Partial<Omit<SessionRecord, "summary" | "items">> = {},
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
    contextTokens: 24_000,
    ...over,
  });
}

export function createFloatingJumpScenario(opts: { bg?: boolean } = {}): MockServerState {
  const clock = createClock(FIXED_NOW_MS);
  const state = applyModelABranding(createDefaultMockState(clock));
  state.sessions.clear();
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

  const mainItems = buildConversation("Main", 24, 0);
  const mainSummary = createSessionSummary(
    {
      id: JUMP_SESSIONS.main.id,
      source: "acp",
      acpAgent: "model-a",
      title: JUMP_SESSIONS.main.title,
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/retry-bounds",
      activity: "idle",
      status: "idle",
      updatedAt: clock.minutesAgo(2),
      createdAt: clock.hoursAgo(3),
    },
    clock,
  );

  const approvalsItems = buildConversation("Deploy", 20, 10);
  const approvalsSummary = createSessionSummary(
    {
      id: JUMP_SESSIONS.approvals.id,
      source: "acp",
      acpAgent: "model-a",
      title: JUMP_SESSIONS.approvals.title,
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/schema-check",
      activity: "asking",
      status: "running",
      asking: true,
      resident: createResident({
        phase: "working",
        queued: 2,
        queuedMessages: [
          { id: "q-jump-1", text: "Run the smoke tests once the dry-run finishes." },
          { id: "q-jump-2", text: "Export the verification summary into docs/notes.md." },
        ],
        turnStartedAt: clock.isoOffset(-48_000),
      }),
      updatedAt: clock.isoOffset(-15_000),
      createdAt: clock.hoursAgo(2),
    },
    clock,
  );

  const unreadItems = buildConversation("Review", 24, 20);
  const unreadSummary = createSessionSummary(
    {
      id: JUMP_SESSIONS.unread.id,
      source: "acp",
      acpAgent: "model-a",
      title: JUMP_SESSIONS.unread.title,
      cwd: SYNTHETIC_PROJECTS.docsSite,
      gitBranch: "feat/pagination-check",
      activity: opts.bg ? "background" : "idle",
      status: "idle",
      unread: true,
      unreadCount: 16,
      resident: createResident({
        phase: "idle",
        background: opts.bg ? 2 : 0,
        tasks: opts.bg
          ? [
              {
                taskId: "bg-jump-1",
                background: true,
                description: "Watch integration suite logs",
                startedAt: clock.isoOffset(-120_000),
                durationMs: 120_000,
              },
              {
                taskId: "bg-jump-2",
                background: false,
                agentType: "Verifier",
                description: "Check pagination snapshots across themes",
                startedAt: clock.isoOffset(-45_000),
                durationMs: 45_000,
              },
            ]
          : [],
      }),
      updatedAt: clock.minutesAgo(1),
      createdAt: clock.hoursAgo(2),
    },
    clock,
  );

  const pane2Items = buildConversation("Cache", 20, 30);
  const pane2Summary = createSessionSummary(
    {
      id: JUMP_SESSIONS.pane2.id,
      source: "acp",
      acpAgent: "model-a",
      title: JUMP_SESSIONS.pane2.title,
      cwd: SYNTHETIC_PROJECTS.shopApi,
      gitBranch: "feat/cache-metrics",
      updatedAt: clock.minutesAgo(4),
      createdAt: clock.hoursAgo(3),
    },
    clock,
  );

  const pane3Items = buildConversation("Logs", 20, 40);
  const pane3Summary = createSessionSummary(
    {
      id: JUMP_SESSIONS.pane3.id,
      source: "acp",
      acpAgent: "model-a",
      title: JUMP_SESSIONS.pane3.title,
      cwd: SYNTHETIC_PROJECTS.docsSite,
      gitBranch: "feat/log-format",
      updatedAt: clock.minutesAgo(6),
      createdAt: clock.hoursAgo(3),
    },
    clock,
  );

  const records: SessionRecord[] = [
    makeModelARecord(mainSummary, mainItems),
    makeModelARecord(approvalsSummary, approvalsItems, {
      permissions: [
        {
          requestId: "perm-jump-1",
          kind: "acp",
          state: "pending",
          toolName: "workspace:run_check",
          toolCallId: "tu-perm-jump-1",
          title: "Run schema verification script",
          reason: "Confirms column constraints before generating the migration diff.",
          input: JSON.stringify({ target: "schema-check", dryRun: true }, null, 2),
          options: [
            { id: "allow_once", name: "Allow once", kind: "allow_once" },
            { id: "reject_once", name: "Reject", kind: "reject_once" },
          ],
          selectedOptionId: null,
          createdAt: clock.minutesAgo(1),
          answeredAt: null,
          answeredBy: null,
        },
      ],
    }),
    makeModelARecord(unreadSummary, unreadItems),
    makeModelARecord(pane2Summary, pane2Items),
    makeModelARecord(pane3Summary, pane3Items),
  ];

  for (const record of records) {
    state.sessions.set(sessionRecordKey(record.summary.source, record.summary.id), record);
  }
  state.settings = { ...state.settings, claudeSessionCount: 0, codexSessionCount: 0 };

  const splitLayout: PaneNode = {
    type: "split",
    id: "split-root-3",
    direction: "row",
    ratio: 0.42,
    children: [
      {
        type: "leaf",
        id: "pane-left",
        content: { kind: "session", source: "acp", id: JUMP_SESSIONS.main.id },
      },
      {
        type: "split",
        id: "split-right-2",
        direction: "column",
        ratio: 0.5,
        children: [
          {
            type: "leaf",
            id: "pane-top-right",
            content: { kind: "session", source: "acp", id: JUMP_SESSIONS.pane2.id },
          },
          {
            type: "leaf",
            id: "pane-bottom-right",
            content: { kind: "session", source: "acp", id: JUMP_SESSIONS.pane3.id },
          },
        ],
      },
    ],
  };

  state.screens = {
    listRevision: 1,
    screens: [
      {
        id: SPLIT_SCREEN_ID,
        name: "Three-pane workspace",
        emoji: "3",
        layout: splitLayout,
        createdAt: clock.hoursAgo(2),
        updatedAt: clock.minutesAgo(1),
      },
    ],
  };

  return state;
}
