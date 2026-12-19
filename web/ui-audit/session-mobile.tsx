/*
 * Synthetic session & mobile visual fixture (`?fixture=session-mobile`):
 * covers PermissionCard (pending + settled), QuestionCard (single-tap +
 * multi-select + settled), SessionHeader metadata chips (AgentNameChip,
 * SessionMetaChip), ActivityBar + real SessionDetail jump-to-newest strip,
 * BackgroundTaskPanel (3 tasks + foldable 5 tasks), and SecondaryPane
 * PanePicker / SessionPickerPanel.
 *
 * 100% synthetic, neutral data only.
 */
import "@/index.css";
import { GitBranchIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { PaneLeafContent } from "@/app/secondary-pane";
import type { PaneContent } from "@/app/pane-tree";
import { SourceIcon } from "@/components/source-icon";
import { AccountSettings } from "@/features/cloud/account-settings";
import { ActivityBar } from "@/features/sessions/activity-bar";
import { BackgroundTaskPanel } from "@/features/sessions/background-panel";
import { FirstUnreadButton } from "@/features/sessions/first-unread-view";
import { PendingPermissions, PermissionCardView } from "@/features/sessions/permission-card";
import { QuestionCardView } from "@/features/sessions/question-card";
import type { LiveSubtask } from "@/features/sessions/session-activity";
import { SessionDetail } from "@/features/sessions/session-detail";
import { SessionHeader } from "@/features/sessions/session-header";
import { AgentNameChip, SessionMetaChip, sessionMetaFacts } from "@/features/sessions/session-meta";
import type { SessionPermission } from "@/features/sessions/session-permissions";
import type { QuestionDraft, SessionQuestion } from "@/features/sessions/session-questions";
import { applyLanguage, type LanguagePref } from "@/i18n";
import type { AccountPasskey, SignInMethods } from "@/lib/hub/api";
import { createClock } from "../fixtures/datasets/common";
import {
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type TranscriptItem,
} from "../fixtures/datasets/sessions";
import { createAccount } from "../fixtures/datasets/settings";
import { sessionRecordKey } from "../fixtures/mock-transport";
import { clearLocalStorageSafely, mountMockMachine, noop, renderAuditApp } from "./harness";

const BASE_MS = Date.UTC(2026, 10, 15, 14, 20, 0);
const at = (offsetMs: number) => new Date(BASE_MS + offsetMs).toISOString();

const PENDING_PERMISSION: SessionPermission = {
  requestId: "perm-audit-1",
  toolName: "mcp:workspace:run_command",
  title: "Run integration test suite in workspace",
  reason: "Verifies stream chunker fixes before committing changes.",
  input: "cargo test -p tokenizer --test stream_boundary -- --nocapture",
  options: [
    { id: "allow-once", name: "Allow once", kind: "allow_once" },
    { id: "allow-always", name: "Always allow", kind: "allow_always" },
    { id: "reject-once", name: "Reject", kind: "reject_once" },
  ],
  state: "pending",
  createdAt: at(0),
};

const SETTLED_PERMISSION: SessionPermission = {
  requestId: "perm-audit-2",
  toolName: "Edit",
  title: "Update stream boundary parser in src/stream/chunker.rs",
  reason: null,
  input: null,
  options: [
    { id: "allow-once", name: "Allow once", kind: "allow_once" },
    { id: "reject-once", name: "Reject", kind: "reject_once" },
  ],
  state: "resolved",
  selectedOptionId: "allow-once",
  answeredBy: "operator",
  createdAt: at(-120_000),
  answeredAt: at(-115_000),
};

const SINGLE_QUESTION_ITEM: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "tool_use",
  toolName: "AskUserQuestion",
  toolUseId: "q-single-1",
  meta: "Model A",
  timestamp: at(10_000),
});

