/*
 * Synthetic session transcript fixture (`?fixture=session-font-scale`):
 * verifies that transcript typography scales proportionally when the root
 * font-size setting changes (87.5% / 100% / 112.5% / 125%) without causing
 * horizontal overflow on narrow viewports.
 *
 * Pass `&view=shot` for the compact representative conversation used in
 * before/after visual comparisons. Default mode mounts every transcript site
 * migrated to rem so the audit catches regressions on each of them.
 *
 * 100% synthetic data only.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import { DiagramRendering } from "@/components/markdown";
import { MermaidBlock } from "@/components/mermaid-block";
import { QuestionCardView } from "@/features/sessions/question-card";
import type { SessionQuestion } from "@/features/sessions/session-questions";
import { DetailPre, ToolLine } from "@/features/sessions/tool-line";
import {
  BubbleModelContext,
  InBubbleContext,
  LiveContext,
  PairingContext,
  type TranscriptItem,
} from "@/features/sessions/transcript-context";
import { pairToolResults } from "@/features/sessions/transcript-groups";
import { ItemBlock } from "@/features/sessions/transcript-rows";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { applyFontSize, FONT_SIZE_PCT, type FontSize } from "@/lib/font-size";
import { ICON_CONTEXT } from "@/lib/icon";
import { createTranscriptItem } from "../fixtures/datasets/sessions";
import { renderAuditApp } from "./harness";

const BASE_MS = Date.UTC(2026, 10, 15, 14, 0, 0);
const at = (offsetMs: number) => new Date(BASE_MS + offsetMs).toISOString();

const USER_MESSAGE: TranscriptItem = createTranscriptItem({
  role: "user",
  kind: "text",
  timestamp: at(0),
  text: "Review the stream buffer patch and summarize what changed in `chunker.rs`.",
});

const TOOL_USE: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "tool_use",
  toolName: "Read",
  toolUseId: "font-scale-read-1",
  text: "src/stream/chunker.rs",
  meta: "@1+48",
  timestamp: at(1_200),
});

const TOOL_RESULT: TranscriptItem = createTranscriptItem({
  role: "user",
  kind: "tool_result",
  resultOf: "font-scale-read-1",
  text: "pub fn push(&mut self, chunk: &str) -> Vec<Token>",
  detail: [
    "pub fn push(&mut self, chunk: &str) -> Vec<Token> {",
    "    let mut buf = std::mem::take(&mut self.pending) + chunk;",
    "    let cut = buf.len() - buf.ends_with('\\r') as usize;",
    "    self.pending = buf.split_off(cut);",
    "    self.lex(&buf)",
    "}",
  ].join("\n"),
  timestamp: at(1_450),
});

const EDIT_TOOL_USE: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "tool_use",
  toolName: "Edit",
  toolUseId: "font-scale-edit-1",
  text: "src/stream/chunker.rs",
  meta: "lines 18–24",
  timestamp: at(1_800),
});

const EDIT_TOOL_RESULT: TranscriptItem = createTranscriptItem({
  role: "user",
  kind: "tool_result",
  resultOf: "font-scale-edit-1",
  text: "Updated src/stream/chunker.rs",
  structuredPatch: [
    {
      oldStart: 18,
      oldLines: 3,
      newStart: 18,
      newLines: 4,
      lines: [
        " pub fn push(&mut self, chunk: &str) -> Vec<Token> {",
        "-    let cut = buf.len();",
        "+    let cut = buf.len() - buf.ends_with('\\r') as usize;",
        "+    self.pending = buf.split_off(cut);",
        " }",
      ],
    },
  ],
  timestamp: at(2_100),
});

const DETAIL_PRE_ITEM: TranscriptItem = createTranscriptItem({
  role: "user",
  kind: "tool_result",
  resultOf: "font-scale-subagent-1",
  text: "Subagent finished",
  detail: "Checked 3 stream chunker test cases: all passed.",
  timestamp: at(2_300),
});

const SUBAGENT_BUBBLE_MSG: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "text",
  model: "Model B",
  timestamp: at(2_500),
  text: "Verified edge-case split across single-byte frames.",
});

const SYNTHETIC_NOTICE: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "text",
  synthetic: true,
  timestamp: at(2_700),
  text: "Workspace hourly limit reached. Retry after 15:00 UTC.",
});

const QUESTION_ITEM: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "tool_use",
  toolName: "AskUserQuestion",
  toolUseId: "font-scale-q-1",
  meta: "1 question",
  text: "Run benchmarks too?",
  timestamp: at(2_850),
});

const SETTLED_QUESTION: SessionQuestion = {
  requestId: "req-font-scale-1",
  toolUseId: "font-scale-q-1",
  state: "answered",
  createdAt: at(2_850),
  answeredAt: at(2_900),
  answeredBy: "reviewer",
  answers: { "Run benchmarks too?": "Yes, quick pass" },
  response: null,
  questions: [
    {
      header: "Verification",
      question: "Run benchmarks too?",
      multiSelect: false,
      options: [
        { label: "Yes, quick pass", description: "Run the fast throughput check." },
        { label: "Unit tests only", description: "Skip micro-benchmarks." },
      ],
    },
  ],
};

const ASSISTANT_REPLY: TranscriptItem = createTranscriptItem({
  role: "assistant",
  kind: "text",
  model: "Model A",
  timestamp: at(3_000),
  text: [
    "Checked `Chunker::push` against the line-ending rules in [RFC 9110](https://example.org/spec). When a chunk ends with a lone `\\r`, the parser now holds that byte until the next frame arrives.",
    "",
    "## Summary of changes",
    "",
    "- Keep trailing `\\r` in `self.pending` via `buf.split_off(cut)` instead of emitting an early break.",
    "- Flush any remaining pending byte inside `finish()` at EOF so single-byte streams stay lossless.",
    "- Cover split `\\r\\n` boundaries with deterministic unit tests in `tests/stream.rs`.",
    "",
    "```rust",
    "pub fn push(&mut self, chunk: &str) -> Vec<Token> {",
    "    let mut buf = std::mem::take(&mut self.pending) + chunk;",
    "    let cut = buf.len() - buf.ends_with('\\r') as usize;",
    "    self.pending = buf.split_off(cut);",
    "    self.lex(&buf)",
    "}",
    "```",
    "",
    "| Case | Input | Result |",
    "| --- | --- | --- |",
    "| Split CRLF | `a\\r` + `\\nb` | One line break |",
    "| Trailing CR | `a\\r` + EOF | Flushed on finish |",
    "",
    "All stream boundary checks pass with zero extra allocations on the fast path.",
  ].join("\n"),
});

const MERMAID_SOURCE = "graph LR\n  A[Chunk] --> B[Token]";

const PAIRED = pairToolResults([TOOL_USE, TOOL_RESULT, EDIT_TOOL_USE, EDIT_TOOL_RESULT]);

function SessionFontScaleFixture({ shotOnly }: { shotOnly: boolean }) {
  return (
    <IconContext.Provider value={ICON_CONTEXT}>
      <PairingContext.Provider value={PAIRED}>
        <DiagramRendering.Provider value={true}>
          <InBubbleContext.Provider value={false}>
            <LiveContext.Provider value={false}>
              <div data-fixture-root="" className="flex h-full min-w-0 flex-col bg-bg">
                <div
                  data-transcript-scroller=""
                  className="transcript-scroll min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto"
                >
                  <div data-transcript-items="" className="py-2">
                    <div data-audit-case="user-message">
                      <ItemBlock item={USER_MESSAGE} />
                    </div>
                    <div data-audit-case="tool-call">
                      {shotOnly ? (
                        <ItemBlock item={TOOL_USE} />
                      ) : (
                        <ToolLine item={TOOL_USE} result={TOOL_RESULT} defaultOpen />
                      )}
                    </div>
                    <div data-audit-case="assistant-reply">
                      <ItemBlock item={ASSISTANT_REPLY} />
                    </div>
                    {!shotOnly && (
                      <>
                        <div data-audit-case="tool-diff">
                          <ToolLine item={EDIT_TOOL_USE} result={EDIT_TOOL_RESULT} defaultOpen />
                        </div>
                        <div data-audit-case="tool-detail-pre" className="px-4 py-1.5">
                          <DetailPre item={DETAIL_PRE_ITEM} />
                        </div>
                        <div data-audit-case="bubble-model" className="px-4 py-1.5">
                          <InBubbleContext.Provider value={true}>
                            <BubbleModelContext.Provider value="Model A">
                              <ItemBlock item={SUBAGENT_BUBBLE_MSG} />
                            </BubbleModelContext.Provider>
                          </InBubbleContext.Provider>
                        </div>
                        <div data-audit-case="synthetic-notice">
                          <ItemBlock item={SYNTHETIC_NOTICE} />
                        </div>
                        <div data-audit-case="question-card">
                          <QuestionCardView item={QUESTION_ITEM} question={SETTLED_QUESTION} />
                        </div>
                        <div data-audit-case="mermaid-source" className="px-4 py-1.5">
                          <MermaidBlock code={MERMAID_SOURCE} fallback={<pre><code>{MERMAID_SOURCE}</code></pre>} />
                        </div>
                        <div data-audit-case="math-copied" className="px-4 py-2.5">
                          <span className="math math-inline" data-tex="a^2 + b^2 = c^2" data-copied="copied">
                            a² + b² = c²
                          </span>
                        </div>
                      </>
                    )}
                  </div>
                </div>
              </div>
            </LiveContext.Provider>
          </InBubbleContext.Provider>
        </DiagramRendering.Provider>
      </PairingContext.Provider>
    </IconContext.Provider>
  );
}

export async function mountSessionFontScale(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  const size = query.get("fontSize");
  if (size && Object.hasOwn(FONT_SIZE_PCT, size)) {
    applyFontSize(size as FontSize);
  }
  const shotOnly = query.get("view") === "shot";
  renderAuditApp(<SessionFontScaleFixture shotOnly={shotOnly} />, {
    machine: "audit-font-scale",
    icons: true,
  });
}
