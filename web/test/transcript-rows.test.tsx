// What a transcript row says about time, about boilerplate, and about a
// background task's report.
//
// `react-dom/server` with no DOM, like `session-activity-render.test.tsx`:
// collapsed folds mount their body lazily when opened, so tests asserting on
// expanded bodies pass `defaultOpen` / `defaultResultOpen`.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { components } from "../src/api/schema.js";
import { createGlobalFeedStore, GlobalFeedContext } from "../src/app/global-feed.js";
import { BubbleRun } from "../src/features/sessions/bubble-run.js";
import { LOCAL } from "../src/lib/machines/key.js";
import { SystemLine } from "../src/features/sessions/system-line.js";
import { ToolLine } from "../src/features/sessions/tool-line.js";
import {
  InRaisedSurfaceContext,
  InStepGroupContext,
  LiveContext,
  PairingContext,
  RejectedToolCallsContext,
  RunningCallsContext,
  StateLiveContext,
} from "../src/features/sessions/transcript-context.js";
import { externalResultsForGroup, pairToolResults, runningCallIds } from "../src/features/sessions/transcript-groups.js";
import { AgentTranscriptBody, ItemBlock, StepGroup, SubagentTool } from "../src/features/sessions/transcript-rows.js";
import {
  ModelFallbackNotice,
  modelFallbackOf,
  SyntheticNotice,
} from "../src/features/sessions/transcript-notices.js";
import { transcriptItem as item } from "./session-fixtures.js";
import { makeI18n, pageDraw } from "./render.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";

type TranscriptItem = components["schemas"]["TranscriptItem"];

// English keys are the source strings, so an empty resource bundle renders the
// same text the untranslated UI does — and asserting on it asserts on the key.
const i18n = makeI18n({
  lng: "en",
  resources: { en: { translation: {} } }
});

// A subagent card holds a query it does not run until it is opened, so the
// client here never fetches — it exists because `useQuery` needs one.
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
const session = { source: "claude" as const, id: "s1" };

const draw = pageDraw(i18n, (node) => <QueryClientProvider client={queryClient}>{node}</QueryClientProvider>);

const call = (over: Partial<TranscriptItem> = {}) =>
  item({ kind: "tool_use", toolName: "Bash", text: "cargo test", toolUseId: "t1", ...over });
const answer = (over: Partial<TranscriptItem> = {}) =>
  item({ kind: "tool_result", role: "user", resultOf: "t1", text: "ok", ...over });

function summaryOf(html: string): string {
  const summary = /<summary\b[^>]*>([\s\S]*?)<\/summary>/.exec(html);
  assert.ok(summary, "the command and result remain expandable");
  return summary[1]!;
}

function visibleText(html: string): string {
  return html.replace(/<[^>]*>/g, "");
}

/* ── compact tool summaries ────────────────────────────────────────────── */

test("a tool summary shows its icon, tool name, description and failure exit code", () => {
  const description = "Prepare key file, check available keys, confirm upstream clone and free space";
  const command = "umask 077; mkdir -p ~/.config/example";
  const props = {
    item: call({ text: description, meta: `$ ${command}`, detail: command }),
    result: answer({ text: "Exit code 1", detail: "Permission denied", isError: true }),
  };
  const collapsed = draw(<ToolLine {...props} />);
  const summary = summaryOf(collapsed);
  assert.match(summary, /<svg/, "uses a Phosphor category icon instead of the gear character");
  assert.doesNotMatch(summary, /⚙/);
  assert.equal(visibleText(summary), `Bash${description}failed · exit 1`);
  assert.doesNotMatch(summary, /umask|mkdir|Permission denied/);
  assert.match(summary, /data-tool-name/, "tool name is visible on the collapsed row");
  assert.match(summary, /data-signal="failed"/, "failure carries the failed signal");
  assert.doesNotMatch(collapsed, /<pre|Permission denied|aria-label="copy"/, "collapsed fold omits body DOM until expanded");
  const html = draw(<ToolLine {...props} defaultOpen />);
  assert.match(html, /<pre[^>]*>umask 077; mkdir/);
  assert.match(html, /Permission denied/);
  assert.match(html, /aria-label="copy"/, "expanded input and error sections include copy buttons");
});

test("Codex's exit metadata shows duration inline and keeps metadata in the output header", () => {
  const html = draw(
    <ToolLine
      item={call({ toolName: "exec_command", text: "Run the checks", meta: "/workspace", detail: "cargo test" })}
      result={answer({ text: "42 tests passed", meta: "1.25s · exit 0" })}
      defaultOpen
    />,
  );
  const summary = summaryOf(html);
  assert.equal(visibleText(summary), "exec_commandRun the checks1.3s");
  assert.match(summary, /aria-label="succeeded"/, "completed calls show a quiet check mark");
  assert.match(html, /<pre[^>]*>42 tests passed<\/pre>/, "even a result without detail stays readable");
  assert.match(html, /\/workspace/, "working directory metadata moves into the fold");
  assert.match(html, /1\.25s · exit 0/, "result metadata stays visible in the expanded output header");
});

test("a result without an exit code shows a quiet check mark without inventing zero", () => {
  const html = draw(<ToolLine item={call({ text: "Run checks" })} result={answer({ text: "42 tests passed" })} />);
  const summary = summaryOf(html);
  assert.equal(visibleText(summary), "BashRun checks");
  assert.match(summary, /aria-label="succeeded"/);
  assert.doesNotMatch(summary, /exit 0/);
});

test("a codex command that yielded reads as running in the background, not completed", () => {
  // The server's shape for an `exec_command` answered with a session id: no
  // exit code, not an error, and the partial output in the fold.
  const html = draw(
    <ToolLine
      item={call({ toolName: "shell", text: "uv run long.py", meta: "/w", detail: "uv run long.py" })}
      result={answer({
        text: "Command running in background (session 87142)",
        meta: "running · session 87142 · 1.0s",
        detail: "Downloading torch",
      })}
      defaultOpen
    />,
  );
  assert.equal(visibleText(summaryOf(html)), "shelluv run long.py1.0sbackground");
  assert.doesNotMatch(summaryOf(html), /completed/);
  assert.match(html, /<pre[^>]*>Downloading torch<\/pre>/, "what it printed so far stays readable");
});

test("an exit-code phrase inside output is not promoted to a status code", () => {
  const html = draw(
    <ToolLine item={call({ text: "Review a failure" })} result={answer({ text: "The old build had Exit code 1" })} />,
  );
  assert.equal(visibleText(summaryOf(html)), "BashReview a failure");
  assert.doesNotMatch(summaryOf(html), /failed/);
});

test("a failed call without an exit code keeps a compact failure status", () => {
  const html = draw(
    <ToolLine item={call({ text: "Read config" })} result={answer({ text: "Access denied to a long file path", isError: true })} defaultOpen />,
  );
  assert.equal(visibleText(summaryOf(html)), "BashRead configfailed");
  assert.match(summaryOf(html), /text-danger/);
  assert.match(html, /<pre[^>]*>Access denied/);
});

test("a user or policy rejection renders as rejected in amber instead of failed", () => {
  for (const text of [
    "The user doesn't want to proceed with this tool use. The tool use was not executed.",
    "The user denied permission to use Bash.",
    "Permission for Bash denied by agent chief (claude/boss): wait for human",
  ]) {
    const html = draw(
      <ToolLine
        item={call({ text: "Force-push tag", detail: "git push --force" })}
        result={answer({ text, isError: true })}
      />,
    );
    const summary = summaryOf(html);
    assert.equal(visibleText(summary), "BashForce-push tagrejected", text);
    assert.match(summary, /data-signal="rejected"/, text);
    assert.match(summary, /text-warn-fg/, text);
    assert.doesNotMatch(summary, /text-danger/, text);
  }
});

test("RejectedToolCallsContext marks a custom-reason or empty-output denied call as rejected in ItemBlock and StepGroup", () => {
  const customCall = call({ toolUseId: "tu-custom", text: "Delete cache", detail: "rm -rf .cache" });
  const customRes = answer({ resultOf: "tu-custom", text: "Please check git status first", isError: true });
  const acpCall = call({ toolName: "shell", toolUseId: "tu-acp-empty", text: "deploy" });
  const acpRes = answer({ resultOf: "tu-acp-empty", text: "no output", isError: true });
  const items = [customCall, customRes, acpCall, acpRes];
  const pairing = pairToolResults(items);
  const rejected = new Set(["tu-custom", "tu-acp-empty"]);

  const rowHtml = draw(
    <PairingContext.Provider value={pairing}>
      <RejectedToolCallsContext.Provider value={rejected}>
        <ItemBlock item={customCall} />
      </RejectedToolCallsContext.Provider>
    </PairingContext.Provider>,
  );
  const rowSummary = summaryOf(rowHtml);
  assert.equal(visibleText(rowSummary), "BashDelete cacherejected");
  assert.match(rowSummary, /data-signal="rejected"/);
  assert.doesNotMatch(rowSummary, /text-danger/);

  const groupHtml = draw(
    <PairingContext.Provider value={pairing}>
      <RejectedToolCallsContext.Provider value={rejected}>
        <StepGroup items={items} base={0} />
      </RejectedToolCallsContext.Provider>
    </PairingContext.Provider>,
  );
  const groupSummary = summaryOf(groupHtml);
  assert.match(groupSummary, /2 rejected/);
  assert.doesNotMatch(groupSummary, /failed/);
});

