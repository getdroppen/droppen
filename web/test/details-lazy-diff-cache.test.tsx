// Live-DOM regression tests for lazy `<details>` disclosure mounting, cached
// diff computation, CSS-only row hover, narrowed `LiveContext`, and search
// fold-open + highlight painting over lazy-mounted bodies.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
// jsdom has no layout geometry; stub Range rects just as `session-search-jump.test.tsx` does.
(window as unknown as { Range: { prototype: Record<string, unknown> } }).Range.prototype.getBoundingClientRect = () =>
  ({ top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, x: 0, y: 0 }) as DOMRect;

// Minimal CSS Custom Highlight API stub so we can verify search paints ranges
// over newly lazy-mounted `<details>` bodies.
class FakeHighlight {
  priority = 0;
  readonly ranges: Range[] = [];
  add(r: Range) {
    this.ranges.push(r);
  }
}
const highlightRegistry = new Map<string, FakeHighlight>();
(globalThis as unknown as { Highlight: typeof FakeHighlight }).Highlight = FakeHighlight;
(globalThis as unknown as { CSS: { highlights: Map<string, FakeHighlight> } }).CSS = {
  highlights: highlightRegistry,
};

// Stub fetch/Request for `useSessionSearch`'s query endpoint (returns synthetic matches).
class StubRequest {
  readonly url: string;
  readonly method: string;
  readonly headers: Headers;
  constructor(url: string, init: RequestInit = {}) {
    this.url = url;
    this.method = init.method ?? "GET";
    this.headers = new Headers(init.headers ?? {});
  }
}
let searchAnswer: (url: string) => unknown = () => ({ matches: [], total: 0, truncated: false });
globalThis.Request = StubRequest as unknown as typeof Request;
globalThis.fetch = (async (request: StubRequest) =>
  new Response(JSON.stringify(searchAnswer(request.url)), {
    status: 200,
    headers: { "content-type": "application/json" },
  })) as unknown as typeof fetch;

after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { Profiler, act, memo } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { cachedDiffFor } = await import("../src/lib/diff.js");
const { BackgroundTaskPanel } = await import("../src/features/sessions/background-panel.js");
const { SystemLine } = await import("../src/features/sessions/system-line.js");
const { ToolLine } = await import("../src/features/sessions/tool-line.js");
const { CommandChip, CompactDivider } = await import("../src/features/sessions/transcript-notices.js");
const {
  LiveContext,
  PairingContext,
  RunningCallsContext,
  useStableIdSet,
} = await import("../src/features/sessions/transcript-context.js");
const { pairToolResults, runningCallIds } = await import("../src/features/sessions/transcript-groups.js");
const { ItemBlock, StepGroup, SubagentTool } = await import("../src/features/sessions/transcript-rows.js");
const { useSessionSearch } = await import("../src/features/sessions/session-search-view.js");
const { transcriptItem: item } = await import("./session-fixtures.js");
const { makeI18n } = await import("./render.js");

type TranscriptItem = import("../src/features/sessions/session-feed-state.js").TranscriptItem;
type TranscriptWindow = import("../src/features/sessions/session-feed-state.js").TranscriptWindow;
type SessionSearch = import("../src/features/sessions/session-search-view.js").SessionSearch;

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
const session = { source: "claude" as const, id: "s-lazy-1" };

function wrap(node: React.ReactNode): React.ReactElement {
  return (
    <I18nextProvider i18n={i18n}>
      <QueryClientProvider client={queryClient}>{node}</QueryClientProvider>
    </I18nextProvider>
  );
}

/** Toggle a `<details>` element in jsdom the way a browser user click does. */
async function setDetailsOpen(details: HTMLDetailsElement, open: boolean) {
  await act(async () => {
    details.open = open;
    details.dispatchEvent(new window.Event("toggle"));
  });
}

function makeLargeEditDetail(lines = 80): string {
  const removed = Array.from({ length: lines }, (_, i) => `- const oldLine${i} = ${i};`);
  const added = Array.from({ length: lines }, (_, i) =>
    i % 10 === 0 ? `+ const updatedLine${i} = ${i + 1};` : `+ const oldLine${i} = ${i};`,
  );
  return [...removed, ...added].join("\n");
}

/* ── 1. Lazy mount & unmount across every transcript `<details>` ─────────── */

