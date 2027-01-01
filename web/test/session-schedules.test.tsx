// A session and the scheduled tasks around it, on the page as the app routes
// it and against the preview's device: a message made for later from its menu,
// and what archiving it asks when tasks still send to it.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import type { Schedule } from "../fixtures/datasets/schedules.js";
import { createClock } from "../fixtures/datasets/common.js";
import { createMockServer, type MockServerState } from "../fixtures/mock-transport.js";
import { getScenario } from "../fixtures/scenarios/index.js";
import { localInputOf } from "../src/features/schedule/editor/editor-model.js";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

// Under Node the router runs as on a server, where it follows no navigation; under this name, as in a browser.
process.env.NODE_ENV = "test";
const harness = await bootLiveTest({ act: true, queryBody: true, localStorage: true });

/** The list draws only the rows that fit its box, and here nothing has a size but by this. */
class Sizes {
  constructor(private readonly tell: ResizeObserverCallback) {}
  observe(target: Element) {
    const height = target.getAttribute("class")?.includes("overflow-y-auto") ? 900 : 53;
    const box = [{ blockSize: height, inlineSize: 300 }];
    const contentRect = { x: 0, y: 0, top: 0, left: 0, right: 300, bottom: height, width: 300, height, toJSON() {} };
    this.tell([{ target, contentRect, borderBoxSize: box, contentBoxSize: box, devicePixelContentBoxSize: [] } as unknown as ResizeObserverEntry], this as unknown as ResizeObserver);
  }
  unobserve() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver = Sizes;
(window as unknown as Record<string, unknown>).ResizeObserver = Sizes;
window.HTMLElement.prototype.scrollTo = () => undefined;
window.scrollTo = () => undefined;

const { act } = await import("react");
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { SessionsLayout } = await import("../src/features/sessions/sessions-layout.js");
const { SessionDetail } = await import("../src/features/sessions/session-detail.js");
const { MessageDialogForm } = await import("../src/app/lazy-views.js");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { closeMachine } = await import("../src/lib/machines/registry.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
// Loaded once here, so that no test waits for it.
await Promise.all([MessageDialogForm.preload(), import("../src/features/schedule/session-tasks.js")]);

const { createRootRoute, createRoute, createRouter, createMemoryHistory, Outlet, RouterProvider } = harness.router;
const rootRoute = createRootRoute({
  component: () => (
    <GlobalFeedProvider>
      <Outlet />
      <ConfirmHost />
    </GlobalFeedProvider>
  ),
});
const sessionsRoute = createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: SessionsLayout });
const detailRoute = createRoute({ getParentRoute: () => sessionsRoute, path: "$source/$id", component: SessionDetail });
const settingsRoute = createRoute({ getParentRoute: () => rootRoute, path: "settings", component: () => <p>settings</p> });
const routeTree = rootRoute.addChildren([sessionsRoute.addChildren([detailRoute]), settingsRoute]);

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const $ = <E extends Element = HTMLElement>(selector: string) => document.querySelector<E>(selector);
const $$ = (selector: string) => [...document.querySelectorAll<HTMLElement>(selector)];
const text = (selector: string) => ($(selector)?.textContent ?? "").replace(/\s+/g, " ").trim();
/** What is open; what closed stays in the page here, where no animation ends. */
const items = () => $$('[data-open] [role="menuitem"]');
const options = () => $$('[data-open] [role="option"]');
const QUESTION = '[role="dialog"][data-open]';
const button = (within: string, name: RegExp) => $$(`${within} button`).find((b) => name.test((b.getAttribute("aria-label") ?? b.textContent ?? "").trim()));

async function click(el: Element | null | undefined) {
  assert.ok(el, "nothing to click");
  await act(async () => {
    el.dispatchEvent(new window.PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new window.MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new window.MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
    await sleep(20);
  });
}

async function type(selector: string, value: string) {
  const el = $<HTMLInputElement | HTMLTextAreaElement>(selector);
  assert.ok(el, `no ${selector}`);
  await act(async () => {
    const proto = el instanceof window.HTMLTextAreaElement ? window.HTMLTextAreaElement : window.HTMLInputElement;
    Object.getOwnPropertyDescriptor(proto.prototype, "value")!.set!.call(el, value);
    el.dispatchEvent(new window.Event("input", { bubbles: true }));
    await sleep(5);
  });
}

async function escape(init: KeyboardEventInit = {}) {
  await act(async () => {
    (document.activeElement ?? document.body).dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true, ...init }));
    await sleep(30);
  });
}

