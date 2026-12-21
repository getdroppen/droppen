// The session view, routed as the app routes it, with its feed on a fake
// socket — at two presses that must not go where they cannot be meant:
//
// - a question card in a session this page cannot answer for (another
//   instance's, an offline copy, another device's) is a record, not a form:
//   its buttons would send an answer the server refuses, or answer for a
//   session that is not this page's to drive;
// - stopping a background task cannot be undone, so it is asked first — in
//   the app's own dialog, because the macOS app's WKWebView answers
//   `window.confirm` with no, unseen, and the press did nothing there.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { JsonFakeSocket as FakeSocket } from "./fake-socket.js";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const { container, createRoot, QueryClient, QueryClientProvider, router, MachineProvider, LOCAL, registry } = await bootLiveTest({
  act: true,
  resizeObserver: true,
  queryBody: true,
});
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { SessionDetail } = await import("../src/features/sessions/session-detail.js");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { requestDraftKey } = await import("../src/features/sessions/question-draft.js");
type Transport = import("../src/lib/transport/types.js").Transport;

// The browser's own dialog as WKWebView has it: answered at once, with no.
window.confirm = () => false;
window.HTMLElement.prototype.scrollTo ??= () => undefined;

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 80) => React.act(async () => void (await sleep(ms)));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));

const COLOUR = {
  question: "Which colour do you prefer?",
  header: "Colour",
  multiSelect: false,
  options: [
    { label: "Red", description: "Warm" },
    { label: "Blue", description: "Cool" },
  ],
};
const ask = {
  role: "assistant", kind: "tool_use", toolName: "AskUserQuestion", toolUseId: "toolu-ask", text: COLOUR.question, detail: null,
  meta: null, isError: false, question: [COLOUR], timestamp: null, truncated: false,
};
const said = { role: "user", kind: "text", text: "pick a colour for the chart", detail: null, isError: false, meta: null, question: null, timestamp: null, toolName: null, truncated: false };
const QUESTION = {
  requestId: "req-ask", toolUseId: "toolu-ask", questions: [COLOUR], state: "pending",
  answers: null, response: null, answeredBy: null, answeredAt: null, createdAt: "2026-12-01T10:00:00Z",
};

function row(id: string, over: Record<string, unknown> = {}) {
  return {
    source: "claude", id, title: "a demo session", cwd: "/home/demo/app", filePath: "/x.jsonl", gitBranch: "main", repoKey: null,
    createdAt: "2026-12-01T09:00:00Z", updatedAt: "2026-12-01T10:00:00Z", sizeBytes: 1, scope: "owned", status: "idle", activity: "idle",
    attentionAt: null, unread: false, unreadCount: 0, resident: null, claudeRoot: "local",
    ...over,
  };
}

interface Sent {
  method: string;
  path: string;
}

/**
 * The device: its reads answered, its writes recorded (but for the page
 * marking the session read, which lands whenever it does), its sockets handed
 * to the test.
 */
