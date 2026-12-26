// What the scheduled tasks list says: every state of a task, every way a run
// can go, and nothing that would read as more than is known.
import assert from "node:assert/strict";
import test from "node:test";
import {
  formatDayTime,
  formatSpan,
  nextWords,
  problemText,
  runNotes,
  runWarnings,
  runWords,
  whenText,
  type ScheduleRun,
} from "../src/features/schedule/schedule-words.js";

type Schedule = import("../src/api/schema.js").components["schemas"]["Schedule"];

/** The key with its values filled in: what English shows. */
const t = (key: string, opts: Record<string, unknown> = {}) => key.replace(/\{\{(\w+)\}\}/g, (_, name) => String(opts[name]));

function run(fields: Partial<ScheduleRun> = {}): ScheduleRun {
  return {
    runId: "run-1",
    scheduleId: "sched-1",
    scheduledFor: "2026-01-01T09:00:00.000Z",
    firedAt: "2026-01-01T09:00:00.000Z",
    finishedAt: null,
    durationMs: null,
    lateByMs: 0,
    trigger: "timer",
    status: "started",
    outcome: null,
    sessionRef: "claude/s-1",
    archive: null,
    archiveError: null,
    error: null,
    warning: null,
    qid: null,
    ...fields,
  };
}

function schedule(fields: Partial<Schedule> = {}): Schedule {
  return {
    id: "sched-1",
    name: "Task",
    state: "active",
    trigger: { cron: "0 9 * * *" },
    action: { kind: "start_session", source: "claude", cwd: "/work", prompt: "Go." },
    createdAt: "2026-01-01T00:00:00.000Z",
    updatedAt: "2026-01-01T00:00:00.000Z",
    createdBy: null,
    expiresAt: null,
    finishedAt: null,
    jitterSeconds: 0,
    lastRun: null,
    legacyStart: false,
    maxRuns: null,
    missed: "skip",
    nextRunAt: null,
    notifyOnFailure: null,
    overlap: "skip",
    problem: null,
    runCount: 0,
    approval: null,
    ...fields,
  };
}

const said = (r: ScheduleRun, running = false) => {
  const { text, tone } = runWords(r, t, { running });
  return [text, tone];
};

test("a run is green only once its first turn ended well", () => {
  const finished = { finishedAt: "2026-01-01T09:03:12.000Z", durationMs: 192_000 };
  assert.deepEqual(said(run({ outcome: "completed", ...finished })), ["started a session; first turn took 3 min 12 s", "ok"]);
  assert.deepEqual(said(run({ outcome: "completed" })), ["started a session; first turn done", "ok"]);
  assert.deepEqual(said(run({ outcome: "error", ...finished })), ["started a session; first turn failed", "danger"]);
  assert.deepEqual(said(run({ outcome: "exited", ...finished })), ["started a session; it exited before its first turn was over", "danger"]);
  assert.deepEqual(said(run({ status: "delivered" })), ["delivered to the session when it was sent", "neutral"]);
  assert.deepEqual(said(run({ status: "queued" })), ["queued when it was sent; open the session for what came next", "neutral"]);
  assert.deepEqual(said(run({ status: "failed", error: "no such directory" })), ["failed: no such directory", "danger"]);
  assert.deepEqual(said(run({ status: "failed" })), ["failed", "danger"]);
  assert.deepEqual(said(run({ status: "skipped_busy", warning: "its last message still waits" })), ["skipped: its last message still waits", "warn"]);
  assert.deepEqual(said(run({ status: "skipped_busy" })), ["skipped: the run before was not over", "warn"]);
  assert.deepEqual(said(run({ status: "skipped_missed" })), ["missed: the server was not running then", "warn"]);
});

test("a run without a result is called running only when its session still is", () => {
  assert.deepEqual(said(run(), true), ["running; no result yet", "neutral"]);
  assert.deepEqual(said(run(), false), ["started a session", "neutral"]);
});

test("a status from a newer device is shown as it is, never dropped", () => {
  assert.deepEqual(said(run({ status: "postponed" as ScheduleRun["status"] })), ["unknown result “postponed”", "neutral"]);
});

test("the notes beside a run: by hand, made up, how late, and its archiving", () => {
  assert.deepEqual(runNotes(run(), t), []);
  assert.deepEqual(runNotes(run({ lateByMs: 60_000 }), t), [], "a minute is the scheduler's own tick");
  assert.deepEqual(runNotes(run({ lateByMs: 12 * 60_000 + 9_000 }), t), ["12 min late"], "in minutes, no seconds");
  assert.deepEqual(runNotes(run({ lateByMs: 125 * 60_000, trigger: "catch_up" }), t), ["made up for a missed time", "2 h 5 min late"]);
  assert.deepEqual(runNotes(run({ lateByMs: 12 * 60_000, trigger: "manual" }), t), ["by hand"], "a run by hand is not late");
  assert.deepEqual(runNotes(run({ lateByMs: 12 * 60_000, status: "skipped_missed" }), t), [], "a missed one did not run late");
  assert.deepEqual(runNotes(run({ archive: "archived" }), t), ["session archived"]);
  assert.deepEqual(runNotes(run({ archive: "pending" }), t), ["session waits to be archived"]);
});