async function pick(label: string, option: RegExp) {
  await click($(`[role="combobox"][aria-label="${label}"]`));
  await until(`the options of ${label}`, () => options().length > 0);
  await click(options().find((o) => option.test((o.textContent ?? "").trim())));
  await until(`${label} closed`, () => options().length === 0);
}

const HERE = "claude/sess-checkout-retry";
const THERE = "claude/sess-cache-eviction";

/** An answer that is not there yet; call it to let it come: the device's own, unless `response` is another. */
function held(answers: Opened["answers"], name: string, response: () => Response | undefined | Promise<Response | undefined> = () => undefined) {
  let release = () => {};
  const gate = new Promise<void>((resolve) => (release = resolve));
  answers.set(name, async () => {
    await gate;
    return response();
  });
  return () =>
    act(async () => {
      release();
      await sleep(40);
    });
}
/** What is sent there by the tasks of the preview that go on, in the order the device gives them. */
const SENDING_HERE = ["Stand-up reminder", "Clean up the preview branch"];
/** The strip over the list of sessions. */
const STRIP = '[data-audit-row="notice-bar"]';
const strips = () => $$(STRIP).map((strip) => strip.textContent);
const titleOf = (state: MockServerState, ref: string) => state.sessions.get(ref)!.summary.title!;

interface Opened {
  state: MockServerState;
  asked: { name: string; body: unknown }[];
  /** The requests called `name`. */
  requests: (name: string) => unknown[];
  /** What to answer instead of the device; undefined leaves it to the device. */
  answers: Map<string, () => Response | undefined | Promise<Response | undefined>>;
  path: () => string;
  /** Another page, as a link of the app opens it. */
  go: (to: string) => Promise<void>;
}

async function open(t: TestContext, prepare?: (state: MockServerState) => void, at = HERE): Promise<Opened> {
  const start = getScenario("session-schedules").createState(createClock());
  prepare?.(start);
  const server = createMockServer(start, { replyDelayMs: 0 });
  const asked: Opened["asked"] = [];
  const answers: Opened["answers"] = new Map();
  harness.openLocalMachine({
    ...server.transport,
    fetch: async (request: Request) => {
      const name = `${request.method} ${new URL(request.url, "http://device.test").pathname}`;
      asked.push({ name, body: request.method === "GET" ? null : await request.clone().json().catch(() => null) });
      return (await answers.get(name)?.()) ?? server.transport.fetch(request);
    },
  } as never);
  const routes = createRouter({ routeTree, history: createMemoryHistory({ initialEntries: [`/sessions/${at}`] }) });
  await routes.load();
  const host = harness.container.appendChild(document.createElement("div"));
  const root = harness.createRoot(host);
  const client = new harness.QueryClient({ defaultOptions: { queries: { retry: false } } });
  await act(async () => {
    root.render(
      <harness.QueryClientProvider client={client}>
        <harness.MachineProvider machine={LOCAL}>
          <RouterProvider router={routes} />
        </harness.MachineProvider>
      </harness.QueryClientProvider>,
    );
  });
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
    client.clear();
    server.dispose();
    closeMachine(LOCAL, { evenTheHome: true });
    localStorage.clear();
  });
  await until("the session", () => $('button[aria-label="session actions"]') !== null && $("[data-ctx-row]") !== null);
  return {
    state: server.state,
    asked,
    requests: (name) => asked.filter((r) => r.name === name).map((r) => r.body),
    answers,
    path: () => routes.state.location.href,
    go: (to) =>
      act(async () => {
        void routes.navigate({ to });
        await sleep(30);
      }),
  };
}

const menu = async () => {
  await click($('button[aria-label="session actions"]'));
  await until("the menu", () => items().length > 0);
  return items().map((item) => item.textContent ?? "");
};
const choose = async (name: string) => click(items().find((item) => item.textContent === name));

const LATER = "send a message later";
const MESSAGE = "[data-message-text]";
const SAVE = "[data-schedule-save]";
const openForm = async () => {
  await menu();
  await choose(LATER);
  await until("the form", () => $(MESSAGE) !== null);
};
const onlyTasks = (state: MockServerState, change: (schedule: Schedule) => Schedule | null) => {
  state.schedules = { ...state.schedules, schedules: state.schedules.schedules.map(change).filter((s): s is Schedule => s !== null) };
};

/* ── A message for later ─────────────────────────────────────────────── */

