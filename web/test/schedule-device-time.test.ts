// How far a device's clock is from this browser's, worked out from the next
// runs the device computed. A doubt is `null`, never a number.
import assert from "node:assert/strict";
import test from "node:test";
import { deviceClockDiff } from "../src/features/schedule/device-time.js";

type Schedule = import("../src/api/schema.js").components["schemas"]["Schedule"];

const TOKYO = 9 * 60;
const UTC = 0;
const INDIA = 5 * 60 + 30;
const at = (offset: number) => () => offset;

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

test("a clock change between two next runs is a doubt, not a wrong number", () => {
  // The device keeps New York time, this browser UTC: five hours apart in winter, four in summer.
  const winter = task("0 9 * * *", "2030-03-09T14:00:00.000Z");
  const summer = task("30 9 * * 1", "2030-03-11T13:30:00.000Z");
  assert.equal(deviceClockDiff([winter], at(UTC)), -300);
  assert.equal(deviceClockDiff([summer], at(UTC)), -240);
  assert.equal(deviceClockDiff([winter, summer], at(UTC)), null);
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