test("a warning can come with any status, and a busy skip's is not said twice", () => {
  assert.deepEqual(runWarnings(run({ outcome: "completed", warning: "the session it reports to is archived" }), t), [
    { text: "note: the session it reports to is archived", tone: "warn" },
  ]);
  assert.deepEqual(runWarnings(run({ status: "failed", error: "gone", warning: "nobody could be told" }), t), [
    { text: "note: nobody could be told", tone: "warn" },
  ]);
  assert.deepEqual(runWarnings(run({ status: "skipped_busy", warning: "still working" }), t), []);
  assert.deepEqual(runWarnings(run({ outcome: "error", error: "out of quota" }), t), [{ text: "out of quota", tone: "danger" }]);
  const unchecked = "Some actions did not run: auto mode's safety check was unavailable. This account or gateway may not support it.";
  const fromServer = `${unchecked} Set the task's or session's permission to acceptEdits: commands then wait for approval.`;
  assert.deepEqual(runWarnings(run({ outcome: "error", error: fromServer }), t), [{ text: unchecked, tone: "danger" }]);
  assert.deepEqual(runWarnings(run({ outcome: "error", error: `API Error: Connection error.\n${fromServer}` }), t), [
    { text: "API Error: Connection error.", tone: "danger" },
    { text: unchecked, tone: "danger" },
  ]);
  assert.deepEqual(runWarnings(run({ archive: "gave_up", archiveError: "a task still runs" }), t), [
    { text: "the session was not archived: a task still runs", tone: "warn" },
  ]);
  assert.deepEqual(runWarnings(run({ archive: "gave_up" }), t), [{ text: "the session was not archived", tone: "warn" }]);
});

test("spans are said in words", () => {
  const spans: [number, string][] = [
    [0, "0 s"],
    [48_400, "48 s"],
    [59_600, "1 min"],
    [60_000, "1 min"],
    [192_000, "3 min 12 s"],
    [3_599_600, "1 h"],
    [2 * 3_600_000, "2 h"],
    [125 * 60_000, "2 h 5 min"],
  ];
  for (const [ms, words] of spans) assert.equal(formatSpan(ms, t), words, String(ms));
});

test("when a task fires: words where there are some, else the expression as it was written", () => {
  const cron = (expr: string) => whenText({ cron: expr }, t);
  assert.deepEqual(cron("0 9 * * *"), { text: "every day at 09:00", raw: false });
  assert.deepEqual(cron("0 9,17 * * *"), { text: "every day at 09:00, 17:00", raw: false });
  assert.deepEqual(cron("30 8 * * 1-5"), { text: "Monday to Friday at 08:30", raw: false });
  assert.deepEqual(cron("0 18 * * 1,3"), { text: "every Monday, Wednesday at 18:00", raw: false });
  assert.deepEqual(cron("0 9 1 * *"), { text: "every month on day 1 at 09:00", raw: false });
  assert.deepEqual(cron("*/15 9-17 * * 1-5"), { text: "*/15 9-17 * * 1-5", raw: true });
  assert.deepEqual(cron("0 9 L * *"), { text: "0 9 L * *", raw: true });
});

// Against a clock now and one a year on: nothing here may depend on today's date.
for (const [name, now] of [["today", new Date()], ["a year on", new Date(Date.now() + 366 * 86_400_000)]] as const) {
  test(`a moment is said by how near it is · ${name}`, () => {
    const at = (days: number, hour = 9) => new Date(now.getFullYear(), now.getMonth(), now.getDate() + days, hour, 5);
    const words = (when: Date, lang = "en") => formatDayTime(when.toISOString(), lang, now.getTime());
    assert.equal(words(at(0)), "today 09:05");
    assert.equal(words(at(1)), "tomorrow 09:05");
    assert.equal(words(at(-1, 23)), "yesterday 23:05");
    assert.equal(words(at(1), "zh-CN"), "明天 09:05");
    assert.match(words(at(3)), /^(Mon|Tue|Wed|Thu|Fri|Sat|Sun) 09:05$/);
    assert.match(words(at(-3)), /^\w{3} \d+(, \d{4})? 09:05$/, "a day gone by is a date, not a weekday that could be next week's");
    assert.match(words(new Date(now.getFullYear() + 2, 0, 15, 9, 5)), new RegExp(`${now.getFullYear() + 2} 09:05$`), "another year is named");
    assert.equal(formatDayTime("not a time", "en", now.getTime()), "not a time");
  });

  test(`what comes next · ${name}`, () => {
    const ms = now.getTime();
    const next = (fields: Partial<Schedule>) => {
      const { text, tone } = nextWords(schedule(fields), t, "en", ms);
      return [text, tone];
    };
    const past = { at: new Date(ms - 60_000).toISOString() };
    const coming = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, 9, 0).toISOString();
    assert.deepEqual(next({ nextRunAt: coming }), ["tomorrow 09:00", "neutral"]);
    assert.deepEqual(next({ problem: "the schedule never comes round" }), ["will not run", "warn"]);
    assert.deepEqual(next({}), ["no next run", "warn"]);
    assert.deepEqual(next({ state: "paused" }), ["paused", "neutral"]);
    assert.deepEqual(next({ state: "paused", trigger: past }), ["paused; its time has passed", "neutral"]);
    assert.deepEqual(next({ state: "paused", trigger: { at: coming } }), ["paused", "neutral"]);
    assert.deepEqual(next({ state: "completed" }), ["finished", "neutral"]);
    assert.deepEqual(next({ state: "expired" }), ["ended", "neutral"]);
  });
}

test("the server's fixed reasons are translated; the parser's own sentence stays as it is", () => {
  const zh = (key: string) => `译：${key}`;
  for (const fixed of ["the schedule never comes round", "the schedule does not parse", "the schedule is empty", "the time is not an RFC 3339 time with an offset"]) {
    assert.equal(problemText(fixed, zh), `译：${fixed}`);
  }
  assert.equal(problemText("CronPattern contains illegal characters.", zh), "CronPattern contains illegal characters.");
});