test("a message for later: once, at the next whole hour, to this session, and nothing is asked before", async (t) => {
  const { requests, asked } = await open(t);
  assert.deepEqual(await menu(), ["rename session", LATER, "archive session"]);
  assert.deepEqual(requests("GET /api/schedules"), [], "the entry is known without a request");
  await choose(LATER);
  await until("the form", () => $(MESSAGE) !== null);
  assert.match(text(QUESTION), /to Add jittered retry backoff to checkout webhook/);
  assert.equal($("[data-message-target], [data-composer] [data-schedule-more], [aria-label='reports to'], [aria-label='session title']"), null, "nothing of a new session, no other session to pick");
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, true);
  assert.match(text("[data-schedule-lacks]"), /write the message first/);

  await type(MESSAGE, "  Read the review.\nFix what it found.\n");
  await click($(SAVE));
  await until("saved", () => $("[data-message-scheduled]") !== null);
  const [body, ...more] = requests("POST /api/schedules") as [Record<string, unknown> & { trigger: { at: string } }];
  assert.equal(more.length, 0);
  const at = new Date(body.trigger.at);
  assert.equal(at.getMinutes(), 0);
  const ahead = at.getTime() - Date.now();
  assert.ok(ahead > 14 * 60_000 && ahead <= 75 * 60_000, `${ahead} ms ahead`);
  assert.deepEqual({ ...body, trigger: null }, {
    name: "Read the review.",
    trigger: null,
    action: { kind: "send_message", target: HERE, message: "Read the review.\nFix what it found." },
  });
  assert.match(text("[data-message-scheduled]"), /Scheduled\. Next: (today|tomorrow) \d\d:00\./);
  assert.deepEqual(asked.filter((r) => r.name.startsWith("POST") && r.name.includes("/sessions/")).filter((r) => !/seen|read/.test(r.name)), [], "nothing is sent to it now");
});

test("the way to the scheduled tasks from what was just made, or back to the session", async (t) => {
  const { path } = await open(t);
  await openForm();
  await type(MESSAGE, "Go on.");
  await click($(SAVE));
  await until("saved", () => $("[data-message-done]") !== null);
  await click($("[data-message-done]"));
  assert.equal($(QUESTION), null, "closed, and nothing asked: it is saved");
  assert.match(path(), /^\/sessions\//);

  await openForm();
  assert.equal($<HTMLTextAreaElement>(MESSAGE)?.value, "", "the next one starts empty");
  await type(MESSAGE, "Go on, again.");
  await click($(SAVE));
  await until("saved again", () => $("[data-message-scheduled]") !== null);
  await click(button("[data-message-scheduled]", /^see scheduled tasks$/));
  await until("the settings", () => path().startsWith("/settings"));
  assert.match(path(), /section=scheduled(\+|%20)tasks/);
});

test("again and again, one at a time, and what else is set goes with it", async (t) => {
  const { requests } = await open(t);
  await openForm();
  assert.doesNotMatch(text(QUESTION), /no other is sent/, "a single one has no last one");
  await type(MESSAGE, "What is still open?");
  await pick("how often", /^every week$/);
  assert.match(text(QUESTION), /While the last one still waits in the queue, no other is sent/);
  await pick("when the session is busy", /^skip this one$/);
  await click($("[data-schedule-more] > button"));
  assert.equal($('[role="combobox"][aria-label="the last one still running"]'), null, "only sessions it starts can overlap");
  await type("[data-schedule-name]", "Stand-up");
  await type('[aria-label="at most this many runs"]', "5");
  await click($(SAVE));
  await until("saved", () => $("[data-message-scheduled]") !== null);
  const [body] = requests("POST /api/schedules") as [Record<string, unknown>];
  const hour = (body.trigger as { cron: string }).cron.split(" ")[1];
  assert.deepEqual(body, {
    name: "Stand-up",
    trigger: { cron: `0 ${hour} * * 1-5` },
    maxRuns: 5,
    action: { kind: "send_message", target: HERE, message: "What is still open?", ifBusy: "skip" },
  });
});

test("a device or a session that takes no such message has no entry", async (t) => {
  await t.test("the last release without them", async (t) => {
    const { requests } = await open(t, (state) => {
      state.serverInfo = { ...state.serverInfo, serverVersion: "0.2.160" };
    });
    assert.deepEqual(await menu(), ["rename session", "archive session"]);
    assert.deepEqual(requests("GET /api/schedules"), []);
  });
  await t.test("the release after it", async (t) => {
    await open(t, (state) => {
      state.serverInfo = { ...state.serverInfo, serverVersion: "0.2.161" };
    });
    assert.ok((await menu()).includes(LATER));
  });
  await t.test("a session made outside Droppen", async (t) => {
    await open(t, (state) => {
      state.sessions.get(HERE)!.summary.scope = "external";
    });
    assert.ok(!(await menu()).includes(LATER));
  });
});

test("closing it asks once there is something to lose, and only then", async (t) => {
  await open(t);
  await openForm();
  await escape();
  assert.equal($(QUESTION), null, "nothing was filled in");

  await openForm();
  await type(MESSAGE, "Half a thought");
  for (const its of [{ isComposing: true }, { keyCode: 229 }]) {
    await escape(its);
    assert.equal($$(QUESTION).length, 1, "the input method's own Esc closes its candidates");
  }
  await escape();
  await until("the question", () => $$(QUESTION).length === 2);
  assert.match($$(QUESTION)[1]!.textContent ?? "", /Leave without saving\?/);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "keep editing"));
  await until("the form alone", () => $$(QUESTION).length === 1);
  assert.equal($<HTMLTextAreaElement>(MESSAGE)?.value, "Half a thought");

  await click(button(QUESTION, /^cancel$/));
  await until("the question again", () => $$(QUESTION).length === 2);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "leave"));
  await until("both closed", () => $$(QUESTION).length === 0);
});