test("without a description a command-only Bash call keeps its command visible on the row", () => {
  const html = draw(<ToolLine item={call({ text: "$ cargo test" })} defaultOpen />);
  assert.equal(visibleText(summaryOf(html)), "Bashcargo test");
  assert.match(html, /<pre[^>]*>\$ cargo test<\/pre>/);
});

test("a command caption remains accessible when an older item has no detail", () => {
  const html = draw(<ToolLine item={call({ text: "Run checks", meta: "$ cargo test" })} defaultOpen />);
  assert.equal(visibleText(summaryOf(html)), "BashRun checks");
  assert.match(html, /<pre[^>]*>\$ cargo test<\/pre>/);
});

test("an Edit row surfaces inline diff stats on its collapsed summary and a Copy button in the Diff header", () => {
  const props = {
    item: call({ toolName: "Edit", text: "docs/release.md" }),
    result: answer({
      text: "The file docs/release.md has been updated.",
      structuredPatch: [
        {
          oldStart: 10,
          oldLines: 3,
          newStart: 10,
          newLines: 4,
          lines: [" ctx", "-old", "+new1", "+new2"],
        },
      ],
    }),
  };
  const collapsed = draw(<ToolLine {...props} />);
  const summary = summaryOf(collapsed);
  assert.equal(visibleText(summary), "Editdocs/release.md+2−1");
  assert.match(summary, /data-diff=""/);
  assert.doesNotMatch(collapsed, />Diff<|aria-label="copy"/, "collapsed Edit row omits diff DOM until opened");
  const html = draw(<ToolLine {...props} defaultOpen />);
  assert.match(html, />Diff</);
  assert.match(html, /aria-label="copy"/);
});

test("long tool output collapses after 20 lines with a Show all toggle", () => {
  const thirtyFiveLines = Array.from({ length: 35 }, (_, i) => `line ${i + 1}`).join("\n");
  const html = draw(
    <ToolLine
      item={call({ text: "Run full matrix" })}
      result={answer({ text: "35 lines", detail: thirtyFiveLines })}
      defaultOpen
    />,
  );
  assert.match(html, /Show all 35 lines/);
  assert.match(html, /35 lines/);
  assert.match(html, /line 14/);
  assert.doesNotMatch(html, /line 35/);
  assert.match(html, /\[&amp;::-webkit-details-marker\]:hidden/, "hides WebKit's native disclosure triangle");
});

test("single-line huge JSON output clamps by character count and says Show full output", () => {
  const hugeLine = JSON.stringify({ payload: "x".repeat(4000) });
  const html = draw(
    <ToolLine
      item={call({ toolName: "tracker:upsert_issue", text: "Sync issue" })}
      result={answer({ text: hugeLine })}
      defaultOpen
    />,
  );
  assert.match(html, /Show full output/);
  assert.doesNotMatch(html, /Show all 1 lines/);
  assert.doesNotMatch(html, new RegExp("x".repeat(2000)), "clamped preview omits the long tail");
});

/* ── how long it took ───────────────────────────────────────────────────── */

test("a long call renders its duration inline on the collapsed row and in the hover title", () => {
  // Real history holds a single `Agent` call that ran for ninety-two minutes
  // and rendered as an ordinary row with nothing to distinguish it.
  const html = draw(
    <ToolLine
      item={call({ timestamp: "2026-08-30T04:00:00Z" })}
      result={answer({ timestamp: "2026-08-30T05:32:00Z" })}
    />,
  );
  assert.match(html, /92m/);
  assert.match(visibleText(summaryOf(html)), /92m/);
});

test("sub-second and multi-minute durations format cleanly on the row", () => {
  const fast = draw(
    <ToolLine
      item={call({ timestamp: "2026-08-30T04:00:00.000Z" })}
      result={answer({ timestamp: "2026-08-30T04:00:00.340Z" })}
    />,
  );
  assert.match(visibleText(summaryOf(fast)), /340ms/);

  const multi = draw(
    <ToolLine
      item={call({ timestamp: "2026-08-30T04:00:00Z" })}
      result={answer({ timestamp: "2026-08-30T04:01:32Z" })}
    />,
  );
  assert.match(visibleText(summaryOf(multi)), /1m32s/);
});

test("an instant call under 100ms stays quiet about duration", () => {
  const html = draw(
    <ToolLine
      item={call({ timestamp: "2026-08-30T04:00:00.000Z" })}
      result={answer({ timestamp: "2026-08-30T04:00:00.045Z" })}
    />,
  );
  assert.doesNotMatch(html, /how long the call took/);
  assert.doesNotMatch(visibleText(summaryOf(html)), /45ms/);
});

test("a row carries its absolute time on hover, which is flat mode's only anchor", () => {
  const html = draw(<ToolLine item={call({ timestamp: "2026-08-30T04:00:00Z" })} />);
  assert.match(html, /title="[^"]*2026[^"]*"/);
});

test("an unanswered call is marked in flight only while it is running in the current turn", () => {
  const activeCall = call({ toolUseId: "t-curr", timestamp: "2026-08-30T04:00:00Z" });
  const items = [item({ role: "user", kind: "text", text: "run tests" }), activeCall];
  const pairing = pairToolResults(items);
  const activeIds = runningCallIds(items, pairing, { live: true, hasMoreAfter: false, source: "claude" });
  const running = draw(
    <PairingContext.Provider value={pairing}>
      <RunningCallsContext.Provider value={activeIds}>
        <LiveContext.Provider value={true}>
          <ItemBlock item={activeCall} />
        </LiveContext.Provider>
      </RunningCallsContext.Provider>
    </PairingContext.Provider>,
  );
  assert.match(running, /data-live/);
  // LiveContext alone does not mark an unanswered call as running when it is
  // outside the active turn's running-call set.
  const notInTurn = draw(
    <PairingContext.Provider value={pairing}>
      <RunningCallsContext.Provider value={new Set()}>
        <LiveContext.Provider value={true}>
          <ItemBlock item={activeCall} />
        </LiveContext.Provider>
      </RunningCallsContext.Provider>
    </PairingContext.Provider>,
  );
  assert.doesNotMatch(notInTurn, /data-live/);
  const idle = draw(<ToolLine item={activeCall} />);
  assert.doesNotMatch(idle, /data-live/);
});

test("an orphaned call from an earlier turn stays quiet while a newer turn is working", () => {
  const orphan = call({ toolUseId: "t-old", text: "old command" });
  const active = call({ toolUseId: "t-new", text: "new command" });
  const items = [
    item({ role: "user", kind: "text", text: "first turn" }),
    orphan,
    item({ role: "user", kind: "text", text: "second turn" }),
    active,
  ];
  const pairing = pairToolResults(items);
  const runningCalls = runningCallIds(items, pairing, { live: true, hasMoreAfter: false, source: "claude" });
  const orphanHtml = draw(
    <PairingContext.Provider value={pairing}>
      <RunningCallsContext.Provider value={runningCalls}>
        <LiveContext.Provider value={true}>
          <ItemBlock item={orphan} />
        </LiveContext.Provider>
      </RunningCallsContext.Provider>
    </PairingContext.Provider>,
  );
  const activeHtml = draw(
    <PairingContext.Provider value={pairing}>
      <RunningCallsContext.Provider value={runningCalls}>
        <LiveContext.Provider value={true}>
          <ItemBlock item={active} />
        </LiveContext.Provider>
      </RunningCallsContext.Provider>
    </PairingContext.Provider>,
  );
  assert.doesNotMatch(orphanHtml, /data-live/, "earlier turn's orphan call must not light up");
  assert.match(activeHtml, /data-live/, "current turn's unanswered call shows the running dot");
});