test("collapsed `<details>` bodies stay unmounted until opened and unmount when closed", async (t) => {
  const editCall = item({
    kind: "tool_use",
    toolName: "Edit",
    toolUseId: "e-1",
    text: "src/app.ts",
    detail: makeLargeEditDetail(40),
  });
  const editRes = item({
    role: "user",
    kind: "tool_result",
    resultOf: "e-1",
    text: "Updated src/app.ts",
  });
  const bashCall = item({
    kind: "tool_use",
    toolName: "Bash",
    toolUseId: "b-1",
    text: "Run checks",
    detail: "pnpm test",
  });
  const bashRes = item({
    role: "user",
    kind: "tool_result",
    resultOf: "b-1",
    text: "42 tests passed",
    detail: "full test runner log line",
  });
  const sysReport = item({
    role: "system",
    kind: "text",
    background: true,
    text: "⏱ nightly audit",
    detail: "| file | status |\n| --- | --- |\n| main.ts | pass |",
    taskStatus: "completed",
  });
  const thinking = item({
    kind: "thinking",
    text: "Short prefix followed by a much longer hidden analytical tail that should mount lazily on expand.",
  });
  const compact = item({ kind: "compact", text: "Conversation compacted", detail: "Compaction summary payload" });
  const command = item({ kind: "command", text: "/compact", detail: "Command expanded body payload" });
  const subagentCall = item({
    kind: "tool_use",
    toolName: "Task",
    toolUseId: "a-1",
    agent: "agent-1",
    text: "Audit changes",
  });
  const subagentRes = item({
    role: "user",
    kind: "tool_result",
    resultOf: "a-1",
    text: "Audit finished",
    detail: "Subagent detailed report body",
  });

  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(
      wrap(
        <div>
          <div data-case="edit">
            <ToolLine item={editCall} result={editRes} />
          </div>
          <div data-case="bash">
            <ToolLine item={bashCall} result={bashRes} />
          </div>
          <div data-case="system">
            <SystemLine item={sysReport} rowClass="" />
          </div>
          <div data-case="thinking">
            <ItemBlock item={thinking} />
          </div>
          <div data-case="compact">
            <CompactDivider item={compact} />
          </div>
          <div data-case="command">
            <CommandChip item={command} />
          </div>
          <div data-case="subagent">
            <SubagentTool item={subagentCall} session={session} taskStatus="completed" result={subagentRes} />
          </div>
          <div data-case="bg-panel">
            <BackgroundTaskPanel
              now={Date.parse("2026-12-01T00:01:00Z")}
              panel={{
                count: 1,
                subtasks: [
                  {
                    id: "t-bg",
                    kind: "agent",
                    text: "Check docs",
                    detail: "Full background prompt payload",
                    startedAt: "2026-12-01T00:00:00Z",
                  },
                ],
                injectionRunning: false,
              }}
            />
          </div>
        </div>,
      ),
    );
  });

  // Collapsed defaults: summaries visible, expanded bodies completely absent from DOM.
  const editBox = host.querySelector<HTMLElement>('[data-case="edit"]')!;
  assert.match(editBox.textContent ?? "", /\+4−4/, "Edit summary still surfaces cached diff stats while collapsed");
  assert.equal(editBox.querySelectorAll("pre, table, button").length, 0, "collapsed Edit mounts no diff/copy DOM");

  const bashBox = host.querySelector<HTMLElement>('[data-case="bash"]')!;
  assert.equal(bashBox.querySelector("pre"), null, "collapsed Bash mounts no <pre>");

  const sysBox = host.querySelector<HTMLElement>('[data-case="system"]')!;
  assert.equal(sysBox.querySelector("table"), null, "collapsed SystemLine mounts no Markdown table");

  const thinkBox = host.querySelector<HTMLElement>('[data-case="thinking"]')!;
  assert.equal(thinkBox.querySelector("details > div"), null, "collapsed ThinkingRow mounts no body div");

  const compactBox = host.querySelector<HTMLElement>('[data-case="compact"]')!;
  assert.doesNotMatch(compactBox.textContent ?? "", /Compaction summary payload/);

  const commandBox = host.querySelector<HTMLElement>('[data-case="command"]')!;
  assert.doesNotMatch(commandBox.textContent ?? "", /Command expanded body payload/);

  const subagentBox = host.querySelector<HTMLElement>('[data-case="subagent"]')!;
  assert.doesNotMatch(subagentBox.textContent ?? "", /Subagent detailed report body/);

  const bgBox = host.querySelector<HTMLElement>('[data-case="bg-panel"]')!;
  assert.equal(bgBox.querySelector("pre"), null, "collapsed BackgroundTaskPanel subtask mounts no prompt <pre>");

  // Open every fold and verify its body mounts cleanly.
  for (const details of host.querySelectorAll<HTMLDetailsElement>("details")) {
    await setDetailsOpen(details, true);
  }
  assert.match(editBox.textContent ?? "", /updatedLine0/, "expanded Edit mounts diff rows");
  assert.ok(editBox.querySelector('button[aria-label="copy"]'), "expanded Edit mounts Copy button");
  assert.match(bashBox.querySelector("pre")?.textContent ?? "", /pnpm test/, "expanded Bash mounts command <pre>");
  assert.match(bashBox.textContent ?? "", /full test runner log line/, "expanded Bash mounts output");
  assert.ok(sysBox.querySelector("table"), "expanded SystemLine mounts Markdown table");
  assert.match(thinkBox.querySelector("details > div")?.textContent ?? "", /hidden analytical tail/);
  assert.match(compactBox.textContent ?? "", /Compaction summary payload/);
  assert.match(commandBox.textContent ?? "", /Command expanded body payload/);
  assert.match(subagentBox.textContent ?? "", /Subagent detailed report body/);
  assert.match(bgBox.querySelector("pre")?.textContent ?? "", /Full background prompt payload/);

  // Collapse every fold again and verify bodies unmount.
  for (const details of host.querySelectorAll<HTMLDetailsElement>("details")) {
    await setDetailsOpen(details, false);
  }
  assert.equal(editBox.querySelectorAll("pre, button").length, 0);
  assert.equal(bashBox.querySelector("pre"), null);
  assert.equal(sysBox.querySelector("table"), null);
  assert.equal(thinkBox.querySelector("details > div"), null);
  assert.doesNotMatch(compactBox.textContent ?? "", /Compaction summary payload/);
  assert.doesNotMatch(commandBox.textContent ?? "", /Command expanded body payload/);
  assert.doesNotMatch(subagentBox.textContent ?? "", /Subagent detailed report body/);
  assert.equal(bgBox.querySelector("pre"), null);
});

/* ── 2. Copy button (including lazy diff text materialisation) ───────────── */

test("Copy buttons work after expanding Edit (lazy diffRowsAsText) and Bash cards", async (t) => {
  const copied: string[] = [];
  const origClipboard = Object.getOwnPropertyDescriptor(window.navigator, "clipboard");
  Object.defineProperty(window.navigator, "clipboard", {
    configurable: true,
    value: {
      writeText: async (text: string) => {
        copied.push(text);
      },
    },
  });
  t.after(() => {
    if (origClipboard) Object.defineProperty(window.navigator, "clipboard", origClipboard);
    else delete (window.navigator as unknown as { clipboard?: unknown }).clipboard;
  });

  // Edit with `detail: null` and `structuredPatch` forces the lazy `() => diffRowsAsText(rows)` path.
  const editCall = item({ kind: "tool_use", toolName: "Edit", toolUseId: "c-edit", text: "src/lib.ts", detail: null });
  const editRes = item({
    role: "user",
    kind: "tool_result",
    resultOf: "c-edit",
    text: "ok",
    structuredPatch: [
      { oldStart: 5, oldLines: 2, newStart: 5, newLines: 2, lines: [" keep", "-oldVal", "+newVal"] },
    ],
  });
  const bashCall = item({
    kind: "tool_use",
    toolName: "Bash",
    toolUseId: "c-bash",
    text: "Print version",
    detail: "node -v",
  });
  const bashRes = item({ role: "user", kind: "tool_result", resultOf: "c-bash", text: "v22.23.3" });

  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(
      wrap(
        <div>
          <div data-case="edit">
            <ToolLine item={editCall} result={editRes} />
          </div>
          <div data-case="bash">
            <ToolLine item={bashCall} result={bashRes} />
          </div>
        </div>,
      ),
    );
  });

  for (const d of host.querySelectorAll<HTMLDetailsElement>("details")) {
    await setDetailsOpen(d, true);
  }

  const editCopy = host.querySelector<HTMLButtonElement>('[data-case="edit"] button[aria-label="copy"]')!;
  assert.ok(editCopy, "expanded Edit exposes Copy button");
  await act(async () => {
    editCopy.click();
  });
  assert.equal(copied[0], "  keep\n- oldVal\n+ newVal", "Edit Copy lazily materialises structuredPatch diff text");

  const bashButtons = [...host.querySelectorAll<HTMLButtonElement>('[data-case="bash"] button[aria-label="copy"]')];
  assert.equal(bashButtons.length, 2, "expanded Bash exposes Copy buttons for input and output");
  await act(async () => {
    bashButtons[0]!.click();
    bashButtons[1]!.click();
  });
  assert.equal(copied[1], "node -v");
  assert.equal(copied[2], "v22.23.3");
});