test("another page asks too, and leaving means leaving", async (t) => {
  const { go, path } = await open(t);
  await openForm();
  await type(MESSAGE, "Half a thought");
  await go("/settings");
  await until("the question", () => $$(QUESTION).length === 2);
  assert.match($$(QUESTION)[1]!.textContent ?? "", /Leave without saving\?/);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "keep editing"));
  await until("the form alone", () => $$(QUESTION).length === 1);
  assert.equal(path(), `/sessions/${HERE}`);
  assert.equal($<HTMLTextAreaElement>(MESSAGE)?.value, "Half a thought");
  await go("/settings");
  await until("the question again", () => $$(QUESTION).length === 2);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "leave"));
  await until("the other page", () => path() === "/settings");
});

// Where the saving has got to × where the person is. The last row is a session archived somewhere else meanwhile.
const CREATE = "POST /api/schedules";
const inDialog = (selector: string) => $$(QUESTION).find((dialog) => dialog.querySelector(selector));
const answerLeaving = async (label: string) => {
  const open = $$(QUESTION).length;
  await click($$(`${QUESTION} button`).find((b) => b.textContent === label));
  await until("the question gone", () => $$(QUESTION).length < open);
};
const SAVES: Record<string, { answer?: () => Response | undefined; form: () => void; made: number }> = {
  "not back yet": {
    form: () => {
      assert.ok(inDialog(MESSAGE));
      assert.equal($<HTMLButtonElement>(SAVE)?.disabled, true);
      assert.equal($("[data-save-trouble]"), null);
    },
    made: 0,
  },
  saved: { answer: () => undefined, form: () => assert.ok(inDialog("[data-message-scheduled]")), made: 1 },
  "refused, the session archived meanwhile": {
    answer: () => Response.json({ error: `the session ${HERE} is archived` }, { status: 409 }),
    form: () => {
      assert.match(text("[data-save-trouble]"), /It was not saved: the session .* is archived/);
      assert.equal($<HTMLTextAreaElement>(MESSAGE)?.value, "Go on.");
      assert.equal($<HTMLButtonElement>(SAVE)?.disabled, false);
    },
    made: 0,
  },
};
const LEAVING: Record<string, { by: (opened: Opened) => Promise<void>; at: string }> = {
  "closing it": { by: () => escape(), at: HERE },
  "another session": { by: ({ go }) => go(`/sessions/${THERE}`), at: THERE },
};
for (const [what, { answer, form, made }] of Object.entries(SAVES)) {
  const start = async (t: TestContext) => {
    const opened = await open(t);
    const before = opened.state.schedules.schedules.length;
    await openForm();
    await type(MESSAGE, "Go on.");
    const release = held(opened.answers, CREATE, answer);
    await click($(SAVE));
    await until("the request", () => opened.requests(CREATE).length === 1);
    /** What has come back by then has, and longer than anything here waits. */
    const back = async () => {
      if (answer) await release();
    };
    const settled = async () => {
      await act(async () => void (await sleep(200)));
      assert.equal(opened.state.schedules.schedules.length - before, made, "what goes to the device is the same from anywhere");
      assert.equal(opened.requests(CREATE).length, 1);
    };
    return { ...opened, back, settled };
  };
  test(`a message that is ${what} × on the form`, async (t) => {
    const { back, settled } = await start(t);
    await back();
    await settled();
    assert.equal($$(QUESTION).length, 1);
    form();
  });
  for (const [way, { by, at }] of Object.entries(LEAVING)) {
    const asked = async (opened: Opened) => {
      await by(opened);
      await until("the question", () => $$(QUESTION).length === 2);
    };
    test(`a message that is ${what} × ${way}, being asked`, async (t) => {
      const opened = await start(t);
      await asked(opened);
      await opened.back();
      await opened.settled();
      assert.equal($$(QUESTION).length, 2);
      assert.match($$(QUESTION)[1]!.textContent ?? "", /It is still being saved\. Leave now/);
      assert.ok(inDialog(MESSAGE), "the form is under it");
      assert.equal(opened.path(), `/sessions/${HERE}`);
    });
    test(`a message that is ${what} × ${way}, and staying`, async (t) => {
      const opened = await start(t);
      await asked(opened);
      await opened.back();
      await answerLeaving("wait here");
      await opened.settled();
      assert.equal($$(QUESTION).length, 1);
      assert.equal(opened.path(), `/sessions/${HERE}`);
      form();
    });
    for (const [when, first] of [["and leaving", false], ["gone before", true]] as const) {
      test(`a message that is ${what} × ${way}, ${when}`, async (t) => {
        const opened = await start(t);
        await asked(opened);
        if (!first) await opened.back();
        await answerLeaving("leave");
        await until("the form gone", () => $$(QUESTION).length === 0);
        if (first) await opened.back();
        await opened.settled();
        assert.equal($$(QUESTION).length, 0, "nothing comes up where the person is now");
        assert.equal(opened.path(), `/sessions/${at}`);
      });
    }
  }
}

