/*
 * Synthetic transcript visual fixture (`?fixture=transcript-cards`):
 * covers user message cards (short, long multi-paragraph, with images),
 * agent replies (prose, inline code, multiple fenced code blocks including
 * long code lines), collapsed/expanded/running/failed/many-step StepGroups,
 * and both flat and bubble display styles (`&style=bubble`).
 *
 * 100% synthetic data only.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import { BubbleRun } from "@/features/sessions/bubble-run";
import { ToolLine } from "@/features/sessions/tool-line";
import {
  InBubbleContext,
  LiveContext,
  PairingContext,
  StepNumberContext,
  type SubagentCtx,
  type TranscriptItem,
} from "@/features/sessions/transcript-context";
import { pairToolResults } from "@/features/sessions/transcript-groups";
import { ItemBlock, StepGroup, SubagentTool } from "@/features/sessions/transcript-rows";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { ICON_CONTEXT } from "@/lib/icon";
import { createTranscriptItem } from "../fixtures/datasets/sessions";
import { mountMockMachine, renderAuditApp } from "./harness";

const BASE_MS = Date.UTC(2026, 10, 15, 14, 0, 0);
const at = (offsetMs: number) => new Date(BASE_MS + offsetMs).toISOString();

const item = (over: Partial<TranscriptItem> = {}): TranscriptItem =>
  createTranscriptItem({ kind: "tool_use", timestamp: at(0), ...over });

const IMG_WIDE = "/tmp/synthetic-transcript-wide.png";
const IMG_CARD = "/tmp/synthetic-transcript-card.png";

async function makePng(width: number, height: number, bg: string, fg: string, label: string): Promise<Blob> {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("2d canvas unavailable");
  ctx.fillStyle = bg;
  ctx.fillRect(0, 0, width, height);
  ctx.strokeStyle = fg;
  ctx.lineWidth = 4;
  ctx.strokeRect(10, 10, width - 20, height - 20);
  ctx.fillStyle = fg;
  ctx.font = "600 28px monospace";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(label, width / 2, height / 2);
  const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  if (!blob) throw new Error("failed to encode synthetic png");
  return blob;
}

// 1. Many-step collapsed StepGroup (8 steps across 5 tool types, 1 failed, 1 rejected).
const COLLAPSED_STEPS: TranscriptItem[] = [
  item({ toolName: "Read", toolUseId: "tc-1", text: "src/stream/chunker.rs", meta: "@1+80", timestamp: at(0) }),
  item({ role: "user", kind: "tool_result", resultOf: "tc-1", text: "pub struct Chunker { pending: String }", timestamp: at(300) }),
  item({ toolName: "Grep", toolUseId: "tc-2", text: "split_off", meta: "src/stream", timestamp: at(500) }),
  item({ role: "user", kind: "tool_result", resultOf: "tc-2", text: "src/stream/chunker.rs:45: self.pending = buf.split_off(cut);", timestamp: at(900) }),
  item({ toolName: "Read", toolUseId: "tc-3", text: "tests/stream.rs", meta: "@1+60", timestamp: at(1200) }),
  item({ role: "user", kind: "tool_result", resultOf: "tc-3", text: "fn crlf_split_across_chunks() { ... }", timestamp: at(1600) }),
  item({ toolName: "Edit", toolUseId: "tc-4", text: "src/stream/chunker.rs", detail: "- let cut = buf.len();\n+ let cut = buf.len() - buf.ends_with('\\r') as usize;", timestamp: at(2000) }),
  item({ role: "user", kind: "tool_result", resultOf: "tc-4", text: "Updated src/stream/chunker.rs", timestamp: at(2800) }),
  item({ toolName: "Write", toolUseId: "tc-5", text: "tests/fixtures/crlf.txt", detail: "alpha\\r\\nbeta\\r\\n", timestamp: at(3200) }),
  item({ role: "user", kind: "tool_result", resultOf: "tc-5", text: "Created tests/fixtures/crlf.txt", timestamp: at(3600) }),
  item({ toolName: "Bash", toolUseId: "tc-6", text: "Run parser unit tests", detail: "cargo test -p tokenizer stream", timestamp: at(4000) }),
  item({ role: "user", kind: "tool_result", resultOf: "tc-6", text: "Exit code: 1", detail: "test stream::eof_cr ... FAILED", isError: true, timestamp: at(6500) }),
  item({ toolName: "Edit", toolUseId: "tc-7", text: "src/stream/chunker.rs", detail: "+ pub fn finish(&mut self) -> Vec<Token> { self.lex_tail() }", timestamp: at(7000) }),
  item({ role: "user", kind: "tool_result", resultOf: "tc-7", text: "Updated src/stream/chunker.rs", timestamp: at(7600) }),
  item({ toolName: "Bash", toolUseId: "tc-8", text: "Force-push tag", detail: "git push --force origin v0.1.0", timestamp: at(8000) }),
  item({ role: "user", kind: "tool_result", resultOf: "tc-8", text: "The user doesn't want to proceed with this tool use. The tool use was not executed.", isError: true, timestamp: at(9400) }),
];

// 2. Agent reply with prose, inline code, and multiple fenced code blocks
// (including a long line, an unbreakable URL/hash/path, and a language-less fence).
const AGENT_CODE_REPLY: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "text",
  model: "Model A",
  timestamp: at(12_000),
  text: [
    "Found it: `Chunker::push` lexed a trailing `\\r` before its `\\n` arrived. A lone `\\r` now waits for the next chunk:",
    "",
    "```rust",
    "pub fn push(&mut self, chunk: &str) -> Vec<Token> {",
    "    let mut buf = std::mem::take(&mut self.pending) + chunk;",
    "    // A lone '\\r' may be half of \"\\r\\n\": hold it until the next boundary arrives across stream chunks without copying twice.",
    "    let cut = buf.len() - buf.ends_with('\\r') as usize;",
    "    self.pending = buf.split_off(cut);",
    "    self.lex(&buf)",
    "}",
    "```",
    "",
    "Added `crlf_split_across_chunks` to `tests/stream.rs` — all **38** tests pass; artifact digest and plain output:",
    "",
    "```json",
    '{ "suite": "tokenizer::stream", "passed": 38, "artifact": "https://artifacts.example.test/builds/2026/12/19/sha256-9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08/tokenizer-linux-x86_64.tar.gz" }',
    "```",
    "",
    "```",
    "checksum e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b8550123456789abcdef",
    "/workspace/services/ingestion/pipelines/tokenizer/benchmarks/fixtures/windows_crlf_boundary_regression_2026_12_19.txt",
    "```",
  ].join("\n"),
});

// 3. Short user message.
const USER_SHORT: TranscriptItem = createTranscriptItem({
  role: "user",
  kind: "text",
  timestamp: at(15_000),
  text: "Nice. Bench the hot path before and after, so we know the hold-back costs nothing.",
});

// 4. Long multi-paragraph user message with inline code + images.
const USER_LONG_WITH_IMAGES: TranscriptItem = createTranscriptItem({
  role: "user",
  kind: "text",
  timestamp: at(18_000),
  text: [
    "Also make `finish()` flush a lone trailing `\\r` at EOF, and cover it with a regression test that feeds single-byte chunks across every boundary.",
    "",
    "Attached two captures from the benchmark comparison so we can verify both the wide throughput strip and the allocation profile stay flat.",
  ].join("\n"),
  images: [IMG_WIDE, IMG_CARD],
});

// 5. StepGroup to expand in audit (thinking + Read + Edit with diff + Bash failed).
const EXPANDABLE_STEPS: TranscriptItem[] = [
  item({ kind: "thinking", text: "Check throughput benchmark inputs and compare allocation counts before running.", timestamp: at(20_000) }),
  item({ toolName: "Read", toolUseId: "ex-1", text: "benches/throughput.rs", meta: "58 lines", timestamp: at(20_200) }),
  item({ role: "user", kind: "tool_result", resultOf: "ex-1", text: "fn crlf_heavy(c: &mut Criterion) { ... }", timestamp: at(20_350) }),
  item({ toolName: "Edit", toolUseId: "ex-2", text: "benches/throughput.rs", timestamp: at(20_500) }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "ex-2",
    text: "Updated benches/throughput.rs",
    structuredPatch: [
      {
        oldStart: 18,
        oldLines: 4,
        newStart: 18,
        newLines: 6,
        lines: [
          " fn bench_stream(c: &mut Criterion) {",
          "-    let input = sample_ascii(64 * 1024);",
          "+    let input = sample_crlf(64 * 1024);",
          "+    let split = input.as_bytes().chunks(13);",
          "+    c.bench_function(\"crlf_heavy\", |b| b.iter(|| run(split.clone())));",
          " }",
        ],
      },
    ],
    timestamp: at(20_900),
  }),
  item({ toolName: "Bash", toolUseId: "ex-3", text: "Verify bench target compiles", detail: "cargo bench --no-run -p tokenizer", timestamp: at(21_100) }),
  item({ role: "user", kind: "tool_result", resultOf: "ex-3", text: "Exit code: 1", detail: "error[E0425]: cannot find function `sample_crlf` in this scope", isError: true, timestamp: at(22_400) }),
];

// 6. Live running StepGroup + live running trailing ToolLine.
const RUNNING_STEPS: TranscriptItem[] = [
  item({ toolName: "Read", toolUseId: "rn-1", text: "benches/throughput.rs", meta: "58 lines", timestamp: at(25_000) }),
  item({ role: "user", kind: "tool_result", resultOf: "rn-1", text: "fn bench_stream() { ... }", timestamp: at(25_150) }),
  item({ toolName: "Edit", toolUseId: "rn-2", text: "benches/throughput.rs", detail: "+ fn sample_crlf(n: usize) -> String { ... }", timestamp: at(25_400) }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "rn-2",
    text: "Updated benches/throughput.rs",
    structuredPatch: [
      {
        oldStart: 4,
        oldLines: 2,
        newStart: 4,
        newLines: 4,
        lines: [" use tokenizer::Chunker;", "+fn sample_crlf(n: usize) -> String {", "+    \"line\\r\\n\".repeat(n / 6)", "+}"],
      },
    ],
    timestamp: at(25_700),
  }),
  item({ toolName: "Bash", toolUseId: "rn-3", text: "cargo bench -p tokenizer --bench throughput -- --save-baseline crlf", detail: "cargo bench -p tokenizer --bench throughput -- --save-baseline crlf", timestamp: at(26_000) }),
];

const LIVE_TRAILING_CALL: TranscriptItem = item({
  toolName: "Bash",
  toolUseId: "rn-live",
  text: "cargo bench -p tokenizer --bench throughput -- --baseline crlf",
  detail: "cargo bench -p tokenizer --bench throughput -- --baseline crlf",
  timestamp: new Date(Date.now() - 12_000).toISOString(),
});

const LIVE_TRAILING_THINKING: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "thinking",
  text: "Comparing the crlf_heavy throughput run against the ascii baseline before summarizing the numbers.",
  timestamp: new Date(Date.now() - 4_000).toISOString(),
});

// 7. Synthetic CLI notice (rate-limit / quota wall written by the CLI).
const SYNTHETIC_NOTICE: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "text",
  synthetic: true,
  timestamp: at(24_000),
  text: "You've hit the **hourly quota limit** for this workspace. Resume after 15:00 UTC or switch to another account.",
});

// 8. Subagent card with an expandable synthetic transcript (completed Read + running Bash).
const SUBAGENT_SESSION: SubagentCtx = { source: "claude", id: "audit-session" };
const SUBAGENT_CALL: TranscriptItem = item({
  toolName: "Agent",
  toolUseId: "sub-audit-1",
  agent: "ag-audit-1",
  text: "Audit stream chunker invariants",
  timestamp: at(29_000),
});
const SUBAGENT_RESULT: TranscriptItem = item({
  role: "user",
  kind: "tool_result",
  resultOf: "sub-audit-1",
  agent: "ag-audit-1",
  text: "Checked 4 stream modules; no violations.",
  detail: "Checked chunker.rs, lexer.rs, decoder.rs, and tests/stream.rs.",
  timestamp: at(31_000),
});
const SUBAGENT_TRANSCRIPT_ITEMS: TranscriptItem[] = [
  item({
    toolName: "Read",
    toolUseId: "sa-read-1",
    text: "src/stream/chunker.rs",
    detail: JSON.stringify({ path: "src/stream/chunker.rs", startLine: 1, endLine: 20 }, null, 2),
    timestamp: at(29_200),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "sa-read-1",
    text: "pub struct Chunker { pending: String }",
    detail: "pub struct Chunker {\n  pending: String,\n}",
    timestamp: at(29_500),
  }),
  item({
    toolName: "Bash",
    toolUseId: "sa-run-1",
    text: "Run subagent verification checks",
    detail: "cargo test -p tokenizer --quiet",
    timestamp: at(29_800),
  }),
];

const ALL_PAIRED = pairToolResults([
  ...COLLAPSED_STEPS,
  ...EXPANDABLE_STEPS,
  ...RUNNING_STEPS,
  SUBAGENT_CALL,
  SUBAGENT_RESULT,
]);

function TranscriptCardsFixture({ bubble }: { bubble: boolean }) {
  return (
    <IconContext.Provider value={ICON_CONTEXT}>
      <PairingContext.Provider value={ALL_PAIRED}>
        <InBubbleContext.Provider value={false}>
          <div data-fixture-root="" className="mx-auto max-w-4xl bg-bg py-3">
            {bubble ? (
              <>
                <LiveContext.Provider value={false}>
                  <div data-audit-case="collapsed-steps">
                    <BubbleRun role="assistant" model="Model A" timestamp={at(0)}>
                      <StepGroup items={COLLAPSED_STEPS} base={0} />
                      <ItemBlock item={AGENT_CODE_REPLY} />
                    </BubbleRun>
                  </div>
                  <div data-audit-case="user-short">
                    <BubbleRun role="user" model={null} timestamp={at(15_000)}>
                      <ItemBlock item={USER_SHORT} />
                    </BubbleRun>
                  </div>
                  <div data-audit-case="user-images">
                    <BubbleRun role="user" model={null} timestamp={at(18_000)}>
                      <ItemBlock item={USER_LONG_WITH_IMAGES} />
                    </BubbleRun>
                  </div>
                  <div data-audit-case="expanded-steps">
                    <BubbleRun role="assistant" model="Model A" timestamp={at(20_000)}>
                      <StepGroup items={EXPANDABLE_STEPS} base={40} />
                    </BubbleRun>
                  </div>
                  <div data-audit-case="synthetic-notice">
                    <BubbleRun role="assistant" model={null} timestamp={at(24_000)}>
                      <ItemBlock item={SYNTHETIC_NOTICE} />
                    </BubbleRun>
                  </div>
                </LiveContext.Provider>
                <LiveContext.Provider value={true}>
                  <div data-audit-case="running-steps">
                    <BubbleRun role="assistant" model="Model A" timestamp={at(25_000)}>
                      <StepGroup items={RUNNING_STEPS} base={80} live runningCount={1} />
                      <StepNumberContext.Provider value={null}>
                        <ToolLine item={LIVE_TRAILING_CALL} live />
                        <ItemBlock item={LIVE_TRAILING_THINKING} streaming />
                      </StepNumberContext.Provider>
                    </BubbleRun>
                  </div>
                  <div data-audit-case="subagent-steps">
                    <BubbleRun role="assistant" model="Model A" timestamp={at(29_000)}>
                      <SubagentTool item={SUBAGENT_CALL} session={SUBAGENT_SESSION} result={SUBAGENT_RESULT} />
                    </BubbleRun>
                  </div>
                </LiveContext.Provider>
              </>
            ) : (
              <>
                <LiveContext.Provider value={false}>
                  <div data-audit-case="collapsed-steps">
                    <StepGroup items={COLLAPSED_STEPS} base={0} />
                  </div>
                  <div data-audit-case="agent-code">
                    <ItemBlock item={AGENT_CODE_REPLY} />
                  </div>
                  <div data-audit-case="user-short">
                    <ItemBlock item={USER_SHORT} />
                  </div>
                  <div data-audit-case="user-images">
                    <ItemBlock item={USER_LONG_WITH_IMAGES} />
                  </div>
                  <div data-audit-case="expanded-steps">
                    <StepGroup items={EXPANDABLE_STEPS} base={40} />
                  </div>
                  <div data-audit-case="synthetic-notice">
                    <ItemBlock item={SYNTHETIC_NOTICE} />
                  </div>
                </LiveContext.Provider>
                <LiveContext.Provider value={true}>
                  <div data-audit-case="running-steps">
                    <StepGroup items={RUNNING_STEPS} base={80} live runningCount={1} />
                    <StepNumberContext.Provider value={null}>
                      <ToolLine item={LIVE_TRAILING_CALL} live />
                      <ItemBlock item={LIVE_TRAILING_THINKING} streaming />
                    </StepNumberContext.Provider>
                  </div>
                  <div data-audit-case="subagent-steps">
                    <SubagentTool item={SUBAGENT_CALL} session={SUBAGENT_SESSION} result={SUBAGENT_RESULT} />
                  </div>
                </LiveContext.Provider>
              </>
            )}
          </div>
        </InBubbleContext.Provider>
      </PairingContext.Provider>
    </IconContext.Provider>
  );
}

const AUDIT_MACHINE = "audit-transcript";

export async function mountTranscriptCards(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const wide = await makePng(640, 140, "#e2e8f0", "#334155", "640 x 140 benchmark strip");
  const card = await makePng(420, 320, "#e5e7eb", "#1f2937", "420 x 320 alloc profile");
  const blobs = new Map<string, Blob>([
    [IMG_WIDE, wide],
    [IMG_CARD, card],
  ]);

  mountMockMachine(undefined, {
    machineKey: AUDIT_MACHINE,
    machineName: "workstation",
    shell: "hub",
    wrapTransport: (base) => ({
      ...base,
      tunneled: true,
      async fetch(request, options) {
        const url = new URL(request.url, "http://machine.invalid");
        if (url.pathname === "/api/fs/download") {
          const filePath = url.searchParams.get("path") ?? "";
          const blob = blobs.get(filePath);
          if (blob) {
            return new Response(blob, { status: 200, headers: { "content-type": "image/png" } });
          }
        }
        if (url.pathname === "/api/sessions/claude/audit-session/agents/ag-audit-1") {
          return new Response(
            JSON.stringify({
              agentId: "ag-audit-1",
              agentType: "Explore",
              description: "Audit stream chunker invariants",
              totalItems: SUBAGENT_TRANSCRIPT_ITEMS.length,
              omittedItems: 0,
              items: SUBAGENT_TRANSCRIPT_ITEMS,
            }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        return base.fetch(request, options);
      },
    }),
  });

  renderAuditApp(<TranscriptCardsFixture bubble={query.get("style") === "bubble"} />, {
    machine: AUDIT_MACHINE,
    icons: true,
  });
}
