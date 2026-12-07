/*
 * Synthetic transcript fixture for real-Chromium verification of built-in
 * in-session search over lazy-mounted `<details>` folds:
 * 1. Single-layer collapsed `ToolLine` with match deep in Output (below 14-line Input)
 * 2. Two-layer nested collapsed `StepGroup` -> `ToolLine` with match deep in Output
 * 3. Manual fold expansion while search bar is open on an idle session
 */
import "@/index.css";
import { useMemo, useRef } from "react";
import { applyLanguage } from "@/i18n";
import { SessionSearchBar, useSessionSearch } from "@/features/sessions/session-search-view";
import { pairToolResults } from "@/features/sessions/transcript-groups";
import { PairingContext } from "@/features/sessions/transcript-context";
import { ItemBlock, StepGroup } from "@/features/sessions/transcript-rows";
import {
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type TranscriptItem,
} from "../fixtures/datasets/sessions";
import { sessionRecordKey } from "../fixtures/mock-transport";
import { mountMockMachine, noop, renderAuditApp } from "./harness";

const SESSION_ID = "audit-search-lazy-fold";
const makeItem = (over: Partial<TranscriptItem>): TranscriptItem =>
  createTranscriptItem({ timestamp: "2026-12-01T12:00:00.000Z", ...over });

const LONG_INPUT = Array.from({ length: 14 }, (_, i) => `input command line ${i + 1}: build-step --flag=${i}`).join("\n");
const LONG_OUTPUT_TOP = [
  ...Array.from({ length: 11 }, (_, i) => `stdout preamble line ${i + 1} with diagnostic context`),
  "target match: AUDIT_SINGLE_LAYER_NEEDLE right at line 12",
  "stdout trailer line 13",
].join("\n");
const LONG_OUTPUT_NESTED = [
  ...Array.from({ length: 11 }, (_, i) => `nested stdout line ${i + 1} with diagnostic context`),
  "target match: AUDIT_TWO_LAYER_NEEDLE right at line 12",
  "nested stdout trailer line 13",
].join("\n");

const ITEMS: TranscriptItem[] = [];
for (let i = 0; i < 25; i++) {
  ITEMS.push(makeItem({ role: i % 2 === 0 ? "user" : "assistant", text: `Filler message #${i}: normal transcript paragraph creating scroll height.` }));
}
// Index 25 (call) + 26 (result): 1-level collapsed ToolLine
ITEMS.push(makeItem({ kind: "tool_use", toolName: "Bash", toolUseId: "audit-single", text: "Run single-layer diagnostic", detail: LONG_INPUT }));
ITEMS.push(makeItem({ role: "user", kind: "tool_result", resultOf: "audit-single", text: "completed", detail: LONG_OUTPUT_TOP }));
for (let i = 0; i < 3; i++) {
  ITEMS.push(makeItem({ role: "assistant", text: `Bridge paragraph ${i} between single-layer tool and step group.` }));
}
// Indices 30..35: 2-level collapsed StepGroup -> ToolLine (result at 33 -> row 32)
const STEP_START = ITEMS.length;
const STEP_ITEMS: TranscriptItem[] = [
  makeItem({ kind: "tool_use", toolName: "Read", toolUseId: "audit-sg-1", text: "src/alpha.ts", detail: "read src/alpha.ts" }),
  makeItem({ role: "user", kind: "tool_result", resultOf: "audit-sg-1", text: "ok", detail: "alpha contents" }),
  makeItem({ kind: "tool_use", toolName: "Bash", toolUseId: "audit-sg-2", text: "Run nested step diagnostic", detail: LONG_INPUT }),
  makeItem({ role: "user", kind: "tool_result", resultOf: "audit-sg-2", text: "completed", detail: LONG_OUTPUT_NESTED }),
  makeItem({ kind: "tool_use", toolName: "Read", toolUseId: "audit-sg-3", text: "src/beta.ts", detail: "read src/beta.ts" }),
  makeItem({ role: "user", kind: "tool_result", resultOf: "audit-sg-3", text: "ok", detail: "beta contents" }),
];
ITEMS.push(...STEP_ITEMS);
const STEP_END = ITEMS.length;
for (let i = 0; i < 4; i++) {
  ITEMS.push(makeItem({ role: "assistant", text: `Spacer paragraph ${i} after step group.` }));
}
// Indices 40..43: two collapsed ToolLines for manual-expand highlight check
ITEMS.push(makeItem({ kind: "tool_use", toolName: "Bash", toolUseId: "audit-manual-1", text: "First manual check", detail: "echo AUDIT_MANUAL_NEEDLE first" }));
ITEMS.push(makeItem({ role: "user", kind: "tool_result", resultOf: "audit-manual-1", text: "ok" }));
ITEMS.push(makeItem({ kind: "tool_use", toolName: "Bash", toolUseId: "audit-manual-2", text: "Second manual check", detail: "echo AUDIT_MANUAL_NEEDLE second" }));
ITEMS.push(makeItem({ role: "user", kind: "tool_result", resultOf: "audit-manual-2", text: "ok" }));
for (let i = 0; i < 25; i++) {
  ITEMS.push(makeItem({ role: i % 2 === 0 ? "user" : "assistant", text: `Trailing message #${i}: padding below folds so scroller centers cleanly.` }));
}

