// How far a device's clock is from this browser's, worked out from the next
// runs the device computed. A doubt is `null`, never a number.
import assert from "node:assert/strict";
import test from "node:test";
import { deviceClockDiff as clockDiff } from "../src/features/schedule/device-time.js";

type Schedule = import("../src/api/schema.js").components["schemas"]["Schedule"];

const TOKYO = 9 * 60;
const UTC = 0;
const INDIA = 5 * 60 + 30;
const HOUR = 3_600_000;
const at = (offset: number) => () => offset;

/** Asked two hours before the first of the runs is due, unless the test says when. */
function deviceClockDiff(schedules: Schedule[], offsetAt: (ms: number) => number, now?: number): number | null {
  const due = schedules.flatMap((s) => (s.nextRunAt ? [Date.parse(s.nextRunAt)] : []));
  return clockDiff(schedules, offsetAt, now ?? Math.min(...due, Date.parse("2030-05-06T00:00:00.000Z")) - 2 * HOUR);
}

const WALL = { hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric" } as const;
const clocks = new Map<string, Intl.DateTimeFormat>();
/** The minute, hour, day and month `zone`'s clock shows at `ms`, and how many minutes ahead of UTC it is. */
function wallIn(zone: string, ms: number) {
  let clock = clocks.get(zone);
  if (!clock) clocks.set(zone, (clock = new Intl.DateTimeFormat("en-US", { timeZone: zone, ...WALL })));
  const part = Object.fromEntries(clock.formatToParts(ms).map((p) => [p.type, Number(p.value)])) as Record<string, number>;
  const shown = Date.UTC(part.year!, part.month! - 1, part.day, part.hour, part.minute);
  return { ...part, offset: Math.round((shown - ms) / 60_000) } as { minute: number; hour: number; day: number; month: number; offset: number };
}
const offsetIn = (zone: string) => (ms: number) => wallIn(zone, ms).offset;

/** An active recurring task whose next run the device put at `utc`. */
function task(cron: string, utc: string, fields: Partial<Schedule> = {}): Schedule {
  return {
    id: "0000000a-0000-4000-8000-000000000000",
    state: "active",
    trigger: { cron },
    nextRunAt: utc,
    jitterSeconds: 0,
    ...fields,
  } as Schedule;
}

test("one daily task settles it, whole hours and half hours alike", () => {
  // 09:00 in Tokyo is midnight UTC.
  const daily = [task("0 9 * * *", "2030-05-06T00:00:00.000Z")];
  assert.equal(deviceClockDiff(daily, at(TOKYO)), 0);
  assert.equal(deviceClockDiff(daily, at(UTC)), 540);
  // 09:00 in India is 03:30 UTC: three and a half hours behind Tokyo.
  assert.equal(deviceClockDiff([task("0 9 * * *", "2030-05-06T03:30:00.000Z")], at(TOKYO)), INDIA - TOKYO);
});

test("tasks that leave a doubt say nothing, and the ones that settle it still do", () => {
  const hourly = task("15 * * * *", "2030-05-06T00:15:00.000Z");
  assert.equal(deviceClockDiff([hourly], at(UTC)), 0, "the same clock is one of the readings");
  assert.equal(deviceClockDiff([hourly], at(INDIA)), null, "any whole hour fits: no number");
  assert.equal(deviceClockDiff([hourly, task("0 9 * * *", "2030-05-06T00:00:00.000Z")], at(INDIA)), TOKYO - INDIA);
  // 11:00 at 22:00 UTC the day before is +13:00 or -11:00.
  assert.equal(deviceClockDiff([task("0 11 * * *", "2030-05-05T22:00:00.000Z")], at(UTC)), null);
  // A weekday tells the two apart: Monday the 6th, still Sunday at -11:00.
  assert.equal(deviceClockDiff([task("0 11 * * 1", "2030-05-05T22:00:00.000Z")], at(UTC)), 13 * 60);
});

test("a run months away says nothing of the clock now", () => {
  // The device is in Denver, and on 23 December it shows just what Phoenix does; by July it will not.
  const now = Date.parse("2026-12-23T18:00:00.000Z");
  const july = [task("0 9 1 7 *", "2027-07-01T15:00:00.000Z")];
  assert.equal(clockDiff(july, offsetIn("America/Phoenix"), now), null);
  // The device is in Tokyo, 14 hours ahead of New York now and 13 in July.
  const tokyo = task("0 9 1 7 *", "2027-07-01T00:00:00.000Z");
  assert.equal(clockDiff([tokyo], offsetIn("America/New_York"), now), null);
  assert.equal(clockDiff([tokyo, task("0 9 * * 4", "2026-12-24T00:00:00.000Z")], offsetIn("America/New_York"), now), 14 * 60);
  // With a daily task the clocks are the same now, and still not in July: no number, and not "the same" either.
  assert.equal(clockDiff([...july, task("0 9 * * *", "2026-12-24T16:00:00.000Z")], offsetIn("America/Phoenix"), now), null);
  // A day is as far as a daily task's next run ever is.
  const daily = [task("0 9 * * *", "2026-12-24T00:00:00.000Z")];
  assert.equal(clockDiff(daily, at(UTC), Date.parse("2026-12-23T00:00:00.000Z")), 540);
  assert.equal(clockDiff(daily, at(UTC), Date.parse("2026-12-22T23:59:00.000Z")), null);
});

test("on the day a clock changes, a run after the change says nothing of the clock now", () => {
  // New York goes from five hours behind UTC to four at 07:00 UTC on 10 March 2030.
  const winter = task("0 9 * * *", "2030-03-08T14:00:00.000Z");
  assert.equal(deviceClockDiff([winter], at(UTC)), -300);
  const after = task("0 9 * * *", "2030-03-10T13:00:00.000Z");
  const eve = Date.parse("2030-03-09T20:00:00.000Z");
  assert.equal(clockDiff([after], at(UTC), eve), null, "the device's clock is about to change");
  assert.equal(clockDiff([task("0 22 * * *", "2030-03-10T13:00:00.000Z")], offsetIn("America/New_York"), eve), null, "this browser's is");
  assert.equal(clockDiff([after], at(UTC), Date.parse("2030-03-12T14:00:00.000Z")), null, "and an old next run");
  assert.equal(deviceClockDiff([task("0 9 * * *", "2030-03-12T13:00:00.000Z")], at(UTC)), -240);
});

test("the same clock is known from any run, however far off and whatever changes in between", () => {
  const denver = offsetIn("America/Denver");
  const july = task("0 9 1 7 *", "2027-07-01T15:00:00.000Z");
  assert.equal(clockDiff([july], denver, Date.parse("2026-12-23T18:00:00.000Z")), 0);
  const eve = Date.parse("2027-03-13T20:00:00.000Z");
  assert.equal(clockDiff([july, task("0 9 * * *", "2027-03-14T15:00:00.000Z")], denver, eve), 0);
});

test("no zone's clock change is read as a number of hours", () => {
  // Every zone this runtime knows, on every day of a year its clock shows something else a day later.
  const start = Date.parse("2027-01-01T12:00:00.000Z");
  let changes = 0;
  for (const zone of Intl.supportedValuesOf("timeZone")) {
    for (let day = 0; day < 365; day += 1) {
      const now = start + day * 24 * HOUR;
      const due = now + 24 * HOUR;
      const then = wallIn(zone, due);
      if (then.offset === wallIn(zone, now).offset) continue;
      changes += 1;
      const run = task(`${then.minute} ${then.hour} ${then.day} ${then.month} *`, new Date(due).toISOString());
      // From a clock an hour off, where neither reading is "the same".
      assert.equal(clockDiff([run], at(then.offset - 180), now), null, `${zone} at ${new Date(due).toISOString()}`);
    }
  }
  assert.ok(changes > 100, `only ${changes} changes seen`);
});

test("the jitter the device added is taken off first, and unknown jitter is no evidence", () => {
  // The id's first eight hex digits are 10: ten seconds of the sixty allowed.
  const jittered = task("0 9 * * *", "2030-05-06T00:00:10.000Z", { jitterSeconds: 59 });
  assert.equal(deviceClockDiff([jittered], at(UTC)), 540);
  // Two minutes of it would otherwise put the run at a minute the expression does not name.
  const minutes = task("0 9 * * *", "2030-05-06T00:02:00.000Z", { id: "00000078-0000-4000-8000-000000000000", jitterSeconds: 899 });
  assert.equal(deviceClockDiff([minutes], at(UTC)), 540);
  assert.equal(deviceClockDiff([{ ...minutes, id: "named-by-hand" }], at(UTC)), null);
});

test("only an active recurring task with a next run is evidence", () => {
  const utc = "2030-05-06T00:00:00.000Z";
  assert.equal(deviceClockDiff([], at(UTC)), null);
  assert.equal(deviceClockDiff([task("0 9 * * *", utc, { state: "paused" })], at(UTC)), null);
  assert.equal(deviceClockDiff([task("0 9 * * *", utc, { nextRunAt: null })], at(UTC)), null);
  assert.equal(deviceClockDiff([task("0 9 L * *", utc)], at(UTC)), null, "an expression this page cannot read");
  assert.equal(deviceClockDiff([task("", utc, { trigger: { at: utc } })], at(UTC)), null);
  assert.equal(deviceClockDiff([task("7 9 * * *", utc)], at(UTC)), null, "a time no zone puts there");
});
