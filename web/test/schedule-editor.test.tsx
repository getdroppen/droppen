// The schedule form against the preview's device: what a new task and an edit
// send, what a pick here must never write, and every way a save can end.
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
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

// Under Node the router runs as on a server, where it follows no navigation; under this name, as in a browser.
process.env.NODE_ENV = "test";
const harness = await bootLiveTest({ act: true, queryBody: true, localStorage: true, resizeObserver: true });
const { act } = await import("react");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { createGlobalFeedStore, GlobalFeedContext } = await import("../src/app/global-feed.js");
const { closeMachine } = await import("../src/lib/machines/registry.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { writeNewSessionDraft, EMPTY_NEW_SESSION_DRAFT } = await import("../src/features/sessions/new-session.js");

type Transport = import("../src/lib/transport/index.js").Transport;
type FeedContent = Parameters<typeof createGlobalFeedStore>[1];

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const $ = <E extends Element = HTMLElement>(selector: string) => document.querySelector<E>(selector);
const $$ = (selector: string) => [...document.querySelectorAll<HTMLElement>(selector)];
const text = (selector: string) => ($(selector)?.textContent ?? "").replace(/\s+/g, " ").trim();
const named = (within: string, name: RegExp) => $$(`${within} button`).find((b) => name.test((b.getAttribute("aria-label") ?? b.textContent ?? "").trim()));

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

async function key(name: string) {
  await act(async () => {
    const at = document.activeElement ?? document.body;
    at.dispatchEvent(new window.KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true }));
    at.dispatchEvent(new window.KeyboardEvent("keyup", { key: name, bubbles: true, cancelable: true }));
    await sleep(20);
  });
}

/** The options of the list that is open; one that closed stays in the page here, where no animation ends. */
const options = () => $$('[data-open] [role="option"]');

/** The option's own label, apart from any trailing plain-language hint. */
const optionLabel = (o: HTMLElement) => {
  const text = (o.textContent ?? "").trim();
  const hint = o.querySelector("[data-option-hint]")?.textContent?.trim();
  return hint && text.endsWith(hint) ? text.slice(0, -hint.length).trim() : text;
};

/** Pick `option` in the select called `label`. */
async function pick(label: string, option: RegExp) {
  await click($(`[role="combobox"][aria-label="${label}"]`));
  await until(`the options of ${label}`, () => options().length > 0);
  const wanted = options().find((o) => option.test(optionLabel(o)));
  assert.ok(wanted, `no ${option} in ${label}: ${options().map((o) => o.textContent)}`);
  await click(wanted);
  await until(`${label} closed`, () => options().length === 0);
}

const harnessRouter = harness.router;
/** Where the page is, and how to leave it as the rest of the app does. */
let app: ReturnType<typeof harnessRouter.useRouter>;
/** The settings, and another page to be on. */
function Pages() {
  app = harnessRouter.useRouter();
  const path = harnessRouter.useRouterState({ select: (s) => (s.resolvedLocation ?? s.location).pathname });
  return path === "/elsewhere" ? <p data-elsewhere="" /> : <ScheduleSection />;
}
const go = (to: string) =>
  act(async () => {
    app.history.push(to);
    await sleep(20);
  });
const elsewhereNow = () => $("[data-elsewhere]") !== null;

/** An answer that is not there yet; call it to let it come: the device's own, unless `response` is another. */
function held(answers: Opened["answers"], name: string, response: () => Response | undefined = () => undefined) {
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

interface Sent {
  name: string;
  body: Record<string, unknown> | null;
}

interface Opened {
  state: MockServerState;
  sent: Sent[];
  /** What was asked to be changed, reads left out. */
  writes: () => Sent[];
  /** What to answer instead of the device; undefined leaves it to the device. */
  answers: Map<string, () => Response | undefined | Promise<Response | undefined>>;
  task: (id: string) => Schedule;
  errors: unknown[];
  /** The page's next regular look at the device. */
  refresh: () => Promise<void>;
}

async function open(t: TestContext, schedule: string, prepare?: (state: MockServerState) => void): Promise<Opened> {
  const state = getScenario("settings-schedules").createState(createClock());
  prepare?.(state);
  const server = createMockServer(state, { replyDelayMs: 0 });
  const sent: Sent[] = [];
  const answers: Opened["answers"] = new Map();
  harness.openLocalMachine({
    ...server.transport,
    fetch: async (request: Request) => {
      const name = `${request.method} ${new URL(request.url, "http://device.test").pathname}`;
      const body = request.method === "GET" ? null : await request.clone().json().catch(() => null);
      sent.push({ name, body });
      return (await answers.get(name)?.()) ?? server.transport.fetch(request);
    },
    openSocket: harness.noopSocket,
  } as Transport);
  const feed = createGlobalFeedStore(LOCAL, {
    connected: true,
    failed: false,
    settings: state.serverInfo,
    sessions: [...state.sessions.values()].map((record) => record.summary),
  } as FeedContent);
  const page = await harness.mountTree(
    <GlobalFeedContext.Provider value={feed}>
      <Pages />
      <ConfirmHost />
    </GlobalFeedContext.Provider>,
    { withRouter: true, initialEntries: [`/settings?section=scheduled+tasks&schedule=${encodeURIComponent(schedule)}`], flushMs: 40 },
  );
  t.after(() => {
    page.unmount();
    server.dispose();
    closeMachine(LOCAL, { evenTheHome: true });
    localStorage.clear();
  });
  return {
    state: server.state,
    sent,
    writes: () => sent.filter((s) => !s.name.startsWith("GET")),
    answers,
    task: (id) => {
      const found = server.state.schedules.schedules.find((s) => s.id === id);
      assert.ok(found, `no ${id}`);
      return found;
    },
    errors: page.errors,
    refresh: () => act(async () => void (await page.queryClient.refetchQueries())),
  };
}

const FORM = "[data-schedule-editor=new], [data-schedule-editor=edit]";
const PROMPT = "[data-composer] textarea";
const SAVE = "[data-schedule-save]";
const DIALOG = '[role="dialog"]';
/** The form, with the models and the logins in. */
const ready = () => until("the form", () => $(FORM) !== null && !/loading/.test(text(FORM)) && $('[role="combobox"][aria-label="model"]') !== null);
const onList = () => until("the list", () => $("[data-schedules-page=list]") !== null);
const answer = async (label: RegExp) => {
  await until("the question", () => $(DIALOG) !== null);
  await click(named(DIALOG, label));
  await until("the question gone", () => $(DIALOG) === null);
};
/** Somebody else's change, on the device. */
const elsewhere = (state: MockServerState, id: string, change: (schedule: Schedule) => Schedule) => {
  state.schedules = {
    ...state.schedules,
    schedules: state.schedules.schedules.map((s) => (s.id === id ? { ...change(s), updatedAt: new Date(Date.now() + 1000).toISOString() } : s)),
  };
};

test("a new task: the new session's choices, and one request with what is shown", async (t) => {
  const { writes, state } = await open(t, "new");
  await ready();
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, true);
  assert.match(text("[data-schedule-lacks]"), /say what to do first/);
  assert.equal($("[data-schedule-editor] [data-attachments-strip], [data-schedule-editor] input[type=file]"), null, "text only");

  await type(PROMPT, "Check the lockfile.\nThen report.");
  await pick("how often", /^every week$/);
  await click($('[data-weekday="3"]'));
  await click($(`[data-directory$="/docs-site"]`));
  await click($(SAVE));
  await onList();
  const [made, ...others] = writes();
  assert.deepEqual(others, []);
  assert.equal(made?.name, "POST /api/schedules");
  const { action, ...rest } = made!.body as { action: Record<string, unknown> };
  assert.deepEqual(rest, { name: "Check the lockfile.", trigger: { cron: "0 9 * * 1,2,4,5" } });
  assert.deepEqual(
    { ...action, model: typeof action.model, effort: typeof action.effort },
    {
      kind: "start_session",
      source: "claude",
      // What is shown is what is saved; the login is left to the device, as in a new session.
      model: "string",
      effort: "string",
      permission: "auto",
      cwd: "/Users/alex/code/docs-site",
      prompt: "Check the lockfile.\nThen report.",
    },
  );
  assert.ok(state.schedules.schedules.some((s) => s.name === "Check the lockfile."));
});