/* ── 3. Hover produces zero React commits & uses pure CSS hover ──────────── */

test("hovering ToolLine and ThinkingRow triggers 0 React commits and uses CSS [&:hover]:bg-hover", async (t) => {
  const editCall = item({
    kind: "tool_use",
    toolName: "Edit",
    toolUseId: "h-1",
    text: "src/heavy.ts",
    detail: makeLargeEditDetail(120),
  });
  const thinking = item({ kind: "thinking", text: "Evaluating hover path without React state." });

  let commits = 0;
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(
      wrap(
        <Profiler
          id="hover-check"
          onRender={() => {
            commits++;
          }}
        >
          <ToolLine item={editCall} />
          <ItemBlock item={thinking} />
        </Profiler>,
      ),
    );
  });

  commits = 0;
  const summaries = [...host.querySelectorAll<HTMLElement>("summary")];
  assert.equal(summaries.length, 2);
  for (const summary of summaries) {
    assert.match(summary.className, /\[&:hover\]:bg-hover/);
    assert.equal(summary.hasAttribute("data-hovered"), false);
    await act(async () => {
      summary.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
      summary.dispatchEvent(new window.MouseEvent("mouseenter", { bubbles: false }));
      summary.dispatchEvent(new window.MouseEvent("mouseleave", { bubbles: false }));
      summary.dispatchEvent(new window.MouseEvent("mouseout", { bubbles: true }));
    });
    assert.equal(summary.hasAttribute("data-hovered"), false);
  }
  assert.equal(commits, 0, "hovering ToolLine and ThinkingRow causes 0 React commits");
});

/* ── 4. Diff cache reuse and structuredPatch invalidation ────────────────── */

test("ToolLine reuses cachedDiffFor on expand and updates when structuredPatch arrives", async (t) => {
  const editCall = item({
    kind: "tool_use",
    toolName: "Edit",
    toolUseId: "d-1",
    text: "src/diff.ts",
    detail: makeLargeEditDetail(30),
  });
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(wrap(<ToolLine item={editCall} />));
  });
  const cachedBeforeOpen = cachedDiffFor(editCall, undefined);
  assert.deepEqual(cachedBeforeOpen.stats, { adds: 3, dels: 3 });

  const details = host.querySelector<HTMLDetailsElement>("details")!;
  await setDetailsOpen(details, true);
  assert.equal(cachedDiffFor(editCall, undefined), cachedBeforeOpen, "opening reuses the cached diff object");
  assert.match(host.textContent ?? "", /updatedLine0/);

  // Deliver a result carrying structuredPatch with real file line numbers (starting at 77).
  const patchResult = item({
    role: "user",
    kind: "tool_result",
    resultOf: "d-1",
    text: "Updated src/diff.ts",
    structuredPatch: [
      { oldStart: 77, oldLines: 2, newStart: 77, newLines: 3, lines: [" ctx", "-before", "+after1", "+after2"] },
    ],
  });
  await act(async () => {
    root.render(wrap(<ToolLine item={editCall} result={patchResult} />));
  });
  assert.match(host.querySelector("summary")?.textContent ?? "", /\+2−1/, "summary stats refresh for structuredPatch");
  assert.match(host.textContent ?? "", /77/, "expanded diff renders line numbers from structuredPatch");
  assert.match(host.textContent ?? "", /after2/);
  assert.equal(details.open, true, "delivering structuredPatch keeps an open Edit card expanded");
});

/* ── 5. Narrowed LiveContext: 0 re-renders on completed rows; live rows update ─ */

