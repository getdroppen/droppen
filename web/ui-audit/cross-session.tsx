/*
 * Messages from other sessions and Droppen's receipts about them, in both
 * transcript styles (`?fixture=cross-session`, `&style=flat|bubble|both`):
 * a sender the session list has (idle, and an ACP agent at work), one it
 * does not (another sender's own form), and receipts naming a session. The
 * session list and the peek are the fixture's own (`&stale=1` draws the list
 * as an offline copy), so a sender's card has every row it can have.
 *
 * 100% synthetic data.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createRoot } from "react-dom/client";
import type { components } from "@/api/schema";
import { createGlobalFeedStore, GlobalFeedContext, type ServerInfo } from "@/app/global-feed";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { BubbleRun, PeerBubble } from "@/features/sessions/bubble-run";
import { bubbleRuns, chunkItems, firstTimestamp, type Chunk } from "@/features/sessions/transcript-groups";
import { InBubbleContext, OpenSessionContext, type OpenSessionNav, type TranscriptItem } from "@/features/sessions/transcript-context";
import { ItemBlock } from "@/features/sessions/transcript-rows";
import { ICON_CONTEXT } from "@/lib/icon";
import { MachineProvider } from "@/lib/machines/context";
import { LOCAL } from "@/lib/machines/key";
import { openMachine, setShell } from "@/lib/machines/registry";
import { constantStore } from "@/lib/machines/store";
import type { Transport } from "@/lib/transport/types";

type SessionSummary = components["schemas"]["SessionSummary"];

const BASE_MS = Date.UTC(2026, 10, 15, 10, 0, 0);
const at = (minutes: number) => new Date(BASE_MS + minutes * 60_000).toISOString();
const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();

function item(role: TranscriptItem["role"], text: string, minutes: number, model?: string): TranscriptItem {
  return {
    role,
    kind: "text",
    text,
    detail: null,
    isError: false,
    meta: null,
    question: null,
    timestamp: at(minutes),
    toolName: null,
    truncated: false,
    ...(model ? { model } : {}),
  } as TranscriptItem;
}

const envelope = (from: string, name: string, body: string) =>
  `<cross-session-message from="${from}" from-name="${name}" hop="1">\n\n${body}\n</cross-session-message>`;

const RECEIPT = (event: string, status: string, subject: string, name: string, body: string) =>
  `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="${event}" subject="${subject}" subject-name="${name}" status="${status}" since="${at(20)}" sent="${at(25)}" id="r-${event}" depth="1">\n\n<status-receipt>\n<session ref="${subject}" name="${name}"/>\n${body}\n</status-receipt>\n</cross-session-message>`;

const ITEMS: TranscriptItem[] = [
  item("user", "Hand the parser fix to @builder and tell me when the review is in.", 0),
  item("assistant", "Started **@builder** on the parser fix and asked **agy-review** to check it when it lands.", 1, "claude-opus-5"),
  item(
    "user",
    envelope("claude/7d1e", "@builder", "The parser fix is pushed on the fix/parser-escape branch.\n\n- 14 new cases for nested quotes\n- the old fallback path is gone\n\nReady for review."),
    12,
  ),
  item("user", envelope("acp/9711", "agy-review", "Reviewing fix/parser-escape now; I'll report back in this session."), 14),
  item("user", envelope("uds:/tmp/peer-3.sock", "terminal-peer", "Heads up: the nightly job reuses the same fixture directory."), 16),
  item(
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
  item(
    "user",
    RECEIPT("waiting", "waiting_permission", "acp/9711", "agy-review", '<state event="waiting" status="waiting_permission" for="6m"/>\n<waiting-on kind="permission">Bash: run the full test suite</waiting-on>'),
    26,
  ),
  item("assistant", "Both are on it. I'll answer agy-review's permission request once you say so.", 27, "claude-opus-5"),
];

const ROW_BASE = {
  pinned: false,
  scope: "owned",
  server: "fixture",
  repoKey: "/home/demo/work/parser",
  gitBranch: "fix/parser-escape",
  createdAt: at(1),
  sizeBytes: 48_000,
  claudeRoot: null,
  accountId: null,
  attentionAt: null,
  unread: false,
  unreadCount: 0,
  resident: null,
  asking: false,
};

const ROWS = [
  {
    ...ROW_BASE,
    source: "claude",
    id: "7d1e",
    title: "Fix the parser's escape handling",
    cwd: "/home/demo/work/parser",
    filePath: "/home/demo/.claude/projects/parser/7d1e.jsonl",
    updatedAt: ago(4),
    status: "idle",
    activity: "idle",
    acpAgent: null,
    agentName: "builder",
  },
  {
    ...ROW_BASE,
    source: "acp",
    id: "9711",
    title: "Review fix/parser-escape",
    cwd: "/home/demo/work/parser",
    filePath: "/home/demo/.local/share/droppen/acp/9711.jsonl",
    updatedAt: ago(1),
    status: "running",
    activity: "working",
    acpAgent: "agy",
  },
  {
    ...ROW_BASE,
    source: "claude",
    id: "1a2b",
    title: "Plan the parser release",
    cwd: "/home/demo/work",
    filePath: "/home/demo/.claude/projects/work/1a2b.jsonl",
    updatedAt: ago(2),
    status: "idle",
    activity: "idle",
    acpAgent: null,
  },
] as unknown as SessionSummary[];

const PEEKS: Record<string, unknown> = {
  "/api/sessions/claude/7d1e/peek": { model: "claude-opus-5", effort: "high", createdBy: "claude/1a2b", reportTo: "claude/1a2b" },
  "/api/sessions/acp/9711/peek": { model: "review-model", createdBy: "claude/1a2b", reportTo: "claude/1a2b" },
};

const transport: Transport = {
  fetch: async (request: Request) => {
    const answer = PEEKS[new URL(request.url).pathname];
    return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
  },
  socketUrl: async (path: string) => path,
  openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
} as unknown as Transport;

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
        <section data-audit-row="peer-bubble">
          <div className="mb-1 px-4 font-mono text-2xs text-muted">Bubble transcript</div>
          <div className="border-t border-border py-2">
            <Bubbles chunks={chunks} />
          </div>
        </section>
      )}
    </div>
  );
}

export async function mountCrossSession(query: URLSearchParams): Promise<void> {
  const stale = query.get("stale") === "1";
  setShell("local", LOCAL);
  openMachine(LOCAL, transport, {
    info: constantStore(
      stale
        ? { key: LOCAL, name: "studio", state: "offline" as const, since: BASE_MS, copyAsOf: Date.now() - 42 * 60_000, canManage: true, live: "copy" as const }
        : { key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const },
    ),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const feed = createGlobalFeedStore(LOCAL, {
    connected: !stale,
    settings: { homeDir: "/home/demo" } as ServerInfo,
    sessions: ROWS,
  });
  createRoot(document.getElementById("root")!).render(
    <IconContext.Provider value={ICON_CONTEXT}>
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedContext.Provider value={feed}>
            <OpenSessionContext.Provider value={NAV}>
              <CrossSessionFixture style={query.get("style") ?? "both"} />
            </OpenSessionContext.Provider>
          </GlobalFeedContext.Provider>
        </MachineProvider>
      </QueryClientProvider>
    </IconContext.Provider>,
  );
}