test("no pick in the form reaches the new session: not its draft, not what the next one opens with", async (t) => {
  writeNewSessionDraft(localStorage, LOCAL, { ...EMPTY_NEW_SESSION_DRAFT, text: "Half a thought", cwd: "/Users/alex/code/shop-api" });
  const stored = () => JSON.stringify(Object.entries({ ...localStorage, ...Object.fromEntries(Array.from({ length: localStorage.length }, (_, i) => [localStorage.key(i), localStorage.getItem(localStorage.key(i)!)])) }));
  const before = stored();
  assert.match(before, /Half a thought/);
  const { writes, state } = await open(t, "new");
  await ready();
  const prefs = JSON.stringify(state.composerPrefs);
  assert.equal($<HTMLTextAreaElement>(PROMPT)?.value, "", "the draft is not the task's");
  await type(PROMPT, "Every pick there is.");
  await pick("model", /Opus/);
  await pick("effort", /^high$/);
  await pick("permission", /^plan$/);
  await click($(`[data-directory$="/docs-site"]`));
  await pick("agent", /^Codex$/);
  await until("Codex's models", () => $('[role="combobox"][aria-label="model"]') !== null);
  await pick("permission", /^read-only$/);
  await click($(SAVE));
  await onList();
  assert.deepEqual(writes().map((w) => w.name), ["POST /api/schedules"]);
  assert.equal(JSON.stringify(state.composerPrefs), prefs);
  assert.equal(stored(), before);
});

test("an edit sends what was changed and nothing else, after reading the task again", async (t) => {
  const { sent, writes, task } = await open(t, "sched-once-cleanup");
  await ready();
  const was = task("sched-once-cleanup");
  assert.equal($<HTMLTextAreaElement>(PROMPT)?.value, was.action.kind === "start_session" ? was.action.prompt : "");
  assert.equal($("[data-when-field]")?.dataset.whenField, "once");
  sent.length = 0;
  await click(named("[data-schedule-more]", /more options/));
  await type("[data-schedule-name]", "Another name");
  await click($(SAVE));
  await onList();
  assert.deepEqual(writes(), [{ name: "PATCH /api/schedules/sched-once-cleanup", body: { name: "Another name" } }]);
  const [read, write] = [sent.findIndex((s) => s.name === "GET /api/schedules"), sent.findIndex((s) => s.name.startsWith("PATCH"))];
  assert.ok(read >= 0 && read < write);
});

test("nothing changed: nothing is sent, and the list is back", async (t) => {
  const { writes } = await open(t, "sched-hourly-audit");
  await ready();
  await click($(SAVE));
  await onList();
  assert.deepEqual(writes(), []);
});

test("a task whose agent is gone from the device keeps it until another is picked", async (t) => {
  const { writes, task } = await open(t, "sched-build-runner");
  await until("the form", () => $(FORM) !== null);
  await until("the notice", () => /docs-agent, which this device does not have any more/.test(text(FORM)));
  assert.match($('[data-chip="agent"]')?.textContent ?? "", /docs-agent/);
  await type(PROMPT, "Build it twice.");
  await click($(SAVE));
  await onList();
  assert.deepEqual(writes()[0]?.body, { action: { ...task("sched-build-runner").action, prompt: "Build it twice." } });
  const { action } = task("sched-build-runner");
  assert.deepEqual([action.kind === "start_session" && action.source, action.kind === "start_session" && action.acpAgent], ["acp", "docs-agent"]);
});

test("a login that is gone is said, and kept until another is picked", async (t) => {
  const { writes, task } = await open(t, "sched-once-cleanup", (state) => {
    state.accounts = { ...state.accounts, accounts: state.accounts.accounts.filter((a) => a.id !== "acct-claude-work") };
  });
  await ready();
  await until("the notice", () => /account this task names is not on this device/.test(text(FORM)));
  await type(PROMPT, "Again.");
  await click($(SAVE));
  await onList();
  assert.equal((writes()[0]?.body?.action as { account?: string }).account, "acct-claude-work");
  assert.equal(task("sched-once-cleanup").action.kind, "start_session");
});

test("changed somewhere else: nothing is sent, what changed is listed, and mine can go on top", async (t) => {
  const { state, writes, task } = await open(t, "sched-daily-digest");
  await ready();
  await type(PROMPT, "Mine.");
  elsewhere(state, "sched-daily-digest", (s) => ({ ...s, name: "Theirs", overlap: "allow", action: { ...s.action, title: "Their title" } as Schedule["action"] }));
  await click($(SAVE));
  await until("what changed", () => $("[data-save-trouble]") !== null);
  assert.deepEqual(writes(), []);
  assert.deepEqual($$("[data-changed-field]").map((li) => li.textContent), [
    "name: Daily dependency check → Theirs",
    "the last one still running: skip this one → start another beside it",
    "session title: none → Their title",
  ]);
  assert.equal($<HTMLTextAreaElement>(PROMPT)?.value, "Mine.", "what was typed is still there");

  await click(named("[data-save-trouble]", /save mine all the same/));
  await onList();
  assert.equal(writes().length, 1);
  assert.deepEqual(Object.keys(writes()[0]!.body!), ["action"]);
  const now = task("sched-daily-digest");
  assert.deepEqual([now.name, now.overlap], ["Theirs", "allow"]);
  assert.deepEqual(now.action.kind === "start_session" && [now.action.prompt, now.action.title], ["Mine.", "Their title"]);
});

