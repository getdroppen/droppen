/*
 * Messages from other sessions and Droppen's receipts about them, in both
 * transcript styles (`?fixture=cross-session`, `&style=flat|bubble|queue|both`):
 * backed by the shared `web/fixtures/` mock server and dataset builders.
 *
 * 100% synthetic data.
 */
import "@/index.css";
import { createGlobalFeedStore, GlobalFeedContext, type ServerInfo } from "@/app/global-feed";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { BubbleRun, PeerBubble } from "@/features/sessions/bubble-run";
import { ServerQueueList } from "@/features/sessions/server-queue";
import type { QueuedMessage } from "@/features/sessions/session-activity";
import { bubbleRuns, chunkItems, firstTimestamp, type Chunk } from "@/features/sessions/transcript-groups";
import { InBubbleContext, OpenSessionContext, type OpenSessionNav, type TranscriptItem } from "@/features/sessions/transcript-context";
import { ItemBlock } from "@/features/sessions/transcript-rows";
import { LOCAL } from "@/lib/machines/key";
import { createClock } from "../fixtures/datasets/common";
import {
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionRecord,
} from "../fixtures/datasets/sessions";
import { sessionRecordKey } from "../fixtures/mock-transport";
import { mountMockMachine, renderAuditApp } from "./harness";

const BASE_MS = Date.UTC(2026, 10, 15, 10, 0, 0);
const at = (minutes: number) => new Date(BASE_MS + minutes * 60_000).toISOString();

const peerItem = (role: TranscriptItem["role"], text: string, minutes: number, model?: string): TranscriptItem =>
  createTranscriptItem({ role, text, timestamp: at(minutes), ...(model ? { model } : {}) });

const envelope = (from: string, name: string, body: string) =>
  `<cross-session-message from="${from}" from-name="${name}" hop="1">\n\n${body}\n</cross-session-message>`;

const RECEIPT = (event: string, status: string, subject: string, name: string, body: string) =>
  `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="${event}" subject="${subject}" subject-name="${name}" status="${status}" since="${at(20)}" sent="${at(25)}" id="r-${event}" depth="1">\n\n<status-receipt>\n<session ref="${subject}" name="${name}"/>\n${body}\n</status-receipt>\n</cross-session-message>`;

const ITEMS: TranscriptItem[] = [
  peerItem("user", "Hand the parser fix to @builder and tell me when the review is in.", 0),
  peerItem("assistant", "Started **@builder** on the parser fix and asked **agy-review** to check it when it lands.", 1, "claude-opus-5"),
  peerItem(
    "user",
    envelope("claude/7d1e", "@builder", "The parser fix is pushed on the fix/parser-escape branch.\n\n- 14 new cases for nested quotes\n- the old fallback path is gone\n\nReady for review."),
    12,
  ),
  peerItem("user", envelope("acp/9711", "agy-review", "Reviewing fix/parser-escape now; I'll report back in this session."), 14),
  peerItem("user", envelope("uds:/tmp/peer-3.sock", "terminal-peer", "Heads up: the nightly job reuses the same fixture directory."), 16),
  peerItem("user", envelope("codex/4c8a", "codex: Check parser edge cases", "Ran the fuzz corpus against nested escapes; zero regressions."), 18),
  peerItem("user", envelope("claude/2b5d", "@triage", "Watching the CI queue for the parser branch."), 20),
  peerItem(
    "user",
    RECEIPT(
      "turn_end",
      "idle",
      "claude/7d1e",
      "@builder",
      '<state event="turn_end" status="idle" for="5m"/>\n<last-line truncated="false">Pushed the fix and asked for review.</last-line>',
    ),
    25,
  ),
  peerItem(
    "user",
    RECEIPT("waiting", "waiting_permission", "acp/9711", "agy-review", '<state event="waiting" status="waiting_permission" for="6m"/>\n<waiting-on kind="permission">Bash: run the full test suite</waiting-on>'),
    26,
  ),
  peerItem("assistant", "Both are on it. I'll answer agy-review's permission request once you say so.", 27, "claude-opus-5"),
];