test("LiveContext flips skip completed rows and toggle unanswered rows without unmounting open ToolLine", async (t) => {
  const prose = item({ role: "assistant", kind: "text", text: "Finished explanation." });
  const thinking = item({ kind: "thinking", text: "Finished thought." });
  const doneTool = item({ kind: "tool_use", toolName: "Bash", toolUseId: "done-1", text: "echo ok", detail: "echo ok" });
  const doneToolRes = item({ role: "user", kind: "tool_result", resultOf: "done-1", text: "ok" });
  const doneAgent = item({ kind: "tool_use", toolName: "Task", toolUseId: "done-a", agent: "ag-done", text: "Finished child" });
  const doneAgentRes = item({ role: "user", kind: "tool_result", resultOf: "done-a", text: "done" });
  const openTool = item({ kind: "tool_use", toolName: "Bash", toolUseId: "live-1", text: "running test", detail: "pnpm test" });
  const liveAgent = item({ kind: "tool_use", toolName: "Task", toolUseId: "live-a", agent: "ag-live", text: "Running child" });

  const allItems = [prose, thinking, doneTool, doneToolRes, doneAgent, doneAgentRes, openTool, liveAgent];
  const basePairing = pairToolResults(allItems);

  const renderCounts: Record<string, number> = {
    prose: 0,
    thinking: 0,
    doneTool: 0,
    doneAgent: 0,
    openTool: 0,
    liveAgent: 0,
  };
  const count = (id: string) => () => {
    renderCounts[id] = (renderCounts[id] ?? 0) + 1;
  };

  // Memoized container isolates the `LiveContext` update from parent re-renders,
  // matching `SessionDetailInner`'s memoized `rows` subtree.
  const StaticRows = memo(function StaticRows() {
    return (
      <div>
        <Profiler id="prose" onRender={count("prose")}>
          <div data-row="prose">
            <ItemBlock item={prose} subagentSession={session} />
          </div>
        </Profiler>
        <Profiler id="thinking" onRender={count("thinking")}>
          <div data-row="thinking">
            <ItemBlock item={thinking} subagentSession={session} />
          </div>
        </Profiler>
        <Profiler id="doneTool" onRender={count("doneTool")}>
          <div data-row="doneTool">
            <ItemBlock item={doneTool} subagentSession={session} />
          </div>
        </Profiler>
        <Profiler id="doneAgent" onRender={count("doneAgent")}>
          <div data-row="doneAgent">
            <ItemBlock item={doneAgent} subagentSession={session} />
          </div>
        </Profiler>
        <Profiler id="openTool" onRender={count("openTool")}>
          <div data-row="openTool">
            <ItemBlock item={openTool} subagentSession={session} />
          </div>
        </Profiler>
        <Profiler id="liveAgent" onRender={count("liveAgent")}>
          <div data-row="liveAgent">
            <ItemBlock item={liveAgent} subagentSession={session} />
          </div>
        </Profiler>
      </div>
    );
  });

  let setLive!: (next: boolean) => void;
  let setPairing!: (next: ReturnType<typeof pairToolResults>) => void;
  let bumpFrame!: () => void;

  function Harness() {
    const [live, _setLive] = React.useState(true);
    const [pairing, _setPairing] = React.useState(basePairing);
    const [, setTick] = React.useState(0);
    setLive = _setLive;
    setPairing = _setPairing;
    bumpFrame = () => setTick((n) => n + 1);
    const runningCalls = useStableIdSet(
      React.useMemo(
        () => runningCallIds(allItems, pairing, { live, hasMoreAfter: false, source: "claude" }),
        [pairing, live],
      ),
    );
    return wrap(
      <PairingContext.Provider value={pairing}>
        <RunningCallsContext.Provider value={runningCalls}>
          <LiveContext.Provider value={live}>
            <StaticRows />
          </LiveContext.Provider>
        </RunningCallsContext.Provider>
      </PairingContext.Provider>,
    );
  }

  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(<Harness />);
  });

  // Expand the in-flight ToolLine before flipping live & before its result arrives.
  const openToolDetails = host.querySelector<HTMLDetailsElement>('[data-row="openTool"] details')!;
  const doneToolDetails = host.querySelector<HTMLDetailsElement>('[data-row="doneTool"] details')!;
  const thinkingDetails = host.querySelector<HTMLDetailsElement>('[data-row="thinking"] details')!;
  const doneAgentCard = host.querySelector<HTMLElement>('[data-row="doneAgent"] [data-subagent-card]')!;
  await setDetailsOpen(openToolDetails, true);
  assert.equal(openToolDetails.open, true);
  assert.ok(host.querySelector('[data-row="openTool"] [data-live]'), "unanswered ToolLine shows live dot while live=true");
  assert.ok(host.querySelector('[data-row="liveAgent"] [data-live]'), "unanswered SubagentTool shows live dot while live=true");
  assert.equal(host.querySelector('[data-row="doneTool"] [data-live]'), null);
  assert.equal(host.querySelector('[data-row="doneAgent"] [data-live]'), null);

  // While a call is running, a state frame that leaves the running-call set
  // unchanged must trigger 0 renders across every row (`useStableIdSet` holds).
  for (const k of Object.keys(renderCounts)) renderCounts[k] = 0;
  await act(async () => bumpFrame());
  assert.equal(renderCounts.prose, 0, "unchanged running-call set triggers 0 renders on prose");
  assert.equal(renderCounts.thinking, 0, "unchanged running-call set triggers 0 renders on thinking");
  assert.equal(renderCounts.doneTool, 0, "unchanged running-call set triggers 0 renders on completed ToolLine");
  assert.equal(renderCounts.doneAgent, 0, "unchanged running-call set triggers 0 renders on completed SubagentTool");
  assert.equal(renderCounts.openTool, 0, "unchanged running-call set triggers 0 renders on active ToolLine");

  // Reset counters and flip live: true -> false -> true while `openTool` is in flight.
  for (const k of Object.keys(renderCounts)) renderCounts[k] = 0;

  await act(async () => setLive(false));
  assert.equal(host.querySelector('[data-row="openTool"] [data-live]'), null, "unanswered ToolLine clears live dot when idle");
  assert.equal(host.querySelector('[data-row="liveAgent"] [data-live]'), null, "unanswered SubagentTool clears live dot when idle");

  await act(async () => setLive(true));
  assert.ok(host.querySelector('[data-row="openTool"] [data-live]'), "unanswered ToolLine restores live dot when working again");
  assert.ok(host.querySelector('[data-row="liveAgent"] [data-live]'), "unanswered SubagentTool restores live dot when working again");

  // Each flip changes `RunningCallsContext` once (Set(["live-1"]) <-> NO_RUNNING_CALLS),
  // so `ItemBlock` runs its shallow boolean lookup exactly once per flip (2) while
  // `memo(ItemRow)` keeps every completed row's DOM nodes untouched.
  assert.equal(renderCounts.prose, 2, "prose ItemBlock runs exactly once per RunningCallsContext change");
  assert.equal(renderCounts.thinking, 2, "thinking ItemBlock runs exactly once per RunningCallsContext change");
  assert.equal(renderCounts.doneTool, 2, "doneTool ItemBlock runs exactly once per RunningCallsContext change");
  assert.equal(renderCounts.doneAgent, 2, "doneAgent ItemBlock runs exactly once per RunningCallsContext change");
  assert.equal(host.querySelector('[data-row="doneTool"] details'), doneToolDetails, "completed ToolLine DOM node is preserved");
  assert.equal(host.querySelector('[data-row="thinking"] details'), thinkingDetails, "ThinkingRow DOM node is preserved");
  assert.equal(host.querySelector('[data-row="doneAgent"] [data-subagent-card]'), doneAgentCard, "completed SubagentTool DOM node is preserved");
  assert.ok(renderCounts.openTool >= 2, "unanswered ToolLine updates on live flips");
  assert.ok(renderCounts.liveAgent >= 2, "unanswered SubagentTool updates on live flips");

  // Deliver the result for the open in-flight ToolLine; its `<details>` must remain open (no unmount/remount).
  const openToolRes = item({ role: "user", kind: "tool_result", resultOf: "live-1", text: "all green" });
  await act(async () => {
    setPairing(pairToolResults([...allItems, openToolRes]));
  });
  const afterDetails = host.querySelector<HTMLDetailsElement>('[data-row="openTool"] details')!;
  assert.equal(afterDetails, openToolDetails, "ToolLine DOM element identity is preserved when result arrives");
  assert.equal(afterDetails.open, true, "open in-flight ToolLine stays expanded when its result arrives");
  assert.match(afterDetails.textContent ?? "", /all green/);

  // Once no running calls are in flight, LiveContext flips leave `RunningCallsContext`
  // on the shared empty set so even `ItemBlock` does 0 renders on completed rows.
  for (const k of Object.keys(renderCounts)) renderCounts[k] = 0;
  await act(async () => setLive(false));
  await act(async () => setLive(true));
  assert.equal(renderCounts.prose, 0, "prose ItemRow does 0 re-renders on LiveContext flips");
  assert.equal(renderCounts.thinking, 0, "ThinkingRow does 0 re-renders on LiveContext flips");
  assert.equal(renderCounts.doneTool, 0, "completed ToolLine does 0 re-renders on LiveContext flips");
  assert.equal(renderCounts.doneAgent, 0, "completed SubagentTool does 0 re-renders on LiveContext flips");
  assert.ok(renderCounts.liveAgent >= 2, "unanswered SubagentTool updates on live flips");
});

/* ── 6. Search OPEN_FOLD_EVENT & highlights over 1-level & 2-level lazy folds ─ */