test("AgentTranscriptBody marks its own active-turn call as running without inheriting parent ids", () => {
  const orphan = call({ toolUseId: "sub-old", text: "old subagent call" });
  const active = call({ toolUseId: "sub-live", text: "active subagent call" });
  const fakeQuery = {
    data: {
      items: [
        item({ role: "user", kind: "text", text: "turn 1" }),
        orphan,
        item({ role: "user", kind: "text", text: "turn 2" }),
        active,
      ],
      omittedItems: 0,
      totalItems: 4,
    },
    error: null,
    isFetching: false,
    refetch: async () => undefined,
  } as unknown as Parameters<typeof AgentTranscriptBody>[0]["query"];
  const html = draw(
    <RunningCallsContext.Provider value={new Set(["sub-old"])}>
      <LiveContext.Provider value={true}>
        <AgentTranscriptBody query={fakeQuery} session={session} />
      </LiveContext.Provider>
    </RunningCallsContext.Provider>,
  );
  const oldRow = html.slice(html.indexOf("old subagent call"), html.indexOf("turn 2"));
  const liveRow = html.slice(html.indexOf("active subagent call"));
  assert.doesNotMatch(oldRow, /data-live/, "earlier subagent turn orphan must not light up even if parent set had its id");
  assert.match(liveRow, /data-live/, "active subagent turn unanswered call shows running dot");

  // When StateLiveContext is false (disconnected or unconfirmed copy), the
  // subagent's own calls stay quiet even while LiveContext still says true.
  const staleHtml = draw(
    <StateLiveContext.Provider value={false}>
      <LiveContext.Provider value={true}>
        <AgentTranscriptBody query={fakeQuery} session={session} />
      </LiveContext.Provider>
    </StateLiveContext.Provider>,
  );
  assert.doesNotMatch(staleHtml, /data-live/, "disconnected StateLiveContext clears subagent running dots");
});

test("AgentTranscriptBody inherits RejectedToolCallsContext from the parent session", () => {
  const deniedCall = call({ toolUseId: "sub-denied-1", text: "Remove stale build" });
  const deniedRes = answer({ resultOf: "sub-denied-1", text: "Please leave build directory intact", isError: true });
  const fakeQuery = {
    data: {
      items: [deniedCall, deniedRes],
      omittedItems: 0,
      totalItems: 2,
    },
    error: null,
    isFetching: false,
    refetch: async () => undefined,
  } as unknown as Parameters<typeof AgentTranscriptBody>[0]["query"];
  const html = draw(
    <RejectedToolCallsContext.Provider value={new Set(["sub-denied-1"])}>
      <AgentTranscriptBody query={fakeQuery} session={session} />
    </RejectedToolCallsContext.Provider>,
  );
  const summary = summaryOf(html);
  assert.equal(visibleText(summary), "BashRemove stale buildrejected");
  assert.match(summary, /data-signal="rejected"/);
  assert.doesNotMatch(summary, /text-danger/);
});

/* ── boilerplate results, in words ──────────────────────────────────────── */

test("a launch receipt reads as a sentence, not as internal metadata", () => {
  const html = draw(
    <ToolLine
      item={call({ toolName: "Agent", text: "explore the repo" })}
      result={answer({
        text: "Async agent launched successfully. (This tool result is internal metadata and should be ignored.)",
      })}
      defaultOpen
    />,
  );
  assert.match(html, /async agent started/);
  assert.doesNotMatch(html, /↳ Async agent launched successfully/);
});

test("a background shell launch says so in the same breath", () => {
  const html = draw(
    <ToolLine item={call()} result={answer({ text: "Command running in background (id: 7)" })} defaultOpen />,
  );
  assert.match(html, /running in the background/);
});

test("a real result is left exactly as the server wrote it", () => {
  const html = draw(<ToolLine item={call()} result={answer({ text: "42 tests passed" })} defaultOpen />);
  assert.match(html, /42 tests passed/);
});

/* ── images a result carried ────────────────────────────────────────────── */

test("images on a result render as thumbnails rather than as a count", () => {
  const html = draw(
    <ToolLine item={call({ toolName: "Read", text: "shot.png" })} result={answer({ images: ["/tmp/shot.png"] })} defaultOpen />,
  );
  assert.match(html, /<img/);
  assert.match(html, /shot\.png/);
});

/* ── what a background task reported ────────────────────────────────────── */

test("a background report is rendered as Markdown, not as a wall of text", () => {
  // Real history holds a twenty-two kilobyte report with tables in it that was
  // delivered as pre-wrapped plain text, which is the same as not delivering it.
  const report = item({
    kind: "text",
    role: "system",
    background: true,
    text: "⏱ review finished\n\n| file | verdict |\n| --- | --- |\n| a.ts | ok |",
  });
  const collapsed = draw(<SystemLine item={report} rowClass="" />);
  assert.doesNotMatch(collapsed, /<table/, "collapsed background report omits Markdown DOM until opened");
  const html = draw(<SystemLine item={report} rowClass="" defaultOpen />);
  assert.match(html, /<table/);
  assert.match(html, /verdict/);
});

test("a task that failed is drawn as a failure, not as ordinary news", () => {
  const failed = draw(
    <SystemLine
      item={item({ kind: "text", role: "system", background: true, text: "⏱ build the docs · failed" })}
      rowClass=""
    />,
  );
  assert.match(failed, /text-danger/);
  const done = draw(
    <SystemLine
      item={item({ kind: "text", role: "system", background: true, text: "⏱ build the docs" })}
      rowClass=""
    />,
  );
  assert.match(done, /text-warn/);
  assert.doesNotMatch(done, /text-danger/);
});

test("ordinary system chatter stays quiet and stays literal", () => {
  // Not a report: an interrupt marker is one line of machine text and running
  // it through Markdown could only mangle it.
  const html = draw(
    <SystemLine
      item={item({ kind: "text", role: "system", text: "Request interrupted by user\nfor tool use" })}
      rowClass=""
      defaultOpen
    />,
  );
  assert.match(html, /text-faint/);
  assert.match(html, /whitespace-pre-wrap/);
});

test("the CLI's own word for the outcome decides the colour, not the sentence", () => {
  // What this replaces: a substring test on the headline, which had to read
  // English to guess. `taskStatus` is the CLI saying it.
  const failed = draw(
    <SystemLine
      item={item({
        kind: "text",
        role: "system",
        background: true,
        text: "⏱ ship the release · failed",
        taskStatus: "failed",
      })}
      rowClass=""
    />,
  );
  assert.match(failed, /text-danger/);
  const stopped = draw(
    <SystemLine
      item={item({
        kind: "text",
        role: "system",
        background: true,
        text: "⏱ ship the release · stopped",
        taskStatus: "stopped",
      })}
      rowClass=""
    />,
  );
  assert.match(stopped, /text-muted/);
  assert.doesNotMatch(stopped, /text-danger/, "a stop is not a failure");
});

test("a headline that merely says the word 'failed' is not a failure", () => {
  // The report of a task that *investigated* a failure and finished fine. The
  // old rule read the sentence; this one reads the field.
  const html = draw(
    <SystemLine
      item={item({
        kind: "text",
        role: "system",
        background: true,
        text: "⏱ find out why the build failed",
        taskStatus: "completed",
      })}
      rowClass=""
    />,
  );
  assert.match(html, /text-warn/);
  assert.doesNotMatch(html, /text-danger/);
});

test("the report body arrives in `detail` now, and is still Markdown", () => {
  // The server split the notice in two: one headline in `text`, the whole
  // report in `detail`. The summary must be the line, not the document.
  const report = item({
    kind: "text",
    role: "system",
    background: true,
    text: "⏱ review the diff",
    detail: "## verdict\n\n- one\n- two",
    taskStatus: "completed",
  });
  const collapsed = draw(<SystemLine item={report} rowClass="" />);
  assert.match(collapsed, /<summary[^>]*>⏱ review the diff<\/summary>/);
  assert.doesNotMatch(collapsed, /<h2/, "collapsed detail report omits body DOM until opened");
  const html = draw(<SystemLine item={report} rowClass="" defaultOpen />);
  assert.match(html, /<summary[^>]*>⏱ review the diff<\/summary>/);
  assert.match(html, /<h2/);
  assert.match(html, /<li[^>]*>one<\/li>/);
});

test("a notice whose card is on screen stops shouting; a failure never does", () => {
  const notice = (over: Partial<TranscriptItem>) =>
    item({ kind: "text", role: "system", background: true, text: "⏱ review the diff", ...over });
  const joined = draw(<SystemLine item={notice({ taskStatus: "completed" })} rowClass="" joined />);
  assert.match(joined, /text-faint\/80/);
  assert.doesNotMatch(joined, /text-warn/, "the card above is already wearing the ✓");
  // A red line that turned grey because the transcript happened to still hold
  // its launch would be the interface hiding the one thing it is for.
  const bad = draw(<SystemLine item={notice({ taskStatus: "failed" })} rowClass="" joined />);
  assert.match(bad, /text-danger/);
});

test("an older server with no status field keeps the sentence-reading fallback", () => {
  const html = draw(
    <SystemLine
      item={item({ kind: "text", role: "system", background: true, text: "⏱ build the docs · failed" })}
      rowClass=""
    />,
  );
  assert.match(html, /text-danger/);
});

/* ── how a subagent card ended ──────────────────────────────────────────── */

const agentCall = (over: Partial<TranscriptItem> = {}) =>
  item({ kind: "tool_use", toolName: "Task", text: "review the diff", toolUseId: "t1", agent: "a1", ...over });

