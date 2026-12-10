/**
 * Synthetic 1350-item ACP session dataset for reproducing and testing mobile
 * cached-copy -> live-sync scroll transitions.
 *
 * Lives under `web/test/playwright/` so it never pollutes `web/fixtures/`
 * public scenarios or the deployed preview bundle.
 */
import type { FeedState } from "@/features/sessions/session-feed-pool";
import { OPENING_ITEMS } from "@/features/sessions/feed-constants";
import { RESUME_OVERLAP } from "@/features/sessions/session-feed-state";
import { createClock, FIXED_NOW_MS, SYNTHETIC_PROJECTS } from "../../fixtures/datasets/common";
import {
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionRecord,
  type TranscriptItem,
} from "../../fixtures/datasets/sessions";
import { createDefaultMockState, sessionRecordKey, type MockServerState } from "../../fixtures/mock-transport";

export const CACHED_ACP_SESSION_ID = "sess-acp-cached-jump";
export const CACHED_ACP_SESSION_KEY = `acp/${CACHED_ACP_SESSION_ID}`;
export const DELTA_SESSION_TITLE = "Refactor the parser module";
export const SNAPSHOT_SESSION_TITLE = "Rewrite syntax error formatter";
export const CACHED_COPY_END_INDEX = 1287;
export const LIVE_TOTAL_ITEMS = 1350;
export const UNREAD_MESSAGE_COUNT = 4;
export const FIRST_UNREAD_INDEX = LIVE_TOTAL_ITEMS - UNREAD_MESSAGE_COUNT; // 1346

function isoAt(baseMs: number, offsetMinutes: number): string {
  return new Date(baseMs + offsetMinutes * 60_000).toISOString();
}

function makeStepPair(
  id: string,
  toolName: string,
  text: string,
  resultText: string,
  timestamp: string,
): [TranscriptItem, TranscriptItem] {
  return [
    createTranscriptItem({
      role: "assistant",
      kind: "tool_use",
      toolName,
      toolUseId: id,
      text,
      timestamp,
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "tool_result",
      resultOf: id,
      text: resultText,
      timestamp,
    }),
  ];
}

