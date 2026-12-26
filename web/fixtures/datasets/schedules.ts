/**
 * Synthetic scheduled tasks and their runs: one of every state a task or a
 * run can be in, all made up, all relative to the clock handed in. Times line
 * up with the expressions in the browser's own zone, moved by
 * `deviceAheadMinutes` for a device whose clock is somewhere else.
 */
import type { components } from "@/api/schema";
import { nextOccurrences } from "@/features/schedule/cron-model";
import { createClock, SYNTHETIC_PROJECTS, type Clock } from "./common";

export type Schedule = components["schemas"]["Schedule"];
export type ScheduleList = components["schemas"]["ScheduleList"];
export type ScheduleRun = NonNullable<components["schemas"]["ScheduleRun"]>;
type ScheduledTask = components["schemas"]["ScheduledTask"];
type ScheduledTaskCreate = components["schemas"]["ScheduledTaskCreate"];
type StartSession = Extract<Schedule["action"], { kind: "start_session" }>;

const MINUTE = 60_000;
const DAY = 24 * 60 * MINUTE;

/** A target no session list has: what an archived session looks like from the page. */
const GONE_SESSION = "claude/sess-archived-notes";

/** The session of the one run whose first turn is still going. */
export const RUNNING_SESSION = "acp/sess-release-notes";

/** The session of the task whose gateway leaves auto mode's checks unanswered. */
export const UNCHECKED_SESSION = "claude/sess-gateway-changelog";

/** What a device writes down for a turn that failed on that. */
export const UNCHECKED_ERROR =
  "Some actions did not run: auto mode's safety check was unavailable. This account or gateway may not support it. Set the task's or session's permission to acceptEdits: commands then wait for approval.";

/** The next time `expr` names, on a clock `aheadMinutes` ahead of this browser's. */
export function nextRunOf(expr: string, now: number, aheadMinutes = 0): string | null {
  const ahead = aheadMinutes * MINUTE;
  const next = nextOccurrences(expr, new Date(now + ahead), 1)[0];
  return next ? new Date(next.getTime() - ahead).toISOString() : null;
}

/** The clock the preview is made at, and how far the device's own is ahead of it. */
type DeviceClock = Clock & { deviceAheadMinutes?: number };

function schedule(clock: DeviceClock, fields: Pick<Schedule, "id" | "name" | "trigger" | "action"> & Partial<Schedule>): Schedule {
  const base: Schedule = {
    ...fields,
    state: fields.state ?? "active",
    createdAt: fields.createdAt ?? clock.daysAgo(12),
    updatedAt: fields.updatedAt ?? clock.daysAgo(2),
    createdBy: fields.createdBy ?? null,
    expiresAt: fields.expiresAt ?? null,
    finishedAt: fields.finishedAt ?? null,
    jitterSeconds: fields.jitterSeconds ?? 0,
    lastRun: fields.lastRun ?? null,
    legacyStart: fields.legacyStart ?? false,
    maxRuns: fields.maxRuns ?? null,
    missed: fields.missed ?? "skip",
    nextRunAt: fields.nextRunAt ?? null,
    overlap: fields.overlap ?? "skip",
    problem: fields.problem ?? null,
    runCount: fields.runCount ?? 0,
    approval: fields.approval ?? null,
    notifyOnFailure: fields.notifyOnFailure ?? null,
  };
  if (base.state === "active" && !base.problem && fields.nextRunAt === undefined) {
    base.nextRunAt = "cron" in base.trigger ? nextRunOf(base.trigger.cron, clock.now, clock.deviceAheadMinutes) : base.trigger.at;
  }
  return base;
}

function start(fields: Omit<StartSession, "kind">): StartSession {
  return { kind: "start_session", ...fields };
}

