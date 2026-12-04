/*
 * The lines a session says when it runs without some of the instance's extra
 * MCP servers (`?fixture=mcp-notice`, `&lang=en|zh-CN|zh-TW|ja`): the agent
 * would not start with one of them, and two run a local command, which
 * sessions are not given yet. Between ordinary turns, in both transcript
 * styles.
 *
 * 100% synthetic data.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createRoot } from "react-dom/client";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { BubbleRun } from "@/features/sessions/bubble-run";
import { bubbleRuns, chunkItems, firstTimestamp, type Chunk } from "@/features/sessions/transcript-groups";
import { InBubbleContext, type TranscriptItem } from "@/features/sessions/transcript-context";
import { ItemBlock } from "@/features/sessions/transcript-rows";
import { ICON_CONTEXT } from "@/lib/icon";

const BASE_MS = Date.UTC(2026, 10, 15, 10, 0, 0);
const at = (minutes: number) => new Date(BASE_MS + minutes * 60_000).toISOString();

function item(role: TranscriptItem["role"], text: string, minutes: number, extra: Partial<TranscriptItem> = {}): TranscriptItem {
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
    ...extra,
  } as TranscriptItem;
}

const ITEMS: TranscriptItem[] = [
  item("user", "Look up what we decided about the parser release in the team notes.", 0),
  item(
    "system",
    "The agent could not start with the extra MCP server example-broken, so this session runs without it. Check it in Settings.",
    1,
    { mcpNotice: { reason: "agent_refused", servers: ["example-broken"] } } as Partial<TranscriptItem>,
  ),
  item(
    "system",
    "Extra MCP servers that run a local command are not supported in sessions yet, so this session runs without example-local, example-notes. A later version adds them.",
    1,
    { mcpNotice: { reason: "stdio_unsupported", servers: ["example-local", "example-notes"] } } as Partial<TranscriptItem>,
  ),
  item("assistant", "Found it in **example-memory**: the release waits for the escape fix, then ships on Thursday.", 2, { model: "example-model" }),
];

function Flat({ chunks }: { chunks: Chunk[] }) {
  return <>{chunks.map((chunk, i) => (chunk.kind === "item" ? <ItemBlock key={i} item={chunk.item} /> : null))}</>;
}

function Bubbles({ chunks }: { chunks: Chunk[] }) {
  return (
    <>
      {bubbleRuns(chunks).map((run, i) => {
        const rows = run.chunks.map((chunk, j) => (chunk.kind === "item" ? <ItemBlock key={j} item={chunk.item} /> : null));
        if (run.role === "system" || run.role === "peer") return <div key={i}>{rows}</div>;
        return (
          <BubbleRun key={i} role={run.role} model={run.model} timestamp={firstTimestamp(run.chunks)}>
            {rows}
          </BubbleRun>
        );
      })}
    </>
  );
}

function McpNoticeFixture() {
  const chunks = chunkItems(ITEMS, false);
  return (
    <div data-fixture-root="" className="mx-auto max-w-3xl bg-bg py-4">
      <section data-audit-row="mcp-flat" className="mb-6">
        <div className="mb-1 px-4 font-mono text-2xs text-muted">Flat transcript</div>
        <div className="border-t border-border">
          <InBubbleContext.Provider value={false}>
            <Flat chunks={chunks} />
          </InBubbleContext.Provider>
        </div>
      </section>
      <section data-audit-row="mcp-bubble">
        <div className="mb-1 px-4 font-mono text-2xs text-muted">Bubble transcript</div>
        <div className="border-t border-border py-2">
          <Bubbles chunks={chunks} />
        </div>
      </section>
    </div>
  );
}

export async function mountMcpNotice(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  createRoot(document.getElementById("root")!).render(
    <IconContext.Provider value={ICON_CONTEXT}>
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <McpNoticeFixture />
      </QueryClientProvider>
    </IconContext.Provider>,
  );
}