test("in-session search expands 1-level and 2-level lazy folds and paints highlights over mounted bodies", async (t) => {
  const topBashCall = item({
    kind: "tool_use",
    toolName: "Bash",
    toolUseId: "s-top",
    text: "Run diagnostic",
    detail: "echo TOP_LEVEL_NEEDLE",
  });
  const topBashRes = item({
    role: "user",
    kind: "tool_result",
    resultOf: "s-top",
    text: "ok",
    detail: "output with TOP_RESULT_NEEDLE inside",
  });
  const longThinking = item({
    kind: "thinking",
    text: `${"x".repeat(120)} THINKING_BODY_NEEDLE at the end`,
  });
  const sysReport = item({
    role: "system",
    kind: "text",
    background: true,
    text: "⏱ background report",
    detail: "Report table mentioning SYSTEM_REPORT_NEEDLE",
    taskStatus: "completed",
  });
  // 2-level nested fold: collapsed StepGroup containing a collapsed ToolLine.
  const nestedItems: TranscriptItem[] = [
    item({ kind: "tool_use", toolName: "Read", toolUseId: "n-1", text: "a.ts", detail: "read a.ts" }),
    item({ role: "user", kind: "tool_result", resultOf: "n-1", text: "ok" }),
    item({
      kind: "tool_use",
      toolName: "Bash",
      toolUseId: "n-2",
      text: "Check logs",
      detail: "cat log.txt",
    }),
    item({
      role: "user",
      kind: "tool_result",
      resultOf: "n-2",
      text: "log summary",
      detail: "deeply hidden NESTED_STEP_NEEDLE payload",
    }),
    item({ kind: "tool_use", toolName: "Read", toolUseId: "n-3", text: "b.ts", detail: "read b.ts" }),
    item({ role: "user", kind: "tool_result", resultOf: "n-3", text: "ok" }),
  ];

  // Build window items so indices match rendered `[data-ti]`:
  // 0: topBashCall, 1: topBashRes (paired into 0), 2: longThinking, 3: sysReport, 4..9: nestedItems in one StepGroup.
  const allItems = [topBashCall, topBashRes, longThinking, sysReport, ...nestedItems];
  const win: TranscriptWindow = {
    sig: "v1",
    items: allItems,
    startIndex: 0,
    endIndex: allItems.length,
    totalItems: allItems.length,
    hasMoreBefore: false,
    startFp: "fp-0",
  };

  let captured: SessionSearch | null = null;
  function SearchHarness() {
    const scrollRef = React.useRef<HTMLDivElement>(null);
    const rowsRef = React.useRef<HTMLDivElement>(null);
    const pairing = React.useMemo(() => pairToolResults(allItems), []);
    captured = useSessionSearch({
      source: "claude",
      id: "search-lazy",
      window: win,
      isLoadingEarlier: false,
      isResyncing: false,
      historyError: null,
      loadEarlier: () => null,
      scrollRef,
      rowsRef,
      unpin: () => undefined,
    });
    return wrap(
      <PairingContext.Provider value={pairing}>
        <div ref={scrollRef}>
          <div ref={rowsRef}>
            <div data-ti={0}>
              <ItemBlock item={topBashCall} />
            </div>
            <div data-ti={2}>
              <ItemBlock item={longThinking} />
            </div>
            <div data-ti={3}>
              <ItemBlock item={sysReport} />
            </div>
            <StepGroup items={nestedItems} base={4} />
          </div>
        </div>
      </PairingContext.Provider>,
    );
  }

  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    searchAnswer = () => ({ matches: [], total: 0, truncated: false });
    highlightRegistry.clear();
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(<SearchHarness />);
  });

  // Helper: execute a search query, wait for debounce + follow-up rAFs + highlight paint, and inspect active highlight.
  async function runQuery(query: string, index: number, field: "text" | "detail") {
    searchAnswer = () => ({
      matches: [{ index, role: "assistant", kind: "text", field, snippet: query }],
      total: 1,
      truncated: false,
    });
    await act(async () => {
      captured!.openBar();
      captured!.setText(query);
    });
    // Debounce (200ms) + fetch + up to 2 rAFs for 2-level nested lazy fold + 80ms highlight paint.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 380));
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 150));
    });
  }

  // Case A: 1-level lazy ToolLine paired result (`field: "detail"` on result index 1 -> row 0).
  await runQuery("TOP_RESULT_NEEDLE", 1, "detail");
  const topRow = host.querySelector<HTMLElement>('[data-ti="0"]')!;
  assert.equal(topRow.querySelector<HTMLDetailsElement>("details")?.open, true, "top ToolLine opens on search hit");
  assert.match(topRow.textContent ?? "", /TOP_RESULT_NEEDLE/, "top ToolLine lazy body mounts on search hit");
  const activeA = highlightRegistry.get("rh-search-active")?.ranges ?? [];
  assert.ok(activeA.length > 0, "rh-search-active paints over newly mounted ToolLine body");
  assert.equal(activeA[0]!.toString(), "TOP_RESULT_NEEDLE");

  // Case B: 1-level lazy ThinkingRow (`field: "text"`, match past 90-char preview).
  await runQuery("THINKING_BODY_NEEDLE", 2, "text");
  const thinkRow = host.querySelector<HTMLElement>('[data-ti="2"]')!;
  assert.equal(thinkRow.querySelector<HTMLDetailsElement>("details")?.open, true, "ThinkingRow opens on hidden body hit");
  assert.match(thinkRow.textContent ?? "", /THINKING_BODY_NEEDLE/);
  const activeB = highlightRegistry.get("rh-search-active")?.ranges ?? [];
  assert.ok(activeB.length > 0, "rh-search-active paints over newly mounted ThinkingRow body");
  assert.equal(activeB[0]!.toString(), "THINKING_BODY_NEEDLE");

  // Case C: 1-level lazy SystemLine Markdown body.
  await runQuery("SYSTEM_REPORT_NEEDLE", 3, "detail");
  const sysRow = host.querySelector<HTMLElement>('[data-ti="3"]')!;
  assert.equal(sysRow.querySelector<HTMLDetailsElement>("details")?.open, true, "SystemLine opens on search hit");
  assert.match(sysRow.textContent ?? "", /SYSTEM_REPORT_NEEDLE/);
  const activeC = highlightRegistry.get("rh-search-active")?.ranges ?? [];
  assert.ok(activeC.length > 0, "rh-search-active paints over newly mounted SystemLine body");
  assert.equal(activeC[0]!.toString(), "SYSTEM_REPORT_NEEDLE");

  // Case D: 2-level nested lazy fold (collapsed StepGroup -> collapsed ToolLine -> paired tool_result index 7 -> row 6).
  await runQuery("NESTED_STEP_NEEDLE", 7, "detail");
  const nestedRow = host.querySelector<HTMLElement>('[data-ti="6"]')!;
  assert.ok(nestedRow, "outer StepGroup expanded to mount inner ToolLine row");
  const nestedDetails = nestedRow.querySelector<HTMLDetailsElement>("details")!;
  assert.equal(nestedDetails?.open, true, "inner ToolLine inside expanded StepGroup opens on 2-level search hit");
  assert.match(nestedRow.textContent ?? "", /NESTED_STEP_NEEDLE/, "inner ToolLine lazy body mounts");
  assert.equal(nestedRow.getAttribute("data-search-active"), "", "nested row carries data-search-active");
  const activeD = highlightRegistry.get("rh-search-active")?.ranges ?? [];
  assert.ok(activeD.length > 0, "rh-search-active paints over 2-level lazy-mounted ToolLine body");
  assert.equal(activeD[0]!.toString(), "NESTED_STEP_NEEDLE");
});