const SINGLE_QUESTION: SessionQuestion = {
  requestId: "q-req-1",
  toolUseId: "q-single-1",
  state: "pending",
  questions: [
    {
      header: "Fallback strategy",
      question: "How should a lone trailing CR at EOF be handled when the stream closes cleanly?",
      multiSelect: false,
      options: [
        { label: "Flush as literal CR", description: "Preserve every byte from the upstream pipe" },
        { label: "Normalize to LF", description: "Match line endings emitted by mid-stream chunks" },
        { label: "Emit parse warning", description: "Surface truncation in the diagnostic channel" },
      ],
    },
  ],
  createdAt: at(10_000),
};

const MULTI_QUESTION_ITEM: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "tool_use",
  toolName: "AskUserQuestion",
  toolUseId: "q-multi-1",
  meta: "Model A",
  timestamp: at(20_000),
});

const MULTI_QUESTION: SessionQuestion = {
  requestId: "q-req-2",
  toolUseId: "q-multi-1",
  state: "pending",
  questions: [
    {
      header: "Verification scope",
      question: "Which checks should run before marking the task complete?",
      multiSelect: true,
      options: [
        { label: "Unit tests", description: "Fast stream boundary regressions" },
        { label: "Fuzz corpus", description: "Replay saved crash inputs across chunk sizes" },
      ],
    },
  ],
  createdAt: at(20_000),
};

const MULTI_DRAFT: QuestionDraft = {
  picked: { 0: [0] },
  other: {},
};

const SETTLED_QUESTION_ITEM: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "tool_use",
  toolName: "AskUserQuestion",
  toolUseId: "q-settled-1",
  meta: "Model A",
  timestamp: at(-60_000),
});

const SETTLED_QUESTION: SessionQuestion = {
  requestId: "q-req-3",
  toolUseId: "q-settled-1",
  state: "answered",
  questions: [
    {
      header: "Target branch",
      question: "Should the patch target the stable release branch as well?",
      multiSelect: false,
      options: [
        { label: "Main only", description: "Keep the release branch frozen" },
        { label: "Backport to stable", description: "Cherry-pick after CI passes" },
      ],
    },
  ],
  answers: {
    "Should the patch target the stable release branch as well?": "Main only",
  },
  answeredBy: "operator",
  createdAt: at(-60_000),
  answeredAt: at(-52_000),
};

const BG_SUBTASKS_THREE: LiveSubtask[] = [
  {
    id: "bg-1",
    taskId: "task-shell-1",
    background: true,
    text: "cargo bench -p tokenizer --bench throughput -- --baseline crlf",
    meta: "shell command",
    detail: "cargo bench -p tokenizer --bench throughput -- --baseline crlf\nRunning benches/throughput.rs (target/release/deps/throughput)",
    durationMs: 142_000,
    startedAt: at(-142_000),
  },
  {
    id: "bg-2",
    taskId: "task-agent-1",
    background: false,
    subagentType: "Explore",
    text: "Audit decoder state machine for partial UTF-8 sequences",
    meta: "subagent",
    detail: "Inspect src/stream/utf8.rs and check how incomplete multi-byte sequences behave across chunk boundaries.",
    lastToolName: "Grep",
    toolUses: 7,
    totalTokens: 18_400,
    durationMs: 68_000,
    startedAt: at(-68_000),
  },
  {
    id: "bg-3",
    taskId: "task-agent-2",
    background: false,
    subagentType: "Worker",
    text: "Verify fixture parity across narrow viewports",
    meta: "subagent",
    lastToolName: "Read",
    toolUses: 3,
    totalTokens: 9_200,
    durationMs: 29_000,
    startedAt: at(-29_000),
  },
];

const BG_SUBTASKS_FIVE: LiveSubtask[] = [
  ...BG_SUBTASKS_THREE,
  {
    id: "bg-4",
    taskId: "task-agent-3",
    background: false,
    subagentType: "Worker",
    text: "Check locale bundles for missing keys",
    durationMs: 19_000,
    startedAt: at(-19_000),
  },
  {
    id: "bg-5",
    taskId: "task-shell-2",
    background: true,
    text: "node scripts/check-module-size.mjs",
    durationMs: 11_000,
    startedAt: at(-11_000),
  },
];

