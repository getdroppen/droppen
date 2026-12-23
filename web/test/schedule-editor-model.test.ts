// The schedule form without its controls: a schedule read into it and back,
// what an edit sends, what somebody else changed, and what a device can do.
import assert from "node:assert/strict";
import test from "node:test";
import type { StartSessionSchedule } from "../src/features/schedule/approval-model.js";
import {
  changesBetween,
  copyForm,
  createBody,
  exprOf,
  formOf,
  localInputOf,
  losesRecurring,
  missedOf,
  momentOf,
  nameOf,
  newForm,
  optionsSet,
  switchWhen,
  updateBody,
  timeProblem,
  whenOf,
  whenProblem,
  type EditorForm,
  type Filled,
} from "../src/features/schedule/editor/editor-model.js";
import { editorSearch, editorTarget, showsForm } from "../src/features/schedule/editor/schedule-address.js";
import { scheduleSupport } from "../src/features/schedule/schedule-support.js";

const DAY = 86_400_000;
const NOW = Date.now();
const iso = (ms: number) => new Date(ms).toISOString();

function schedule(over: Partial<StartSessionSchedule> = {}, action: Partial<StartSessionSchedule["action"]> = {}): StartSessionSchedule {
  return {
    id: "task",
    name: "Nightly check",
    state: "active",
    trigger: { cron: "0 9 * * *" },
    approval: null,
    createdAt: iso(NOW - DAY),
    updatedAt: iso(NOW - DAY),
    createdBy: null,
    expiresAt: null,
    finishedAt: null,
    jitterSeconds: 0,
    lastRun: null,
    legacyStart: false,
    maxRuns: null,
    missed: "skip",
    nextRunAt: iso(NOW + DAY),
    notifyOnFailure: null,
    overlap: "skip",
    problem: null,
    runCount: 0,
    ...over,
    action: { kind: "start_session", source: "claude", cwd: "/code/shop", prompt: "Look.", model: "m-1", effort: "low", permission: "auto", ...action },
  };
}

/** The form as it opens on `opened`, with `change` made on it: what the page would hand over. */
function filled(opened: StartSessionSchedule, change: Partial<EditorForm> = {}, over: Partial<Filled> = {}): Filled {
  const { cwd, model, effort, permission } = opened.action;
  return {
    form: { ...formOf(opened), ...change },
    cwd,
    model: model ?? null,
    effort: effort ?? null,
    permission: permission ?? null,
    ...over,
  };
}

const edit = (opened: StartSessionSchedule, change: Partial<EditorForm> = {}, over: Partial<Filled> = {}, latest = opened) =>
  updateBody(filled(opened, change, over), opened, latest);

test("a form nobody touched sends nothing, however the schedule was written", () => {
  const plain = [
    schedule(),
    schedule({ trigger: { cron: "0 9 * * MON-FRI" } }),
    schedule({ trigger: { cron: "00 09 * * *" } }),
    schedule({ trigger: { cron: "*/7 1-5 2 * *" }, jitterSeconds: 30, overlap: "allow", missed: "run_once" }),
    // Seconds, and another offset, neither of which the fields can show.
    schedule({ trigger: { at: iso(NOW + 3 * DAY + 12_345) }, missed: "run_once" }),
    schedule({ trigger: { at: iso(NOW + 3 * DAY) }, missed: "skip" }),
    schedule({ expiresAt: iso(NOW + 9 * DAY + 12_345), maxRuns: 5, notifyOnFailure: "claude/a" }),
    schedule({}, { model: null, effort: null, permission: null, account: "local", title: " {date} ", reportTo: "codex/b", afterRun: "keep", statusReceipts: false }),
    schedule({}, { source: "acp", acpAgent: "gone-agent", model: null, effort: null, permission: null }),
  ];
  for (const opened of plain) assert.equal(edit(opened), null, JSON.stringify(opened.trigger));
});

test("an edit sends only the field that was changed", () => {
  const opened = schedule({ notifyOnFailure: "claude/a", expiresAt: iso(NOW + 9 * DAY), maxRuns: 5 });
  assert.deepEqual(edit(opened, { name: "Another" }), { name: "Another" });
  assert.deepEqual(edit(opened, { when: { ...whenOf(opened.trigger), hour: 7 } }), { trigger: { cron: "0 7 * * *" } });
  assert.deepEqual(edit(opened, { missed: "run_once" }), { missed: "run_once" });
  assert.deepEqual(edit(opened, { overlap: "allow" }), { overlap: "allow" });
  assert.deepEqual(edit(opened, { maxRuns: "8" }), { maxRuns: 8 });
  assert.deepEqual(edit(opened, { notifyOnFailure: "codex/b" }), { notifyOnFailure: "codex/b" });
});