test("changed again after that: it is asked again, not written over", async (t) => {
  const { state, writes } = await open(t, "sched-daily-digest");
  await ready();
  await type(PROMPT, "Mine.");
  elsewhere(state, "sched-daily-digest", (s) => ({ ...s, name: "Theirs" }));
  await click($(SAVE));
  await until("what changed", () => $("[data-save-trouble]") !== null);
  elsewhere(state, "sched-daily-digest", (s) => ({ ...s, name: "Theirs again", updatedAt: "2099-01-01T00:00:00Z" }));
  state.schedules.schedules.find((s) => s.id === "sched-daily-digest")!.updatedAt = new Date(Date.now() + 9000).toISOString();
  await click(named("[data-save-trouble]", /save mine all the same/));
  await until("the second change", () => /Theirs again/.test(text("[data-save-trouble]")));
  assert.deepEqual(writes(), []);
});

test("filled in again from the latest: theirs, with nothing of mine left", async (t) => {
  const { state, writes } = await open(t, "sched-daily-digest");
  await ready();
  await type(PROMPT, "Mine.");
  elsewhere(state, "sched-daily-digest", (s) => ({ ...s, action: { ...s.action, prompt: "Theirs." } as Schedule["action"] }));
  await click($(SAVE));
  await until("what changed", () => $("[data-save-trouble]") !== null);
  await click(named("[data-save-trouble]", /fill in again/));
  await until("theirs", () => $<HTMLTextAreaElement>(PROMPT)?.value === "Theirs.");
  assert.equal($("[data-save-trouble]"), null);
  await click($(SAVE));
  await onList();
  assert.deepEqual(writes(), []);
});

test("saved elsewhere without a change is no reason to stop", async (t) => {
  const { state, writes } = await open(t, "sched-daily-digest");
  await ready();
  await type(PROMPT, "Mine.");
  elsewhere(state, "sched-daily-digest", (s) => s);
  await click($(SAVE));
  await onList();
  assert.equal(writes().length, 1);
});

test("deleted somewhere else: it can be saved as a new task", async (t) => {
  const { state, writes } = await open(t, "sched-once-cleanup");
  await ready();
  await type(PROMPT, "Mine.");
  state.schedules = { ...state.schedules, schedules: state.schedules.schedules.filter((s) => s.id !== "sched-once-cleanup") };
  await click($(SAVE));
  await until("that it is gone", () => /was deleted after you opened it/.test(text("[data-save-trouble]")));
  assert.deepEqual(writes(), []);
  await click(named("[data-save-trouble]", /save as a new task/));
  await onList();
  assert.deepEqual(writes().map((w) => w.name), ["POST /api/schedules"]);
  assert.equal(writes()[0]!.body!.name, "Clean up the preview branch");
  assert.equal((writes()[0]!.body!.action as { prompt: string }).prompt, "Mine.");
});

test("the task as it is now cannot be read: nothing is sent, and why is said", async (t) => {
  const { answers, writes } = await open(t, "sched-daily-digest");
  await ready();
  await type(PROMPT, "Mine.");
  answers.set("GET /api/schedules", () => Response.json({ error: "the schedules could not be read" }, { status: 500 }));
  await click($(SAVE));
  await until("why", () => /could not be read/.test(text("[data-save-trouble]")));
  assert.deepEqual(writes(), []);
  assert.equal($<HTMLTextAreaElement>(PROMPT)?.value, "Mine.", "the list failing does not take the form away");
});

test("refused by the device: its own words, and the form as it was", async (t) => {
  const { answers } = await open(t, "new");
  await ready();
  await type(PROMPT, "Mine.");
  answers.set("POST /api/schedules", () => Response.json({ error: "no such model for this CLI" }, { status: 400 }));
  await click($(SAVE));
  await until("why", () => /It was not saved: no such model for this CLI/.test(text("[data-save-trouble]")));
  assert.equal($<HTMLTextAreaElement>(PROMPT)?.value, "Mine.");
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, false);
});

test("a task that asks nobody, deleted meanwhile: a new one like it is asked about first", async (t) => {
  const { state, writes } = await open(t, "sched-daily-digest", (state) => {
    elsewhere(state, "sched-daily-digest", (schedule) => ({ ...schedule, action: { ...schedule.action, permission: "bypassPermissions" } as Schedule["action"] }));
  });
  await ready();
  await type("[data-schedule-name]", "Renamed");
  state.schedules = { ...state.schedules, schedules: state.schedules.schedules.filter((s) => s.id !== "sched-daily-digest") };
  await click($(SAVE));
  await until("that it is gone", () => /was deleted/.test(text("[data-save-trouble]")));
  await click(named("[data-save-trouble]", /^save as a new task$/));
  await until("the question", () => $(DIALOG) !== null);
  assert.match(text(DIALOG), /nothing it does is asked about first/);
  await answer(/^go back$/);
  assert.deepEqual(writes(), []);
  await click(named("[data-save-trouble]", /^save as a new task$/));
  await answer(/^save all the same$/);
  await onList();
  assert.deepEqual(writes().map((w) => w.name), ["POST /api/schedules"]);
});

test("what is wrong with the time is said by the buttons too, each as it is", async (t) => {
  await open(t, "sched-daily-digest");
  await ready();
  await pick("how often", /^every week$/);
  for (const day of $$('[data-weekday][aria-pressed="true"]')) await click(day);
  assert.match(text("[data-schedule-lacks]"), /^pick at least one day$/);
  await pick("how often", /^cron expression$/);
  await type('[aria-label="cron expression"]', "0 9 * *");
  assert.match(text("[data-schedule-lacks]"), /five fields/);
  await type('[aria-label="cron expression"]', "0 9 * * *");
  await click(named("[data-schedule-more]", /more options/));
  await type('[aria-label="until"]', "2020-01-01T09:00");
  assert.match(text("[data-schedule-lacks]"), /^that time has already passed$/);
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, true);
});

test("changed to run once meanwhile: what only a repeating task has is said to be left out", async (t) => {
  const { state, writes } = await open(t, "sched-daily-digest");
  await ready();
  await click(named("[data-schedule-more]", /more options/));
  await type('[aria-label="at most this many runs"]', "3");
  await type(PROMPT, "Mine.");
  elsewhere(state, "sched-daily-digest", (schedule) => ({ ...schedule, trigger: { at: new Date(Date.now() + 86_400_000).toISOString() }, expiresAt: null, maxRuns: null }));
  await click($(SAVE));
  await until("the warning", () => $("[data-save-trouble]") !== null);
  assert.equal(text("[data-save-loses]"), "It runs once now, so what you set for a repeating task (overlap, end, limit) is left out.");
  await click(named("[data-save-trouble]", /^save mine all the same$/));
  await onList();
  assert.deepEqual(Object.keys(writes()[0]!.body!), ["action"]);
});