function device(sockets: FakeSocket[], sent: Sent[], extraReads: Record<string, unknown> = {}): Transport {
  const reads: Record<string, unknown> = {
    "/api/prefs": { composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" },
    "/api/composer-prefs": { defaults: {}, sessions: {} },
    "/api/models": { models: [{ id: "sonnet", label: null, efforts: ["low", "high"], defaultEffort: "high" }], source: "cache" },
    "/api/accounts": { accounts: [], defaultAccountId: null, defaultCodexAccountId: null },
    "/api/stats/quota": { accounts: [], claude: null, codex: null },
    ...extraReads,
  };
  return {
    fetch: async (request: Request) => {
      const path = new URL(request.url).pathname;
      if (request.method !== "GET") {
        if (!path.endsWith("/seen")) sent.push({ method: request.method, path });
        return Response.json({});
      }
      if (path.endsWith("/checklist")) return Response.json({ done: 0, total: 0, items: [] });
      const answer = reads[path];
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path) => path,
    openSocket: (url) => {
      const socket = new FakeSocket(url);
      sockets.push(socket);
      return socket;
    },
  };
}

/** `SessionDetail` for session `id`, routed, under the page's feed, beside the dialog host. */
async function open(id: string, source: "claude" | "agy" | "acp" = "claude", extraReads: Record<string, unknown> = {}) {
  const sockets: FakeSocket[] = [];
  const sent: Sent[] = [];
  registry.setCurrentShell(null);
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, device(sockets, sent, extraReads), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  localStorage.clear();
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const detailRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions/$source/$id", component: SessionDetail });
  const listRoute = router.createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => null });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([detailRoute, listRoute]),
    history: router.createMemoryHistory({ initialEntries: [`/sessions/${source}/${id}`] }),
  });
  await routes.load();
  const errors: unknown[] = [];
  const page = createRoot(container as never, {
    onUncaughtError: (error) => void errors.push(error),
    onCaughtError: (error) => void errors.push(error),
  });
  await React.act(async () => {
    page.render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={routes} />
            <ConfirmHost />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await sleep(50);
  });
  await until("the device's socket", () => sockets.some((s) => s.url.startsWith("/api/events")));
  const hub = sockets.find((s) => s.url.startsWith("/api/events"))!;
  await React.act(async () => hub.open());
  await until("the session's subscription", () => hub.sent.some((m) => m.type === "sub"));
  const sub = (hub.sent.find((m) => m.type === "sub")!.feeds as { sub: number }[])[0]!.sub;
  /** The session as the device answers it: its transcript and its state, in one snapshot. */
  const feed = (items: unknown[], state: Record<string, unknown>) =>
    React.act(async () => {
      hub.frame({ type: "hello" });
      hub.frame({
        sub, type: "snapshot", sig: "live:1", startIndex: 0, endIndex: items.length, totalItems: items.length, items, fp: "fp1", prefixFp: "fp0",
        canSend: true, sendBlockReason: null, injection: null, contextTokens: 1000, contextWindow: 200_000,
        claudeRoot: "local", account: null, rotation: null, receipts: [], questions: [], permissions: [],
        cliChoice: { model: "sonnet", effort: "high", permission: "acceptEdits", at: "2026-12-01T10:00:00Z" },
        ...state,
      });
      await sleep(30);
    });
  /**
   * The page goes, and the machine's feeds with it. They are the machine's,
   * not the page's: the page's teardown stops the socket while the transcript
   * still watches its feed, so a feed left open goes back for its session half
   * a second later — onto the next test's socket, asked for ahead of that
   * test's session, and handed the snapshot meant for it.
   */
  const unmount = async () => {
    await React.act(async () => page.unmount());
    registry.closeMachine(LOCAL, { evenTheHome: true });
  };
  return { unmount, errors, sent, feed, hub, sub };
}

const card = () => document.querySelector<HTMLElement>("[data-question]");
const cardButtons = () => [...(card()?.querySelectorAll("button") ?? [])].map((b) => b.textContent ?? "");

test("a session of another instance: its open question is drawn as a record, with nothing to press", async (t) => {
  const { unmount, errors, sent, feed } = await open("s-external");
  t.after(unmount);
  await feed([said, ask], { summary: row("s-external", { scope: "external" }), questions: [QUESTION] });
  await until("the question card", () => card() !== null);
  await settle();
  assert.equal(card()!.getAttribute("data-question"), "pending");
  assert.deepEqual(cardButtons(), [], `no option, no Other field's send, no decline (${JSON.stringify(cardButtons())})`);
  assert.equal(card()!.querySelector("input"), null, "and no field to type an answer into");
  assert.match(card()!.textContent ?? "", /waiting for your answer/, "it says it is open");
  assert.deepEqual(sent, []);
  assert.deepEqual(errors, []);
});

