// The recording modal's waveform data (`levels.ts`): a bar per 50 ms of what
// the microphone hands over, its RMS on a decibel scale from −60 dBFS (0) to
// −12 dBFS (1), bent so that quiet and loud speech stand apart, smoothed as a
// level meter is (up at once, down slowly), the last 80 bars kept, newest
// last, and dated so that the waveform can scroll between them.
import assert from "node:assert/strict";
import test from "node:test";
import { LEVEL_BARS, levelOf, smoothed, VoiceLevels } from "../src/features/voice-input/levels.js";

const RATE = 48_000;
/** Samples in one bar at 48 kHz. */
const BAR = RATE / 20;

/** A tone whose RMS is `rms`: a square wave, so every window has exactly that RMS. */
const square = (count: number, rms: number) => Float32Array.from({ length: count }, (_, i) => (i % 2 ? rms : -rms));
const db = (value: number) => 10 ** (value / 20);
const close = (a: number, b: number, what: string) => assert.ok(Math.abs(a - b) < 1e-6, `${what}: ${a} against ${b}`);
/** The bars `heard` levels in a row make, from nothing. */
const run = (heard: number[]) => {
  let last = 0;
  return heard.map((level) => (last = smoothed(last, level)));
};

test("the scale: −60 dBFS and below is nothing, −12 dBFS and above is full, and bent in between", () => {
  close(levelOf(0), 0, "silence");
  close(levelOf(Number.NaN), 0, "not a number");
  close(levelOf(-0.5), 0, "below zero");
  close(levelOf(db(-70)), 0, "under the floor");
  close(levelOf(db(-60)), 0, "the floor");
  close(levelOf(db(-36)), 0.25, "halfway in decibels is a quarter");
  close(levelOf(db(-12)), 1, "the ceiling");
  close(levelOf(1), 1, "full scale");
});

test("the range: quiet and loud speech are drawn far apart", () => {
  const murmur = levelOf(db(-40));
  const spoken = levelOf(db(-28));
  const stressed = levelOf(db(-16));
  assert.ok(stressed - murmur > 0.5, `a stressed word against a murmur: ${stressed} against ${murmur}`);
  assert.ok(spoken < 0.5 && spoken > murmur * 2, `plain speech in between: ${spoken}`);
  assert.ok(levelOf(db(-55)) < 0.02, "a room is all but nothing");
});

test("smoothing: a bar rises at once, and falls away over the next ones", () => {
  assert.ok(smoothed(0, 1) >= 0.8, "up at once");
  assert.ok(smoothed(1, 0) >= 0.6, "down slowly");
  const falling = run([1, 0, 0, 0, 0, 0, 0]);
  for (let i = 1; i < falling.length; i++) assert.ok(falling[i]! < falling[i - 1]!, "still falling");
  assert.ok(falling.at(-1)! < 0.1, `gone after 300 ms of silence: ${falling.at(-1)}`);
  close(smoothed(0.4, 0.4), 0.4, "a steady level stays");
});

test("a bar per 50 ms, from pieces of any size, carried over between them", () => {
  const whole = new VoiceLevels();
  whole.push(square(BAR * 3, db(-36)), RATE);
  assert.deepEqual(whole.current().map((level) => level.toFixed(6)), run([0.25, 0.25, 0.25]).map((level) => level.toFixed(6)));

  const pieces = new VoiceLevels();
  const signal = square(BAR * 3 + 100, db(-24));
  for (let at = 0; at < signal.length; at += 128) pieces.push(signal.subarray(at, at + 128), RATE);
  assert.equal(pieces.current().length, 3, "the 100 left over wait for the next piece");
  assert.deepEqual(pieces.current().map((level) => level.toFixed(6)), run([0.5625, 0.5625, 0.5625]).map((level) => level.toFixed(6)));
});