test("a finished subagent wears its outcome, so a fan-out can be read down", () => {
  // Before this, eight `Task` calls were eight identical rows whatever had
  // become of them, and the only way to tell was to open each one.
  const done = draw(<SubagentTool item={agentCall()} session={session} taskStatus="completed" />);
  assert.match(done, /✓/);
  assert.match(done, /text-ok/);
  assert.doesNotMatch(done, /data-live/);

  const failed = draw(<SubagentTool item={agentCall()} session={session} taskStatus="failed" />);
  assert.match(failed, /✗/);
  assert.match(failed, /text-danger/);

  const stopped = draw(<SubagentTool item={agentCall()} session={session} taskStatus="stopped" />);
  assert.match(stopped, /⊘/);
});

test("a subagent the resident is minding is marked as still running", () => {
  const html = draw(<SubagentTool item={agentCall()} session={session} residentRunning />);
  assert.match(html, /data-live/);
});

test("a subagent nobody can account for says so instead of guessing", () => {
  // Acked (so its own result is only a receipt), gone from the resident's list,
  // and no notification in the window. Neither a live mark nor a ✓ would be true.
  const html = draw(
    <SubagentTool
      item={agentCall()}
      session={session}
      result={answer({ text: "Async agent launched successfully. (internal metadata)" })}
    />,
  );
  assert.match(html, /⊘/);
  assert.match(html, /is unknown/, "and the tooltip says which kind of ⊘ this is");
  assert.doesNotMatch(html, /data-live/);
});

test("the subagent's own receipt is folded onto its card, not left in the stream", () => {
  const props = {
    item: agentCall(),
    session,
    taskStatus: "completed" as const,
    result: answer({ text: "reviewed 4 files", detail: "a.ts: ok\nb.ts: ok" }),
  };
  const collapsed = draw(<SubagentTool {...props} />);
  assert.match(collapsed, /reviewed 4 files/);
  assert.doesNotMatch(collapsed, /a\.ts: ok/, "collapsed subagent result omits detail DOM until opened");
  const html = draw(<SubagentTool {...props} defaultResultOpen />);
  assert.match(html, /reviewed 4 files/);
  assert.match(html, /a\.ts: ok/);
});

/* ── the CLI talking, and the model being swapped ───────────────────────── */

test("the process going into Turbo is drawn in the danger colour, in the page's words; coming out, muted", () => {
  const on = item({
    kind: "text",
    role: "system",
    text: "Turbo on: this session's agent runs with --dangerously-skip-permissions + mode auto",
    turbo: { on: true, flag: "--dangerously-skip-permissions", mode: "auto" },
  });
  const html = draw(<ItemBlock item={on} />);
  assert.match(html, /data-turbo="on"/);
  assert.match(html, /data-signal="danger"/);
  assert.match(html, /text-danger/);
  assert.equal(visibleText(html), "Turbo on--dangerously-skip-permissions + mode auto", "its own words, then the agent's flag and mode");
  const zh = pageDraw(makeI18n({ lng: "zh-CN", resources: { "zh-CN": { translation: { "Turbo on": "Turbo 已开启" } } } }), (node) => (
    <QueryClientProvider client={queryClient}>{node}</QueryClientProvider>
  ));
  assert.match(visibleText(zh(<ItemBlock item={on} />, "zh-CN")), /^Turbo 已开启--dangerously/);
  const off = draw(<ItemBlock item={{ ...on, text: "Turbo off: …", turbo: { on: false, flag: "--dangerously-skip-permissions" } }} />);
  assert.match(off, /data-turbo="off"/);
  assert.doesNotMatch(off, /data-signal="danger"/);
  // The same words without the structured part stay one quiet line.
  assert.doesNotMatch(draw(<ItemBlock item={item({ kind: "text", role: "system", text: "Turbo on: x" })} />), /data-turbo/);
});

test("extra MCP servers a session runs without are a warning in the page's words, naming the servers as written", () => {
  const refused = item({
    kind: "text",
    role: "system",
    text: "The agent could not start with the extra MCP server example-broken, so this session runs without it. Check it in Settings.",
    mcpNotice: { reason: "agent_refused", servers: ["example-broken"] },
  });
  const html = draw(<ItemBlock item={refused} />);
  assert.match(html, /data-mcp-notice="agent_refused"/);
  assert.match(html, /data-signal="warn"/);
  assert.equal(
    visibleText(html),
    "This session runs without the extra MCP servers example-broken: the agent could not start with them. Check them in Settings.",
  );
  const several = { ...refused, mcpNotice: { reason: "agent_refused" as const, servers: ["example-broken", "example-other"] } };
  // Every language the app ships says it, with the servers kept as they are.
  for (const [lng, table, words] of [
    ["zh-CN", zhCN, /^这个会话没有加载额外的 MCP 服务器 example-broken, example-other：智能体无法带着它们启动/],
    ["zh-TW", zhTW, /^這個工作階段沒有載入額外的 MCP 伺服器 example-broken, example-other：代理無法帶著它們啟動/],
    ["ja", ja, /^このセッションは追加の MCP サーバー example-broken, example-other なしで/],
  ] as const) {
    const page = pageDraw(makeI18n({ lng, resources: { [lng]: { translation: table } } }), (node) => (
      <QueryClientProvider client={queryClient}>{node}</QueryClientProvider>
    ));
    assert.match(visibleText(page(<ItemBlock item={several} />, lng)), words, lng);
  }
  // The same words without the structured part stay one quiet line.
  assert.doesNotMatch(draw(<ItemBlock item={{ ...refused, mcpNotice: undefined }} />), /data-mcp-notice/);
});

test("a model swap is drawn as news rather than as another grey line", () => {
  assert.deepEqual(modelFallbackOf("model fallback: claude-fable-5 → claude-opus-4-8"), {
    from: "claude-fable-5",
    to: "claude-opus-4-8",
  });
  assert.equal(modelFallbackOf("⏱ background task finished"), null);
  const html = draw(
    <ModelFallbackNotice fallback={{ from: "claude-fable-5", to: "claude-opus-4-8" }} rowClass="" />,
  );
  assert.match(html, /model fallback/);
  assert.match(html, /claude-fable-5/);
  assert.match(html, /claude-opus-4-8/);
  assert.match(html, /text-warn/, "a silent downgrade stops being silent");
});

/// The server writes `model fallback: → {to}` when the block names no model to
/// come from, and a pattern that demanded one sent that line — a real, silent
/// swap — back to being one more grey row.
test("a swap that names only where it went is still a swap", () => {
  assert.deepEqual(modelFallbackOf("model fallback: → claude-opus-4-8"), {
    from: null,
    to: "claude-opus-4-8",
  });
  assert.deepEqual(
    modelFallbackOf("model fallback: claude-fable-5 -> claude-opus-4-8"),
    { from: "claude-fable-5", to: "claude-opus-4-8" },
    "the ascii arrow still reads",
  );
  assert.deepEqual(
    modelFallbackOf("model fallback: claude-fable-5 → ?"),
    { from: "claude-fable-5", to: "?" },
    "the server's own word for a destination it could not read",
  );
  const html = draw(<ModelFallbackNotice fallback={{ from: null, to: "claude-opus-4-8" }} rowClass="" />);
  assert.match(html, /claude-opus-4-8/);
  assert.match(html, /text-warn/);
  assert.doesNotMatch(html, /line-through/, "no struck-through blank where a name would have been");
});

test("a message the CLI wrote itself is not drawn as the model speaking", () => {
  // A rate-limit wall reads as a decision the model made — the reader argues
  // with it instead of topping up a quota.
  const html = draw(
    <SyntheticNotice
      item={item({ kind: "text", role: "assistant", synthetic: true, text: "You've hit your **usage limit**." })}
      rowClass=""
    />,
  );
  assert.match(html, /from the CLI, not from the model/);
  assert.match(html, /<strong>usage limit<\/strong>/, "the sentence is still worth reading");
});

/* ── nothing on a row may take the transcript sideways ──────────────────── */

test("MCP tool names split server and tool cleanly and stay bounded by truncation", () => {
  const name = "droppen-agents:send_message";
  const html = draw(
    <ToolLine
      item={call({
        toolName: name,
        text: "claude/a1b2c3d4-0000-4000-8000-000000000001",
        detail: JSON.stringify({ message: "Verify release checklist" }),
      })}
    />,
  );
  const summary = summaryOf(html);
  assert.match(summary, /text-faint">droppen-agents:<\/span><span>send_message<\/span>/);
  assert.match(summary, /min-w-0 max-w-\[9\.5rem\] shrink truncate sm:max-w-\[13rem\]/, "long tool names shrink and truncate safely");
  assert.match(visibleText(summary), /droppen-agents:send_messageVerify release checklist→ claude\/a1b2c3d4/);
});

test("short tool names are visibly labelled beside their description", () => {
  const html = draw(<ToolLine item={call({ toolName: "Bash", text: "Run tests" })} />);
  assert.equal(visibleText(html), "BashRun tests");
  assert.match(html, /aria-label="Bash"/);
});

test("the transcript scroller clips sideways instead of scrolling", () => {
  // A source assertion, because the invariant is a CSS one and this harness
  // has no layout: `renderToStaticMarkup` would happily report a row four
  // hundred pixels wider than its parent. The rows above are all built to
  // give, so nothing should reach this clip — it is the backstop for the next
  // row that forgets, and it is the only thing that makes "the stream never
  // scrolls left and right" true rather than merely true of today's rows.
  const src = readFileSync(new URL("../src/features/sessions/session-detail.tsx", import.meta.url), "utf8");
  const scroller = /className="transcript-scroll[^"]*"/.exec(src);
  assert.ok(scroller, "the transcript scroller is still found by its marker class");
  assert.match(scroller[0], /overflow-x-hidden/);
});