test("this instance's own session: the same question can be answered", async (t) => {
  const { unmount, errors, sent, feed } = await open("s-owned");
  t.after(unmount);
  await feed([said, ask], { summary: row("s-owned"), questions: [QUESTION] });
  await until("the question card", () => card() !== null);
  await settle();
  assert.ok(cardButtons().some((text) => text.includes("Red")), "its options are offered");
  // Its state just came off the socket, so it is current: the tap is the answer.
  const red = [...card()!.querySelectorAll("button")].find((b) => b.textContent?.includes("Red"))!;
  await React.act(async () => void click(red));
  await until("the answer", () => sent.length > 0);
  assert.deepEqual(sent, [{ method: "POST", path: "/api/sessions/claude/s-owned/questions/req-ask/answer" }]);
  assert.deepEqual(errors, []);
});

test("a card drawn first as a record, then answerable in place, finds what was typed into it before", async (t) => {
  const { unmount, errors, feed } = await open("s-draft");
  t.after(unmount);
  // Typed on this page earlier, before a reload drew the session from another instance's view of it.
  const key = requestDraftKey(LOCAL, { source: "claude", id: "s-draft" }, "req-ask");
  localStorage.setItem(key, JSON.stringify({ version: 1, writtenAt: Date.now(), picked: {}, other: { 0: "Teal, like the logo" } }));
  await feed([said, ask], { summary: row("s-draft", { scope: "external" }), questions: [QUESTION] });
  await until("the question card, as a record", () => card() !== null && cardButtons().length === 0);
  await feed([said, ask], { summary: row("s-draft"), questions: [QUESTION] });
  await until("the card, answerable", () => cardButtons().some((text) => text.includes("Red")));
  const other = card()!.querySelector<HTMLInputElement>('input[aria-label="other answer…"]');
  assert.equal(other?.value, "Teal, like the logo", "the stored answer is back in its field");
  assert.match(localStorage.getItem(key) ?? "", /Teal, like the logo/, "and still stored, not overwritten by an empty draft");
  assert.deepEqual(errors, []);
});

test("stopping a background task asks in the app's dialog, and stops it only on yes", async (t) => {
  const { unmount, errors, sent, feed } = await open("s-tasks");
  t.after(unmount);
  const resident = {
    phase: "idle", queued: 0, queuedMessages: [], background: 1, awaitingBackground: false, stalled: false,
    tasks: [{ id: "b0task", description: "build the docs", taskType: "local_bash", startedAt: "2026-12-01T09:59:00Z" }],
  };
  await feed([said], { summary: row("s-tasks", { resident, activity: "background" }) });
  await until("the task's stop", () => document.querySelector('button[aria-label="stop this background task"]') !== null);
  const stop = () => document.querySelector<HTMLButtonElement>('button[aria-label="stop this background task"]')!;
  const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]');
  const dialogButton = (text: string) => [...(dialog()?.querySelectorAll("button") ?? [])].find((b) => b.textContent === text) ?? null;

  await React.act(async () => void click(stop()));
  await until("the question, asked in the app, not by a browser confirm WKWebView answers no to unseen", () => dialog() !== null);
  assert.match(dialog()!.textContent ?? "", /Stop the background task "build the docs"\? It cannot be resumed\./);
  await React.act(async () => void click(dialogButton("cancel")!));
  await settle(40);
  assert.deepEqual(sent, [], "no: the task runs on");

  await React.act(async () => void click(stop()));
  await until("the question asked again", () => dialogButton("stop") !== null);
  assert.equal(dialogButton("stop")?.getAttribute("data-variant"), "danger", "a press that cannot be undone looks it");
  await React.act(async () => void click(dialogButton("stop")!));
  await until("the stop to reach the device", () => sent.length > 0);
  await settle(40);
  assert.deepEqual(sent, [{ method: "POST", path: "/api/sessions/claude/s-tasks/tasks/b0task/stop" }], "yes: it is stopped");
  assert.deepEqual(errors, []);
});