/* ── 7. MEDIUM-1 race (rAF before commit), LOW-1 (div->details), LOW-2 (manual expand), LOW-5 (Show all), LOW-6 ─ */

test("MEDIUM-1: search landing survives rAF firing before React commit for 1-level and 2-level lazy folds", async (t) => {
  // Stub rAF to fire synchronously *before* React's MessageChannel commit,
  // reproducing the exact r1 race where rAF1 beats setOpen(true)'s render.
  const origRaf = window.requestAnimationFrame;
  const origCancelRaf = window.cancelAnimationFrame;
  const origGlobalRaf = globalThis.requestAnimationFrame;
  const origGlobalCancelRaf = globalThis.cancelAnimationFrame;
  let rafId = 1;
  const syncRaf = (cb: FrameRequestCallback) => {
    cb(performance.now());
    return rafId++;
  };
  const noopCancel = () => undefined;
  window.requestAnimationFrame = syncRaf;
  window.cancelAnimationFrame = noopCancel;
  globalThis.requestAnimationFrame = syncRaf;
  globalThis.cancelAnimationFrame = noopCancel;

  const origRangeRect = window.Range.prototype.getBoundingClientRect;
  window.Range.prototype.getBoundingClientRect = function () {
    const txt = this.toString();
    if (txt.includes("RACE_TOP_NEEDLE") || txt.includes("RACE_NESTED_NEEDLE")) {
      return { top: 1800, left: 0, right: 200, bottom: 1818, width: 200, height: 18, x: 0, y: 1800, toJSON() {} } as DOMRect;
    }
    return origRangeRect.call(this);
  };

  t.after(() => {
    window.requestAnimationFrame = origRaf;
    window.cancelAnimationFrame = origCancelRaf;
    globalThis.requestAnimationFrame = origGlobalRaf;
    globalThis.cancelAnimationFrame = origGlobalCancelRaf;
    window.Range.prototype.getBoundingClientRect = origRangeRect;
    searchAnswer = () => ({ matches: [], total: 0, truncated: false });
    highlightRegistry.clear();
  });

  const topCall = item({
    kind: "tool_use",
    toolName: "Bash",
    toolUseId: "race-top",
    text: "Run race check",
    detail: "input line\n".repeat(12),
  });
  const topRes = item({
    role: "user",
    kind: "tool_result",
    resultOf: "race-top",
    text: "ok",
    detail: "deep output with RACE_TOP_NEEDLE here",
  });
  const nestedItems: TranscriptItem[] = [
    item({ kind: "tool_use", toolName: "Read", toolUseId: "rn-1", text: "a.ts", detail: "a" }),
    item({ role: "user", kind: "tool_result", resultOf: "rn-1", text: "ok" }),
    item({ kind: "tool_use", toolName: "Bash", toolUseId: "rn-2", text: "Nested check", detail: "run" }),
    item({ role: "user", kind: "tool_result", resultOf: "rn-2", text: "ok", detail: "deep RACE_NESTED_NEEDLE match" }),
    item({ kind: "tool_use", toolName: "Read", toolUseId: "rn-3", text: "b.ts", detail: "b" }),
    item({ role: "user", kind: "tool_result", resultOf: "rn-3", text: "ok" }),
  ];
  const allItems = [topCall, topRes, ...nestedItems];
  const win: TranscriptWindow = {
    sig: "v1",
    items: allItems,
    startIndex: 0,
    endIndex: allItems.length,
    totalItems: allItems.length,
    hasMoreBefore: false,
    startFp: "fp-0",
  };

  let captured: SessionSearch | null = null;
  let scrollerEl: HTMLDivElement | null = null;
  function RaceHarness() {
    const scrollRef = React.useRef<HTMLDivElement>(null);
    const rowsRef = React.useRef<HTMLDivElement>(null);
    const pairing = React.useMemo(() => pairToolResults(allItems), []);
    captured = useSessionSearch({
      source: "claude",
      id: "search-race",
      window: win,
      isLoadingEarlier: false,
      isResyncing: false,
      historyError: null,
      loadEarlier: () => null,
      scrollRef,
      rowsRef,
      unpin: () => undefined,
    });
    return wrap(
      <PairingContext.Provider value={pairing}>
        <div
          ref={(el) => {
            scrollRef.current = el;
            scrollerEl = el;
          }}
        >
          <div ref={rowsRef}>
            <div data-ti={0}>
              <ItemBlock item={topCall} />
            </div>
            <StepGroup items={nestedItems} base={2} />
          </div>
        </div>
      </PairingContext.Provider>,
    );
  }

  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => {
    root.render(<RaceHarness />);
  });
  Object.defineProperty(scrollerEl!, "clientHeight", { configurable: true, value: 400 });
  Object.defineProperty(scrollerEl!, "scrollHeight", { configurable: true, value: 5000 });
  scrollerEl!.getBoundingClientRect = () =>
    ({ top: 0, left: 0, right: 800, bottom: 400, width: 800, height: 400, x: 0, y: 0, toJSON() {} }) as DOMRect;

  async function runRaceQuery(query: string, index: number) {
    scrollerEl!.scrollTop = 0;
    searchAnswer = () => ({
      matches: [{ index, role: "assistant", kind: "tool_result", field: "detail", snippet: query }],
      total: 1,
      truncated: false,
    });
    await act(async () => {
      captured!.openBar();
      captured!.setText(query);
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 380));
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 150));
    });
  }

  // 1-level: centers onto the real Output Range (1800 - (400 - 18)/2 = 1609), NOT summary (0).
  await runRaceQuery("RACE_TOP_NEEDLE", 1);
  assert.ok(scrollerEl!.scrollTop > 1500, `1-level lazy fold centered on deep output range (got scrollTop=${scrollerEl!.scrollTop})`);
  assert.equal(highlightRegistry.get("rh-search-active")?.ranges[0]?.toString(), "RACE_TOP_NEEDLE");

  // 2-level: outer StepGroup mounts -> FOLD_MOUNTED_EVENT opens inner ToolLine -> inner mounts -> centers & highlights!
  await runRaceQuery("RACE_NESTED_NEEDLE", 5);
  const innerRow = host.querySelector<HTMLElement>('[data-ti="4"]')!;
  assert.equal(innerRow.querySelector<HTMLDetailsElement>("details")?.open, true, "2-level inner ToolLine opened despite rAF firing before commit");
  assert.match(innerRow.textContent ?? "", /RACE_NESTED_NEEDLE/);
  assert.ok(scrollerEl!.scrollTop > 1500, `2-level lazy fold centered on deep output range (got scrollTop=${scrollerEl!.scrollTop})`);
  assert.equal(highlightRegistry.get("rh-search-active")?.ranges[0]?.toString(), "RACE_NESTED_NEEDLE");
});