test("another session opened over what was just scheduled: nothing of it goes along", async (t) => {
  const { go, path } = await open(t);
  await openForm();
  await type(MESSAGE, "Go on.");
  await click($(SAVE));
  await until("saved", () => inDialog("[data-message-scheduled]") !== undefined);
  await go(`/sessions/${THERE}`);
  await until("the other one", () => path() === `/sessions/${THERE}`);
  assert.equal($$(QUESTION).length, 0);
  await until("its page", () => $('button[aria-label="session actions"]') !== null);
  await openForm();
  assert.equal($<HTMLTextAreaElement>(MESSAGE)?.value, "");
});

test("what cannot be sent is said, and what was written stays", async (t) => {
  const { answers, requests } = await open(t);
  await openForm();
  // Three bytes each: over the limit in bytes, well under it in letters.
  await type(MESSAGE, "字".repeat(5_462));
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, true);
  assert.match(text("[data-schedule-lacks]"), /too long: at most 16 KB/);
  await type(MESSAGE, "字".repeat(5_461));
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, false);

  await type('[aria-label="date and time"]', localInputOf(Date.now() - 3_600_000));
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, true);
  assert.match(text("[data-schedule-lacks]"), /that time has already passed/);
  await type('[aria-label="date and time"]', localInputOf(Date.now() + 7_200_000));

  answers.set("POST /api/schedules", () => Response.json({ error: `target session not found: ${HERE}` }, { status: 404 }));
  await type(MESSAGE, "Go on.");
  await click($(SAVE));
  await until("why", () => $("[data-save-trouble]") !== null);
  assert.match(text("[data-save-trouble]"), /It was not saved: a session this task sends to is no longer there/);
  assert.equal($<HTMLTextAreaElement>(MESSAGE)?.value, "Go on.");
  answers.clear();
  await click($(SAVE));
  await until("saved", () => $("[data-message-scheduled]") !== null);
  assert.equal(requests("POST /api/schedules").length, 2);
});

/* ── Archiving a session tasks still send to ─────────────────────────── */

const ARCHIVE = `POST /api/sessions/${HERE}/archive`;
const NOTICE = /Scheduled tasks still send or report here \((\d+)\): (.*?)\. What they send does not arrive while it is archived\./;
const named = () => {
  const [, n, names] = NOTICE.exec(text(QUESTION)) ?? [];
  assert.ok(names, `no notice in: ${text(QUESTION)}`);
  assert.equal(Number(n), names.split(", ").length);
  return names.split(", ");
};
const archiveHere = async () => {
  await menu();
  await choose("archive session");
};
/** The row's or the folder's own menu in the list. */
async function rowMenu(row: string) {
  await until(`row ${row}`, () => $(`[data-ctx-row="${row}"]`) !== null);
  const el = $(`[data-ctx-row="${row}"]`);
  assert.ok(el, `no row ${row}`);
  await act(async () => {
    el.dispatchEvent(new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 50, clientY: 80 }));
    await sleep(30);
  });
  await until("the row's menu", () => items().length > 0);
}

/** Wait for directory grouping to render the folder header ending with `suffix`. */
async function folderRow(suffix: string): Promise<string> {
  let folder: string | undefined;
  await until(`folder ${suffix}`, () => {
    folder = $$("[data-ctx-row]")
      .map((el) => el.dataset.ctxRow!)
      .find((row) => row.startsWith("h:") && row.endsWith(suffix));
    return folder !== undefined;
  });
  return folder!;
}

