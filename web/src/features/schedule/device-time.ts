/*
 * How far a device's clock is from this browser's, worked out from the times
 * the device itself computed.
 *
 * A recurring expression is read in the device's own time zone, and no route
 * says which one that is. But `nextRunAt` is an instant the device worked out
 * from the expression, so the two together do: at that instant the device's
 * clock shows a minute the expression names. One daily task pins the offset;
 * an hourly one only its minutes, so every task gets a say and only what they
 * all agree on counts. Whenever that leaves a doubt, the answer is "not
 * known": saying nothing is better than a wrong number of hours.
 */
import type { Schedule } from "./approval-model";
import { cronMatchesWall, parseCron } from "./cron-model";

const MINUTE_MS = 60_000;
/** Every offset in use is a multiple of 15 minutes, from -12:00 to +14:00. */
const OFFSET_STEP = 15;
const MIN_OFFSET = -12 * 60;
const MAX_OFFSET = 14 * 60;

/** Minutes this browser's clock is ahead of UTC at `ms`. */
function browserOffsetAt(ms: number): number {
  return -new Date(ms).getTimezoneOffset();
}

/**
 * How late the device runs `schedule` on purpose, in ms, or null when that
 * cannot be told: the server spreads the jitter by the first eight hex digits
 * of the id (`jitter_offset` in `schedule/timing.rs`).
 */
function jitterOffsetMs(schedule: Schedule): number | null {
  if (!schedule.jitterSeconds) return 0;
  const seed = /^[0-9a-f]{8}/i.exec(schedule.id);
  return seed ? (Number.parseInt(seed[0], 16) % (schedule.jitterSeconds + 1)) * 1000 : null;
}

/** The differences (device minus browser, minutes) one task's own numbers allow, or null when it says nothing. */
function allowedDiffs(schedule: Schedule, offsetAt: (ms: number) => number): Set<number> | null {
  if (schedule.state !== "active" || !schedule.nextRunAt) return null;
  const trigger = schedule.trigger as { cron?: unknown };
  const fields = typeof trigger.cron === "string" ? parseCron(trigger.cron) : null;
  const jitter = jitterOffsetMs(schedule);
  const next = Date.parse(schedule.nextRunAt);
  if (!fields || jitter === null || Number.isNaN(next)) return null;
  const at = next - jitter;
  const here = offsetAt(at);
  const diffs = new Set<number>();
  for (let offset = MIN_OFFSET; offset <= MAX_OFFSET; offset += OFFSET_STEP) {
    if (cronMatchesWall(fields, new Date(at + offset * MINUTE_MS))) diffs.add(offset - here);
  }
  // A time no zone could have put there (a clock change, an older next run
  // still stored) is no evidence either way.
  return diffs.size > 0 ? diffs : null;
}

/**
 * Minutes the device's clock is ahead of this browser's, `0` when the two may
 * well be the same, or `null` when the tasks do not settle it.
 */
export function deviceClockDiff(
  schedules: readonly Schedule[],
  offsetAt: (ms: number) => number = browserOffsetAt,
): number | null {
  const said = schedules.map((schedule) => allowedDiffs(schedule, offsetAt)).filter((diffs) => diffs !== null);
  const [first, ...others] = said;
  if (!first) return null;
  const agreed = [...first].filter((diff) => others.every((diffs) => diffs.has(diff)));
  if (agreed.includes(0)) return 0;
  return agreed.length === 1 ? agreed[0]! : null;
}