function SearchLazyFoldFixture() {
  const scrollRef = useRef<HTMLDivElement>(null);
  const rowsRef = useRef<HTMLDivElement>(null);
  const pairing = useMemo(() => pairToolResults(ITEMS), []);
  const win = useMemo(
    () => ({
      items: ITEMS,
      startIndex: 0,
      endIndex: ITEMS.length,
      totalItems: ITEMS.length,
      hasMoreBefore: false,
    }),
    [],
  );
  const search = useSessionSearch({
    source: "claude",
    id: SESSION_ID,
    window: win,
    isLoadingEarlier: false,
    isResyncing: false,
    historyError: null,
    loadEarlier: () => null,
    scrollRef,
    rowsRef,
    unpin: noop,
  });

  const rows = [];
  for (let i = 0; i < ITEMS.length; i++) {
    if (i === STEP_START) {
      rows.push(<StepGroup key="sg" items={STEP_ITEMS} base={STEP_START} />);
      i = STEP_END - 1;
      continue;
    }
    rows.push(
      <div key={i} data-ti={i}>
        <ItemBlock item={ITEMS[i]!} />
      </div>,
    );
  }

  // Fixed 520px viewport box ensures centering on `<summary>` leaves the deep
  // Output needle (~540px below `<summary>`) strictly outside the scroll box.
  return (
    <div data-fixture-root="" className="flex flex-col bg-bg text-fg" style={{ height: 520 }}>
      <div className="flex items-center gap-2 border-b border-border px-3 py-1.5">
        <button type="button" data-audit-open-search="" onClick={() => search.openBar()} className="border border-border px-2 py-0.5 text-xs">
          Search
        </button>
      </div>
      <SessionSearchBar search={search} />
      <PairingContext.Provider value={pairing}>
        <div ref={scrollRef} data-audit-scroller="" className="min-h-0 flex-1 overflow-y-auto">
          <div ref={rowsRef} className="transcript-rows">
            {rows}
          </div>
        </div>
      </PairingContext.Provider>
    </div>
  );
}

export async function mountSearchLazyFold(): Promise<void> {
  await applyLanguage("en");
  mountMockMachine(
    (state, clock) => {
      const record = createSessionRecord(
        createSessionSummary({ id: SESSION_ID, source: "claude", title: "Search lazy fold audit" }, clock),
        ITEMS,
      );
      state.sessions.set(sessionRecordKey("claude", SESSION_ID), record);
    },
    { machineName: "local", shell: null, holdSockets: true },
  );
  renderAuditApp(<SearchLazyFoldFixture />);
}