test("archiving from the session's page: the tasks that go on sending to it are named first", async (t) => {
  const { requests } = await open(t);
  await archiveHere();
  await until("the question", () => $(QUESTION) !== null);
  assert.deepEqual(named(), SENDING_HERE);
  await click(button(QUESTION, /^cancel$/));
  await until("answered", () => $(QUESTION) === null);
  assert.deepEqual(requests(ARCHIVE), []);

  await archiveHere();
  await until("the question", () => $(QUESTION) !== null);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "archive"));
  await until("archived", () => requests(ARCHIVE).length === 1);
});

test("which tasks count: those that run, or will once approved, whichever way they tell it", async (t) => {
  const { state } = await open(t);
  const [message] = state.schedules.schedules.filter((s) => s.action.kind === "send_message" && s.action.target === HERE);
  const [report] = state.schedules.schedules.filter((s) => s.action.kind === "start_session" && s.action.reportTo === HERE);
  assert.ok(message && report && report.action.kind === "start_session");
  const quiet = { ...report, notifyOnFailure: null, action: { ...report.action, reportTo: null } };
  const waits = (then: Schedule["state"]) => ({ askedAt: report.createdAt, askedBy: "codex/x", changed: ["created"], then });
  state.schedules = {
    ...state.schedules,
    schedules: [
      { ...message, id: "a", name: "sends" },
      { ...report, id: "b", name: "reports" },
      { ...quiet, id: "c", name: "tells of failures", notifyOnFailure: HERE },
      { ...quiet, id: "d", name: "is about something else" },
      { ...message, id: "e", name: "is switched off", state: "paused" },
      { ...message, id: "f", name: "is done", state: "completed" },
      { ...message, id: "g", name: "has ended", state: "expired" },
      { ...report, id: "h", name: "will once approved", state: "needs_approval", approval: waits("active") },
      { ...report, id: "i", name: "stays off once approved", state: "needs_approval", approval: waits("paused") },
    ],
  };
  await archiveHere();
  await until("the question", () => $(QUESTION) !== null);
  assert.deepEqual(named(), ["sends", "reports", "tells of failures", "will once approved"]);
});

test("many of them are counted, and the first few named", async (t) => {
  const { state } = await open(t);
  const [message] = state.schedules.schedules.filter((s) => s.action.kind === "send_message" && s.action.target === HERE);
  state.schedules = { ...state.schedules, schedules: Array.from({ length: 7 }, (_, i) => ({ ...message!, id: `n-${i}`, name: `task ${i + 1}` })) };
  await archiveHere();
  await until("the question", () => $(QUESTION) !== null);
  assert.match(text(QUESTION), /here \(7\): task 1, task 2, task 3, task 4, task 5…\. What/);
});

// What the device says of its tasks × whether the person is still there to be asked.
const NO_ANSWER = new Promise<undefined>(() => {});
const LISTS: Record<string, { prepare?: (state: MockServerState) => void; answer?: () => Response | undefined | Promise<Response | undefined>; asks?: true }> = {
  "some that send to it": { asks: true },
  "none that sends to it": {
    prepare: (state) => onlyTasks(state, (s) => (s.action.kind === "send_message" ? null : { ...s, notifyOnFailure: null, action: { ...s.action, reportTo: null } as Schedule["action"] })),
  },
  "no such route": { prepare: (state) => (state.schedulesRoute = "absent") },
  "no such route, through the account": { answer: () => Response.json({ error: "not_offered" }, { status: 403 }) },
  "an error": { prepare: (state) => (state.schedulesRoute = "error") },
  "nothing, the request never got there": { answer: () => Promise.reject(new TypeError("Failed to fetch")) },
  "nothing for a long time": { answer: () => NO_ANSWER },
};
for (const [what, { prepare, answer, asks }] of Object.entries(LISTS)) {
  for (const gone of [false, true]) {
    test(`archiving, and the device has ${what} × ${gone ? "gone to another session meanwhile" : "still there"}`, async (t) => {
      const { state, answers, requests, go, path } = await open(t, prepare);
      const release = held(answers, "GET /api/schedules", answer);
      const from = Date.now();
      await archiveHere();
      if (gone) {
        await go(`/sessions/${THERE}`);
        await until("the other session", () => path() === `/sessions/${THERE}`);
      }
      assert.deepEqual(requests(ARCHIVE), [], "not before the tasks are known, or were waited for");
      await release();
      if (!asks) await until("archived", () => requests(ARCHIVE).length === 1, 5_000);
      assert.ok(Date.now() - from < 4_000);
      await act(async () => void (await sleep(200)));
      assert.equal(requests(ARCHIVE).length, asks ? 0 : 1);
      assert.equal($$(QUESTION).length, asks && !gone ? 1 : 0);
      assert.deepEqual(
        strips(),
        asks && gone ? [`Not archived: ${titleOf(state, HERE)}. Scheduled tasks still send or report there (2).`] : [],
        "said when it was not archived, and only then",
      );
      assert.equal(path(), gone ? `/sessions/${THERE}` : asks ? `/sessions/${HERE}` : "/sessions");
    });
  }
}