const HEADER_FACTS = sessionMetaFacts({
  cwd: "/workspace/demo-repo",
  updatedAt: at(0),
  sizeBytes: 48_213,
  totalItems: 142,
  omittedItems: 0,
});

function CardsSection() {
  const [singleDraft, setSingleDraft] = useState<QuestionDraft>({ picked: {}, other: {} });
  const [multiDraft, setMultiDraft] = useState<QuestionDraft>(MULTI_DRAFT);
  return (
    <div data-audit-case="cards" className="flex flex-col gap-3 bg-bg">
      <div data-audit-case="permission-dock" className="border-t border-border bg-panel pb-3">
        <PendingPermissions
          permissions={[PENDING_PERMISSION]}
          session={{ source: "claude", id: "sess-audit-1" }}
        />
      </div>
      <div data-audit-case="permission-settled" className="px-4 max-md:px-2">
        <PermissionCardView permission={SETTLED_PERMISSION} />
      </div>
      <div data-audit-case="question-single">
        <QuestionCardView
          item={SINGLE_QUESTION_ITEM}
          question={SINGLE_QUESTION}
          draft={singleDraft}
          onDraft={setSingleDraft}
          onSubmit={noop}
          onDismiss={noop}
        />
      </div>
      <div data-audit-case="question-multi">
        <QuestionCardView
          item={MULTI_QUESTION_ITEM}
          question={MULTI_QUESTION}
          draft={multiDraft}
          onDraft={setMultiDraft}
          onSubmit={noop}
          onDismiss={noop}
        />
      </div>
      <div data-audit-case="question-settled">
        <QuestionCardView item={SETTLED_QUESTION_ITEM} question={SETTLED_QUESTION} />
      </div>
    </div>
  );
}

function HeaderSection() {
  return (
    <div data-audit-case="header-meta" className="bg-bg">
      <SessionHeader
        titleRow={
          <span className="min-w-0 flex-1 truncate text-[13px] font-semibold max-md:text-[15px]">
            Fix CRLF split across stream chunks
          </span>
        }
        metadata={
          <>
            <SourceIcon source="claude" className="text-muted" />
            <AgentNameChip name="worker-alpha-01" />
            <span className="flex min-w-0 items-center gap-1 font-mono text-2xs text-muted" title="feat/stream-fix">
              <GitBranchIcon aria-hidden="true" className="size-3 shrink-0" />
              <span className="truncate">feat/stream-fix</span>
            </span>
            <SessionMetaChip facts={HEADER_FACTS} />
          </>
        }
      />
    </div>
  );
}

function ControlsSection() {
  return (
    <div data-audit-case="controls" className="flex flex-col gap-3 bg-bg">
      <div data-audit-case="first-unread-strip" className="relative flex h-8 shrink-0 items-center border-y border-border bg-bg px-3">
        <FirstUnreadButton
          view={{ kind: "offer", target: { index: 4, count: 12 } }}
          onJump={noop}
          onCancel={noop}
          className="mx-auto"
        />
      </div>
      <div data-audit-case="activity-working" className="bg-panel">
        <ActivityBar
          banner={{ kind: "working", queued: 2, stalled: false }}
          subtask={{ id: "sub-1", background: true, text: "cargo bench -p tokenizer --bench throughput" }}
          progress={{ count: 14, startedAtMs: BASE_MS - 125_000, lastAtMs: BASE_MS - 4_000 }}
          stopping={false}
          onStop={noop}
        />
      </div>
    </div>
  );
}

function BackgroundSection() {
  return (
    <div data-audit-case="background" className="flex flex-col gap-3 bg-bg">
      <div data-audit-case="background-three">
        <BackgroundTaskPanel
          panel={{ count: 3, subtasks: BG_SUBTASKS_THREE }}
          now={BASE_MS}
          onStop={noop}
        />
      </div>
      <div data-audit-case="background-foldable">
        <BackgroundTaskPanel
          panel={{ count: 5, subtasks: BG_SUBTASKS_FIVE }}
          now={BASE_MS}
          onStop={noop}
        />
      </div>
    </div>
  );
}