test("each bar is its own 50 ms: loud, then quiet, then loud again", () => {
  const levels = new VoiceLevels();
  levels.push(square(BAR, db(-12)), RATE);
  levels.push(square(BAR, db(-60)), RATE);
  levels.push(square(BAR, db(-12)), RATE);
  assert.deepEqual(levels.current().map((level) => level.toFixed(6)), run([1, 0, 1]).map((level) => level.toFixed(6)));
});

test("a rate that changes mid-bar starts the bar afresh, at the new rate", () => {
  const levels = new VoiceLevels();
  levels.push(square(BAR / 2, db(-12)), RATE);
  levels.push(square(800, db(-36)), 16_000);
  assert.equal(levels.current().length, 1, "800 samples at 16 kHz: one bar, without the half bar before");
  close(levels.current()[0]!, smoothed(0, 0.25), "the new rate's bar alone");
});

test("samples that are not numbers are silence", () => {
  const levels = new VoiceLevels();
  const samples = square(BAR, db(-12));
  samples.fill(Number.NaN, 0, BAR / 2);
  levels.push(samples, RATE);
  // Half the window at −12 dBFS, half silent: the RMS falls by 3 dB.
  close(levels.current()[0]!, smoothed(0, levelOf(db(-12) / Math.SQRT2)), "half the power");
});

test("the last 80 bars are kept, the newest last", () => {
  const levels = new VoiceLevels();
  for (let bar = 0; bar < 100; bar++) levels.push(square(BAR, db(-12)), RATE);
  assert.equal(LEVEL_BARS, 80);
  assert.equal(levels.current().length, LEVEL_BARS);
  close(levels.current().at(-1)!, 1 - 0.2 ** 100, "the newest, as loud as the tone");
});

test("listeners hear of a bar once per piece that adds one; the bars stay the same array until then", () => {
  const levels = new VoiceLevels();
  let heard = 0;
  const stop = levels.subscribe(() => heard++);
  const before = levels.current();
  levels.push(square(BAR - 1, db(-30)), RATE);
  assert.equal(heard, 0, "no bar yet");
  assert.ok(levels.current() === before, "the same array");
  levels.push(square(BAR + 1, db(-30)), RATE);
  assert.equal(heard, 1, "two bars, one notice");
  assert.equal(levels.current().length, 2);
  assert.ok(levels.current() !== before, "a new array once a bar is in: what draws them sees the change");
  stop();
  levels.push(square(BAR, db(-30)), RATE);
  assert.equal(heard, 1, "unsubscribed");
});

test("the newest bar is dated as it comes in, so the waveform can scroll from it", () => {
  let now = 1_000;
  const levels = new VoiceLevels(() => now);
  assert.equal(levels.newestAt(), 0);
  levels.push(square(BAR - 1, db(-30)), RATE);
  now = 1_040;
  levels.push(square(1, db(-30)), RATE);
  assert.equal(levels.newestAt(), 1_040, "when the bar was made whole");
  now = 1_060;
  levels.push(square(10, db(-30)), RATE);
  assert.equal(levels.newestAt(), 1_040, "a piece that makes no bar dates nothing");
});

test("reset: none, and those listening hear of it; a partial bar is dropped, and the smoothing starts from nothing", () => {
  const levels = new VoiceLevels();
  let heard = 0;
  levels.subscribe(() => heard++);
  levels.reset();
  assert.equal(heard, 0, "nothing to clear");
  levels.push(square(BAR + BAR / 2, db(-12)), RATE);
  heard = 0;
  levels.reset();
  assert.equal(heard, 1);
  assert.deepEqual(levels.current(), []);
  levels.push(square(BAR / 2, db(-36)), RATE);
  assert.equal(levels.current().length, 0, "the half bar before the reset is not counted in");
  levels.push(square(BAR / 2, db(-36)), RATE);
  close(levels.current()[0]!, smoothed(0, 0.25), "a whole bar after the reset, of what came after it, from nothing");
});