test("LOW-1: ToolLine transitioning from div (no body) to details binds OPEN_FOLD_EVENT via callback ref", async (t) => {
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  const call = item({ kind: "tool_use", toolName: "Bash", toolUseId: "t-later", text: "ls" });
  const res = item({ role: "user", kind: "tool_result", resultOf: "t-later", text: "done", detail: "LATE_BODY_PAYLOAD" });

  await act(async () => {
    root.render(wrap(<ToolLine item={call} rowClass="px-3" />));
  });
  assert.equal(host.querySelector("details"), null, "initially renders a plain div when hasBody=false");

  await act(async () => {
    root.render(wrap(<ToolLine item={call} result={res} rowClass="px-3" />));
  });
  const details = host.querySelector<HTMLDetailsElement>("details")!;
  assert.ok(details, "transitions to <details> once result arrives");
  assert.equal(details.open, false);

  // Dispatch ONLY `rh-open-fold` (do NOT mutate `details.open = true` first,
  // which would queue a native `toggle` task and bypass OPEN_FOLD_EVENT).
  await act(async () => {
    details.dispatchEvent(new window.Event("rh-open-fold"));
  });
  assert.equal(details.open, true, "OPEN_FOLD_EVENT opens a details element mounted after initial render");
  assert.match(details.textContent ?? "", /LATE_BODY_PAYLOAD/, "OPEN_FOLD_EVENT mounts the lazy body via callback ref");
});

test("LOW-2: manually expanding a collapsed fold while search bar is open paints highlights on idle session", async (t) => {
  const call1 = item({ kind: "tool_use", toolName: "Bash", toolUseId: "m-1", text: "first", detail: "MANUAL_HIT alpha" });
  const call2 = item({ kind: "tool_use", toolName: "Bash", toolUseId: "m-2", text: "second", detail: "MANUAL_HIT beta" });
  const allItems = [call1, call2];
  const win: TranscriptWindow = {
    sig: "v1",
    items: allItems,
    startIndex: 0,
    endIndex: allItems.length,
    totalItems: allItems.length,
    hasMoreBefore: false,
    startFp: "fp-0",
  };
  let captured: SessionSearch | null = null;
  function ManualHarness() {
    const scrollRef = React.useRef<HTMLDivElement>(null);
    const rowsRef = React.useRef<HTMLDivElement>(null);
    const pairing = React.useMemo(() => pairToolResults(allItems), []);
    captured = useSessionSearch({
      source: "claude",
      id: "search-manual",
      window: win,
      isLoadingEarlier: false,
      isResyncing: false,
      historyError: null,
      loadEarlier: () => null,
      scrollRef,
      rowsRef,
      unpin: () => undefined,
    });
    return wrap(
      <PairingContext.Provider value={pairing}>
        <div ref={scrollRef}>
          <div ref={rowsRef}>
            <div data-ti={0}><ItemBlock item={call1} /></div>
            <div data-ti={1}><ItemBlock item={call2} /></div>
          </div>
        </div>
      </PairingContext.Provider>,
    );
  }

  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    searchAnswer = () => ({ matches: [], total: 0, truncated: false });
    highlightRegistry.clear();
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => root.render(<ManualHarness />));
  // Search matches both index 0 and 1; newest-first lands on index 1 (`call2`), leaving `call1` collapsed.
  searchAnswer = () => ({
    matches: [
      { index: 0, role: "assistant", kind: "tool_use", field: "detail", snippet: "MANUAL_HIT alpha" },
      { index: 1, role: "assistant", kind: "tool_use", field: "detail", snippet: "MANUAL_HIT beta" },
    ],
    total: 2,
    truncated: false,
  });
  await act(async () => {
    captured!.openBar();
    captured!.setText("MANUAL_HIT");
  });
  // Wait for debounce + fetch + land, then drain any follow-up rAF + 80ms paint timers completely.
  await act(async () => {
    await new Promise((r) => setTimeout(r, 320));
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 150));
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 150));
  });
  assert.equal((highlightRegistry.get("rh-search-active")?.ranges ?? []).length, 1, "initial paint completed on active match");
  assert.equal((highlightRegistry.get("rh-search-hit")?.ranges ?? []).length, 0, "collapsed non-active row has 0 painted hit ranges");

  // User manually opens the collapsed first ToolLine on this idle session (no deltas, no stepping).
  const firstDetails = host.querySelector<HTMLDetailsElement>('[data-ti="0"] details')!;
  await act(async () => {
    firstDetails.open = true;
    firstDetails.dispatchEvent(new window.Event("toggle"));
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 150));
  });
  const hitsAfterManualOpen = highlightRegistry.get("rh-search-hit")?.ranges ?? [];
  assert.ok(hitsAfterManualOpen.length > 0, "manual fold expansion while search is open paints rh-search-hit immediately");
  assert.equal(hitsAfterManualOpen[0]!.toString(), "MANUAL_HIT");
});

test("LOW-5: ToolLine preserves Show all N lines expanded state across collapse and reopen", async (t) => {
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  const longOutput = Array.from({ length: 25 }, (_, i) => `output line ${i + 1}`).join("\n");
  const call = item({ kind: "tool_use", toolName: "Bash", toolUseId: "t-long", text: "cat big.log" });
  const res = item({ role: "user", kind: "tool_result", resultOf: "t-long", text: "ok", detail: longOutput });

  await act(async () => {
    root.render(wrap(<ToolLine item={call} result={res} rowClass="px-3" />));
  });
  const details = host.querySelector<HTMLDetailsElement>("details")!;
  await act(async () => {
    details.open = true;
    details.dispatchEvent(new window.Event("toggle"));
  });
  const showAllBtn = [...details.querySelectorAll("button")].find((b) => b.textContent?.includes("Show all 25 lines"))!;
  assert.ok(showAllBtn, "long output starts in preview mode with Show all button");
  await act(async () => showAllBtn.click());
  assert.match(details.textContent ?? "", /output line 25/, "clicking Show all reveals full output");

  // Collapse then re-open the fold.
  await act(async () => {
    details.open = false;
    details.dispatchEvent(new window.Event("toggle"));
  });
  await act(async () => {
    details.open = true;
    details.dispatchEvent(new window.Event("toggle"));
  });
  assert.match(details.textContent ?? "", /output line 25/, "expanded Show all state survives collapse and reopen");
});