const PASSKEY_ROWS: AccountPasskey[] = [
  {
    id: "pk-audit-1",
    label: "Workstation Key",
    provider: "Platform Keychain",
    credentialId: "AQID",
    credHash: "ab".repeat(32),
    backupEligible: true,
    backupState: true,
    prf: "yes",
    createdMs: Date.UTC(2026, 9, 17, 10, 0),
    createdBy: "d-1",
    lastUsedMs: Date.UTC(2026, 10, 14, 18, 30),
    unlock: "on",
  },
  {
    id: "pk-audit-2",
    label: "",
    provider: "Hardware Key 5",
    credentialId: "BAUG",
    credHash: "cd".repeat(32),
    backupEligible: false,
    backupState: false,
    prf: "yes",
    createdMs: Date.UTC(2026, 9, 20, 12, 0),
    createdBy: "d-1",
    lastUsedMs: null,
    unlock: "off",
  },
];

function PasskeyVerifyFixture() {
  const methods: SignInMethods = { password: true, max: 10, passkeys: PASSKEY_ROWS };
  const hashes = new Map(PASSKEY_ROWS.map((p) => [p.id, p.credHash]));
  const fakeAccount = {
    account: "acct-audit-1",
    standing: "active",
    isAdmin: true,
    chain: { isV3: true, currentRecoveryKey: new Uint8Array(32) },
    session: { token: "fixture-token" },
    passkeySlotFor: (hash: string) => (hash === PASSKEY_ROWS[0]!.credHash ? { slot: { slot: "p-aaaaaaaaaaaa" } } : null),
  } as never;
  return (
    <div data-fixture-root="" className="mx-auto max-w-3xl bg-bg py-2">
      <AccountSettings
        account={fakeAccount}
        email="operator@example.test"
        verified
        methods={methods}
        hashes={hashes}
        loadError={null}
        rpId="example.test"
        token="fixture-token"
        onChanged={noop}
        onWords={noop}
      />
    </div>
  );
}

function PanePickerSection() {
  const [content, setContent] = useState<PaneContent>({ kind: "picker" });
  return (
    <div data-audit-case="secondary-pane" className="flex flex-col border border-border bg-bg" style={{ height: 520 }}>
      <PaneLeafContent content={content} onChange={setContent} onClose={noop} />
    </div>
  );
}

const SESSION_ID = "sess-mobile-audit-1";
const AUDIT_MACHINE = "workstation";

function buildLongTranscript(): TranscriptItem[] {
  const out: TranscriptItem[] = [];
  for (let i = 0; i < 16; i++) {
    out.push(
      createTranscriptItem({
        role: i % 2 === 0 ? "user" : "assistant",
        kind: "text",
        model: i % 2 === 1 ? "Model A" : undefined,
        timestamp: at(-600_000 + i * 25_000),
        text:
          i % 2 === 0
            ? `Step ${i / 2 + 1}: verify stream chunk boundary behavior when chunks split across CRLF markers.`
            : `Checked chunk boundary case ${Math.floor(i / 2) + 1}: buffered trailing carriage return stays intact until the next frame arrives and flushes cleanly at EOF.`,
      }),
    );
  }
  return out;
}