test("agy and acp sessions list waiting commands without Stop, replace last activity in the status bar, and gate the queue busy hint", async () => {
  for (const source of ["agy", "acp"] as const) {
    const id = `s-${source}-wait`;
    const { unmount, errors, feed } = await open(id, source);
    try {
      const resident = {
        phase: "working",
        queued: 1,
        queuedMessages: [{ id: "q-1", text: "follow up after build", steered: false }],
        background: 1,
        awaitingBackground: false,
        stalled: false,
        tasks: [{ id: "exec-1", description: "Run integration tests", taskType: "local_bash", toolUseId: "exec-1", startedAt: "2026-12-01T09:58:00Z" }],
        turnStartedAt: "2026-12-01T09:57:00Z",
      };
      await feed([said], {
        summary: row(id, { source, resident, activity: "working", status: "running" }),
        injection: { state: "running", startedAt: "2026-12-01T09:57:00Z", finishedAt: null, error: null, interrupted: false },
      });
      await until(`${source}: background panel rendered`, () => document.querySelector("[data-background-panel]") !== null);
      const panel = document.querySelector("[data-background-panel]")!;
      assert.match(panel.textContent ?? "", /Run integration tests/);
      assert.equal(panel.querySelector('button[aria-label="stop this background task"]'), null, `${source}: no Stop button on panel`);

      const bar = document.querySelector("[data-activity-bar]")!;
      assert.match(bar.textContent ?? "", /waiting on 1 background command/, `${source}: status bar says waiting on background command`);
      assert.doesNotMatch(bar.textContent ?? "", /last activity/);

      assert.ok(document.querySelector("[data-queue-busy-hint]"), `${source}: queue busy hint shown while turn is working`);

      // Holding (rate-limit hold): resident phase flips to idle even while injection remains running.
      await feed([said], {
        summary: row(id, { source, resident: { ...resident, phase: "idle" }, activity: "queued", status: "idle" }),
        injection: { state: "running", startedAt: "2026-12-01T09:57:00Z", finishedAt: null, error: null, interrupted: false },
      });
      await until(`${source}: busy hint hidden while holding`, () => document.querySelector("[data-queue-busy-hint]") === null);

      // Pending permission during working turn suppresses the busy hint.
      await feed([said], {
        summary: row(id, { source, resident, activity: "working", status: "running" }),
        injection: { state: "running", startedAt: "2026-12-01T09:57:00Z", finishedAt: null, error: null, interrupted: false },
        permissions: [{
          requestId: "perm-1",
          toolName: "Bash",
          toolTitle: "Run command",
          toolInput: {},
          options: [{ id: "allow", label: "Allow", kind: "allow_once" }],
          state: "pending",
          createdAt: "2026-12-01T09:59:00Z",
        }],
      });
      await settle(40);
      assert.equal(document.querySelector("[data-queue-busy-hint]"), null, `${source}: busy hint hidden while waiting on permission`);
      assert.deepEqual(errors, []);
    } finally {
      await unmount();
    }
  }
});