test("a mode that asks nobody is asked about once, and only when it is chosen here", async (t) => {
  const { writes } = await open(t, "new");
  await ready();
  await type(PROMPT, "Mine.");
  await pick("permission", /^bypassPermissions$/);
  await click($(SAVE));
  await until("the question", () => $(DIALOG) !== null);
  assert.match(text(DIALOG), /Every run of this task uses bypassPermissions/);
  await answer(/^go back$/);
  assert.deepEqual(writes(), []);
  await click($(SAVE));
  await answer(/^save all the same$/);
  await onList();
  assert.equal((writes()[0]!.body!.action as { permission: string }).permission, "bypassPermissions");
});

test("a task that waits for approval: saving is not approving, and says so before", async (t) => {
  const { writes, task } = await open(t, "sched-pending-release");
  await ready();
  assert.match(text("[data-schedule-lacks]"), /Saving is not approving/);
  // Its mode was somebody else's choice and is not made again by another name.
  await click(named("[data-schedule-more]", /more options/));
  await type("[data-schedule-name]", "Another name");
  await click($(SAVE));
  await onList();
  assert.deepEqual(writes(), [{ name: "PATCH /api/schedules/sched-pending-release", body: { name: "Another name" } }]);
  assert.equal(task("sched-pending-release").state, "needs_approval");
});

test("a task from an older version offers no login, title, report or ACP agent, and can be copied to one that does", async (t) => {
  const { writes, task, state } = await open(t, "sched-nightly-bench");
  await ready();
  assert.match(text("[data-schedule-legacy]"), /cannot name an account/);
  assert.equal($("[data-tray-extra]"), null, "no account to pick");
  await click(named("[data-schedule-more]", /more options/));
  for (const label of ["session title", "reports to", "when the first turn is over"]) assert.equal($(`[aria-label="${label}"]`), null, label);
  await click($('[data-chip="agent"]'));
  await until("the agents", () => options().length > 0);
  assert.deepEqual(options().map((o) => o.textContent), ["Claude Code", "Codex", "Antigravity", "manage agents and accounts…"]);
  await key("Escape");
  await until("the agents gone", () => options().length === 0);

  await click(named("[data-schedule-legacy]", /copy it to a new task/));
  await until("the copy", () => $("[data-schedule-editor=new]") !== null);
  await ready();
  assert.match(text("[data-schedule-lacks]"), /the old one is switched off/);
  assert.ok($("[data-tray-extra]"), "a login can be picked now");
  await click($(SAVE));
  await answer(/^keep it, switched off$/);
  await onList();
  assert.deepEqual(writes().map((w) => [w.name, w.name.startsWith("PATCH") ? w.body : null]), [
    ["POST /api/schedules", null],
    ["PATCH /api/schedules/sched-nightly-bench", { enabled: false }],
  ]);
  assert.equal(task("sched-nightly-bench").state, "paused");
  assert.equal(state.schedules.schedules.at(-1)?.state, "active", "the new one is on");
});

test("the old one that cannot be switched off: both are on, said so, and nothing makes a third", async (t) => {
  const { answers, writes, task } = await open(t, "replace:sched-nightly-bench");
  await ready();
  answers.set("PATCH /api/schedules/sched-nightly-bench", () => Response.json({ error: "the disk is full" }, { status: 500 }));
  await click($(SAVE));
  await until("that both are on", () => /both are on\. the disk is full/.test(text("[data-save-trouble]")));
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, true);
  assert.equal(text("[data-schedule-lacks]"), "", "no word any more of what saving will do");
  answers.clear();
  await click(named("[data-save-trouble]", /switch the old one off again/));
  await answer(/^delete the old one$/);
  await onList();
  assert.deepEqual(writes().map((w) => w.name), [
    "POST /api/schedules",
    "PATCH /api/schedules/sched-nightly-bench",
    "PATCH /api/schedules/sched-nightly-bench",
    "DELETE /api/schedules/sched-nightly-bench",
  ]);
  assert.throws(() => task("sched-nightly-bench"));
});

const OLD = "sched-nightly-bench";
const STILL_ON = /“Nightly webhook benchmark .*” could not be switched off, so it is on beside the new task in its place\. the disk is full/;
const full = () => Response.json({ error: "the disk is full" }, { status: 500 });

test("an old one switched on somewhere else meanwhile goes off all the same", async (t) => {
  const { state, writes, task } = await open(t, `replace:${OLD}`, (state) => {
    elsewhere(state, OLD, (schedule) => ({ ...schedule, state: "paused", nextRunAt: null }));
  });
  await ready();
  elsewhere(state, OLD, (schedule) => ({ ...schedule, state: "active" }));
  await click($(SAVE));
  await answer(/^keep it, switched off$/);
  await onList();
  assert.deepEqual(writes().map((w) => w.name), ["POST /api/schedules", `PATCH /api/schedules/${OLD}`]);
  assert.equal(task(OLD).state, "paused");
});

test("an old one that cannot be deleted: said, with the characters of its name nobody sees", async (t) => {
  const { answers, task } = await open(t, `replace:${OLD}`, (state) => {
    elsewhere(state, OLD, (schedule) => ({ ...schedule, name: "Nightly\u202Ehceb" }));
  });
  await ready();
  answers.set(`DELETE /api/schedules/${OLD}`, full);
  await click($(SAVE));
  await until("the question", () => $(DIALOG) !== null);
  assert.match(text(DIALOG), /Nightly\[U\+202E\]hceb/);
  await answer(/^delete the old one$/);
  await until("why it is still there", () => /was not deleted\. the disk is full/.test(text("[data-save-trouble]")));
  assert.equal($<HTMLButtonElement>(SAVE)?.disabled, true, "the new one is saved");
  assert.equal(task(OLD).state, "paused");
  await click(named("[data-save-trouble]", /^back to the list$/));
  await onList();
  assert.equal($("[data-save-trouble]"), null, "it is off: nothing runs twice");
});

test("an old one deleted meanwhile leaves nothing to ask", async (t) => {
  const { state, writes } = await open(t, `replace:${OLD}`);
  await ready();
  state.schedules = { ...state.schedules, schedules: state.schedules.schedules.filter((s) => s.id !== OLD) };
  await click($(SAVE));
  await onList();
  assert.equal($(DIALOG), null);
  assert.deepEqual(writes().map((w) => w.name), ["POST /api/schedules", `PATCH /api/schedules/${OLD}`]);
});

test("an old one that waits for approval is not called off", async (t) => {
  const { writes } = await open(t, `replace:${OLD}`, (state) => {
    elsewhere(state, OLD, (schedule) => ({ ...schedule, state: "needs_approval", approval: { askedAt: schedule.createdAt, askedBy: "codex/x", changed: ["action"], then: "active" } }));
  });
  await ready();
  await click($(SAVE));
  await until("the question", () => $(DIALOG) !== null);
  assert.match(text(DIALOG), /still waits for your approval/);
  await answer(/^delete the old one$/);
  await onList();
  assert.equal(writes().at(-1)?.name, `DELETE /api/schedules/${OLD}`);
});

