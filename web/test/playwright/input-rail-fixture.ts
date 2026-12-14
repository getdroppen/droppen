/**
 * Synthetic sessions for the rail of a session's inputs (`input-rail.spec.ts`
 * and the before/after screenshots): every word made up.
 *
 * - `person`: 60 prompts over 1320 items, each answered after ten folded tool
 *   steps — the window a view opens with holds only the last few of them.
 * - `peer`: a session another session drives: its messages, the receipts
 *   Droppen writes between them (never an input), no prompt of the person's.
 * - `mixed`: enough of both to switch between them, more than a phone's
 *   sheet shows at once.
 * - `many`: 320 prompts, more than a rail has room for and more than the
 *   server lists at once.
 * - `RAIL_SCREEN`: a screen split in two, `person` on the left and `peer` on
 *   the right: a session in a pane of its own, with nothing to its left.
 *
 * Lives under `web/test/playwright/` so it never reaches `web/fixtures/`'s
 * public scenarios or the deployed preview bundle.
 */
import { createClock, FIXED_NOW_MS, SYNTHETIC_PROJECTS } from "../../fixtures/datasets/common";
import { createSessionRecord, createSessionSummary, createTranscriptItem, type TranscriptItem } from "../../fixtures/datasets/sessions";
import { createDefaultMockState, sessionRecordKey, type MockServerState } from "../../fixtures/mock-transport";
import type { PaneNode } from "@/app/pane-tree";

export const RAIL_SESSIONS = {
  person: { source: "claude", id: "sess-rail-person", title: "Tune the search ranking" },
  peer: { source: "acp", id: "sess-rail-peer", title: "Collect nightly failures" },
  mixed: { source: "claude", id: "sess-rail-mixed", title: "Polish the settings page" },
  many: { source: "claude", id: "sess-rail-many", title: "Sweep the lint warnings" },
} as const;

export type RailScenario = keyof typeof RAIL_SESSIONS;

export const RAIL_SCREEN = "scr-rail-split";

/** The person's prompts in `person`, and their count. */
export const PERSON_PROMPTS = 60;
export const MANY_PROMPTS = 320;
export const PEER_MESSAGES = 14;

const PROMPTS = [
  "Profile the indexer on the sample corpus and report the slowest stage.",
  "Add a regression test for the empty-query case.\nKeep it under twenty lines.",
  "Rename scoreOf to rankOf everywhere and update the docs.",
  "Why does the cache miss on the second request? Check the key builder first.",
  "Split ranking.ts into a tokenizer module and a scorer module.",
  "Run the benchmark again with 4 workers and compare it with last week's numbers.",
  "Draft release notes for the ranking change.\nThree bullet points, plain language.",
  "Looks good. Now handle the case where the corpus file is missing.",
  "Revert the last change to the stop-word list; it hurt recall.",
  "Summarise what changed today in five lines.",
  "Check the logs for timeouts between 10:00 and 11:00.",
  "Make the progress bar respect reduced motion.",
];

const TASKS = [
  "Collect the failing cases from the nightly run and group them by suite.",
  "Re-run the flaky date-parsing tests ten times and report how many pass.",
  "Write a one-paragraph summary of the timeout failures for the changelog.",
  "Check whether the retry helper still swallows the original error.",
  "Open a draft fix for the off-by-one in the pagination helper.",
  "List the tests slower than two seconds.",
  "Confirm the fix on the slow runner too.",
];

const PEER_REF = "acp/3d1f8a20";
const PEER_NAME = "Planner";

const isoAt = (minutes: number) => new Date(FIXED_NOW_MS - 20 * 3600_000 + minutes * 60_000).toISOString();

function prompt(text: string, minutes: number): TranscriptItem {
  return createTranscriptItem({ role: "user", kind: "text", text, timestamp: isoAt(minutes) });
}

function peerMessage(n: number, minutes: number): TranscriptItem {
  const body = `Task ${n + 1}: ${TASKS[n % TASKS.length]}`;
  return createTranscriptItem({
    role: "user",
    kind: "text",
    text: `<cross-session-message from="${PEER_REF}" from-name="${PEER_NAME}">\n\n${body}\n</cross-session-message>`,
    timestamp: isoAt(minutes),
  });
}