test("cleared fields are sent the way the device takes for cleared: null would mean unchanged", () => {
  const opened = schedule({ notifyOnFailure: "claude/a", expiresAt: iso(NOW + 9 * DAY), maxRuns: 5 });
  assert.deepEqual(edit(opened, { notifyOnFailure: "", expiresAt: "", maxRuns: "" }), { notifyOnFailure: "", expiresAt: "", maxRuns: 0 });
  // A name cannot be cleared: it goes back to what the task does.
  assert.deepEqual(edit(opened, { name: " " }), { name: "Look." });
});

test("the action goes whole, with what the form does not show left as it was", () => {
  const opened = schedule({}, { account: "acct", title: "Check {date}", reportTo: "codex/b", statusReceipts: false, afterRun: "archive" });
  assert.deepEqual(edit(opened, { prompt: "Look twice." }), { action: { ...opened.action, prompt: "Look twice." } });
  // Set to nothing, a field is left out of the action: that is how it is cleared.
  const { title: _title, reportTo: _reportTo, account: _account, ...rest } = opened.action;
  assert.deepEqual(edit(opened, { title: "", reportTo: "", account: null, afterRun: "keep" })?.action, (({ afterRun: _a, ...kept }) => kept)(rest));
  assert.deepEqual(edit(opened, {}, { cwd: "/code/docs", model: null, effort: "high", permission: "plan" })?.action, {
    ...opened.action,
    cwd: "/code/docs",
    model: null,
    effort: "high",
    permission: "plan",
  });
});

test("another agent takes the login, the ACP agent and the choices with it", () => {
  const opened = schedule({}, { account: "acct" });
  const toAcp = edit(opened, { agent: { source: "acp", acpAgent: "docs" }, account: null }, { model: null, effort: null, permission: null })?.action;
  assert.deepEqual(toAcp, { kind: "start_session", source: "acp", acpAgent: "docs", cwd: "/code/shop", prompt: "Look.", model: null, effort: null, permission: null });
  const back = schedule({}, { source: "acp", acpAgent: "docs" });
  const action = edit(back, { agent: { source: "codex", acpAgent: null } })?.action;
  assert.equal(action?.kind === "start_session" && "acpAgent" in action, false);
});

test("from recurring to once, what a one-time task may not have is cleared", () => {
  const opened = schedule({ jitterSeconds: 60, expiresAt: iso(NOW + 9 * DAY), maxRuns: 5 });
  const when = { ...switchWhen(whenOf(opened.trigger), "once", NOW) };
  assert.deepEqual(edit(opened, { when }), {
    trigger: { at: momentOf(when.at) },
    // It follows the kind, as the form shows it, unless it was picked.
    missed: "run_once",
    expiresAt: "",
    maxRuns: 0,
    jitterSeconds: 0,
  });
  assert.equal(edit(opened, { when, missed: "skip" })?.missed, undefined);
  assert.deepEqual(Object.keys(edit(schedule(), { when }) ?? {}), ["trigger", "missed"]);
});

test("mine over theirs: my fields, on the action as it is now", () => {
  const opened = schedule({}, { title: "Check" });
  const latest = schedule({ name: "Theirs", overlap: "allow" }, { title: "Theirs", prompt: "Theirs.", cwd: "/code/theirs" });
  assert.deepEqual(edit(opened, { prompt: "Mine." }, {}, latest), { action: { ...latest.action, prompt: "Mine." } });
  // The same field on both sides is mine; one only they touched is not sent.
  assert.deepEqual(edit(opened, { name: "Mine" }, {}, latest), { name: "Mine" });
  assert.deepEqual(edit(opened, { title: "" }, {}, latest)?.action, (({ title: _t, ...rest }) => rest)(latest.action));
});

test("made recurring meanwhile, its end, limit and delay are theirs to keep, whatever the form still shows", () => {
  const opened = schedule({ trigger: { at: iso(NOW + DAY) }, missed: "run_once" });
  const latest = schedule({ missed: "run_once", expiresAt: iso(NOW + 30 * DAY), maxRuns: 5, jitterSeconds: 60 });
  const body = edit(opened, { prompt: "Look twice." }, {}, latest);
  assert.deepEqual(body, { action: { ...latest.action, prompt: "Look twice." } });
  const moved = edit(opened, { when: { ...formOf(opened).when, at: localInputOf(NOW + 2 * DAY) } }, {}, latest)!;
  assert.deepEqual([moved.expiresAt, moved.maxRuns, moved.jitterSeconds], ["", 0, 0], "given a time of its own here, it runs once again");
});