test("running dot lights only for the active turn's unanswered call, clears on disconnect (including inside subagent cards), and restores on reconnect", async (t) => {
  const subItems = [
    { ...said, text: "run subagent check" },
    {
      role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: "tu-sub-live", text: "subagent check",
      detail: "subagent check", meta: null, isError: false, question: null, timestamp: null, truncated: false,
    },
  ];
  const { unmount, errors, feed, hub, sub } = await open("s-turn-running", "claude", {
    "/api/sessions/claude/s-turn-running/agents/ag-sub-1": {
      agentId: "ag-sub-1",
      description: "Verify helper",
      agentType: "Explore",
      totalItems: subItems.length,
      omittedItems: 0,
      items: subItems,
    },
  });
  t.after(unmount);
  const turn1User = { ...said, text: "first turn" };
  const turn1Orphan = {
    role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: "tu-orphan", text: "stale command",
    detail: "stale command", meta: null, isError: false, question: null, timestamp: null, truncated: false,
  };
  const turn2User = { ...said, text: "second turn" };
  const turn2Running = {
    role: "assistant", kind: "tool_use", toolName: "Bash", toolUseId: "tu-active", text: "active command",
    detail: "active command", meta: null, isError: false, question: null, timestamp: null, truncated: false,
  };
  const turn2Subagent = {
    role: "assistant", kind: "tool_use", toolName: "Task", toolUseId: "tu-sub-card", agent: "ag-sub-1", text: "Verify helper",
    detail: null, meta: null, isError: false, question: null, timestamp: null, truncated: false,
  };
  const resident = {
    phase: "working", queued: 0, queuedMessages: [], background: 0, awaitingBackground: false, stalled: false,
    tasks: [], turnStartedAt: "2026-12-01T10:00:00Z",
  };
  const allItems = [turn1User, turn1Orphan, turn2User, turn2Running, turn2Subagent];
  const workingSummary = row("s-turn-running", { resident, activity: "working", status: "running" });
  await feed(allItems, { summary: workingSummary });
  await until("active tool row rendered", () => document.querySelector('[data-ti="3"] [data-live]') !== null);
  assert.equal(document.querySelector('[data-ti="1"] [data-live]'), null, "previous turn's orphan call must not light up");
  assert.ok(document.querySelector('[data-ti="3"] [data-live]'), "current turn's unanswered call shows running dot");

  // Expand the subagent card and confirm its own active-turn call shows a running dot.
  const subBtn = document.querySelector<HTMLButtonElement>("[data-subagent-card] button")!;
  await React.act(async () => void click(subBtn));
  await until("subagent inner active call lit", () => document.querySelector('[data-subagent-card] [data-step-row="tool"] [data-live]') !== null);

  // When the feed disconnects (`closed` frame -> stateLive=false), summary still
  // says working, so BOTH the parent call and the subagent's inner call must clear.
  const subsBefore = hub.sent.filter((m) => m.type === "sub").length;
  await React.act(async () => {
    hub.frame({ sub, type: "closed" });
    await sleep(30);
  });
  await until("parent running dot clears on disconnect", () => document.querySelector('[data-ti="3"] [data-live]') === null);
  assert.equal(
    document.querySelector('[data-subagent-card] [data-step-row="tool"] [data-live]'),
    null,
    "subagent inner running dot clears on disconnect too",
  );

  // Once the feed reconnects and stateLive returns to true, both dots light back up
  // while the previous turn's orphan call remains unlit.
  await until("reconnected subscription", () => hub.sent.filter((m) => m.type === "sub").length > subsBefore, 5000);
  const subMsg = hub.sent.filter((m) => m.type === "sub").at(-1)!;
  const sub2 = (subMsg.feeds as { sub: number }[])[0]!.sub;
  await React.act(async () => {
    hub.frame({
      sub: sub2, type: "snapshot", sig: "live:2", startIndex: 0, endIndex: allItems.length, totalItems: allItems.length, items: allItems,
      fp: "fp1", prefixFp: "fp0", summary: workingSummary,
      canSend: true, sendBlockReason: null, injection: null, contextTokens: 1000, contextWindow: 200_000,
      claudeRoot: "local", account: null, rotation: null, receipts: [], questions: [], permissions: [],
      cliChoice: { model: "sonnet", effort: "high", permission: "acceptEdits", at: "2026-12-01T10:00:00Z" },
    });
    await sleep(30);
  });
  await until("parent running dot restores on reconnect", () => document.querySelector('[data-ti="3"] [data-live]') !== null);
  await until("subagent inner running dot restores on reconnect", () => document.querySelector('[data-subagent-card] [data-step-row="tool"] [data-live]') !== null);
  assert.equal(document.querySelector('[data-ti="1"] [data-live]'), null, "previous turn's orphan stays unlit after reconnect");
  assert.deepEqual(errors, []);
});