/** One run. `firedMsAgo` places it; everything else defaults to a first turn that ended well. */
function run(clock: Clock, scheduleId: string, n: number, firedMsAgo: number, fields: Partial<ScheduleRun> = {}): ScheduleRun {
  const fired = clock.now - firedMsAgo;
  const status = fields.status ?? "started";
  const outcome = fields.outcome === undefined ? (status === "started" ? "completed" : null) : fields.outcome;
  const durationMs = fields.durationMs === undefined ? (outcome === "completed" ? 3 * MINUTE + 12_000 : null) : fields.durationMs;
  const lateByMs = fields.lateByMs ?? 4_000;
  return {
    archive: null,
    archiveError: null,
    error: null,
    qid: null,
    sessionRef: null,
    trigger: "timer",
    warning: null,
    ...fields,
    runId: `run-${scheduleId}-${n}`,
    scheduleId,
    status,
    outcome,
    durationMs,
    lateByMs,
    firedAt: new Date(fired).toISOString(),
    scheduledFor: new Date(fired - lateByMs).toISOString(),
    finishedAt: durationMs === null ? null : new Date(fired + durationMs).toISOString(),
  };
}

/** A pending approval's two tasks, as the approval pages have always shown them. */
function pendingSchedules(clock: Clock): Schedule[] {
  return [
    schedule(clock, {
      id: "sched-pending-release",
      name: "Nightly release check",
      state: "needs_approval",
      trigger: { cron: "0 9 * * *" },
      action: start({
        source: "claude",
        cwd: SYNTHETIC_PROJECTS.shopApi,
        prompt: "Verify release artifacts, check dependency audit status, and summarize any blocking errors.",
        permission: "bypassPermissions",
        model: "model-alpha",
        effort: "high",
        account: "acct-claude-work",
      }),
      createdAt: clock.hoursAgo(2),
      updatedAt: clock.minutesAgo(18),
      createdBy: "claude/sess-checkout-retry",
      expiresAt: clock.hoursFromNow(24 * 30),
      maxRuns: 30,
      approval: {
        askedAt: clock.minutesAgo(18),
        askedBy: "claude/sess-checkout-retry",
        changed: ["created"],
        // biome-ignore lint/suspicious/noThenProperty: OpenAPI ScheduleApproval schema field is named "then"
        then: "active",
      },
    }),
    schedule(clock, {
      id: "sched-pending-migration",
      name: "One-time docs migration check",
      state: "needs_approval",
      trigger: { at: clock.hoursFromNow(2) },
      action: start({
        source: "acp",
        acpAgent: "build-runner",
        cwd: SYNTHETIC_PROJECTS.docsSite,
        prompt: "Run the link and schema migration dry run and report any broken references.",
        permission: "custom-unrestricted",
        model: null,
        account: "local",
      }),
      createdAt: clock.hoursAgo(5),
      updatedAt: clock.minutesAgo(7),
      createdBy: "codex/sess-docs-check",
      missed: "run_once",
      approval: {
        askedAt: clock.minutesAgo(7),
        askedBy: "codex/sess-docs-check",
        changed: ["prompt", "permission", "cwd"],
        // biome-ignore lint/suspicious/noThenProperty: OpenAPI ScheduleApproval schema field is named "then"
        then: "active",
      },
    }),
  ];
}

export interface ScheduleFixture {
  list: ScheduleList;
  /** Every task's runs, newest first. */
  runs: Map<string, ScheduleRun[]>;
}