test("left while it was being saved: nothing calls the person back, and the list tells what is still on", async (t) => {
  const { answers, writes, task } = await open(t, `replace:${OLD}`);
  await ready();
  const release = held(answers, `PATCH /api/schedules/${OLD}`, full);
  await click($(SAVE));
  await until("the old one asked off", () => writes().length === 2);
  // The new one is saved by now, so nothing here is lost by leaving.
  await go("/elsewhere");
  assert.equal($(DIALOG), null);
  assert.ok(elsewhereNow());
  await release();
  assert.ok(elsewhereNow(), "still where the person went");
  assert.equal($(DIALOG), null, "and nothing asked there");

  await go("/settings?section=scheduled+tasks");
  await onList();
  await until("that both are on", () => STILL_ON.test(text("[data-save-trouble]")));
  answers.clear();
  await click(named("[data-save-trouble]", /^switch the old one off again$/));
  await until("the word gone", () => $("[data-save-trouble]") === null);
  assert.equal(task(OLD).state, "paused");
});

/* ── Where a save has got to, and where the person is ────────────────── */

const PLACES = ["on the form", "asked whether to leave", "stays", "leaves", "gone before"] as const;
type Place = (typeof PLACES)[number];

/** What is on the screen: the page, the question over it, and what the form says went wrong. */
interface Screen {
  page: "form" | "list" | "elsewhere";
  asked?: RegExp;
  trouble?: RegExp;
}

const TO_LEAVE = /It is still being saved\. Leave now, and only the list tells how it went\./;
const TO_DELETE = /The new task is saved, and the old one is off\. Delete the old one/;
const BOTH_ON = /The new task is saved, but the old one could not be switched off: both are on\. the disk is full/;
const NOT_SAVED = /It was not saved: the disk is full/;
const FORM_ALONE: Screen = { page: "form" };
const POST = "POST /api/schedules";
const OFF = `PATCH /api/schedules/${OLD}`;
const CHANGE = "PATCH /api/schedules/sched-hourly-audit";

/** How far a save has got. */
interface Stage {
  opens: string;
  /** What has been answered, in this order, and how. */
  answered: [string, (() => Response)?][];
  /** What the device has been asked by then, wherever the person is. */
  sent: string[];
  /** What somebody on the form is shown of it. */
  here: Screen;
  /** What the list says of it afterwards. */
  list: (task: Opened["task"]) => void;
}

const STAGES: Record<string, Stage> = {
  "not saved yet": {
    opens: `replace:${OLD}`,
    answered: [],
    sent: [POST],
    here: FORM_ALONE,
    list: (task) => assert.equal(task(OLD).state, "active"),
  },
  "saved, and the old one not off yet": {
    opens: `replace:${OLD}`,
    answered: [[POST]],
    sent: [POST, OFF],
    here: FORM_ALONE,
    list: (task) => assert.equal(task(OLD).state, "active"),
  },
  "saved, and the old one off": {
    opens: `replace:${OLD}`,
    answered: [[POST], [OFF]],
    sent: [POST, OFF],
    here: { page: "form", asked: TO_DELETE },
    list: (task) => assert.equal(task(OLD).state, "paused"),
  },
  "saved, and the old one could not be switched off": {
    opens: `replace:${OLD}`,
    answered: [[POST], [OFF, full]],
    sent: [POST, OFF],
    here: { page: "form", trouble: BOTH_ON },
    list: (task) => {
      assert.equal(task(OLD).state, "active");
      assert.match(text("[data-save-trouble]"), STILL_ON);
    },
  },
  "refused": {
    opens: `replace:${OLD}`,
    answered: [[POST, full]],
    sent: [POST],
    here: { page: "form", trouble: NOT_SAVED },
    list: (task) => assert.equal(task(OLD).state, "active"),
  },
  "a change, saved": {
    opens: "sched-hourly-audit",
    answered: [[CHANGE]],
    sent: [CHANGE],
    here: { page: "list" },
    list: () => assert.match(text('[data-schedule="sched-hourly-audit"]'), /Hourly check/),
  },
};

/** What each place makes of it. Under the question the form says what went wrong, but asks nothing and goes nowhere. */
const expected = (place: Place, { here }: Stage): Screen => {
  if (place === "asked whether to leave") return { page: "form", asked: TO_LEAVE, trouble: here.trouble };
  return place === "on the form" || place === "stays" ? here : { page: "elsewhere" };
};

for (const [stage, how] of Object.entries(STAGES)) {
  for (const place of PLACES) {
    test(`a save that is ${stage} × ${place}`, async (t) => {
      const { answers, writes, task } = await open(t, how.opens);
      await ready();
      if (how.opens === "sched-hourly-audit") await type("[data-schedule-name]", "Hourly check");
      const all = [POST, OFF, CHANGE].map((name) => [name, held(answers, name, () => how.answered.find(([n]) => n === name)?.[1]?.())] as const);
      await click($(SAVE));
      await until("the first request", () => writes().length === 1);
      if (place !== "on the form") {
        await go("/elsewhere");
        await until("the question", () => TO_LEAVE.test(text(DIALOG)));
      }
      if (place === "gone before") {
        await answer(/^leave$/);
        await until("elsewhere", elsewhereNow);
      }
      for (const [name] of how.answered) await all.find(([n]) => n === name)![1]();
      if (place === "stays") await answer(/^wait here$/);
      if (place === "leaves") await answer(/^leave$/);
      // Longer than anything here waits before it asks or goes somewhere.
      await act(async () => void (await sleep(200)));

      const { page, asked, trouble } = expected(place, how);
      assert.equal($(FORM) ? "form" : elsewhereNow() ? "elsewhere" : "list", page);
      assert.match(text(DIALOG), asked ?? /^$/);
      if (page === "form") assert.match(text("[data-save-trouble]"), trouble ?? /^$/);
      assert.deepEqual(writes().map((w) => w.name), how.sent, "what goes to the device is the same from anywhere");

      if (page !== "elsewhere") return;
      await go("/settings?section=scheduled+tasks");
      await onList();
      await act(async () => void (await sleep(30)));
      assert.equal(text(DIALOG), "", "nor is anything asked there");
      if (stage !== "saved, and the old one could not be switched off") assert.equal($("[data-save-trouble]"), null);
      how.list(task);
    });
  }
}