test("trailing thinking row highlights only when live, connected, at tail, and last; clears otherwise", async (t) => {
  const { unmount, errors, feed, hub, sub } = await open("s-thinking-tail", "acp");
  t.after(unmount);
  const workingResident = {
    phase: "working", queued: 0, queuedMessages: [], background: 0, awaitingBackground: false, stalled: false,
    tasks: [], turnStartedAt: "2026-12-01T10:00:00Z",
  };
  const thinking = {
    role: "assistant", kind: "thinking", text: "Checking retry bounds before answering.",
    detail: null, meta: null, isError: false, question: null, timestamp: "2026-12-01T10:00:05Z", toolName: null, truncated: false,
  };
  const reply = {
    role: "assistant", kind: "text", text: "All bounds verified.",
    detail: null, meta: null, isError: false, question: null, timestamp: "2026-12-01T10:00:08Z", toolName: null, truncated: false,
  };

  // 1. Working + connected + at live tail + last item is thinking -> dot + bg-raised + sr-only
  await feed([said, thinking], {
    summary: row("s-thinking-tail", { source: "acp", resident: workingResident, activity: "working", status: "running" }),
  });
  await until("trailing thinking row lights up", () => document.querySelector('[data-step-row="thinking"] [data-live]') !== null);
  const summaryEl = () => document.querySelector<HTMLElement>('[data-step-row="thinking"] > summary')!;
  assert.ok(summaryEl().className.includes("bg-raised"), "trailing thinking row has raised highlight");
  assert.equal(summaryEl().querySelector(".sr-only")?.textContent, "still running");

  // 2. Thinking row is no longer the last item (assistant prose follows) -> highlight clears
  await feed([said, thinking, reply], {
    summary: row("s-thinking-tail", { source: "acp", resident: workingResident, activity: "working", status: "running" }),
  });
  await until("non-tail thinking row clears", () => document.querySelector('[data-step-row="thinking"] [data-live]') === null);
  assert.equal(summaryEl().className.includes("bg-raised"), false);

  // 3. Window detached from live tail (endIndex < totalItems) -> thinking row does not highlight
  await feed([said, thinking], {
    startIndex: 0,
    endIndex: 2,
    totalItems: 10,
    summary: row("s-thinking-tail", { source: "acp", resident: workingResident, activity: "working", status: "running" }),
  });
  await settle(40);
  assert.equal(
    document.querySelector('[data-step-row="thinking"] [data-live]') !== null,
    false,
    "detached history window does not highlight thinking row",
  );

  // 4. Back at live tail, then turn ends (idle) -> highlight clears
  await feed([said, thinking], {
    summary: row("s-thinking-tail", { source: "acp", resident: workingResident, activity: "working", status: "running" }),
  });
  await until("trailing thinking row lights up again", () => document.querySelector('[data-step-row="thinking"] [data-live]') !== null);
  await feed([said, thinking], {
    summary: row("s-thinking-tail", { source: "acp", resident: { ...workingResident, phase: "idle" }, activity: "idle", status: "idle" }),
  });
  await until("idle turn clears thinking row highlight", () => document.querySelector('[data-step-row="thinking"] [data-live]') === null);

  // 5. Working again, then disconnect (`closed` frame -> stateLive=false) -> highlight clears
  await feed([said, thinking], {
    summary: row("s-thinking-tail", { source: "acp", resident: workingResident, activity: "working", status: "running" }),
  });
  await until("thinking row lights up before disconnect", () => document.querySelector('[data-step-row="thinking"] [data-live]') !== null);
  await React.act(async () => {
    hub.frame({ sub, type: "closed" });
    await sleep(30);
  });
  await until("disconnect clears thinking row highlight", () => document.querySelector('[data-step-row="thinking"] [data-live]') === null);
  assert.deepEqual(errors, []);
});