test("made a one-time task meanwhile, it is sent nothing it would be refused for, and what is left out is known", () => {
  const opened = schedule();
  const latest = schedule({ trigger: { at: iso(NOW + DAY) } });
  const change = { prompt: "Look twice.", maxRuns: "3", overlap: "allow" as const, expiresAt: localInputOf(NOW + 9 * DAY) };
  assert.deepEqual(edit(opened, change, {}, latest), { action: { ...latest.action, prompt: "Look twice." } });
  assert.equal(losesRecurring(filled(opened, change), opened, latest), true);
  assert.equal(losesRecurring(filled(opened, { prompt: "Look twice." }), opened, latest), false, "nothing of that was changed here");
  assert.equal(losesRecurring(filled(opened, change), opened, opened), false, "it is recurring still");
  const weekly = { ...change, when: switchWhen(formOf(opened).when, "weekly", NOW) };
  assert.equal(losesRecurring(filled(opened, weekly), opened, latest), false, "mine makes it recurring again");
  assert.equal(edit(opened, weekly, {}, latest)!.maxRuns, 3);
});

test("what keeps a time from being saved is said as it is", () => {
  const form = formOf(schedule());
  const problem = (over: Partial<EditorForm>, before: EditorForm | null = null) => timeProblem({ ...form, ...over }, before, NOW);
  assert.equal(problem({}), null);
  assert.equal(problem({ when: { ...form.when, kind: "weekly", days: [] } }), "pick at least one day");
  assert.match(problem({ when: { ...form.when, kind: "cron", expr: "0 9 * *" } })!, /five fields/);
  assert.equal(problem({ expiresAt: localInputOf(NOW - DAY) }), "that time has already passed");
  // No clock shows it, as none shows an hour that a change to summer time skips.
  assert.equal(problem({ expiresAt: `${new Date(NOW).getFullYear() + 1}-02-30T09:00` }), "a clock change skips that time; pick another");
  assert.equal(problem({ expiresAt: localInputOf(NOW + DAY) }), null);
  const past = { ...form, when: { ...form.when, kind: "once" as const, at: localInputOf(NOW - DAY) } };
  assert.equal(timeProblem(past, null, NOW), "that time has already passed");
  assert.equal(timeProblem({ ...past, name: "Other" }, past, NOW), null, "the moment it already has");
  assert.equal(problem({ when: past.when, expiresAt: localInputOf(NOW - DAY) }, past), null, "a one-time task has no end");
});

test("only the address of a form is one, so only there may a phone's own bars go", () => {
  const section = "scheduled tasks";
  assert.equal(showsForm({ section, schedule: "new" }), true);
  assert.equal(showsForm({ section, schedule: "copy:task" }), true);
  assert.equal(showsForm({ schedule: "new" }), false, "that is the first page of the settings");
  assert.equal(showsForm({ section: "general", schedule: "new" }), false);
  assert.equal(showsForm({ section, schedule: "" }), false, "that is the list");
  assert.equal(showsForm({ section }), false);
});

test("what somebody else changed, field by field", () => {
  const opened = schedule({}, { title: "Check" });
  assert.deepEqual(changesBetween(opened, { ...opened, updatedAt: iso(NOW) }), [], "saved without a change is none");
  assert.deepEqual(changesBetween(opened, schedule({ state: "paused", trigger: { cron: "0 8 * * *" }, maxRuns: 3 }, { prompt: "Theirs.", afterRun: "archive" })), [
    { field: "trigger", was: { cron: "0 9 * * *" }, now: { cron: "0 8 * * *" } },
    { field: "state", was: "active", now: "paused" },
    { field: "maxRuns", was: null, now: 3 },
    { field: "prompt", was: "Look.", now: "Theirs." },
    { field: "title", was: "Check", now: null },
    { field: "afterRun", was: null, now: "archive" },
  ]);
  const sends = { ...schedule(), action: { kind: "send_message" as const, target: "claude/a", message: "Hi" } };
  assert.deepEqual(changesBetween(schedule(), sends), [{ field: "kind", was: "start_session", now: "send_message" }]);
  // A field a device from before it does not send is no change of it.
  const { notifyOnFailure: _n, ...older } = schedule();
  assert.deepEqual(changesBetween(schedule(), older as StartSessionSchedule), []);
});