test("nobody leaves from under a question of the form: it is answered first", async (t) => {
  await t.test("whether to delete the old one", async (t) => {
    const { writes } = await open(t, `replace:${OLD}`);
    await ready();
    await click($(SAVE));
    await until("the question", () => TO_DELETE.test(text(DIALOG)));
    await go("/elsewhere");
    assert.ok($(FORM));
    assert.match(text(DIALOG), TO_DELETE);
    await answer(/^delete the old one$/);
    await onList();
    assert.equal(writes().at(-1)?.name, `DELETE /api/schedules/${OLD}`);
  });
  await t.test("whether to save with a mode that asks nobody", async (t) => {
    const { writes } = await open(t, "new");
    await ready();
    await type(PROMPT, "Mine.");
    await pick("permission", /^bypassPermissions$/);
    await click($(SAVE));
    await until("the question", () => $(DIALOG) !== null);
    await go("/elsewhere");
    assert.match(text(DIALOG), /Every run of this task uses bypassPermissions/);
    await answer(/^go back$/);
    assert.equal($(DIALOG), null, "one question, not two");
    assert.ok($(FORM));
    assert.deepEqual(writes(), []);
  });
});

test("gone right after staying, and the save done meanwhile: nothing brings the person back", async (t) => {
  const { answers } = await open(t, "sched-hourly-audit");
  await ready();
  await type("[data-schedule-name]", "Hourly check");
  const release = held(answers, CHANGE);
  await click($(SAVE));
  await go("/elsewhere");
  await until("the question", () => $(DIALOG) !== null);
  await release();
  await answer(/^wait here$/);
  await go("/elsewhere");
  assert.ok(elsewhereNow(), "it is saved: nothing to ask about");
  await act(async () => void (await sleep(200)));
  assert.ok(elsewhereNow());
});

test("left, and the next page still loading: the form is on the screen, and asks nothing more", async (t) => {
  const { answers, task } = await open(t, `replace:${OLD}`);
  await ready();
  const release = held(answers, POST);
  await click($(SAVE));
  let loaded = () => {};
  const loading = new Promise<void>((resolve) => (loaded = resolve));
  (app.routeTree.options as { beforeLoad?: () => Promise<void> }).beforeLoad = () => loading;
  await go("/elsewhere");
  await answer(/^leave$/);
  await release();
  await act(async () => void (await sleep(200)));
  assert.ok($(FORM), "the next page is not there yet");
  assert.equal(task(OLD).state, "paused");
  assert.equal($(DIALOG), null);
  await act(async () => {
    loaded();
    await sleep(50);
  });
  await until("elsewhere", elsewhereNow);
  assert.equal($(DIALOG), null);
});

test("left before the task was read again: the change still goes out", async (t) => {
  const { answers, writes } = await open(t, "sched-hourly-audit");
  await ready();
  await type("[data-schedule-name]", "Hourly check");
  const release = held(answers, "GET /api/schedules");
  await click($(SAVE));
  await go("/elsewhere");
  await answer(/^leave$/);
  await until("elsewhere", elsewhereNow);
  assert.deepEqual(writes(), []);
  await release();
  await until("the change", () => writes().length === 1);
  assert.deepEqual(writes()[0], { name: CHANGE, body: { name: "Hourly check" } });
});

test("not switched off, but off or gone all the same: nothing is said to be on", async (t) => {
  await t.test("off", async (t) => {
    const { answers, state } = await open(t, `replace:${OLD}`);
    await ready();
    answers.set(OFF, () => {
      elsewhere(state, OLD, (schedule) => ({ ...schedule, state: "paused" }));
      return full();
    });
    await click($(SAVE));
    await until("the question", () => TO_DELETE.test(text(DIALOG)));
    assert.equal($("[data-save-trouble]"), null);
    await answer(/^keep it, switched off$/);
    await onList();
  });
  await t.test("nobody can say", async (t) => {
    const { answers } = await open(t, `replace:${OLD}`);
    await ready();
    answers.set(OFF, () => {
      answers.set("GET /api/schedules", full);
      return full();
    });
    await click($(SAVE));
    await until("both on, for all that is known", () => BOTH_ON.test(text("[data-save-trouble]")));
  });
});

const flip = async (id: string, state: string, task: Opened["task"]) => {
  await click($(`[data-schedule="${id}"] [role="switch"]`));
  await until(`${id} ${state}`, () => task(id).state === state);
  await act(async () => void (await sleep(40)));
};
/** Save the form with the old task refusing to go off, and go back to the list. */
const leaveBothOn = async ({ answers }: Opened, old: string, why = full) => {
  await ready();
  answers.set(`PATCH /api/schedules/${old}`, why);
  await click($(SAVE));
  await until("that both are on", () => /both are on\./.test(text("[data-save-trouble]")));
  await click(named("[data-save-trouble]", /^back to the list$/));
  await onList();
};

test("off once, the word on it is over: on again is somebody's own doing", async (t) => {
  for (const [how, off] of [
    ["by its row", async (task: Opened["task"]) => flip(OLD, "paused", task)],
    ["by the notice", async (task: Opened["task"]) => {
      await click(named("[data-save-trouble]", /^switch the old one off again$/));
      await until("off", () => task(OLD).state === "paused");
    }],
  ] as const) {
    await t.test(how, async (t) => {
      const opened = await open(t, `replace:${OLD}`);
      await leaveBothOn(opened, OLD);
      assert.match(text("[data-save-trouble]"), STILL_ON);
      opened.answers.clear();
      await off(opened.task);
      await until("the word gone", () => $("[data-save-trouble]") === null);
      $("[data-settings-page]")!.scrollTop = 320;
      await flip(OLD, "active", opened.task);
      assert.equal($("[data-save-trouble]"), null);
      assert.equal($("[data-settings-page]")!.scrollTop, 320);
    });
  }
  await t.test("from the form", async (t) => {
    const { answers, state, task, refresh } = await open(t, `replace:${OLD}`);
    await ready();
    answers.set(OFF, full);
    await click($(SAVE));
    await until("that both are on", () => BOTH_ON.test(text("[data-save-trouble]")));
    answers.clear();
    await click(named("[data-save-trouble]", /^switch the old one off again$/));
    await until("the question", () => $(DIALOG) !== null);
    // On again before the list has seen it off.
    elsewhere(state, OLD, (schedule) => ({ ...schedule, state: "active" }));
    await refresh();
    await answer(/^keep it, switched off$/);
    await onList();
    await act(async () => void (await sleep(50)));
    assert.equal(task(OLD).state, "active");
    assert.equal($("[data-save-trouble]"), null);
  });
});

test("two old ones that stayed on: each with its own reason, and one's does not become the other's", async (t) => {
  const OTHER = "sched-daily-digest";
  const opened = await open(t, `replace:${OLD}`);
  await leaveBothOn(opened, OLD);
  await go(`/settings?section=scheduled+tasks&schedule=replace:${OTHER}`);
  await ready();
  const release = held(opened.answers, `PATCH /api/schedules/${OTHER}`, () => Response.json({ error: "no space for it" }, { status: 500 }));
  await click($(SAVE));
  await until("the other one asked off", () => opened.writes().at(-1)?.name === `PATCH /api/schedules/${OTHER}`);
  await go("/settings?section=scheduled+tasks");
  await onList();
  opened.answers.set(OFF, () => Response.json({ error: "it took too long" }, { status: 500 }));
  await click(named("[data-save-trouble]", /^switch the old one off again$/));
  await until("the later reason", () => /it took too long/.test(text("[data-save-trouble]")));
  await release();
  const said = () => $$("[data-save-trouble]").map((n) => (n.textContent ?? "").replace(/switch the old one off again$/, "").replace(/\s+/g, " ").trim());
  await until("both of them", () => said().length === 2);
  assert.match(said()[0]!, /^“Nightly webhook benchmark .* it took too long$/);
  assert.match(said()[1]!, /^“Daily dependency check” .* no space for it$/);

  opened.answers.delete(OFF);
  await flip(OLD, "paused", opened.task);
  await until("one of them", () => said().length === 1);
  assert.match(said()[0]!, /^“Daily dependency check” .* no space for it$/);
});

