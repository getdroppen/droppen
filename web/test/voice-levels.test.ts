// The recording modal's waveform data (`levels.ts`): a bar per 50 ms of what
// the microphone hands over, its RMS on a decibel scale from −54 dBFS (0) to
// −6 dBFS (1), the last 64 bars kept, newest last.
import assert from "node:assert/strict";
import test from "node:test";
import { LEVEL_BARS, levelOf, VoiceLevels } from "../src/features/voice-input/levels.js";

const RATE = 48_000;
/** Samples in one bar at 48 kHz. */
const BAR = RATE / 20;

/** A tone whose RMS is `rms`: a square wave, so every window has exactly that RMS. */
const square = (count: number, rms: number) => Float32Array.from({ length: count }, (_, i) => (i % 2 ? rms : -rms));
const db = (value: number) => 10 ** (value / 20);
const close = (a: number, b: number, what: string) => assert.ok(Math.abs(a - b) < 1e-6, `${what}: ${a} against ${b}`);

test("the scale: −54 dBFS and below is nothing, −6 dBFS and above is full, decibels in between", () => {
  close(levelOf(0), 0, "silence");
  close(levelOf(Number.NaN), 0, "not a number");
  close(levelOf(-0.5), 0, "below zero");
  close(levelOf(db(-60)), 0, "under the floor");
  close(levelOf(db(-54)), 0, "the floor");
  close(levelOf(db(-30)), 0.5, "halfway in decibels");
  close(levelOf(db(-18)), 0.75, "three quarters");
  close(levelOf(db(-6)), 1, "the ceiling");
  close(levelOf(1), 1, "full scale");
});

test("a bar per 50 ms, from pieces of any size, carried over between them", () => {
  const whole = new VoiceLevels();
  whole.push(square(BAR * 3, db(-30)), RATE);
  assert.equal(whole.current().length, 3);
  for (const level of whole.current()) close(level, 0.5, "each bar");

  const pieces = new VoiceLevels();
  const signal = square(BAR * 3 + 100, db(-18));
  for (let at = 0; at < signal.length; at += 128) pieces.push(signal.subarray(at, at + 128), RATE);
  assert.equal(pieces.current().length, 3, "the 100 left over wait for the next piece");
  for (const level of pieces.current()) close(level, 0.75, "each bar");
});

test("each bar is its own 50 ms: loud then quiet then loud", () => {
  const levels = new VoiceLevels();
  levels.push(square(BAR, db(-6)), RATE);
  levels.push(square(BAR, db(-54)), RATE);
  levels.push(square(BAR, db(-30)), RATE);
  assert.deepEqual(
    levels.current().map((level) => Math.round(level * 100) / 100),
    [1, 0, 0.5],
  );
});

test("a rate that changes mid-bar starts the bar afresh, at the new rate", () => {
  const levels = new VoiceLevels();
  levels.push(square(BAR / 2, db(-6)), RATE);
  levels.push(square(800, db(-30)), 16_000);
  assert.equal(levels.current().length, 1, "800 samples at 16 kHz: one bar, without the half bar before");
  close(levels.current()[0]!, 0.5, "the new rate's bar alone");
});

test("samples that are not numbers are silence", () => {
  const levels = new VoiceLevels();
  const samples = square(BAR, db(-6));
  samples.fill(Number.NaN, 0, BAR / 2);
  levels.push(samples, RATE);
  // Half the window at −6 dBFS, half silent: the RMS falls by 3 dB.
  close(levels.current()[0]!, levelOf(db(-6) / Math.SQRT2), "half the power");
});

test("the last 64 bars are kept, the newest last", () => {
  const levels = new VoiceLevels();
  for (let bar = 0; bar < 100; bar++) levels.push(square(BAR, db(-54 + (48 * bar) / 99)), RATE);
  assert.equal(levels.current().length, LEVEL_BARS);
  close(levels.current().at(-1)!, 1, "the newest, loudest, at the end");
  close(levels.current()[0]!, levelOf(db(-54 + (48 * 36) / 99)), "the oldest kept is the 37th");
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

test("reset: none, and those listening hear of it; a partial bar is dropped", () => {
  const levels = new VoiceLevels();
  let heard = 0;
  levels.subscribe(() => heard++);
  levels.reset();
  assert.equal(heard, 0, "nothing to clear");
  levels.push(square(BAR + BAR / 2, db(-6)), RATE);
  heard = 0;
  levels.reset();
  assert.equal(heard, 1);
  assert.deepEqual(levels.current(), []);
  levels.push(square(BAR / 2, db(-30)), RATE);
  assert.equal(levels.current().length, 0, "the half bar before the reset is not counted in");
  levels.push(square(BAR / 2, db(-30)), RATE);
  close(levels.current()[0]!, 0.5, "a whole bar after the reset, of what came after it");
});