test("while archiving is being asked about", async (t) => {
  const asked = async (t: TestContext) => {
    const opened = await open(t);
    await archiveHere();
    await until("the question", () => $(QUESTION) !== null);
    return opened;
  };
  const archive = () => click($$(`${QUESTION} button`).find((b) => b.textContent === "archive"));
  await t.test("nobody leaves from under it", async (t) => {
    const { go, path, requests } = await asked(t);
    await go(`/sessions/${THERE}`);
    assert.equal(path(), `/sessions/${HERE}`);
    assert.deepEqual(named(), SENDING_HERE);
    await click(button(QUESTION, /^cancel$/));
    await until("answered", () => $(QUESTION) === null);
    assert.deepEqual(requests(ARCHIVE), []);
    await go(`/sessions/${THERE}`);
    assert.equal(path(), `/sessions/${THERE}`, "and then one does");
  });
  await t.test("a task changed and another deleted elsewhere: the answer holds, and no task is touched", async (t) => {
    const { state, asked: sent, requests } = await asked(t);
    onlyTasks(state, (s) => (s.name === SENDING_HERE[0] ? null : s.name === SENDING_HERE[1] ? { ...s, name: "Renamed", state: "paused" } : s));
    const now = JSON.stringify(state.schedules);
    await archive();
    await until("archived", () => requests(ARCHIVE).length === 1);
    await act(async () => void (await sleep(50)));
    assert.equal($(QUESTION), null, "one question");
    assert.equal(JSON.stringify(state.schedules), now);
    assert.ok(!sent.some((r) => /^(PATCH|DELETE|POST) \/api\/schedules/.test(r.name)));
  });
  await t.test("the session archived elsewhere: what the device says to that is shown", async (t) => {
    const { answers, path } = await asked(t);
    answers.set(ARCHIVE, () => Response.json({ error: "session not found" }, { status: 404 }));
    await archive();
    await until("why", () => /archive failed: session not found/.test(document.body.textContent ?? ""));
    assert.equal($(QUESTION), null);
    assert.equal(path(), `/sessions/${HERE}`);
  });
});

/** Another task, that sends to the other session. */
const oneForThere = (state: MockServerState, part: Partial<Schedule> = {}) => {
  const [message] = state.schedules.schedules.filter((s) => s.action.kind === "send_message" && s.action.target === HERE);
  state.schedules = { ...state.schedules, schedules: [...state.schedules.schedules, { ...message!, id: "there", name: "For the other", action: { ...message!.action, target: THERE } as Schedule["action"], ...part }] };
};

test("two archived from the list, and gone from it before either could be asked about: one notice for both, there when the list is", async (t) => {
  // It tells the first one of its failures too: a task of both, counted once.
  const { state, answers, requests, go, path } = await open(t, (state) => oneForThere(state, { notifyOnFailure: HERE }));
  const release = held(answers, "GET /api/schedules");
  for (const ref of [HERE, THERE]) {
    await rowMenu(`local|${ref}`);
    await choose("archive session");
  }
  await go("/settings");
  await until("another page", () => $("[data-ctx-row]") === null);
  await release();
  assert.equal(path(), "/settings");
  assert.equal($$(QUESTION).length, 0);
  await go("/sessions");
  await until("the notice", () => strips().length > 0);
  assert.deepEqual(strips(), [`Not archived: ${titleOf(state, HERE)}, ${titleOf(state, THERE)}. Scheduled tasks still send or report there (3).`]);
  assert.deepEqual([...requests(ARCHIVE), ...requests(`POST /api/sessions/${THERE}/archive`)], []);

  // One of them archived again after all: the notice is about the other.
  await rowMenu(`local|${HERE}`);
  await choose("archive session");
  await until("the question", () => $(QUESTION) !== null);
  assert.deepEqual(strips(), [`Not archived: ${titleOf(state, THERE)}. Scheduled tasks still send or report there (1).`]);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "archive"));
  await until("archived", () => requests(ARCHIVE).length === 1);

  // Read and dismissed, it is over.
  await click($(`${STRIP} button`));
  assert.deepEqual(strips(), []);
  await go("/settings");
  await until("another page", () => $("[data-ctx-row]") === null);
  await go("/sessions");
  await until("the list", () => $("[data-ctx-row]") !== null);
  assert.deepEqual(strips(), []);
});