/** One task of every kind and state, each with runs that led there. */
export function createScheduleFixture(clock: DeviceClock = createClock()): ScheduleFixture {
  const runs = new Map<string, ScheduleRun[]>();
  const withRuns = (made: Schedule, history: ScheduleRun[]): Schedule => {
    runs.set(made.id, history);
    return { ...made, lastRun: history[0] ?? null, runCount: made.runCount || history.length };
  };
  // The device's last nine o'clock, whatever hour the preview opens at.
  const there = clock.now + (clock.deviceAheadMinutes ?? 0) * MINUTE;
  const nine = new Date(there);
  nine.setHours(9, 0, 4, 0);
  const sinceNine = there - nine.getTime() + (nine.getTime() > there ? DAY : 0);
  const daily = (days: number) => sinceNine + days * DAY;
  const [checkout, tokens, eviction] = ["claude/sess-checkout-retry", "claude/sess-design-tokens", "claude/sess-cache-eviction"];

  const nightly = "sched-daily-digest";
  const standup = "sched-standup-note";
  const hourly = "sched-hourly-audit";
  const bench = "sched-nightly-bench";
  const queued = "sched-release-reminder";
  const gone = "sched-archived-target";
  const unread = "sched-report-lost";
  const build = "sched-build-runner";
  const changelog = "sched-changelog-draft";

  const schedules: Schedule[] = [
    withRuns(
      schedule(clock, {
        id: nightly,
        name: "Daily dependency check",
        trigger: { cron: "0 9 * * *" },
        action: start({
          source: "claude",
          cwd: SYNTHETIC_PROJECTS.shopApi,
          prompt: "Check the lockfile for outdated packages and summarize what is worth updating.",
          model: "model-alpha",
          effort: "medium",
          permission: "auto",
          afterRun: "archive",
        }),
        maxRuns: 60,
        createdBy: "claude/sess-checkout-retry",
      }),
      [
        run(clock, nightly, 14, daily(0), { sessionRef: checkout, archive: "pending" }),
        run(clock, nightly, 13, daily(0) + 95 * MINUTE, {
          sessionRef: tokens,
          trigger: "manual",
          lateByMs: 0,
          durationMs: 48_000,
        }),
        run(clock, nightly, 12, daily(1) - 12 * MINUTE, {
          status: "failed",
          error: "the working directory does not exist: /Users/alex/code/shop-api",
          lateByMs: 12 * MINUTE,
        }),
        run(clock, nightly, 11, daily(2), {
          sessionRef: eviction,
          outcome: "error",
          error: "the account ran out of quota for this week",
          durationMs: 41_000,
        }),
        run(clock, nightly, 10, daily(3), { status: "skipped_busy" }),
        run(clock, nightly, 9, daily(4), { status: "skipped_missed", lateByMs: 9 * 60 * MINUTE }),
        run(clock, nightly, 8, daily(5) - 40 * MINUTE, {
          sessionRef: tokens,
          trigger: "catch_up",
          lateByMs: 40 * MINUTE,
          archive: "archived",
        }),
        run(clock, nightly, 7, daily(6), {
          sessionRef: tokens,
          outcome: "exited",
          warning: "the session it reports to is archived; the session was started all the same",
        }),
        run(clock, nightly, 6, daily(7), {
          sessionRef: tokens,
          archive: "gave_up",
          archiveError: "a background task is still running in it",
        }),
        ...Array.from({ length: 5 }, (_, i) =>
          run(clock, nightly, 5 - i, daily(8 + i), {
            sessionRef: tokens,
            archive: "archived",
            durationMs: (2 + i) * MINUTE + 7_000,
          }),
        ),
      ],
    ),
    withRuns(
      schedule(clock, {
        id: standup,
        name: "Stand-up reminder",
        trigger: { cron: "30 8 * * 1-5" },
        action: {
          kind: "send_message",
          target: checkout,
          message: "Summarize what changed since yesterday and what is still open.",
          ifBusy: "queue",
        },
      }),
      [
        run(clock, standup, 3, daily(0) + 30 * MINUTE, { status: "delivered", sessionRef: checkout }),
        run(clock, standup, 2, daily(1) + 30 * MINUTE, { status: "queued", sessionRef: checkout }),
        run(clock, standup, 1, daily(2) + 30 * MINUTE, {
          status: "skipped_busy",
          sessionRef: checkout,
          warning: "its last message to claude/sess-checkout-retry is still in that session's queue",
        }),
      ],
    ),
    withRuns(
      schedule(clock, {
        id: hourly,
        name: "Hourly lockfile check",
        trigger: { cron: "15 * * * *" },
        action: start({
          source: "codex",
          cwd: SYNTHETIC_PROJECTS.webApp,
          prompt: "Check lockfile drift and outdated devDependencies.",
          model: "model-beta",
          effort: "low",
          permission: "read-only",
        }),
      }),
      [run(clock, hourly, 1, 45 * MINUTE, { status: "skipped_busy" })],
    ),
    withRuns(
      schedule(clock, {
        id: bench,
        name: "Nightly webhook benchmark with the full regression matrix and a long name",
        trigger: { cron: "30 2 * * *" },
        legacyStart: true,
        action: start({
          source: "claude",
          cwd: `${SYNTHETIC_PROJECTS.shopApi}/packages/checkout/benchmarks/webhook-retry`,
          prompt: "Run synthetic load benchmark and flag regressions > 10%.",
          model: "model-alpha",
          effort: "high",
          permission: "auto",
        }),
        overlap: "allow",
      }),
      [
        run(clock, bench, 1, 11 * 60 * MINUTE, {
          status: "failed",
          error: "the working directory does not exist: /Users/alex/code/shop-api/packages/checkout/benchmarks/webhook-retry",
        }),
      ],
    ),
    withRuns(
      schedule(clock, {
        id: changelog,
        name: "Changelog draft",
        trigger: { cron: "0 7 * * *" },
        action: start({
          source: "claude",
          cwd: SYNTHETIC_PROJECTS.docsSite,
          prompt: "Collect yesterday's merged changes and draft the changelog entry.",
          account: "acct-claude-team",
          permission: "auto",
        }),
      }),
      [2, 1].map((n) =>
        run(clock, changelog, n, daily(2 - n) + 2 * 60 * MINUTE, {
          sessionRef: UNCHECKED_SESSION,
          outcome: "error",
          error: UNCHECKED_ERROR,
          durationMs: 21_000,
        }),
      ),
    ),
    schedule(clock, {
      id: "sched-once-cleanup",
      name: "Clean up the preview branch",
      trigger: { at: clock.hoursFromNow(28) },
      action: start({
        source: "claude",
        cwd: SYNTHETIC_PROJECTS.docsSite,
        prompt: "Delete stale preview snapshots and report what was removed.",
        account: "acct-claude-work",
        model: "claude-opus-4-6",
        effort: "high",
        permission: "acceptEdits",
        title: "Preview cleanup {date}",
        reportTo: checkout,
        afterRun: "archive",
      }),
      missed: "run_once",
      notifyOnFailure: tokens,
    }),
    withRuns(
      schedule(clock, {
        id: queued,
        name: "Release notes reminder",
        trigger: { cron: "0 17 * * 5" },
        action: {
          kind: "send_message",
          target: "acp/sess-release-notes",
          message: "Draft this week's release notes from the merged changes.",
        },
      }),
      [run(clock, queued, 1, 3 * DAY, { status: "queued", sessionRef: "acp/sess-release-notes" })],
    ),
    withRuns(
      schedule(clock, {
        id: gone,
        name: "Weekly research digest",
        trigger: { cron: "0 10 * * 1" },
        action: { kind: "send_message", target: GONE_SESSION, message: "Collect this week's notes into one page." },
      }),
      [run(clock, gone, 1, 4 * DAY, { status: "failed", error: `${GONE_SESSION} is archived` })],
    ),
    withRuns(
      schedule(clock, {
        id: unread,
        name: "Coverage report",
        trigger: { cron: "0 18 * * 1,3" },
        action: start({
          source: "claude",
          cwd: SYNTHETIC_PROJECTS.webApp,
          prompt: "Measure test coverage and report anything that dropped.",
          permission: "auto",
          reportTo: GONE_SESSION,
        }),
      }),
      [
        run(clock, unread, 1, 2 * DAY, {
          sessionRef: tokens,
          warning: `the session it reports to, ${GONE_SESSION}, is archived; the session was started all the same`,
        }),
      ],
    ),
    withRuns(
      schedule(clock, {
        id: build,
        name: "Build runner smoke test",
        trigger: { cron: "0 9,17 * * *" },
        action: start({
          source: "acp",
          acpAgent: "docs-agent",
          cwd: SYNTHETIC_PROJECTS.docsSite,
          prompt: "Build the site and open every page once.",
        }),
        expiresAt: clock.hoursFromNow(24 * 40),
      }),
      [run(clock, build, 1, 6 * MINUTE, { sessionRef: RUNNING_SESSION, outcome: null })],
    ),
    schedule(clock, {
      id: "sched-bad-expression",
      name: "Leap day inventory",
      trigger: { cron: "0 0 30 2 *" },
      legacyStart: true,
      problem: "the schedule never comes round",
      action: start({ source: "claude", cwd: SYNTHETIC_PROJECTS.shopApi, prompt: "Count the inventory." }),
    }),
    schedule(clock, {
      id: "sched-paused-docs",
      name: "Weekly docs link check",
      state: "paused",
      legacyStart: true,
      trigger: { cron: "0 10 * * 1" },
      action: start({
        source: "codex",
        cwd: SYNTHETIC_PROJECTS.docsSite,
        prompt: "Verify all relative Markdown links in docs/.",
      }),
    }),
    {
      ...schedule(clock, {
        id: "sched-newer-action",
        name: "Rotate the preview keys",
        trigger: { cron: "0 4 * * 0" },
        action: start({ source: "claude", cwd: SYNTHETIC_PROJECTS.shopApi, prompt: "" }),
      }),
      // A kind of action this page has never heard of: only the wire can say it, the types cannot.
      action: JSON.parse('{ "kind": "run_command", "command": "rotate-keys" }'),
    },
    ...pendingSchedules(clock),
    withRuns(
      schedule(clock, {
        id: "sched-once-done",
        name: "One-time index rebuild",
        state: "completed",
        trigger: { at: clock.daysAgo(3) },
        finishedAt: clock.daysAgo(3),
        action: start({ source: "claude", cwd: SYNTHETIC_PROJECTS.shopApi, prompt: "Rebuild the search index." }),
        missed: "run_once",
      }),
      [run(clock, "sched-once-done", 1, 3 * DAY, { sessionRef: eviction })],
    ),
    withRuns(
      schedule(clock, {
        id: "sched-trial-ended",
        name: "Trial week summary",
        state: "expired",
        trigger: { cron: "0 20 * * *" },
        expiresAt: clock.daysAgo(5),
        finishedAt: clock.daysAgo(5),
        action: start({ source: "codex", cwd: SYNTHETIC_PROJECTS.webApp, prompt: "Summarize the trial day." }),
      }),
      [run(clock, "sched-trial-ended", 1, 6 * DAY, { sessionRef: "codex/sess-search-index", outcome: "error" })],
    ),
  ];

  return {
    list: {
      schedules,
      total: schedules.length,
      unsupported: [
        {
          id: "sched-from-newer-version",
          name: "Quarterly capacity check",
          unknown: ["trigger.timezone"],
          reason:
            "this version of Droppen does not know what this schedule uses (trigger.timezone); a newer version made it. It is kept as it is and does not run here; it runs again once Droppen is updated",
        },
      ],
    },
    runs,
  };
}