test("collapsed StepGroup followed by prose still counts its in-turn running calls", async (t) => {
  const { unmount, errors, feed } = await open("s-prose-capsule", "acp");
  t.after(unmount);
  const workingResident = {
    phase: "working", queued: 0, queuedMessages: [], background: 0, awaitingBackground: false, stalled: false,
    tasks: [], turnStartedAt: "2026-12-01T10:00:00Z",
  };
  const mk = (over: Record<string, unknown>) => ({
    role: "assistant", kind: "tool_use", toolName: "shell", toolUseId: null, text: "",
    detail: null, meta: null, isError: false, question: null, timestamp: "2026-12-01T10:00:01Z", truncated: false,
    ...over,
  });
  const items = [
    said,
    mk({ toolName: "read", toolUseId: "pr-1", text: "src/a.ts" }),
    mk({ role: "user", kind: "tool_result", toolName: "read", resultOf: "pr-1", text: "ok" }),
    mk({ toolName: "shell", toolUseId: "pr-2", text: "pnpm test" }),
    mk({ toolName: "shell", toolUseId: "pr-3", text: "pnpm lint" }),
    mk({ kind: "text", toolName: null, text: "Tests and lint are still running above." }),
  ];
  await feed(items, {
    summary: row("s-prose-capsule", { source: "acp", resident: workingResident, activity: "working", status: "running" }),
  });
  await until("capsule shows 2 running even after prose", () =>
    (document.querySelector("[data-step-running]")?.textContent ?? "").includes("2 running"),
  );
  assert.ok(document.querySelector("[data-step-running] [data-live]"), "running badge contains LiveDot");

  // Once the turn finishes, the badge disappears.
  await feed(items, {
    summary: row("s-prose-capsule", { source: "acp", resident: { ...workingResident, phase: "idle" }, activity: "idle", status: "idle" }),
  });
  await until("capsule clears running count when turn finishes", () => document.querySelector("[data-step-running]") === null);
  assert.deepEqual(errors, []);
});

test("live StepGroup with N=0 single dot gates on stateLive and live tail (clears on disconnect and detached window)", async (t) => {
  const { unmount, errors, feed, hub, sub } = await open("s-n0-live-dot", "acp");
  t.after(unmount);
  const workingResident = {
    phase: "working", queued: 0, queuedMessages: [], background: 0, awaitingBackground: false, stalled: false,
    tasks: [], turnStartedAt: "2026-12-01T10:00:00Z",
  };
  const mk = (over: Record<string, unknown>) => ({
    role: "assistant", kind: "tool_use", toolName: "read", toolUseId: null, text: "",
    detail: null, meta: null, isError: false, question: null, timestamp: "2026-12-01T10:00:01Z", truncated: false,
    ...over,
  });
  // Four completed calls: `liveTailCut` leaves the 4th outside the fold while
  // the first three fold into a StepGroup (N=0 running calls) tagged `live`.
  const items = [
    said,
    mk({ toolUseId: "n0-1", text: "src/a.ts" }),
    mk({ role: "user", kind: "tool_result", resultOf: "n0-1", text: "ok" }),
    mk({ toolUseId: "n0-2", text: "src/b.ts" }),
    mk({ role: "user", kind: "tool_result", resultOf: "n0-2", text: "ok" }),
    mk({ toolUseId: "n0-3", text: "src/c.ts" }),
    mk({ role: "user", kind: "tool_result", resultOf: "n0-3", text: "ok" }),
    mk({ toolUseId: "n0-4", text: "src/d.ts" }),
    mk({ role: "user", kind: "tool_result", resultOf: "n0-4", text: "ok" }),
    mk({ kind: "thinking", toolName: null, text: "Synthesizing the next step." }),
  ];
  const workingSummary = row("s-n0-live-dot", { source: "acp", resident: workingResident, activity: "working", status: "running" });

  // 1. Connected + working + at live tail -> N=0 single LiveDot lights up on the StepGroup summary.
  await feed(items, { summary: workingSummary });
  await until("N=0 live group shows single LiveDot", () =>
    document.querySelector("[data-step-group] > summary [data-live]") !== null,
  );
  assert.equal(document.querySelector("[data-step-running]") !== null, false, "N=0 shows dot only, not count badge");

  // 2. Feed disconnects (`closed` frame -> stateLive=false) -> single dot clears even though summary still says working.
  const subsBefore = hub.sent.filter((m) => m.type === "sub").length;
  await React.act(async () => {
    hub.frame({ sub, type: "closed" });
    await sleep(30);
  });
  await until("N=0 live group dot clears on disconnect", () =>
    document.querySelector("[data-step-group] > summary [data-live]") === null,
  );

  // 3. Reconnect at live tail -> single dot lights back up.
  await until("reconnected subscription for N=0 live dot", () => hub.sent.filter((m) => m.type === "sub").length > subsBefore, 5000);
  const subMsg = hub.sent.filter((m) => m.type === "sub").at(-1)!;
  const sub2 = (subMsg.feeds as { sub: number }[])[0]!.sub;
  await React.act(async () => {
    hub.frame({
      sub: sub2, type: "snapshot", sig: "live:2", startIndex: 0, endIndex: items.length, totalItems: items.length, items,
      fp: "fp1", prefixFp: "fp0", summary: workingSummary,
      canSend: true, sendBlockReason: null, injection: null, contextTokens: 1000, contextWindow: 200_000,
      claudeRoot: null, account: null, rotation: null, receipts: [], questions: [], permissions: [],
      cliChoice: null,
    });
    await sleep(30);
  });
  await until("N=0 live group dot restores on reconnect", () =>
    document.querySelector("[data-step-group] > summary [data-live]") !== null,
  );

  // 4. Detached history window (endIndex < totalItems -> windowHasMoreAfter=true) -> single dot clears.
  await React.act(async () => {
    hub.frame({
      sub: sub2, type: "snapshot", sig: "live:3", startIndex: 0, endIndex: items.length, totalItems: items.length + 5, items,
      fp: "fp2", prefixFp: "fp0", summary: workingSummary,
      canSend: true, sendBlockReason: null, injection: null, contextTokens: 1000, contextWindow: 200_000,
      claudeRoot: null, account: null, rotation: null, receipts: [], questions: [], permissions: [],
      cliChoice: null,
    });
    await sleep(30);
  });
  await until("N=0 live group dot clears when detached from tail", () =>
    document.querySelector("[data-step-group] > summary [data-live]") === null,
  );
  assert.deepEqual(errors, []);
});