test("a notice that was dismissed is not said again with the next one", async (t) => {
  const { state, answers, go } = await open(t, oneForThere);
  for (const [ref, next] of [[HERE, THERE], [THERE, HERE]] as const) {
    const release = held(answers, "GET /api/schedules");
    await archiveHere();
    await go(`/sessions/${next}`);
    await release();
    await until("the notice", () => strips().length > 0);
    assert.deepEqual(strips(), [`Not archived: ${titleOf(state, ref)}. Scheduled tasks still send or report there (${ref === HERE ? 2 : 1}).`]);
    await click($(`${STRIP} button`));
    assert.deepEqual(strips(), []);
  }
});

test("two sessions archived from the list one right after the other: each is asked about by its name", async (t) => {
  const { requests, answers, state } = await open(t, oneForThere);
  const release = held(answers, "GET /api/schedules");
  for (const ref of [HERE, THERE]) {
    await rowMenu(`local|${ref}`);
    await choose("archive session");
  }
  await release();
  await until("the first question", () => text(QUESTION).includes(titleOf(state, HERE)));
  assert.deepEqual(named(), SENDING_HERE);
  await click(button(QUESTION, /^cancel$/));
  await until("the second", () => text(QUESTION).includes(titleOf(state, THERE)));
  assert.deepEqual(named(), ["For the other"]);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "archive"));
  await until("archived", () => requests(`POST /api/sessions/${THERE}/archive`).length === 1);
  assert.deepEqual(requests(ARCHIVE), []);
});

test("archiving from the list asks the same, once however often it is pressed", async (t) => {
  const { requests, answers, state } = await open(t);
  let answer = () => {};
  answers.set("GET /api/schedules", () => new Promise((resolve) => (answer = () => resolve(Response.json(state.schedules)))));
  await rowMenu(`local|${HERE}`);
  await choose("archive session");
  await rowMenu(`local|${HERE}`);
  await choose("archive session");
  assert.equal(requests("GET /api/schedules").length, 1);
  await act(async () => {
    answer();
    await sleep(20);
  });
  await until("the question", () => $(QUESTION) !== null);
  assert.deepEqual(named(), SENDING_HERE);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "archive"));
  await until("archived", () => requests(ARCHIVE).length === 1);
  await act(async () => void (await sleep(50)));
  assert.equal($(QUESTION), null, "one question");
  assert.equal(requests(ARCHIVE).length, 1);
});

test("a whole folder, and gone from the list before the question: it is asked nowhere, and nothing is archived", async (t) => {
  for (const tasks of [true, false]) {
    await t.test(tasks ? "tasks send to one of them" : "no task sends there", async (t) => {
      const { state, asked, answers, go } = await open(t, (state) => {
        state.sessions.get(HERE)!.summary.pinned = false;
        if (!tasks) state.schedules = { ...state.schedules, schedules: [] };
      });
      const release = held(answers, "GET /api/schedules");
      await rowMenu(await folderRow("/shop-api"));
      await choose("archive all (2)");
      await go("/settings");
      await until("another page", () => $("[data-ctx-row]") === null);
      await release();
      assert.equal($$(QUESTION).length, 0);
      await go("/sessions");
      await until("the list", () => $("[data-ctx-row]") !== null);
      assert.ok(!asked.some((r) => r.name.endsWith("/archive")));
      assert.equal(strips().length, tasks ? 1 : 0);
      // Both of them stayed, whichever the tasks send to.
      const named = [...state.sessions.keys()].filter((ref) => strips()[0]?.includes(titleOf(state, ref)));
      assert.equal(named.length, tasks ? 2 : 0);
      assert.equal(named.includes(HERE), tasks);
    });
  }
});

test("archiving a whole folder: the tasks are added to the question it always asked", async (t) => {
  const { requests } = await open(t, (state) => {
    // Out of the pinned ones, into its folder.
    state.sessions.get(HERE)!.summary.pinned = false;
  });
  await rowMenu(await folderRow("/shop-api"));
  await choose("archive all (2)");
  await until("the question", () => $(QUESTION) !== null);
  assert.equal($$(QUESTION).length, 1);
  assert.match(text(QUESTION), /Archive all 2 sessions under "shop-api"\?/);
  assert.deepEqual(named(), SENDING_HERE);
  await click($$(`${QUESTION} button`).find((b) => b.textContent === "archive"));
  await until("archived", () => requests(ARCHIVE).length === 1);
  await act(async () => void (await sleep(50)));
  assert.equal($(QUESTION), null, "no second question");
});