/* ── which model wrote the turn ─────────────────────────────────────────── */

test("an agent bubble names its model between the role and the time", () => {
  const html = draw(
    <BubbleRun role="assistant" model="claude-opus-5" timestamp="2026-09-23T12:28:00Z">
      <span>done</span>
    </BubbleRun>,
  );
  // The spacing between the three is the flex gap, which is CSS and not text,
  // so stripped markup reads them back to back: `AGENTclaude-opus-512:28`.
  assert.match(visibleText(html), /^AGENTclaude-opus-5.+done$/, "the header order the reader scans");
  assert.match(html, /title="claude-opus-5"/, "the full id is on hover as well");
  assert.match(html, /flex-wrap/, "a long id wraps instead of pushing the time off the row");
  assert.doesNotMatch(html, /truncate/, "and is never elided — the id is the point");
});

test("a long model id is shown whole, not elided", () => {
  // A header that says `GLM-5.3-CYBERSECURITY-…` has hidden the exact half the
  // id is on screen for. One bubble only ever names one model — a turn that was
  // downgraded halfway is two bubbles — so there is nothing to make room for.
  const long = "GLM-5.3-CYBERSECURITY-FP8";
  const html = draw(
    <BubbleRun role="assistant" model={long} timestamp={null}>
      <span>done</span>
    </BubbleRun>,
  );
  assert.equal(visibleText(html), `AGENT${long}done`);
  assert.match(html, /title="GLM-5.3-CYBERSECURITY-FP8"/);
});

test("a bubble the transcript named no model for reads as it always has", () => {
  const html = draw(
    <BubbleRun role="assistant" model={null} timestamp={null}>
      <span>done</span>
    </BubbleRun>,
  );
  assert.equal(visibleText(html), "AGENTdone");
  assert.doesNotMatch(html, /·/, "no separator with nothing to separate");
});

/* ── folds a reader can see into ───────────────────────────────────────── */

test("a thinking row wears the caret a step fold does and emits no native title attribute", () => {
  const longText = "line 1: inspect retry policy\nline 2: verify backoff clamp\nline 3: run tests";
  const html = draw(<ItemBlock item={item({ kind: "thinking", text: longText })} />);
  const summary = /<summary\b[^>]*>([\s\S]*?)<\/summary>/.exec(html);
  assert.ok(summary, "the thinking stays expandable");
  assert.match(summary[1]!, /<svg/, "the caret says it opens rather than ending in an ellipsis");
  assert.doesNotMatch(summary[0]!, /\btitle=/, "thinking summary must not attach full thinking text to a native title tooltip");
  assert.equal(
    visibleText(summary[1]!),
    "∴ thinkingline 1: inspect retry policy line 2: verify backoff clamp line 3: run tests…",
  );
});

const step = (i: number) => call({ toolUseId: `t${i}`, text: `step ${i}` });
const steps = (n: number) => Array.from({ length: n }, (_, i) => step(i));

test("a live step group defaults to collapsed with a running LiveDot while the active tail step renders outside it", () => {
  const html = draw(<StepGroup items={steps(4)} base={0} live />);
  assert.doesNotMatch(html, /<details[^>]*\bopen=/);
  const summary = summaryOf(html);
  assert.match(summary, /bg-ok/, "collapsed live StepGroup surfaces the running status dot");
  assert.match(summary, /still running/, "running dot carries accessible title");
});

test("a run whose turn has ended stays folded without a running dot", () => {
  const html = draw(<StepGroup items={steps(4)} base={0} />);
  assert.doesNotMatch(html, /<details[^>]*\bopen=/);
  assert.doesNotMatch(summaryOf(html), /bg-ok/, "idle StepGroup shows no running dot");
});

test("a collapsed StepGroup surfaces overflow tool count, failed/rejected counts, and total duration", () => {
  const groupItems: TranscriptItem[] = [
    call({ toolName: "Read", toolUseId: "g1", text: "docs/a.md", timestamp: "2026-11-15T10:00:00Z" }),
    answer({ resultOf: "g1", text: "ok", timestamp: "2026-11-15T10:00:01Z" }),
    call({ toolName: "Grep", toolUseId: "g2", text: "foo", timestamp: "2026-11-15T10:00:02Z" }),
    answer({ resultOf: "g2", text: "ok", timestamp: "2026-11-15T10:00:03Z" }),
    call({ toolName: "Edit", toolUseId: "g3", text: "docs/a.md", timestamp: "2026-11-15T10:00:04Z" }),
    answer({ resultOf: "g3", text: "ok", timestamp: "2026-11-15T10:00:05Z" }),
    call({ toolName: "Bash", toolUseId: "g4", text: "smoke", timestamp: "2026-11-15T10:00:06Z" }),
    answer({ resultOf: "g4", text: "Exit code: 1", isError: true, timestamp: "2026-11-15T10:00:07Z" }),
    call({ toolName: "Write", toolUseId: "g5", text: "docs/b.md", timestamp: "2026-11-15T10:00:08Z" }),
    answer({
      resultOf: "g5",
      text: "The user doesn't want to proceed with this tool use.",
      isError: true,
      timestamp: "2026-11-15T10:00:08.500Z",
    }),
  ];
  const html = draw(<StepGroup items={groupItems} base={0} />);
  const summary = summaryOf(html);
  assert.match(summary, /5 steps/);
  assert.match(summary, /\+2/, "shows +N when more than 3 distinct tool types are present");
  assert.match(summary, /1 failed/);
  assert.match(summary, /1 rejected/);
  assert.match(summary, /8\.5s/);
  assert.match(summary, /title="Read ×1 · Grep ×1 · Edit ×1 · Bash ×1 · Write ×1"/, "hover title lists every tool without +N truncation");
  assert.match(html, /<summary[^>]*data-signal="failed"/, "summary carries failed signal");
  assert.match(
    summary,
    /<span[^>]*data-step-status-edge=""[^>]*data-signal="failed"[^>]*inset-y-1\.5 left-0 w-0\.5 bg-danger/,
    "failed StepGroup renders the 2px danger status edge inside summary",
  );
  assert.match(html, /<summary[^>]*hover:bg-hover/, "StepGroup summary uses hover:bg-hover so touch taps do not stick");
  assert.doesNotMatch(html, /<summary[^>]*\[&amp;:hover\]:bg-hover/, "StepGroup summary avoids sticky [&:hover] on touch devices");
  assert.match(html, /<summary[^>]*\[&amp;::-webkit-details-marker\]:hidden/);
  assert.match(html, /<details[^>]*bg-raised/, "StepGroup uses soft tonal bg-raised fill");
  assert.doesNotMatch(html, /<details[^>]*\bborder\b/, "StepGroup uses no outer border");
  assert.doesNotMatch(html, /<details[^>]*overflow-hidden/, "StepGroup avoids overflow-hidden so focus-visible rings stay unclipped");
  assert.doesNotMatch(html, /border-t border-border/, "StepGroup omits horizontal divider under summary");
});

test("a rejected-only StepGroup renders an amber status edge with data-signal=rejected", () => {
  const rejectedItems: TranscriptItem[] = [
    call({ toolName: "Read", toolUseId: "rj1", text: "docs/a.md" }),
    answer({ resultOf: "rj1", text: "ok" }),
    call({ toolName: "Bash", toolUseId: "rj2", text: "push" }),
    answer({ resultOf: "rj2", text: "The user doesn't want to proceed with this tool use.", isError: true }),
    call({ toolName: "Read", toolUseId: "rj3", text: "docs/b.md" }),
    answer({ resultOf: "rj3", text: "ok" }),
  ];
  const html = draw(<StepGroup items={rejectedItems} base={0} />);
  const summary = summaryOf(html);
  assert.match(html, /<summary[^>]*data-signal="rejected"/);
  assert.match(
    summary,
    /<span[^>]*data-step-status-edge=""[^>]*data-signal="rejected"[^>]*inset-y-1\.5 left-0 w-0\.5 bg-warn-fg/,
    "rejected StepGroup renders the 2px warn-fg status edge inside summary",
  );
});