const LEGACY_STATUS: Partial<Record<ScheduleRun["status"], ScheduledTask["lastStatus"]>> = {
  started: "ok",
  skipped_busy: "skippedBusy",
  skipped_missed: "skippedMissed",
  failed: "failed",
};

/** A schedule as `/api/scheduled-tasks` shows it, or null for one that route leaves out. */
export function scheduledTaskOf(made: Schedule): ScheduledTask | null {
  const { action, trigger } = made;
  if (action.kind !== "start_session" || action.source === "acp" || !("cron" in trigger)) return null;
  return {
    id: made.id,
    name: made.name,
    source: action.source,
    cwd: action.cwd,
    expr: trigger.cron,
    prompt: action.prompt,
    model: action.model ?? null,
    effort: action.effort ?? null,
    permission: action.permission ?? null,
    enabled: made.state === "active",
    skipIfBusy: made.overlap === "skip",
    lastRunAt: made.lastRun?.firedAt ?? null,
    lastStatus: made.problem ? "invalidExpression" : made.lastRun ? (LEGACY_STATUS[made.lastRun.status] ?? null) : null,
    lastError: made.problem ?? made.lastRun?.error ?? null,
    lastSessionId: made.lastRun?.sessionRef?.split("/")[1] ?? null,
    nextRunAt: made.nextRunAt,
    createdAt: made.createdAt,
    updatedAt: made.updatedAt,
  };
}

/** What `POST /api/scheduled-tasks` stores. */
export function scheduleOfTask(id: string, body: ScheduledTaskCreate, clock: Clock = createClock()): Schedule {
  return schedule(clock, {
    id,
    name: body.name ?? "schedule 1",
    state: body.enabled === false ? "paused" : "active",
    legacyStart: true,
    trigger: { cron: body.expr },
    action: start({
      source: body.source,
      cwd: body.cwd,
      prompt: body.prompt,
      model: body.model ?? null,
      effort: body.effort ?? null,
      permission: body.permission ?? null,
    }),
    overlap: body.skipIfBusy === false ? "allow" : "skip",
    createdAt: clock.isoOffset(0),
    updatedAt: clock.isoOffset(0),
  });
}