function receipt(minutes: number): TranscriptItem {
  return createTranscriptItem({
    role: "user",
    kind: "text",
    text: [
      '<cross-session-message from="droppen" kind="status" event="turn_end">',
      "",
      `<status-receipt><session ref="acp/7be21c04" name="Test runner"/><state event="turn_end" status="idle" for="2m"/></status-receipt>`,
      "</cross-session-message>",
    ].join("\n"),
    timestamp: isoAt(minutes),
  });
}

/** Ten folded tool steps and an answer: what a turn looks like. */
function work(turn: number, minutes: number, steps = 10): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  const at = isoAt(minutes);
  for (let s = 0; s < steps; s++) {
    const id = `rail-${turn}-${s}`;
    items.push(
      createTranscriptItem({ role: "assistant", kind: "tool_use", toolName: s % 3 === 0 ? "Read" : "Bash", toolUseId: id, text: s % 3 === 0 ? `src/ranking/stage-${s}.ts` : `npm test -- stage-${s}`, timestamp: at }),
      createTranscriptItem({ role: "user", kind: "tool_result", resultOf: id, text: `ok (${(s + 1) * 12}ms)`, timestamp: at }),
    );
  }
  items.push(
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: `Done with step ${turn + 1}: the checks pass and the change is ready to review.`,
      timestamp: at,
    }),
  );
  return items;
}

function personItems(): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (let t = 0; t < PERSON_PROMPTS; t++) {
    items.push(prompt(PROMPTS[t % PROMPTS.length]!, t * 7), ...work(t, t * 7 + 1));
  }
  return items;
}

function peerItems(): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (let t = 0; t < PEER_MESSAGES; t++) {
    items.push(peerMessage(t, t * 9), ...work(t, t * 9 + 1, 4), receipt(t * 9 + 5));
  }
  return items;
}

function mixedItems(): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (let t = 0; t < 28; t++) {
    const opener = t % 7 < 3 ? prompt(PROMPTS[(t + 3) % PROMPTS.length]!, t * 8) : peerMessage(t, t * 8);
    items.push(opener, ...work(t, t * 8 + 1, 3));
  }
  return items;
}

function manyItems(): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (let t = 0; t < MANY_PROMPTS; t++) {
    items.push(
      prompt(`Warning ${t + 1}: fix the unused import in module ${(t % 40) + 1}.`, t * 2),
      createTranscriptItem({ role: "assistant", kind: "text", text: `Fixed warning ${t + 1}.`, timestamp: isoAt(t * 2 + 1) }),
    );
  }
  return items;
}

export function createInputRailScenario(): MockServerState {
  const clock = createClock(FIXED_NOW_MS);
  const state = createDefaultMockState(clock);
  state.sessions.clear();
  const build: Record<RailScenario, () => TranscriptItem[]> = { person: personItems, peer: peerItems, mixed: mixedItems, many: manyItems };
  let age = 10;
  for (const [name, meta] of Object.entries(RAIL_SESSIONS) as [RailScenario, (typeof RAIL_SESSIONS)[RailScenario]][]) {
    const items = build[name]();
    const summary = createSessionSummary(
      {
        id: meta.id,
        source: meta.source,
        ...(meta.source === "acp" ? { acpAgent: "demo-agent" } : {}),
        title: meta.title,
        cwd: SYNTHETIC_PROJECTS.webApp,
        updatedAt: new Date(FIXED_NOW_MS - age * 60_000).toISOString(),
        activity: "idle",
        status: "idle",
        unread: false,
        unreadCount: 0,
      },
      clock,
    );
    age += 10;
    state.sessions.set(sessionRecordKey(meta.source, meta.id), createSessionRecord(summary, items));
  }
  const layout: PaneNode = {
    type: "split",
    id: "rail-split",
    direction: "row",
    ratio: 0.5,
    children: [
      { type: "leaf", id: "rail-pane-person", content: { kind: "session", source: RAIL_SESSIONS.person.source, id: RAIL_SESSIONS.person.id } },
      { type: "leaf", id: "rail-pane-peer", content: { kind: "session", source: RAIL_SESSIONS.peer.source, id: RAIL_SESSIONS.peer.id } },
    ],
  };
  const at = new Date(FIXED_NOW_MS - 3600_000).toISOString();
  state.screens = {
    listRevision: state.screens.listRevision + 1,
    screens: [{ id: RAIL_SCREEN, title: "Search and nightly", emoji: "🔎", layout, revision: 1, createdAt: at, updatedAt: at }],
  };
  return state;
}