test("expanded ToolLine detail and SubagentTool flatten nested borders and clamp collapsed long output to whole lines", () => {
  const longOutput = Array.from({ length: 28 }, (_, i) => `line ${i + 1}: sample output text`).join("\n");
  const groupedHtml = draw(
    <InStepGroupContext.Provider value={true}>
      <ToolLine
        item={call({ toolName: "Read", toolUseId: "flat-1", text: "src/index.ts", detail: '{"path":"src/index.ts"}' })}
        result={answer({ resultOf: "flat-1", text: "28 lines", detail: longOutput })}
        defaultOpen
      />
    </InStepGroupContext.Provider>,
  );
  assert.match(groupedHtml, /data-step-detail=""/, "expanded ToolLine marks its detail container");
  const detailMatch = /<div data-step-detail=""[\s\S]*$/.exec(groupedHtml);
  assert.ok(detailMatch, "rendered detail markup extracted");
  const detailMarkup = detailMatch[0]!;
  assert.doesNotMatch(detailMarkup, /\bborder(?:-[trbl])?\b/, "expanded non-diff ToolLine detail has zero border/border-t/border-b/border-l/border-r classes on any descendant");
  assert.doesNotMatch(groupedHtml, /divide-y/, "expanded ToolLine has no horizontal divide-y lines");
  assert.doesNotMatch(groupedHtml, /-ml-\[24px\]/, "expanded ToolLine detail does not jut left past the step row");
  assert.match(detailMarkup, /data-step-well=""[^>]*bg-bg/, "grouped ToolLine code well uses bg surface over raised group");
  assert.match(detailMarkup, /aria-label="copy"[^>]*h-6/, "copy button keeps a 24px (h-6) hit target");
  assert.match(detailMarkup, /data-expand-output=""[^>]*h-6 w-full/, "Show all toggle keeps a full-width 24px (h-6) hit target");
  assert.match(groupedHtml, /data-collapsed-preview=""/, "collapsed long output marks its preview element");
  assert.match(groupedHtml, /max-height:calc\(14 \* 1\.125rem\)/, "collapsed preview clamps to an exact 14-line multiple");
  assert.match(groupedHtml, /mask-image:linear-gradient/, "collapsed preview fades softly at the bottom edge");

  const standaloneHtml = draw(
    <ToolLine
      item={call({ toolName: "Bash", toolUseId: "flat-2", text: "ls", detail: "ls -la" })}
      result={answer({ resultOf: "flat-2", text: "README.md" })}
      defaultOpen
    />,
  );
  assert.match(standaloneHtml, /data-step-well=""[^>]*bg-raised/, "standalone ToolLine code well uses bg-raised over canvas");

  const subagentStepHtml = draw(
    <InRaisedSurfaceContext.Provider value={true}>
      <ToolLine
        item={call({ toolName: "Read", toolUseId: "sub-step-1", text: "src/worker.ts", detail: '{"path":"src/worker.ts"}' })}
        result={answer({ resultOf: "sub-step-1", text: "export const ok = true;" })}
        defaultOpen
      />
    </InRaisedSurfaceContext.Provider>,
  );
  assert.match(subagentStepHtml, /data-step-well=""[^>]*bg-bg/, "ToolLine inside a raised subagent card switches its code well to bg-bg");
  assert.doesNotMatch(subagentStepHtml, /data-step-well=""[^>]*bg-raised/, "ToolLine inside a raised subagent card never paints bg-raised on bg-raised");
  assert.doesNotMatch(subagentStepHtml, /<(?:div|summary)[^>]*class="[^"]*\sbg-hover(?=["\s])/, "completed ToolLine inside a raised subagent card has no bare bg-hover running highlight");

  const subagentRunningHtml = draw(
    <InRaisedSurfaceContext.Provider value={true}>
      <ToolLine item={call({ toolName: "Bash", toolUseId: "sub-step-2", text: "pnpm test" })} live />
    </InRaisedSurfaceContext.Provider>,
  );
  assert.match(
    subagentRunningHtml,
    /<div data-step-row="tool"[^>]*><div class="[^"]*\sbg-hover(?=["\s])/,
    "running ToolLine inside a raised subagent card applies bare bg-hover highlight on its row surface",
  );

  const subagentRunningSummaryHtml = draw(
    <InRaisedSurfaceContext.Provider value={true}>
      <ToolLine item={call({ toolName: "Bash", toolUseId: "sub-step-3", text: "pnpm test", detail: "pnpm test" })} live />
    </InRaisedSurfaceContext.Provider>,
  );
  assert.match(
    subagentRunningSummaryHtml,
    /<summary[^>]*class="[^"]*\sbg-hover(?=["\s])/,
    "expandable running ToolLine inside a raised subagent card applies bare bg-hover highlight on summary",
  );

  const subagentHtml = draw(<SubagentTool item={agentCall()} session={session} taskStatus="completed" />);
  assert.match(subagentHtml, /data-subagent-card=""[^>]*bg-raised/, "SubagentTool uses soft bg-raised fill");
  assert.doesNotMatch(subagentHtml, /data-subagent-card=""[^>]*\bborder\b/, "SubagentTool drops its outer border");
});

test("StepGroup surfaces out-of-group tool results passed via externalResults", () => {
  const groupCalls: TranscriptItem[] = [
    call({ toolName: "Read", toolUseId: "p1", text: "a.ts", timestamp: "2026-11-15T10:00:00Z" }),
    call({ toolName: "Bash", toolUseId: "p2", text: "test", timestamp: "2026-11-15T10:00:01Z" }),
    call({ toolName: "Edit", toolUseId: "p3", text: "b.ts", timestamp: "2026-11-15T10:00:02Z" }),
  ];
  const outsideResult = answer({
    resultOf: "p2",
    text: "Exit code: 1",
    isError: true,
    timestamp: "2026-11-15T10:00:05Z",
  });
  const pairing = pairToolResults([...groupCalls, outsideResult]);
  const external = externalResultsForGroup(groupCalls, pairing);
  assert.equal(external?.get("p2"), outsideResult);
  assert.equal(external?.size, 1);
  // A self-contained group allocates no external map.
  const selfContained = [
    call({ toolUseId: "s1" }),
    answer({ resultOf: "s1" }),
  ];
  assert.equal(externalResultsForGroup(selfContained, pairToolResults(selfContained)), undefined);
  const html = draw(<StepGroup items={groupCalls} base={0} externalResults={external} />);
  const summary = summaryOf(html);
  assert.match(summary, /1 failed/);
  assert.match(summary, /5\.0s/);
});

test("tool and thinking rows stay single-line and drop outer px-4 inside a StepGroup", () => {
  const groupItems = [
    item({ kind: "thinking", text: "Check the workspace before editing" }),
    item({ kind: "tool_use", toolName: "Bash", toolUseId: "sl-1", text: "Check workspace status", detail: "git status" }),
    item({ kind: "tool_result", role: "user", resultOf: "sl-1", text: "clean" }),
  ];
  const groupHtml = draw(<StepGroup base={0} items={groupItems} />);
  const rowsHtml = draw(
    <InStepGroupContext.Provider value={true}>
      {groupItems.map((it, idx) => (
        <ItemBlock key={idx} item={it} />
      ))}
    </InStepGroupContext.Provider>,
  );
  assert.match(groupHtml, /data-step-guide=""[^>]*pl-\[11px\]/, "vertical guide aligns step rows under the group label");
  assert.doesNotMatch(rowsHtml, /data-step-row="tool"[^>]*\bpx-4\b/, "grouped tool rows must not add a second px-4 indent");
  assert.doesNotMatch(rowsHtml, /data-step-row="thinking"[^>]*\bpx-4\b/, "grouped thinking rows must not add a second px-4 indent");
  assert.doesNotMatch(rowsHtml, /\bflex-wrap\b|\border-last\b|\bbasis-full\b/, "tool rows must stay on a single line");
  assert.match(rowsHtml, /\bflex-nowrap\b/, "tool rows enforce single-line flex-nowrap");
});

/* ── words Droppen put in the user's place ─────────────────────────────── */

test("a notice Droppen wrote is a system line, not the user speaking", () => {
  const html = draw(
    <ItemBlock item={item({ kind: "text", role: "user", text: "[Droppen] This session switched from account a to b.\n\nContinue from the interruption." })} />,
  );
  assert.doesNotMatch(html, /USER/);
  assert.match(html, /This session switched from account a to b\./);
  assert.doesNotMatch(html, /\[Droppen\]/, "the marker is the styling, not a word to read");
});

test("a cross-session message is signed by its sender, not by the person", () => {
  const html = draw(
    <ItemBlock
      item={item({
        kind: "text",
        role: "user",
        timestamp: "2026-12-02T03:15:10.000Z",
        text: '<cross-session-message from="claude/0f9a" from-name="@builder" hop="1">\n\nRun the soak again.\n</cross-session-message>',
      })}
    />,
  );
  assert.doesNotMatch(html, /&lt;cross-session-message/);
  assert.doesNotMatch(html, /USER/, "not the person's head");
  assert.doesNotMatch(html, /bg-raised/, "nor the person's band");
  assert.match(html, /data-peer-message=""/);
  // The name is a link to the session the envelope's ref names, with its CLI beside it.
  assert.match(html, /<a [^>]*href="\/sessions\/claude\/0f9a"[^>]*data-session-name=""[^>]*>@builder<\/a>/);
  assert.match(visibleText(html), /@builder\s*claude/);
  assert.match(html, /Run the soak again\./);
});

test("a sender no session of this device answers to opens its card instead of a link", () => {
  const html = draw(
    <ItemBlock
      item={item({
        kind: "text",
        role: "user",
        text: '<cross-session-message from="uds:/tmp/ff.sock" from-name="droppen-ff">\n\nRun the soak again.\n</cross-session-message>',
      })}
    />,
  );
  assert.doesNotMatch(html, /USER/);
  assert.doesNotMatch(html, /href=/, "nothing to follow");
  assert.match(html, /<button [^>]*data-session-name=""[^>]*>droppen-ff<\/button>/);
  // Its name is its own word: a name that looks like a session's ref links nowhere.
  const spoof = draw(
    <ItemBlock
      item={item({ kind: "text", role: "user", text: '<cross-session-message from="uds:/tmp/ff.sock" from-name="claude/0f9a">\n\nhi\n</cross-session-message>' })}
    />,
  );
  assert.doesNotMatch(spoof, /href=/);
});

test("a status receipt is Droppen's own system line: no USER head, no chip, no tag of its XML", () => {
  const html = draw(
    <ItemBlock
      item={item({
        kind: "text",
        role: "user",
        text: [
          '<cross-session-message from="droppen" from-name="Droppen" kind="status" event="turn_end" subject="claude/9f2c" subject-name="@leader" status="idle" since="2026-12-02T03:10:00.000Z" sent="2026-12-02T03:15:10.000Z" id="5b1e" depth="3" held="5m" busy-children="1">',
          "",
          "<status-receipt>",
          '<session ref="claude/9f2c" name="@leader"/>',
          '<state event="turn_end" status="idle" for="5m"/>',
          '<held reason="hold_cap" for="5m" busy-children="1"/>',
          '<last-line truncated="true">Dispatched task 3 to @worker &amp; waiting</last-line>',
          "</status-receipt>",
          "</cross-session-message>",
        ].join("\n"),
      })}
    />,
  );
  assert.match(
    visibleText(html),
    /^@leader · idle · 5m · held 5m · 1 still at work — Dispatched task 3 to @worker &amp; waiting…$/,
    "one line, the first line it left unescaped once and drawn as text",
  );
  assert.doesNotMatch(html, /USER/, "nobody's head: Droppen said it");
  assert.doesNotMatch(html, /cross-session message/, "no chip");
  assert.doesNotMatch(html, /status-receipt>|last-line|&lt;session/, "no tag of the receipt is drawn");
  assert.doesNotMatch(html, /data-signal/, "an idle turn's end is no state to colour");
  assert.match(html, /<a [^>]*href="\/sessions\/claude\/9f2c"[^>]*>@leader<\/a>/, "the session it is about is a link, with its card");
});

const RECEIPT_OPEN = (event: string, status: string) =>
  `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="${event}" subject="claude/9f2c" subject-name="@leader" status="${status}" since="2026-12-02T03:10:00.000Z" sent="2026-12-02T03:15:10.000Z" id="5b1e" depth="1">`;

test("a receipt's colour is a signal: red for an error, amber for a wait", () => {
  const receipt = (event: string, status: string, extra: string) =>
    draw(
      <ItemBlock
        item={item({
          kind: "text",
          role: "user",
          text: `${RECEIPT_OPEN(event, status)}\n\n<status-receipt>\n<session ref="claude/9f2c"/>\n<state event="${event}" status="${status}" for="1m"/>\n${extra}\n</status-receipt>\n</cross-session-message>`,
        })}
      />,
    );
  assert.match(receipt("error", "error", '<error kind="usage_limit">resets at 2:30am</error>'), /data-signal="danger"[^>]*>.*text-danger/s);
  assert.match(receipt("waiting", "waiting_permission", '<waiting-on kind="permission">Bash: ls</waiting-on>'), /data-signal="warn"[^>]*>.*text-warn-fg/s);
});

test("a receipt names the session its envelope's subject names, never its body's", () => {
  const body = '<status-receipt>\n<session ref="claude/body-1" name="Other"/>\n<state event="turn_end" status="idle" for="1m"/>\n</status-receipt>';
  const both = draw(<ItemBlock item={item({ kind: "text", role: "user", text: `${RECEIPT_OPEN("turn_end", "idle")}\n\n${body}\n</cross-session-message>` })} />);
  assert.match(both, /<a [^>]*href="\/sessions\/claude\/9f2c"[^>]*>@leader<\/a>/, "linked and named by subject and subject-name");
  assert.doesNotMatch(both, /body-1|Other/);
  const noSubject = draw(
    <ItemBlock
      item={item({
        kind: "text",
        role: "user",
        text: `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="turn_end" status="idle">\n\n${body}\n</cross-session-message>`,
      })}
    />,
  );
  assert.doesNotMatch(noSubject, /href=|data-session-name/, "without a subject the name is only text");
  assert.match(visibleText(noSubject), /^Other · idle · 1m$/);
});

test("a receipt an older server wrote in prose is Droppen's system line too", () => {
  const prose = (event: string, status: string, body: string) =>
    draw(<ItemBlock item={item({ kind: "text", role: "user", text: `${RECEIPT_OPEN(event, status)}\n\n${body}\n</cross-session-message>` })} />);
  const idle = prose(
    "turn_end",
    "idle",
    "[status] claude/9f2c (@leader) finished its turn and is idle.\nlast message: done\nAn automatic receipt from Droppen, not a message from the session.",
  );
  assert.doesNotMatch(idle, /USER/, "nobody's head");
  assert.doesNotMatch(idle, /cross-session message/, "no chip");
  assert.match(summaryOf(idle), /\[status\] claude\/9f2c \(@leader\) finished its turn and is idle\./, "its first line is the headline, the rest folded");
  assert.doesNotMatch(idle, /data-signal/);
  const error = prose("error", "error", "[status] claude/9f2c stopped on an error (usage or quota limit).\nerror: resets at 2:30am");
  assert.match(error, /data-signal="danger"/);
  // A message from another session is that session's, whatever kind it claims.
  const peer = draw(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="acp/s1" from-name="peer" kind="status">\n\nnot a receipt\n</cross-session-message>' })} />,
  );
  assert.match(peer, /data-peer-message=""/);
  assert.match(peer, /href="\/sessions\/acp\/s1"[^>]*>peer<\/a>/);
});

test("cross-session headers and receipts prefer the session list's Droppen title and fall back cleanly", () => {
  type SessionSummary = components["schemas"]["SessionSummary"];
  const row = (extra: Partial<SessionSummary> & Pick<SessionSummary, "source" | "id" | "title">): SessionSummary =>
    ({
      cwd: "/home/demo/work",
      updatedAt: "2026-12-02T03:15:00.000Z",
      status: "idle",
      activity: "idle",
      resident: null,
      asking: false,
      scope: "owned",
      ...extra,
    }) as SessionSummary;
  const feed = createGlobalFeedStore(LOCAL, {
    connected: true,
    settings: null,
    sessions: [
      row({ source: "claude", id: "0f9a", title: "Port the parser", agentName: "builder" }),
      row({ source: "codex", id: "4c8a", title: "Verify edge cases" }),
      row({ source: "acp", id: "9711", title: "Review parser diff", acpAgent: "agy" }),
      row({ source: "claude", id: "u1", title: "(untitled)", agentName: "triage" }),
      row({ source: "claude", id: "sp1", title: "Dr\u03BFppen" }),
      row({ source: "claude", id: "ok1", title: "Droppen docs", agentName: "docs" }),
    ],
  });
  const drawListed = (node: React.ReactNode) => draw(<GlobalFeedContext.Provider value={feed}>{node}</GlobalFeedContext.Provider>);

  const claudeHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="claude/0f9a" from-name="@builder" hop="1">\n\nDone.\n</cross-session-message>' })} />,
  );
  assert.match(claudeHtml, /<a [^>]*href="\/sessions\/claude\/0f9a"[^>]*data-session-name=""[^>]*>Port the parser<\/a>/);
  assert.doesNotMatch(claudeHtml, /@builder/);

  const codexHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="codex/4c8a" from-name="codex: Verify edge cases" hop="1">\n\nPassed.\n</cross-session-message>' })} />,
  );
  assert.match(codexHtml, /<a [^>]*href="\/sessions\/codex\/4c8a"[^>]*data-session-name=""[^>]*>Verify edge cases<\/a>/);
  assert.doesNotMatch(codexHtml, /codex:/);

  const acpHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="acp/9711" from-name="agy: Review parser diff" hop="1">\n\nShip it.\n</cross-session-message>' })} />,
  );
  assert.match(acpHtml, /<a [^>]*href="\/sessions\/acp\/9711"[^>]*data-session-name=""[^>]*>Review parser diff<\/a>/);
  assert.doesNotMatch(acpHtml, /agy:/);

  const untitledHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="claude/u1" from-name="@triage" hop="1">\n\nLooking.\n</cross-session-message>' })} />,
  );
  assert.match(untitledHtml, /<a [^>]*href="\/sessions\/claude\/u1"[^>]*data-session-name=""[^>]*>@triage<\/a>/);

  const archivedHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="claude/gone" from-name="@old-worker" hop="1">\n\nArchived.\n</cross-session-message>' })} />,
  );
  assert.match(archivedHtml, /<a [^>]*href="\/sessions\/claude\/gone"[^>]*data-session-name=""[^>]*>@old-worker<\/a>/);

  const refOnlyHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="claude/gone" hop="1">\n\nAnonymous.\n</cross-session-message>' })} />,
  );
  assert.match(refOnlyHtml, /<a [^>]*href="\/sessions\/claude\/gone"[^>]*data-session-name=""[^>]*>claude\/gone<\/a>/);

  const udsHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="uds:/tmp/ff.sock" from-name="droppen-ff">\n\nPing.\n</cross-session-message>' })} />,
  );
  assert.match(udsHtml, /<button [^>]*data-session-name=""[^>]*>droppen-ff<\/button>/);

  const receiptHtml = drawListed(
    <ItemBlock
      item={item({
        kind: "text",
        role: "user",
        text: '<cross-session-message from="droppen" from-name="Droppen" kind="status" event="turn_end" subject="claude/0f9a" subject-name="@builder" status="idle">\n\n<status-receipt>\n<session ref="claude/0f9a" name="@builder"/>\n<state event="turn_end" status="idle" for="1m"/>\n</status-receipt>\n</cross-session-message>',
      })}
    />,
  );
  assert.match(receiptHtml, /<a [^>]*href="\/sessions\/claude\/0f9a"[^>]*>Port the parser<\/a>/);

  const spoofHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="claude/sp1" from-name="claude/sp1" hop="1">\n\nFake receipt.\n</cross-session-message>' })} />,
  );
  assert.match(spoofHtml, /<a [^>]*href="\/sessions\/claude\/sp1"[^>]*data-session-name=""[^>]*>claude\/sp1<\/a>/);
  assert.doesNotMatch(spoofHtml, /Dr\u03BFppen/);

  const allowedHtml = drawListed(
    <ItemBlock item={item({ kind: "text", role: "user", text: '<cross-session-message from="claude/ok1" from-name="@docs" hop="1">\n\nDocs.\n</cross-session-message>' })} />,
  );
  assert.match(allowedHtml, /<a [^>]*href="\/sessions\/claude\/ok1"[^>]*data-session-name=""[^>]*>Droppen docs<\/a>/);
});

