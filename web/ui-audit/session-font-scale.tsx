/*
 * Synthetic session transcript fixture (`?fixture=session-font-scale`):
 * verifies that transcript typography scales proportionally when the root
 * font-size setting changes (87.5% / 100% / 112.5% / 125%) without causing
 * horizontal overflow on narrow viewports.
 *
 * 100% synthetic data only.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import {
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

const PAIRED = pairToolResults([TOOL_USE, TOOL_RESULT]);

function SessionFontScaleFixture() {
  return (
    <IconContext.Provider value={ICON_CONTEXT}>
      <PairingContext.Provider value={PAIRED}>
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
                    <ItemBlock item={TOOL_USE} />
                  </div>
                  <div data-audit-case="assistant-reply">
                    <ItemBlock item={ASSISTANT_REPLY} />
                  </div>
                </div>
              </div>
            </div>
          </LiveContext.Provider>
        </InBubbleContext.Provider>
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
  renderAuditApp(<SessionFontScaleFixture />, {
    machine: "audit-font-scale",
    icons: true,
  });
}