test("an older device has no such page: the address goes back to its list", async (t) => {
  await open(t, "new", (state) => {
    state.schedulesRoute = "absent";
  });
  await until("the older page", () => $("[data-scheduled-tasks-list]") !== null || $("[data-schedule-new]") !== null);
  await until("its own address", () => !("schedule" in (app.state.location.search as object)));
  assert.equal((app.state.location.search as { section?: string }).section, "scheduled tasks");
});

test("a second task beside the first: a copy leaves the first as it is", async (t) => {
  const { writes } = await open(t, "copy:sched-daily-digest");
  await ready();
  await click($(SAVE));
  await onList();
  assert.deepEqual(writes().map((w) => w.name), ["POST /api/schedules"]);
  assert.equal(writes()[0]!.body!.name, "Daily dependency check (copy)");
});

test("a device from before failure notices: the row says so and offers nothing, and nothing of it is sent", async (t) => {
  const { writes } = await open(t, "new", (state) => {
    state.schedules = {
      ...state.schedules,
      schedules: state.schedules.schedules
        .filter((s) => s.action.kind === "start_session")
        .map(({ notifyOnFailure: _none, ...s }) => s as Schedule),
    };
  });
  await ready();
  await click(named("[data-schedule-more]", /more options/));
  assert.match(text("[data-schedule-more]"), /Update this device to be told of failures/);
  assert.equal($('[aria-label="when it fails, tell"]'), null);
  await type(PROMPT, "Mine.");
  await click($(SAVE));
  await onList();
  assert.equal("notifyOnFailure" in writes()[0]!.body!, false);
});

// The browser's own back is asked about in a browser: `e2e/preview-tests/schedule-editor.spec.ts`.
test("every way out asks: another page, another device, another task", async (t) => {
  await open(t, "new");
  await ready();
  await type(PROMPT, "Mine.");
  for (const to of ["/elsewhere", "/m/other/settings", "/settings?section=scheduled+tasks&schedule=sched-daily-digest"]) {
    await go(to);
    await answer(/^keep editing$/);
    assert.equal($<HTMLTextAreaElement>(PROMPT)?.value, "Mine.");
    await act(async () => void (await sleep(20)));
  }
  await go("/elsewhere");
  await answer(/^leave$/);
  await until("elsewhere", elsewhereNow);
});

test("leaving with something filled in is asked about; with nothing, it is not", async (t) => {
  await open(t, "new");
  await ready();
  await type(PROMPT, "Mine.");
  await click($("[data-schedule-back]"));
  await answer(/^keep editing$/);
  assert.equal($<HTMLTextAreaElement>(PROMPT)?.value, "Mine.");
  await type(PROMPT, "");
  await click($("[data-schedule-back]"));
  assert.equal(text(DIALOG), "", "not asked");
  await onList();
});

test("an address of a task that is not there, or one this form cannot change, says so", async (t) => {
  await open(t, "no-such-task");
  await until("the words", () => /no longer exists/.test(text("[data-schedule-editor=none]")));
});

const MESSAGE = "[data-message-text]";
const messageReady = () => until("the form of a message", () => $("[data-schedule-message]") !== null);

test("a message to a session has a form of its own, and only what was changed is sent, its action whole", async (t) => {
  const { writes, sent, task } = await open(t, "sched-standup-note");
  await messageReady();
  assert.equal($("[data-composer], [data-directory-list], [aria-label='reports to'], [aria-label='session title']"), null, "nothing of a new session");
  assert.ok(!sent.some((s) => /models|accounts/.test(s.name)), "nor asked for");
  const { action } = task("sched-standup-note");
  assert.ok(action.kind === "send_message");
  assert.equal($<HTMLTextAreaElement>(MESSAGE)?.value, action.message);
  assert.match(text('[aria-label="to session"]'), /Add jittered retry backoff to checkout webhook/);

  await type(MESSAGE, "Only what is still open.");
  await click($(SAVE));
  await onList();
  assert.deepEqual(writes(), [
    { name: "PATCH /api/schedules/sched-standup-note", body: { action: { ...action, ifBusy: undefined, message: "Only what is still open." } } },
  ].map((w) => JSON.parse(JSON.stringify(w)) as Sent));
});

test("another session to send to, told what to do when it is busy", async (t) => {
  const { writes, task, state } = await open(t, "sched-standup-note");
  await messageReady();
  const other = [...state.sessions.values()].map((record) => record.summary).find((s) => s.scope === "owned" && s.source === "codex")!;
  await click($('button[aria-label="to session"]'));
  await until("the sessions", () => options().length > 1);
  assert.ok(!options().some((option) => option.textContent === "no one"), "it has to go to one");
  await click(options().find((option) => (option.textContent ?? "").includes(other.title!)));
  await pick("when the session is busy", /^skip this one$/);
  await click($(SAVE));
  await onList();
  const { action } = task("sched-standup-note");
  assert.ok(action.kind === "send_message");
  assert.deepEqual(writes()[0]!.body, { action: { kind: "send_message", target: `codex/${other.id}`, message: action.message, ifBusy: "skip" } });
});

test("a message changed somewhere else: what changed is said in words, and mine keeps the rest of theirs", async (t) => {
  const { state, writes, task } = await open(t, "sched-standup-note");
  await messageReady();
  await type(MESSAGE, "Mine.");
  elsewhere(state, "sched-standup-note", (schedule) => ({
    ...schedule,
    action: { kind: "send_message", target: "codex/sess-ci-matrix", message: "Theirs.", ifBusy: "skip" },
  }));
  await click($(SAVE));
  await until("the warning", () => $("[data-save-trouble]") !== null);
  assert.deepEqual(writes(), []);
  assert.deepEqual(
    $$("[data-changed-field]").map((li) => (li.textContent ?? "").replace(/\s+/g, " ")),
    [
      "to session: claude/sess-checkout-retry → codex/sess-ci-matrix",
      "message: Summarize what changed since yesterday and what is still open. → Theirs.",
      "when the session is busy: wait in its queue → skip this one",
    ],
  );
  await click(named("[data-save-trouble]", /^save mine all the same$/));
  await onList();
  assert.deepEqual(task("sched-standup-note").action, { kind: "send_message", target: "codex/sess-ci-matrix", message: "Mine.", ifBusy: "skip" });
});