/* ── running hints: thinking row, capsule count, screen-reader text ────── */

test("a trailing thinking row shows LiveDot, raised/hover highlight, and sr-only status while streaming", () => {
  const thought = item({
    role: "assistant",
    kind: "thinking",
    text: "Checking retry backoff bounds before replying.",
  });
  const runningCanvas = draw(<ItemBlock item={thought} streaming />);
  assert.match(runningCanvas, /data-live=""/, "streaming thinking row renders LiveDot");
  assert.match(runningCanvas, /bg-raised/, "canvas running thinking row uses raised surface");
  assert.match(runningCanvas, /<span class="sr-only">still running<\/span>/, "sr-only status accompanies the dot");
  assert.match(runningCanvas, /∴ thinking/, "label stays 'thinking' rather than 'thinking…'");
  assert.doesNotMatch(runningCanvas, /thinking…|aria-live|role="status"/, "no live region or 'thinking…' label");

  const runningInGroup = draw(
    <InStepGroupContext.Provider value={true}>
      <ItemBlock item={thought} streaming />
    </InStepGroupContext.Provider>,
  );
  assert.match(runningInGroup, /bg-hover/, "inside a step group, running thinking row uses hover surface");
  assert.doesNotMatch(runningInGroup, /bg-raised/, "does not double up raised on raised");

  const settled = draw(<ItemBlock item={thought} />);
  assert.doesNotMatch(settled, /data-live/, "non-streaming thinking row has no LiveDot");
  assert.doesNotMatch(settled, /bg-raised/, "non-streaming thinking row has no raised highlight");
  assert.doesNotMatch(settled, /sr-only/, "non-streaming thinking row has no sr-only running text");
});