/* ── 8. Pending land cancellation (user scroll, close search) & 600ms fallback ─ */

test("pending lazy-fold land skips pre-mount jump, cancels on user scroll or close(), and falls back after 600ms", async (t) => {
  const silentItem = item({ kind: "tool_use", toolName: "Bash", toolUseId: "fb-1", text: "Silent fold", detail: "FALLBACK_NEEDLE" });
  const win: TranscriptWindow = {
    sig: "v1",
    items: [silentItem],
    startIndex: 0,
    endIndex: 1,
    totalItems: 1,
    hasMoreBefore: false,
    startFp: "fp-0",
  };
  let captured: SessionSearch | null = null;
  let scrollerEl: HTMLDivElement | null = null;
  let rowEl: HTMLDivElement | null = null;
  let detailsEl: HTMLDetailsElement | null = null;

  // Custom <details> with only a <summary> (childElementCount === 1) that never
  // dispatches FOLD_MOUNTED_EVENT, letting us test pre-mount skip, cancellation,
  // and the 600ms fallback cleanly.
  function FallbackHarness() {
    const scrollRef = React.useRef<HTMLDivElement>(null);
    const rowsRef = React.useRef<HTMLDivElement>(null);
    captured = useSessionSearch({
      source: "claude",
      id: "search-fallback",
      window: win,
      isLoadingEarlier: false,
      isResyncing: false,
      historyError: null,
      loadEarlier: () => null,
      scrollRef,
      rowsRef,
      unpin: () => undefined,
    });
    return wrap(
      <div
        ref={(el) => {
          scrollRef.current = el;
          scrollerEl = el;
        }}
      >
        <div ref={rowsRef}>
          <div
            data-ti={0}
            ref={(el) => {
              rowEl = el;
            }}
          >
            <details
              ref={(el) => {
                detailsEl = el;
              }}
            >
              <summary>Silent fold</summary>
            </details>
          </div>
        </div>
      </div>,
    );
  }

  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    searchAnswer = () => ({ matches: [], total: 0, truncated: false });
    highlightRegistry.clear();
    await act(async () => root.unmount());
    host.remove();
  });

  await act(async () => root.render(<FallbackHarness />));
  Object.defineProperty(scrollerEl!, "clientHeight", { configurable: true, value: 400 });
  Object.defineProperty(scrollerEl!, "scrollHeight", { configurable: true, value: 3000 });
  scrollerEl!.getBoundingClientRect = () =>
    ({ top: 0, left: 0, right: 800, bottom: 400, width: 800, height: 400, x: 0, y: 0, toJSON() {} }) as DOMRect;
  rowEl!.getBoundingClientRect = () =>
    ({ top: 1200, left: 0, right: 800, bottom: 1240, width: 800, height: 40, x: 0, y: 1200, toJSON() {} }) as DOMRect;

  async function triggerPendingLand() {
    detailsEl!.open = false;
    scrollerEl!.scrollTop = 0;
    searchAnswer = () => ({
      matches: [{ index: 0, role: "assistant", kind: "tool_use", field: "detail", snippet: "FALLBACK_NEEDLE" }],
      total: 1,
      truncated: false,
    });
    await act(async () => {
      captured!.openBar();
      captured!.setText("FALLBACK_NEEDLE", false);
    });
    await act(async () => {
      captured!.enter(false);
      await new Promise((r) => setTimeout(r, 40));
    });
  }

  // 1. Pre-mount centering is skipped while waiting; 600ms fallback centers onto the row.
  await triggerPendingLand();
  assert.equal(detailsEl!.open, true, "search opens the closed fold");
  assert.equal(scrollerEl!.scrollTop, 0, "pre-mount jump is skipped while waiting for lazy fold mount");
  await act(async () => {
    await new Promise((r) => setTimeout(r, 680));
  });
  assert.equal(scrollerEl!.scrollTop, 1020, "600ms fallback centers scroller on row (1200 - (400 - 40)/2)");

  // 2. Trailing momentum wheel events right after initiating a jump are ignored
  // so macOS trackpad inertia does not silently abort landing.
  await triggerPendingLand();
  scrollerEl!.scrollTop = 180;
  const mountedBody = window.document.createElement("div");
  mountedBody.textContent = "mounted content";
  try {
    await act(async () => {
      scrollerEl!.dispatchEvent(new window.Event("wheel", { bubbles: true }));
      await new Promise((r) => setTimeout(r, 20));
      scrollerEl!.dispatchEvent(new window.Event("wheel", { bubbles: true }));
      detailsEl!.appendChild(mountedBody);
      detailsEl!.dispatchEvent(new window.Event("rh-fold-mounted", { bubbles: true }));
    });
    assert.equal(scrollerEl!.scrollTop, 1200, "trailing momentum wheel within grace window does not cancel landing (180 + 1200 - (400 - 40)/2)");
  } finally {
    mountedBody.remove();
  }

  // 3. Intentional wheel scroll after the grace window cancels pending land so fallback/mount never hijacks scrollTop.
  await triggerPendingLand();
  scrollerEl!.scrollTop = 250;
  await act(async () => {
    await new Promise((r) => setTimeout(r, 170));
    scrollerEl!.dispatchEvent(new window.Event("wheel", { bubbles: true }));
    await new Promise((r) => setTimeout(r, 550));
  });
  assert.equal(scrollerEl!.scrollTop, 250, "manual wheel scroll after grace window cancels pending land");

  // 4. Scroll key (PageDown outside editable inputs) cancels pending land immediately.
  await triggerPendingLand();
  scrollerEl!.scrollTop = 300;
  await act(async () => {
    window.dispatchEvent(new window.KeyboardEvent("keydown", { key: "PageDown", bubbles: true }));
    await new Promise((r) => setTimeout(r, 680));
  });
  assert.equal(scrollerEl!.scrollTop, 300, "PageDown scroll key cancels pending land");

  // 5. Closing search cancels pending land before fallback or late FOLD_MOUNTED_EVENT fires.
  await triggerPendingLand();
  scrollerEl!.scrollTop = 410;
  await act(async () => {
    captured!.close();
    detailsEl!.dispatchEvent(new window.Event("rh-fold-mounted", { bubbles: true }));
    await new Promise((r) => setTimeout(r, 680));
  });
  assert.equal(scrollerEl!.scrollTop, 410, "closing search cancels pending land immediately");
});