test("a new task sends what is set, and leaves the rest to the device's defaults", () => {
  const form = { ...newForm({ source: "claude", acpAgent: null }), prompt: "Check the lockfile.\nThen report." };
  const all: Filled = { form, cwd: "/code/shop", model: "m-1", effort: null, permission: "auto" };
  assert.deepEqual(createBody(all), {
    name: "Check the lockfile.",
    trigger: { cron: "0 9 * * *" },
    action: { kind: "start_session", source: "claude", model: "m-1", effort: null, permission: "auto", cwd: "/code/shop", prompt: "Check the lockfile.\nThen report." },
  });
  const end = localInputOf(NOW + 9 * DAY);
  const set = { ...form, account: "acct", title: "T", reportTo: "a/b", afterRun: "archive" as const, notifyOnFailure: "c/d", missed: "run_once" as const, overlap: "allow" as const, expiresAt: end, maxRuns: "3" };
  assert.deepEqual(createBody({ ...all, form: set }), {
    ...createBody(all),
    action: { ...createBody(all).action, account: "acct", title: "T", reportTo: "a/b", afterRun: "archive" },
    missed: "run_once",
    notifyOnFailure: "c/d",
    overlap: "allow",
    expiresAt: momentOf(end),
    maxRuns: 3,
  });
  // Filled in for a recurring one and then made one-time: none of it goes along.
  const once = createBody({ ...all, form: { ...set, missed: null, when: switchWhen(set.when, "once", NOW) } });
  assert.deepEqual(Object.keys(once).sort(), ["action", "name", "notifyOnFailure", "trigger"]);
});

test("a copy: the same task, with times that are still ahead", () => {
  const past = copyForm(schedule({ trigger: { at: iso(NOW - 3 * DAY) }, missed: "run_once", expiresAt: iso(NOW - DAY) }, { model: null, permission: "plan" }), "Copy", NOW);
  assert.equal(whenProblem(past.when, NOW), null);
  assert.equal(past.expiresAt, "");
  assert.deepEqual(past.picks, { effort: "low", permission: "plan" }, "what was left to a default is picked anew");
  assert.equal(past.name, "Copy");
  const ahead = copyForm(schedule({ trigger: { at: iso(NOW + 3 * DAY) } }), "Copy", NOW);
  assert.equal(ahead.when.at, localInputOf(NOW + 3 * DAY));
});

test("the controls and the expression say the same", () => {
  const shown = (cron: string) => {
    const when = whenOf({ cron });
    return [when.kind, exprOf(when)];
  };
  assert.deepEqual(shown("30 8 * * *"), ["daily", "30 8 * * *"]);
  assert.deepEqual(shown("30 8 * * 1,2,3,4,5"), ["weekly", "30 8 * * 1-5"]);
  assert.deepEqual(shown("0 18 * * 3,1"), ["weekly", "0 18 * * 1,3"]);
  assert.deepEqual(shown("0 18 * * 7"), ["weekly", "0 18 * * 0"]);
  assert.deepEqual(shown("15 * * * *"), ["hours", "15 * * * *"]);
  assert.deepEqual(shown("5 */6 * * *"), ["hours", "5 */6 * * *"]);
  for (const cron of ["0 9,17 * * *", "0 9 1 * *", "*/5 * * * *", "0 0 L * *", "nonsense"]) assert.deepEqual(shown(cron), ["cron", cron]);
  // From a preset to the expression and back keeps what was there.
  const daily = whenOf({ cron: "30 8 * * *" });
  assert.equal(switchWhen(daily, "cron", NOW).expr, "30 8 * * *");
  assert.equal(exprOf(switchWhen(switchWhen(daily, "weekly", NOW), "daily", NOW)), "30 8 * * *");
  assert.equal(switchWhen(daily, "once", NOW).at.slice(11), "08:30", "tomorrow, at the hour that was there");
});

test("what is wrong with a time is said, and only when it is", () => {
  const base = whenOf({ cron: "0 9 * * *" });
  const once = (at: string) => whenProblem({ ...base, kind: "once", at }, NOW);
  assert.equal(once(""), "pick a date and a time");
  assert.equal(once(localInputOf(NOW - 5 * 60_000)), "that time has already passed");
  assert.equal(once(localInputOf(NOW + 5 * 60_000)), null);
  assert.equal(whenProblem({ ...base, kind: "weekly", days: [] }, NOW), "pick at least one day");
  assert.equal(whenProblem({ ...base, kind: "cron", expr: "0 9 * *" }, NOW), "a schedule is five fields: minute hour day-of-month month day-of-week");
  assert.equal(whenProblem({ ...base, kind: "cron", expr: "@daily" }, NOW), null, "the device may read what this page cannot");
});

