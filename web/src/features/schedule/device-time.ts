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
 *
 * Clocks change with the season, and a next run months away tells what the
 * device's clock will show then, not what it shows now. So only a run within
 * a day of now counts, and on the days clocks do change, not one that puts
 * the device on a clock that is changing.
 */
import type { Schedule } from "./approval-model";
import { cronMatchesWall, parseCron } from "./cron-model";

const MINUTE_MS = 60_000;
/** Every offset in use is a multiple of 15 minutes, from -12:00 to +14:00. */
const OFFSET_STEP = 15;
const MIN_OFFSET = -12 * 60;
const MAX_OFFSET = 14 * 60;
/** A next run further off than this says nothing of the clock now. */
const NEAR_MS = 24 * 60 * MINUTE_MS;
/** One place for each clock that is put forward and back; the test holds the list against every zone there is. */
const SEASONAL_ZONES = [
  "America/St_Johns", "America/Miquelon", "America/Halifax", "America/New_York", "America/Chicago", "America/Denver",
  "America/Los_Angeles", "America/Anchorage", "America/Adak", "America/Havana", "America/Nuuk", "America/Santiago",
  "Pacific/Easter", "Atlantic/Azores", "Europe/London", "Europe/Paris", "Europe/Athens", "Europe/Chisinau",
  "Africa/Casablanca", "Africa/Cairo", "Asia/Beirut", "Asia/Gaza", "Asia/Jerusalem", "Australia/Adelaide",
  "Australia/Sydney", "Australia/Lord_Howe", "Pacific/Norfolk", "Pacific/Auckland", "Pacific/Chatham", "Antarctica/Troll",
];

/** Minutes this browser's clock is ahead of UTC at `ms`. */
function browserOffsetAt(ms: number): number {
  return -new Date(ms).getTimezoneOffset();
}

/** How each of those zones reads the clock, made once: making one is slow. A zone this browser does not know is left out. */
let zoneClocks: Intl.DateTimeFormat[] | undefined;
function seasonalClocks(): Intl.DateTimeFormat[] {
  zoneClocks ??= SEASONAL_ZONES.flatMap((timeZone) => {
    try {
      return [
        new Intl.DateTimeFormat("en-US", {
          timeZone, hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric",
        }),
      ];
    } catch {
      return [];
    }
  });
  return zoneClocks;
}

/** Minutes `clock` is ahead of UTC at `ms`. */
function clockOffsetAt(clock: Intl.DateTimeFormat, ms: number): number {
  const parts = clock.formatToParts(ms);
  const part = (type: string) => Number(parts.find((p) => p.type === type)?.value);
  const wall = Date.UTC(part("year"), part("month") - 1, part("day"), part("hour"), part("minute"));
  return Math.round(wall / MINUTE_MS) - Math.floor(ms / MINUTE_MS);
}

/** What the clocks that change within a day of `now` show, before and after, in minutes ahead of UTC. */
function changingOffsets(now: number): Set<number> {
  const changing = new Set<number>();
  for (const clock of seasonalClocks()) {
    const offsets = new Set([now - NEAR_MS, now, now + NEAR_MS].map((ms) => clockOffsetAt(clock, ms)));
    if (offsets.size > 1) for (const offset of offsets) changing.add(offset);
  }
  return changing;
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

/** What one task's next run says about the device's clock. */
interface Reading {
  /** The run is at a minute the expression names on this browser's clock too. */
  same: boolean;
  /** The differences now (device minus browser, minutes) it allows; null where it says nothing of now. */
  diffs: Set<number> | null;
}

/** Null when the task says nothing at all. */
function readingOf(
  schedule: Schedule,
  offsetAt: (ms: number) => number,
  now: number,
  changing: ReadonlySet<number>,
): Reading | null {
  if (schedule.state !== "active" || !schedule.nextRunAt) return null;
  const trigger = schedule.trigger as { cron?: unknown };
  const fields = typeof trigger.cron === "string" ? parseCron(trigger.cron) : null;
  const jitter = jitterOffsetMs(schedule);
  const next = Date.parse(schedule.nextRunAt);
  if (!fields || jitter === null || Number.isNaN(next)) return null;
  const at = next - jitter;
  const here = offsetAt(at);
  const offsets: number[] = [];
  for (let offset = MIN_OFFSET; offset <= MAX_OFFSET; offset += OFFSET_STEP) {
    if (cronMatchesWall(fields, new Date(at + offset * MINUTE_MS))) offsets.push(offset);
  }
  // A time no zone could have put there (a clock change, an older next run
  // still stored) is no evidence either way.
  if (offsets.length === 0) return null;
  const tellsNow = Math.abs(at - now) <= NEAR_MS && here === offsetAt(now) && !offsets.some((offset) => changing.has(offset));
  return {
    same: offsets.includes(here),
    diffs: tellsNow ? new Set(offsets.map((offset) => offset - here)) : null,
  };
}

/**
 * Minutes the device's clock is ahead of this browser's, `0` when every next
 * run fits the two being the same, or `null` when the tasks do not settle it.
 */
export function deviceClockDiff(
  schedules: readonly Schedule[],
  offsetAt: (ms: number) => number = browserOffsetAt,
  now: number = Date.now(),
): number | null {
  const changing = changingOffsets(now);
  const readings = schedules
    .map((schedule) => readingOf(schedule, offsetAt, now, changing))
    .filter((reading) => reading !== null);
  if (readings.length === 0) return null;
  if (readings.every((reading) => reading.same)) return 0;
  const [first, ...others] = readings.map((reading) => reading.diffs).filter((diffs) => diffs !== null);
  if (!first) return null;
  const agreed = [...first].filter((diff) => others.every((diffs) => diffs.has(diff)));
  // The same clock now, and not at one of the runs: no number says that.
  return agreed.length === 1 && agreed[0] !== 0 ? agreed[0]! : null;
}