test("ACP capsule count follows runningCallIds and excludes non-latest unpaired non-shell calls", async (t) => {
  const { unmount, errors, feed } = await open("s-acp-count-filter", "acp");
  t.after(unmount);
  const workingResident = {
    phase: "working", queued: 0, queuedMessages: [], background: 0, awaitingBackground: false, stalled: false,
    tasks: [], turnStartedAt: "2026-12-01T10:00:00Z",
  };
  const mk = (over: Record<string, unknown>) => ({
    role: "assistant", kind: "tool_use", toolName: "read", toolUseId: null, text: "",
    detail: null, meta: null, isError: false, question: null, timestamp: "2026-12-01T10:00:01Z", truncated: false,
    ...over,
  });
  // Group holds 2 unpaired tool_use calls: a non-latest unpaired `read` (not in
  // ACP runningCallIds) and a running `shell` (in runningCallIds). Count must be 1.
  const items = [
    said,
    mk({ toolName: "read", toolUseId: "acp-stale-read", text: "src/config.ts" }),
    mk({ toolName: "read", toolUseId: "acp-done-read", text: "src/index.ts" }),
    mk({ role: "user", kind: "tool_result", toolName: "read", resultOf: "acp-done-read", text: "ok" }),
    mk({ toolName: "shell", toolUseId: "acp-live-shell", text: "pnpm test" }),
    mk({ kind: "text", toolName: null, text: "Test run is still in progress above." }),
  ];
  await feed(items, {
    summary: row("s-acp-count-filter", { source: "acp", resident: workingResident, activity: "working", status: "running" }),
  });
  await until("ACP capsule renders running count badge", () => document.querySelector("[data-step-running]") !== null);
  const badgeText = document.querySelector("[data-step-running]")?.textContent?.trim() ?? "";
  assert.equal(badgeText, "1 running", "must count only runningCallIds (1), not all unpaired calls in group (2)");
  assert.deepEqual(errors, []);
});