test("a moment goes out with this browser's offset, and is the same moment", () => {
  for (const ms of [NOW + DAY, NOW + 100 * DAY, NOW + 200 * DAY, NOW + 300 * DAY]) {
    const input = localInputOf(ms);
    const moment = momentOf(input);
    assert.match(moment ?? "", /^\d{4}-\d\d-\d\dT\d\d:\d\d:00[+-]\d\d:\d\d$/);
    assert.equal(Date.parse(moment!), Math.floor(ms / 60_000) * 60_000);
  }
  assert.equal(momentOf(""), null);
  assert.equal(momentOf("2027-02-30T09:00"), null);
});

test("a missed time follows the kind, unless it was picked or the task had its own", () => {
  const form = newForm({ source: "claude", acpAgent: null });
  const once = { ...form, when: switchWhen(form.when, "once", NOW) };
  assert.equal(missedOf(form, null), "skip");
  assert.equal(missedOf(once, null), "run_once");
  assert.equal(missedOf({ ...once, missed: "skip" }, null), "skip");
  const opened = schedule({ missed: "run_once" });
  assert.equal(missedOf(form, opened), "run_once", "there and back again: what the task has");
});

test("a task without a name is called by the first line of what it does", () => {
  assert.equal(nameOf({ name: " Mine ", prompt: "x" }), "Mine");
  assert.equal(nameOf({ name: "", prompt: "\n  First line  \nsecond" }), "First line");
  assert.equal([...nameOf({ name: "", prompt: "长".repeat(80) })].length, 60);
  assert.equal(nameOf({ name: "", prompt: " " }), "");
});

test("the form's address, both ways", () => {
  for (const target of [{ kind: "new" }, { kind: "edit", id: "a-1" }, { kind: "copy", id: "a-1" }, { kind: "replace", id: "a-1" }] as const) {
    assert.deepEqual(editorTarget(editorSearch(target).schedule), target);
  }
  assert.equal(editorTarget(undefined), null);
  assert.equal(editorTarget(""), null);
});

test("what a device can do is read off its schedules, then off its version", () => {
  const full = schedule();
  const { notifyOnFailure: _n, ...older } = full;
  const basic = older as StartSessionSchedule;
  const sends = { ...basic, action: { kind: "send_message" as const, target: "claude/a", message: "Hi" } };
  assert.equal(scheduleSupport([full], "0.2.160"), "full", "a null field is a field");
  assert.equal(scheduleSupport([basic, sends], "0.2.160"), "full");
  assert.equal(scheduleSupport([basic], "0.3.0"), "basic", "what it sent outweighs its number");
  for (const [version, support] of [
    ["0.2.160", "basic"],
    ["0.2.160+gabc1234", "basic"],
    ["v0.2.159", "basic"],
    ["0.2.161", "full"],
    ["0.10.0", "full"],
    ["1.0.0", "full"],
    ["0.2.160+preview", "full"],
    ["", "basic"],
    [null, "basic"],
  ] as const) {
    assert.equal(scheduleSupport([], version), support, String(version));
  }
});

test("what is set out of sight is counted, and a form nobody touched there counts nothing", () => {
  const all = { legacy: false, notices: true };
  const form = { ...newForm({ source: "claude", acpAgent: null }), prompt: "Check the lockfile.\nThen report." };
  assert.equal(optionsSet(form, null, all), 0);
  const once = { ...form, when: switchWhen(form.when, "once", Date.now()) };
  assert.equal(optionsSet(once, null, all), 0, "a one-time task makes up for a missed time by itself");
  assert.equal(optionsSet({ ...form, name: "Check the lockfile." }, null, all), 0, "the name it would get anyway");
  const set = {
    ...form,
    name: "Weekly check",
    title: "Lockfile {date}",
    afterRun: "archive" as const,
    reportTo: "claude/a",
    notifyOnFailure: "claude/b",
    missed: "run_once" as const,
    overlap: "allow" as const,
    expiresAt: localInputOf(NOW + 30 * DAY),
    maxRuns: "3",
  };
  assert.equal(optionsSet(set, null, all), 9);
  assert.equal(optionsSet(set, null, { legacy: true, notices: true }), 6, "an older task has no title, report or archiving");
  assert.equal(optionsSet(set, null, { legacy: false, notices: false }), 8, "nor an older device the notice");
  assert.equal(optionsSet({ ...set, when: once.when }, null, all), 5, "a one-time task has no overlap, end or limit, and makes up for a missed time anyway");
});
