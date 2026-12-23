// Whether a run's first turn is still going, from the run and its session's row.
import assert from "node:assert/strict";
import test from "node:test";
import type { GlobalFeedState } from "../src/app/global-feed.js";
import { firstTurnGoing } from "../src/features/schedule/first-turn.js";
import type { ScheduleRun } from "../src/features/schedule/schedule-words.js";
import { LOCAL } from "../src/lib/machines/key.js";

const FIRED = Date.parse("2026-03-10T09:00:00Z");
const after = (ms: number) => new Date(FIRED + ms).toISOString();

const run = (over: Partial<ScheduleRun> = {}) =>
  ({
    runId: "run-1",
    status: "started",
    sessionRef: "claude/abc",
    firedAt: after(0),
    outcome: null,
    finishedAt: null,
    ...over,
  }) as ScheduleRun;

const feed = (activity: string, turnStartedAt?: string) =>
  ({
    machine: LOCAL,
    connected: true,
    failed: false,
    settings: null,
    sessions: [{ source: "claude", id: "abc", activity, resident: turnStartedAt ? { turnStartedAt } : null }],
  }) as unknown as GlobalFeedState;

const going = (r: ScheduleRun | null, state: GlobalFeedState) => firstTurnGoing(r, state, LOCAL);

test("it is going while the session works in the turn the run began", () => {
  assert.equal(going(run(), feed("working", after(4_000))), true);
  assert.equal(going(run(), feed("working", after(5 * 60_000))), true, "a CLI can be slow to start");
  assert.equal(going(run(), feed("working")), true, "a CLI that does not say when the turn began");
});

test("a later turn of the same session is not the run's", () => {
  assert.equal(going(run(), feed("working", after(5 * 60_000 + 1))), false);
  assert.equal(going(run(), feed("working", after(86_400_000))), false);
});

test("a run without an outcome is not going by itself: older versions left those behind", () => {
  assert.equal(going(run(), feed("idle")), false);
  assert.equal(going(run({ sessionRef: "claude/gone" }), feed("working", after(0))), false, "not in the list");
  assert.equal(going(run({ sessionRef: null }), feed("working", after(0))), false);
  assert.equal(going(run(), { ...feed("working"), sessions: null }), false, "no list yet");
});

test("a run that ended, or started no session, is not going whatever the session does", () => {
  const busy = feed("working", after(0));
  assert.equal(going(run({ outcome: "ok" as ScheduleRun["outcome"] }), busy), false);
  assert.equal(going(run({ finishedAt: after(60_000) }), busy), false);
  assert.equal(going(run({ status: "delivered" }), busy), false);
  assert.equal(going(null, busy), false);
});