async function mountLiveSessionPart(lang: LanguagePref): Promise<void> {
  const clock = createClock(BASE_MS);
  const items = buildLongTranscript();
  const summary = createSessionSummary(
    {
      id: SESSION_ID,
      source: "claude",
      title: "Fix CRLF split across stream chunks",
      cwd: "/workspace/demo-repo",
      gitBranch: "feat/stream-fix",
      agentName: "worker-alpha-01",
      accountId: "acct-work",
      activity: "working",
      status: "running",
      sizeBytes: 48_213,
      updatedAt: at(0),
      resident: createResident({
        phase: "working",
        queued: 2,
        turnStartedAt: at(-95_000),
      }),
    },
    clock,
  );
  const record = createSessionRecord(summary, items, {
    claudeRoot: "managed",
    account: { id: "acct-work", label: "Work" },
    cliChoice: { model: "model-a", effort: "high", permission: "auto", at: at(0) },
  });

  mountMockMachine(
    (state) => {
      state.sessions.clear();
      state.sessions.set(sessionRecordKey("claude", SESSION_ID), record);
      state.accounts = {
        accounts: [createAccount({ id: "acct-work", label: "Work", usageEnabled: true, rotation: false })],
        defaultAccountId: "acct-work",
        defaultCodexAccountId: null,
      };
      state.composerPrefs = {
        defaults: {},
        sessions: {
          [`claude/${SESSION_ID}`]: { model: "model-b", updatedAt: at(-10_000) },
        },
      };
      state.modelsBySource = {
        ...state.modelsBySource,
        claude: {
          models: [
            { id: "model-a", label: "Model A", efforts: ["low", "medium", "high"], defaultEffort: "high" },
            { id: "model-b", label: "Model B", efforts: ["low", "medium", "high"], defaultEffort: "high" },
          ],
          source: "cache",
        },
      };
      state.prefs = { ...state.prefs, language: lang, transcriptStyle: "flat" };
    },
    { machineKey: AUDIT_MACHINE, machineName: AUDIT_MACHINE, shell: "local", clock },
  );
  clearLocalStorageSafely();
  await applyLanguage(lang);

  const router = await import("@tanstack/react-router");
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const detailRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "sessions/$source/$id",
    component: SessionDetail,
  });
  const listRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => null });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([detailRoute, listRoute]),
    history: router.createMemoryHistory({ initialEntries: [`/sessions/claude/${SESSION_ID}`] }),
  });
  await routes.load();

  renderAuditApp(
    <div data-fixture-root="" data-session-view="" className="flex h-full min-h-0 min-w-0 flex-col bg-bg">
      <router.RouterProvider router={routes} />
    </div>,
    { machine: AUDIT_MACHINE, icons: true, globalFeed: true },
  );
}

export async function mountSessionMobile(query: URLSearchParams): Promise<void> {
  const lang = (query.get("lang") as LanguagePref | null) ?? "en";
  const part = query.get("part") ?? "all";

  if (part === "session") {
    await mountLiveSessionPart(lang);
    return;
  }

  if (part === "passkey") {
    clearLocalStorageSafely();
    await applyLanguage(lang);
    renderAuditApp(<PasskeyVerifyFixture />, { machine: AUDIT_MACHINE, icons: true });
    return;
  }

  const clock = createClock(BASE_MS);
  const sampleSummary = createSessionSummary(
    {
      id: "sess-picker-1",
      source: "claude",
      title: "Fix CRLF split across stream chunks",
      cwd: "/workspace/demo-repo",
      gitBranch: "feat/stream-fix",
      updatedAt: at(-60_000),
    },
    clock,
  );
  mountMockMachine(
    (state) => {
      state.sessions.clear();
      state.sessions.set(sessionRecordKey("claude", sampleSummary.id), createSessionRecord(sampleSummary, []));
      state.prefs = { ...state.prefs, language: lang, transcriptStyle: "flat" };
    },
    { machineKey: AUDIT_MACHINE, machineName: AUDIT_MACHINE, shell: "local", clock },
  );
  clearLocalStorageSafely();
  await applyLanguage(lang);

  renderAuditApp(
    <div data-fixture-root="" className="mx-auto flex max-w-4xl flex-col gap-4 bg-bg py-3">
      {(part === "all" || part === "header") && <HeaderSection />}
      {(part === "all" || part === "cards") && <CardsSection />}
      {(part === "all" || part === "controls") && <ControlsSection />}
      {(part === "all" || part === "background" || part === "bg-pane") && <BackgroundSection />}
      {(part === "all" || part === "pane" || part === "bg-pane") && <PanePickerSection />}
    </div>,
    { machine: AUDIT_MACHINE, icons: true, globalFeed: true },
  );
}