function buildSyntheticAcpItems(): {
  items: TranscriptItem[];
  cachedUpdatedAt: string;
  lastReadAt: string;
  liveUpdatedAt: string;
} {
  const items: TranscriptItem[] = [];
  const startMs = FIXED_NOW_MS - 18 * 3600_000;
  let seq = 0;

  // 1) Older history [0..1187): compact turns with folded tool steps + summaries.
  let turn = 0;
  while (items.length < CACHED_COPY_END_INDEX - OPENING_ITEMS) {
    const remaining = CACHED_COPY_END_INDEX - OPENING_ITEMS - items.length;
    const tIso = isoAt(startMs, turn * 6);
    if (remaining <= 2) {
      items.push(
        createTranscriptItem({
          role: "assistant",
          kind: "text",
          text: `History checkpoint #${turn}: saved normalized token snapshots and verified syntax fixtures.`,
          timestamp: tIso,
        }),
      );
      turn++;
      continue;
    }
    items.push(
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: `Pass #${turn}: inspect parser stage ${turn % 8} and simplify helper signatures.`,
        timestamp: tIso,
      }),
    );
    const stepPairs = Math.min(8, Math.floor((remaining - 2) / 2));
    for (let s = 0; s < stepPairs; s++) {
      seq++;
      items.push(
        ...makeStepPair(
          `hist-${seq}`,
          s % 2 === 0 ? "shell" : "edit",
          `check-stage --stage=${turn} --step=${s}`,
          `ok (${(s + 1) * 10}ms)`,
          tIso,
        ),
      );
    }
    if (items.length < CACHED_COPY_END_INDEX - OPENING_ITEMS) {
      items.push(
        createTranscriptItem({
          role: "assistant",
          kind: "text",
          text: `Finished pass #${turn} across ${stepPairs} steps with clean checks in parser stage ${turn % 8}.`,
          timestamp: tIso,
        }),
      );
    }
    turn++;
  }

  // 2) Cached copy window [1187..1287) = 100 items, timestamp ~12h ago.
  // Mirrors real ACP mobile shape: ~90 items collapsed into compact StepGroups
  // plus a few brief assistant lines and a tall concluding Markdown report that
  // wraps to >700px on a 390px phone viewport.
  const cachedTs = new Date(FIXED_NOW_MS - 12 * 3600_000).toISOString();
  const cachedStart = items.length; // 1187

  const pushFoldedGroup = (pairs: number, thinkingCount: number, tag: string) => {
    for (let k = 0; k < thinkingCount; k++) {
      items.push(
        createTranscriptItem({
          role: "assistant",
          kind: "thinking",
          text: `Evaluating ${tag} step ${k + 1} against baseline metrics.`,
          timestamp: cachedTs,
        }),
      );
    }
    for (let k = 0; k < pairs; k++) {
      seq++;
      items.push(
        ...makeStepPair(
          `cached-${tag}-${seq}`,
          k % 3 === 0 ? "edit" : "shell",
          `verify-${tag} --case=${k + 1}`,
          `passed case ${k + 1}`,
          cachedTs,
        ),
      );
    }
  };

  // Group 1: 18 steps (16 tool pairs + 2 thinking = 34 items)
  pushFoldedGroup(16, 2, "lexer");
  items.push(
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Step 1 of 4: splitting the lexer scanner into small token helper functions.",
      timestamp: cachedTs,
    }),
  );
  // Group 2: 15 steps (12 tool pairs + 3 thinking = 27 items)
  pushFoldedGroup(12, 3, "ast");
  items.push(
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Step 2 of 4: updating AST node helpers and running parser unit assertions.",
      timestamp: cachedTs,
    }),
  );
  // Group 3: 9 steps (7 tool pairs + 2 thinking = 16 items)
  pushFoldedGroup(7, 2, "diagnostics");
  items.push(
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Step 3 of 4: checking syntax error spans and formatter round-trip fixtures.",
      timestamp: cachedTs,
    }),
  );
  // Fill remaining slots up to index 1285 (leaving index 1286 for the tall summary)
  while (items.length < CACHED_COPY_END_INDEX - 1) {
    const left = CACHED_COPY_END_INDEX - 1 - items.length;
    if (left >= 2) {
      seq++;
      items.push(...makeStepPair(`cached-tail-${seq}`, "shell", `parser-check --unit=${seq}`, "ok", cachedTs));
    } else {
      items.push(
        createTranscriptItem({
          role: "assistant",
          kind: "thinking",
          text: "Preparing final summary of parser module changes.",
          timestamp: cachedTs,
        }),
      );
    }
  }

  // Index 1286: tall multi-section Markdown report (exceeds a single mobile viewport height).
  items.push(
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      timestamp: cachedTs,
      text: [
        "Step 4 of 4: summary of the parser module refactor across all seven cleanup tasks (cached boundary #1287):",
        "",
        "1. Lexer token helpers: moved keyword lookup tables into `src/parser/keywords.ts` and simplified escape handling for quoted string literals, multi-line comments, and numeric separators.",
        "2. Expression precedence table: replaced nested switch branches with a flat operator table covering unary prefixes, binary arithmetic, comparison chains, and parenthesized grouping.",
        "3. Syntax error spans: attached line and column offsets to every diagnostic node so formatted error snippets highlight the exact unexpected token without rescanning the source buffer.",
        "4. Statement recovery: added synchronization checkpoints at semicolons and closing braces so a single missing delimiter still reports downstream syntax problems in the same pass.",
        "5. Formatter round-trip checks: verified that parsing and re-printing every sample input file produces identical normalized output with consistent indentation and trailing newline rules.",
        "6. Unit test coverage: added focused test cases for empty files, deeply nested brackets, malformed string escapes, and UTF-8 identifier boundaries under `tests/parser/`.",
        "7. Next planned steps: remove deprecated helper exports, update the module overview in `docs/parser-notes.md`, and run the remaining workspace checks once the diff settles.",
      ].join("\n"),
    }),
  );

  if (items.length !== CACHED_COPY_END_INDEX || cachedStart !== CACHED_COPY_END_INDEX - OPENING_ITEMS) {
    throw new Error(`Expected cached boundary ${CACHED_COPY_END_INDEX}, got ${items.length}`);
  }

  // 3) Live delta items [1287..1346) = 59 items ALREADY READ on desktop before `lastReadAt`.
  // Include ~40 visible user/assistant messages so if the viewport stays stuck at
  // the cached boundary, dozens of already-read messages pile up below it.
  const readStartMs = FIXED_NOW_MS - 6 * 3600_000;
  const alreadyReadCount = FIRST_UNREAD_INDEX - CACHED_COPY_END_INDEX; // 59
  for (let i = 0; i < alreadyReadCount; i++) {
    const abs = CACHED_COPY_END_INDEX + i;
    const ts = isoAt(readStartMs, i * 4);
    if (i % 5 === 0) {
      items.push(
        createTranscriptItem({
          role: "user",
          kind: "text",
          text: `Follow-up #${Math.floor(i / 5) + 1} (read on desktop): inspect parser chunk ${abs} and check edge cases.`,
          timestamp: ts,
        }),
      );
    } else if (i % 5 === 1 || i % 5 === 2) {
      items.push(
        createTranscriptItem({
          role: "assistant",
          kind: "text",
          text: `[Already read #${i}] Checked parser chunk ${abs}: token spans align and formatting fixtures match.`,
          timestamp: ts,
        }),
      );
    } else {
      items.push(
        createTranscriptItem({
          role: "assistant",
          kind: "text",
          text: `[Already read #${i}] Recorded update ${abs} — earlier review completed, moving to the next module file.`,
          timestamp: ts,
        }),
      );
    }
  }

  // Mark `lastReadAt` right after item 1345 (30 minutes ago).
  const lastReadAt = new Date(FIXED_NOW_MS - 30 * 60_000).toISOString();

  // 4) Unread items [1346..1350) = 4 assistant text messages AFTER `lastReadAt`.
  // Long enough together (~700px on mobile) that index 1346 sits above the fold
  // when pinned to bottom at 1349, so the `↑ 4 unread · jump to the first` pill stays up.
  const unreadBodies = [
    [
      "**[Unread #1 / idx 1346]** Finished cleaning up the remaining tokenizer helpers.",
      "- Consolidated duplicate whitespace skippers into one shared utility.",
      "- Simplified comment boundary checks across block and line comment styles.",
      "- All parser unit assertions pass locally after the cleanup.",
    ].join("\n"),
    [
      "**[Unread #2 / idx 1347]** Updated diagnostic formatting for unexpected end-of-file cases.",
      "- Added clear line and column markers for unclosed delimiters.",
      "- Trimmed redundant stack frames from user-facing syntax messages.",
      "- Added four new sample inputs under `tests/parser/errors/`.",
    ].join("\n"),
    [
      "**[Unread #3 / idx 1348]** Completed documentation pass for the updated module layout.",
      "- Documented the token stream interface in `docs/parser-notes.md`.",
      "- Listed exported AST helpers and removed obsolete internal aliases.",
      "- Checked sample code blocks against the current parser API.",
    ].join("\n"),
    [
      "**[Unread #4 / idx 1349 — Latest]** Everything in the parser cleanup is green and ready for review.",
      "- Summary notes written to `docs/parser-notes.md`.",
      "- Waiting for your go-ahead before opening the follow-up cleanup.",
    ].join("\n"),
  ];
  for (let u = 0; u < UNREAD_MESSAGE_COUNT; u++) {
    items.push(
      createTranscriptItem({
        role: "assistant",
        kind: "text",
        text: unreadBodies[u]!,
        timestamp: new Date(FIXED_NOW_MS - (UNREAD_MESSAGE_COUNT - u) * 3 * 60_000).toISOString(),
      }),
    );
  }

  if (items.length !== LIVE_TOTAL_ITEMS) {
    throw new Error(`Expected ${LIVE_TOTAL_ITEMS} items, got ${items.length}`);
  }

  return {
    items,
    cachedUpdatedAt: cachedTs,
    lastReadAt,
    liveUpdatedAt: items[items.length - 1]!.timestamp!,
  };
}