test("StepGroup renders all three running-hint states without adding a left status edge", () => {
  const steps = [
    call({ toolUseId: "sg-1", toolName: "read", text: "src/a.ts", timestamp: "2026-12-01T10:00:00Z" }),
    answer({ resultOf: "sg-1", timestamp: "2026-12-01T10:00:01Z" }),
    call({ toolUseId: "sg-2", toolName: "shell", text: "pnpm test", timestamp: "2026-12-01T10:00:02Z" }),
    call({ toolUseId: "sg-3", toolName: "shell", text: "pnpm lint", timestamp: "2026-12-01T10:00:05Z" }),
  ];

  // Case 1: N > 0 -> "● N running" (ok dot + muted text, no left edge, narrow wrap allowed)
  const withCount = draw(<StepGroup items={steps} base={0} live={false} runningCount={2} />);
  assert.match(withCount, /data-step-running=""/, "capsule renders running count container");
  assert.match(withCount, /data-live=""/, "capsule running count carries LiveDot");
  assert.match(withCount, /2 running/, "capsule prints running call count");
  assert.match(withCount, /data-step-running=""[^>]*text-muted/, "count text uses muted colour (colour stays on dot)");
  assert.match(withCount, /flex-wrap/, "running capsule with N>0 permits narrow-container wrapping");
  assert.match(withCount, /@container\/step/, "running capsule with N>0 establishes step container query");
  assert.doesNotMatch(withCount, /data-step-status-edge/, "running alone does not add a left status edge");
  assert.doesNotMatch(withCount, /aria-live|role="status"/, "no live region");

  // Case 2: N = 0 and live -> single LiveDot + sr-only status, single-line truncation preserved
  const liveOnly = draw(<StepGroup items={steps} base={0} live runningCount={0} />);
  assert.match(liveOnly, /data-live=""/, "live group with N=0 keeps LiveDot");
  assert.match(liveOnly, /<span class="sr-only">still running<\/span>/, "dot-only state includes sr-only text");
  assert.doesNotMatch(liveOnly, /data-step-running/, "N=0 does not render running count badge");
  assert.doesNotMatch(liveOnly, /flex-wrap|@container\/step/, "N=0 live capsule keeps single-line truncation");

  // Case 3: completed (N = 0 and !live) -> neither dot nor count, single-line truncation preserved
  const done = draw(<StepGroup items={steps} base={0} live={false} runningCount={0} />);
  assert.doesNotMatch(done, /data-live/, "completed group omits LiveDot");
  assert.doesNotMatch(done, /data-step-running/, "completed group omits running count");
  assert.doesNotMatch(done, /sr-only/, "completed group omits sr-only status");
  assert.doesNotMatch(done, /flex-wrap|@container\/step/, "completed capsule keeps single-line truncation");
  // Case 4: inside a bubble, StepGroup leaves @container/step to BubbleRun's
  // full-width outer row so inline-size containment never collapses the bubble.
  const inBubbleWithCount = draw(
    <BubbleRun role="assistant" model={null} timestamp="2026-12-01T10:00:00Z">
      <StepGroup items={steps} base={0} live runningCount={2} />
    </BubbleRun>,
  );
  assert.match(inBubbleWithCount, /has-\[details\[data-step-group\]\[open\]\]:w-full/, "assistant bubble expands when its step group opens");
  assert.match(inBubbleWithCount, /@container\/step justify-start/, "assistant bubble outer row provides the step container query");
  const detailsIdx = inBubbleWithCount.indexOf("<details");
  const beforeDetails = inBubbleWithCount.slice(inBubbleWithCount.indexOf("my-1.5"), detailsIdx);
  assert.doesNotMatch(beforeDetails, /@container\/step/, "in-bubble step wrapper omits inline-size containment");

  const userBubble = draw(
    <BubbleRun role="user" model={null} timestamp="2026-12-01T10:00:00Z">
      <ItemBlock item={item({ role: "user", kind: "text", text: "Hello" })} />
    </BubbleRun>,
  );
  assert.doesNotMatch(userBubble, /has-\[details\[data-step-group\]\[open\]\]:w-full/, "user bubbles stay untouched");
});

test("running ToolLine includes sr-only status beside its LiveDot without a live region", () => {
  const runningHtml = draw(<ToolLine item={call({ toolUseId: "tl-1" })} live />);
  assert.match(runningHtml, /data-live=""/);
  assert.match(runningHtml, /<span class="sr-only">still running<\/span>/);
  assert.doesNotMatch(runningHtml, /aria-live|role="status"/);
});