function createPeerRecords(): SessionRecord[] {
  const clock = createClock();
  const common = {
    repoKey: "/home/demo/work/parser",
    gitBranch: "fix/parser-escape",
    createdAt: at(1),
    sizeBytes: 48_000,
    claudeRoot: null,
    accountId: null,
    resident: null,
    asking: false,
  } as const;
  return [
    createSessionRecord(
      createSessionSummary(
        {
          ...common,
          source: "claude",
          id: "7d1e",
          title: "Fix the parser's escape handling",
          cwd: "/home/demo/work/parser",
          filePath: "/home/demo/.claude/projects/parser/7d1e.jsonl",
          updatedAt: clock.minutesAgo(4),
          acpAgent: null,
          agentName: "builder",
        },
        clock,
      ),
      [],
      { peek: { model: "claude-opus-5", effort: "high", createdBy: "claude/1a2b", reportTo: "claude/1a2b" } },
    ),
    createSessionRecord(
      createSessionSummary(
        {
          ...common,
          source: "acp",
          id: "9711",
          title: "Review fix/parser-escape",
          cwd: "/home/demo/work/parser",
          filePath: "/home/demo/.local/share/droppen/acp/9711.jsonl",
          updatedAt: clock.minutesAgo(1),
          status: "running",
          activity: "working",
          acpAgent: "agy",
        },
        clock,
      ),
      [],
      { peek: { model: "review-model", createdBy: "claude/1a2b", reportTo: "claude/1a2b" } },
    ),
    createSessionRecord(
      createSessionSummary(
        {
          ...common,
          source: "codex",
          id: "4c8a",
          title: "Check parser edge cases",
          cwd: "/home/demo/work/parser",
          filePath: "/home/demo/.codex/sessions/4c8a.jsonl",
          updatedAt: clock.minutesAgo(3),
          acpAgent: null,
        },
        clock,
      ),
      [],
      { peek: { model: "gpt-5.4", createdBy: "claude/1a2b", reportTo: "claude/1a2b" } },
    ),
    createSessionRecord(
      createSessionSummary(
        {
          ...common,
          source: "claude",
          id: "2b5d",
          title: "(untitled)",
          cwd: "/home/demo/work/parser",
          filePath: "/home/demo/.claude/projects/parser/2b5d.jsonl",
          updatedAt: clock.minutesAgo(2),
          acpAgent: null,
          agentName: "triage",
        },
        clock,
      ),
      [],
    ),
    createSessionRecord(
      createSessionSummary(
        {
          ...common,
          source: "claude",
          id: "1a2b",
          title: "Plan the parser release",
          cwd: "/home/demo/work",
          filePath: "/home/demo/.claude/projects/work/1a2b.jsonl",
          updatedAt: clock.minutesAgo(2),
          acpAgent: null,
        },
        clock,
      ),
      [],
    ),
  ];
}

/**
 * A link opens nothing here — the fixture is one page — but what it would
 * have opened is kept on `window.__opened`, so the audit can tell a tap that
 * opened the card from one that navigated.
 */
const NAV: OpenSessionNav = {
  href: (source, id) => `/sessions/${source}/${id}`,
  open: (source, id) => {
    const page = window as unknown as { __opened?: string[] };
    page.__opened = [...(page.__opened ?? []), `${source}/${id}`];
  },
};

/** The rows as the session view chunks them, flat. */
function Flat({ chunks }: { chunks: Chunk[] }) {
  return (
    <>
      {chunks.map((chunk, i) => (chunk.kind === "item" ? <ItemBlock key={i} item={chunk.item} /> : null))}
    </>
  );
}

/** The rows as the session view draws them in bubbles (`session-detail.tsx`). */
function Bubbles({ chunks }: { chunks: Chunk[] }) {
  return (
    <>
      {bubbleRuns(chunks).map((run, i) => {
        const rows = run.chunks.map((chunk, j) => (chunk.kind === "item" ? <ItemBlock key={j} item={chunk.item} /> : null));
        if (run.role === "system") return <div key={i}>{rows}</div>;
        if (run.role === "peer") return <PeerBubble key={i}>{rows}</PeerBubble>;
        return (
          <BubbleRun key={i} role={run.role} model={run.model} timestamp={firstTimestamp(run.chunks)}>
            {rows}
          </BubbleRun>
        );
      })}
    </>
  );
}