export interface CachedAcpScenarioBundle {
  state: MockServerState;
  record: SessionRecord;
  cachedFeedState: FeedState;
  lastReadAt: string;
}

export function createCachedAcpScenario(mode: "delta" | "snapshot" = "delta"): CachedAcpScenarioBundle {
  const clock = createClock(FIXED_NOW_MS);
  const state = createDefaultMockState(clock);
  state.prefs = {
    ...state.prefs,
    transcriptStyle: "bubble",
  };

  const { items, cachedUpdatedAt, lastReadAt, liveUpdatedAt } = buildSyntheticAcpItems();

  const summary = createSessionSummary(
    {
      id: CACHED_ACP_SESSION_ID,
      source: "acp",
      acpAgent: "demo-agent",
      title: mode === "snapshot" ? SNAPSHOT_SESSION_TITLE : DELTA_SESSION_TITLE,
      cwd: SYNTHETIC_PROJECTS.webApp,
      gitBranch: mode === "snapshot" ? "refactor/error-format" : "refactor/parser-tokens",
      createdAt: new Date(FIXED_NOW_MS - 18 * 3600_000).toISOString(),
      updatedAt: liveUpdatedAt,
      sizeBytes: 384_120,
      unread: true,
      unreadCount: UNREAD_MESSAGE_COUNT,
      activity: "idle",
      status: "idle",
      resident: createResident({ phase: "idle" }),
    },
    clock,
  );

  const record = createSessionRecord(summary, items, {
    sigSeq: 1,
    cliChoice: {
      model: "acp-balanced",
      effort: "high",
      permission: "auto",
      at: liveUpdatedAt,
    },
  });

  state.sessions.clear();
  state.sessions.set(CACHED_ACP_SESSION_KEY, record);
  // Keep one secondary session in the list for realistic navigation.
  const secondarySummary = createSessionSummary(
    {
      id: "sess-secondary-notes",
      source: "claude",
      title: "Release checklist triage",
      cwd: SYNTHETIC_PROJECTS.webApp,
      updatedAt: new Date(FIXED_NOW_MS - 90 * 60_000).toISOString(),
    },
    clock,
  );
  state.sessions.set(
    sessionRecordKey("claude", secondarySummary.id),
    createSessionRecord(secondarySummary, [
      createTranscriptItem({
        role: "user",
        kind: "text",
        text: "Draft release checklist for next build.",
        timestamp: secondarySummary.updatedAt,
      }),
      createTranscriptItem({
        role: "assistant",
        kind: "text",
        text: "Checklist drafted with 6 verification items.",
        timestamp: secondarySummary.updatedAt,
      }),
    ]),
  );

  const cachedStartIndex = CACHED_COPY_END_INDEX - OPENING_ITEMS; // 1187
  const cachedPrefixFp =
    mode === "snapshot" ? null : `fp:${record.sigSeq}:${Math.max(0, CACHED_COPY_END_INDEX - RESUME_OVERLAP)}`;

  const cachedFeedState: FeedState = {
    sig: `preview:acp:${CACHED_ACP_SESSION_ID}:${record.sigSeq}`,
    summary: {
      ...summary,
      updatedAt: cachedUpdatedAt,
      unread: false,
      unreadCount: 0,
      resident: null,
    },
    injection: null,
    canSend: false,
    sendBlockReason: null,
    cliChoice: null,
    contextTokens: null,
    contextWindow: 200_000,
    claudeRoot: null,
    account: null,
    rotation: null,
    receipts: [],
    questions: [],
    permissions: [],
    notices: [],
    items: items.slice(cachedStartIndex, CACHED_COPY_END_INDEX),
    startIndex: cachedStartIndex,
    endIndex: CACHED_COPY_END_INDEX,
    totalItems: CACHED_COPY_END_INDEX,
    hasMoreBefore: true,
    hasMoreAfter: false,
    omittedItems: cachedStartIndex,
    prefixFp: cachedPrefixFp,
    startFp: `sfp:${record.sigSeq}:${cachedStartIndex}`,
    // Real local IndexedDB device copies are persisted from live windows and do
    // not set `fromCopy: true` (that flag belongs to hub mirror / offline copies).
  };

  return { state, record, cachedFeedState, lastReadAt };
}