test("a message made to go once meanwhile: the limit set here is said to be left out", async (t) => {
  const { state, writes } = await open(t, "sched-standup-note", (state) => elsewhere(state, "sched-standup-note", (schedule) => ({ ...schedule, expiresAt: null, maxRuns: null })));
  await messageReady();
  await click(named("[data-schedule-more]", /more options/));
  await type('[aria-label="at most this many runs"]', "3");
  await type(MESSAGE, "Mine.");
  elsewhere(state, "sched-standup-note", (schedule) => ({ ...schedule, trigger: { at: new Date(Date.now() + 86_400_000).toISOString() } }));
  await click($(SAVE));
  await until("the warning", () => $("[data-save-trouble]") !== null);
  assert.equal(text("[data-save-loses]"), "It runs once now, so what you set for a repeating task (end, limit) is left out.", "a message has no overlap to lose");
  await click(named("[data-save-trouble]", /^save mine all the same$/));
  await onList();
  assert.deepEqual(Object.keys(writes()[0]!.body!), ["action"]);
});

test("a second message beside the first, and one from a task that was deleted meanwhile", async (t) => {
  await t.test("a copy", async (t) => {
    const { writes, task } = await open(t, "copy:sched-standup-note");
    await messageReady();
    await click($(SAVE));
    await onList();
    const { action, trigger } = task("sched-standup-note");
    assert.ok(action.kind === "send_message");
    assert.deepEqual(writes(), [
      { name: "POST /api/schedules", body: { name: "Stand-up reminder (copy)", trigger, missed: "skip", action: { kind: "send_message", target: action.target, message: action.message } } },
    ]);
  });
  await t.test("deleted meanwhile", async (t) => {
    const { state, writes } = await open(t, "sched-standup-note");
    await messageReady();
    await type(MESSAGE, "Still wanted.");
    state.schedules = { ...state.schedules, schedules: state.schedules.schedules.filter((s) => s.id !== "sched-standup-note") };
    await click($(SAVE));
    await until("the words", () => /was deleted/.test(text("[data-save-trouble]")));
    await click(named("[data-save-trouble]", /^save as a new task$/));
    await onList();
    assert.equal(writes().length, 1);
    assert.equal(writes()[0]!.name, "POST /api/schedules");
    assert.deepEqual((writes()[0]!.body!.action as { message: string }).message, "Still wanted.");
  });
});

test("leaving a message with something filled in is asked about; an older task's stand-in is no message", async (t) => {
  await t.test("leaving", async (t) => {
    const { writes } = await open(t, "sched-standup-note");
    await messageReady();
    await type(MESSAGE, "Half");
    await click($("[data-schedule-back]"));
    await answer(/^leave$/);
    await onList();
    assert.deepEqual(writes(), []);
  });
  await t.test("in place of an older task", async (t) => {
    await open(t, "replace:sched-standup-note");
    await until("the words", () => /cannot edit this task/.test(text("[data-schedule-editor=none]")));
  });
});

test("what is set under more options can be told while they are folded away", async (t) => {
  await open(t, "new");
  await ready();
  const more = () => text("[data-schedule-more] > button");
  assert.equal(more(), "more options");
  await click($("[data-schedule-more] > button"));
  await pick("a time missed", /^run once when back$/);
  await type('[aria-label="at most this many runs"]', "3");
  assert.equal(more(), "more options", "open, they speak for themselves");
  await click($("[data-schedule-more] > button"));
  assert.equal(more(), "more options·2 set");
});

test("a task reports only to a session that takes messages: one made outside Droppen is not offered", async (t) => {
  const titles: string[] = [];
  await open(t, "sched-daily-digest", (state) => {
    const [first, second] = [...state.sessions.values()].map((record) => record.summary);
    second!.scope = "external";
    titles.push(first!.title!, second!.title!);
  });
  await ready();
  await click(named(FORM, /^more options/));
  await click($('[data-schedule-editor] button[aria-label="reports to"]'));
  await until("the sessions", () => options().length > 1);
  const offered = options().map((option) => option.textContent ?? "");
  assert.ok(offered.some((option) => option.includes(titles[0]!)), offered.join(" | "));
  assert.ok(!offered.some((option) => option.includes(titles[1]!)), offered.join(" | "));
});

test("a task whose end has passed opens with the end in sight", async (t) => {
  await open(t, "sched-daily-digest", (state) => {
    elsewhere(state, "sched-daily-digest", (schedule) => ({ ...schedule, expiresAt: new Date(Date.now() - 86_400_000).toISOString() }));
  });
  await ready();
  assert.ok($('[data-schedule-more="open"]'));
  assert.match(text("[data-schedule-more]"), /that time has already passed/);
});

const editFromList = async (id: string) => {
  await click($(`[data-testid="actions-schedule-${id}"]`));
  await until("the menu", () => $(`[data-testid="edit-schedule-${id}"]`) !== null);
  await click($(`[data-testid="edit-schedule-${id}"]`));
  await ready();
};

test("back to the list with both on: it opens where that is said, not where it was left", async (t) => {
  const { answers } = await open(t, "");
  await onList();
  $("[data-settings-page]")!.scrollTop = 320;
  await editFromList(OLD);
  await click(named("[data-schedule-editor]", /^copy it to a new task$/));
  await until("the copy", () => $('[data-schedule-editor="new"]') !== null);
  await ready();
  answers.set(`PATCH /api/schedules/${OLD}`, full);
  await click($(SAVE));
  await until("that both are on", () => /both are on/.test(text("[data-save-trouble]")));
  await click(named("[data-save-trouble]", /^back to the list$/));
  await onList();
  await until("that both are on", () => STILL_ON.test(text("[data-save-trouble]")));
  assert.equal($("[data-settings-page]")!.scrollTop, 0);
});

test("back from the form, the list is where it was left; another visit starts at the top", async (t) => {
  await open(t, "");
  await onList();
  const row = (id: string) => `[data-schedule="${id}"]`;
  const area = () => $("[data-settings-page]")!;
  const isOpen = (id: string) => $(`${row(id)} button[aria-expanded]`)?.getAttribute("aria-expanded");
  await click($(`${row("sched-hourly-audit")} button[aria-expanded]`));
  await click($("[data-finished-schedules] > button"));
  area().scrollTop = 320;
  await editFromList("sched-daily-digest");
  assert.equal($("[data-schedules-page]"), null);
  await click($("[data-schedule-back]"));
  await onList();
  assert.equal(area().scrollTop, 320);
  assert.equal(isOpen("sched-hourly-audit"), "true");
  assert.equal(isOpen("sched-daily-digest"), "false");
  assert.equal($("[data-finished-schedules] > button")?.getAttribute("aria-expanded"), "true");
});