const QUEUED_MESSAGES: QueuedMessage[] = [
  { id: "q-1", text: "Run the final contract check after both reviews land.", steered: false },
  {
    id: "q-2",
    text: envelope("claude/7d1e", "@builder", "The parser fix is pushed on fix/parser-escape with 14 nested-quote cases and ready for review."),
    steered: false,
  },
  {
    id: "q-3",
    text: '<cross-session-message from="codex/1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d" hop="1">\n\nFuzz corpus finished against nested escapes with zero regressions.\n</cross-session-message>',
    steered: false,
  },
  {
    id: "q-4",
    text: RECEIPT(
      "turn_end",
      "idle",
      "claude/7d1e",
      "@builder",
      '<state event="turn_end" status="idle" for="5m"/>\n<last-line truncated="false">Pushed the fix and asked for review.</last-line>',
    ),
    steered: false,
  },
  {
    id: "q-5",
    text: RECEIPT(
      "waiting",
      "waiting_permission",
      "acp/9711",
      "agy-review",
      '<state event="waiting" status="waiting_permission" for="6m"/>\n<waiting-on kind="permission">Bash: run the full test suite</waiting-on>',
    ),
    steered: false,
  },
  {
    id: "q-6",
    text: "[Droppen] This session switched from account primary to standby after a quota window.",
    steered: false,
  },
];

const noop = () => {};

function CrossSessionFixture({ style }: { style: string }) {
  const chunks = chunkItems(ITEMS, false);
  return (
    <div data-fixture-root="" className="mx-auto max-w-3xl bg-bg py-4">
      {(style === "flat" || style === "both") && (
        <section data-audit-row="peer-flat" className="mb-6">
          <div className="mb-1 px-4 font-mono text-2xs text-muted">Flat transcript</div>
          <div className="border-t border-border">
            <InBubbleContext.Provider value={false}>
              <Flat chunks={chunks} />
            </InBubbleContext.Provider>
          </div>
        </section>
      )}
      {(style === "bubble" || style === "both") && (
        <section data-audit-row="peer-bubble" className="mb-6">
          <div className="mb-1 px-4 font-mono text-2xs text-muted">Bubble transcript</div>
          <div className="border-t border-border py-2">
            <Bubbles chunks={chunks} />
          </div>
        </section>
      )}
      {(style === "queue" || style === "both") && (
        <section data-audit-row="peer-queue">
          <div className="mb-1 px-4 font-mono text-2xs text-muted">Queued messages</div>
          <div className="border-t border-border">
            <ServerQueueList
              source="claude"
              messages={QUEUED_MESSAGES}
              pendingId={null}
              restartId={null}
              notice={null}
              onSteer={noop}
              onDrop={noop}
            />
          </div>
        </section>
      )}
    </div>
  );
}

export async function mountCrossSession(query: URLSearchParams): Promise<void> {
  const stale = query.get("stale") === "1";
  const records = createPeerRecords();
  mountMockMachine(
    (state) => {
      state.sessions.clear();
      for (const record of records) {
        state.sessions.set(sessionRecordKey(record.summary.source, record.summary.id), record);
      }
    },
    {
      holdSockets: true,
      info: stale
        ? { key: LOCAL, name: "studio", state: "offline", since: BASE_MS, copyAsOf: Date.now() - 42 * 60_000, canManage: true, live: "copy" }
        : { key: LOCAL, name: "studio", state: "online", since: 0, canManage: true, live: "live" },
    },
  );
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const feed = createGlobalFeedStore(LOCAL, {
    connected: !stale,
    settings: { homeDir: "/home/demo" } as ServerInfo,
    sessions: records.map((r) => r.summary),
  });
  renderAuditApp(
    <GlobalFeedContext.Provider value={feed}>
      <OpenSessionContext.Provider value={NAV}>
        <CrossSessionFixture style={query.get("style") ?? "both"} />
      </OpenSessionContext.Provider>
    </GlobalFeedContext.Provider>,
    { icons: true },
  );
}
