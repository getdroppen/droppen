// The microphone's rate brought to 16 kHz (`features/voice-input/resample.ts`):
// a tone the recording can hold comes through at its pitch and level, one it
// cannot is filtered out instead of folding back, and pieces give exactly
// what the whole gives.
import assert from "node:assert/strict";
import test from "node:test";
import { Resampler } from "../src/features/voice-input/resample.js";

function tone(hz: number, rate: number, seconds: number, level = 0.5): Float32Array {
  return Float32Array.from({ length: Math.round(rate * seconds) }, (_, i) => level * Math.sin((2 * Math.PI * hz * i) / rate));
}

function all(resampler: Resampler, input: Float32Array, piece = input.length): Float32Array {
  const out: number[] = [];
  for (let at = 0; at < input.length; at += piece) out.push(...resampler.push(input.subarray(at, at + piece)));
  out.push(...resampler.flush());
  return Float32Array.from(out);
}

function rms(samples: Float32Array): number {
  return Math.sqrt(samples.reduce((sum, s) => sum + s * s, 0) / samples.length);
}

/** The middle of `samples`, clear of the filter's start and end. */
const middle = (samples: Float32Array) => samples.subarray(800, samples.length - 800);

test("48 kHz and 44.1 kHz become 16 kHz: one output second for each input second", () => {
  assert.equal(all(new Resampler(48_000), tone(440, 48_000, 1)).length, 16_000);
  assert.equal(all(new Resampler(44_100), tone(440, 44_100, 1)).length, 16_000);
  assert.equal(all(new Resampler(44_100), tone(440, 44_100, 0.5)).length, 8_000);
});

test("a 440 Hz tone keeps its pitch and its level", () => {
  for (const rate of [48_000, 44_100]) {
    const out = all(new Resampler(rate), tone(440, rate, 1));
    const expected = tone(440, 16_000, 1);
    let worst = 0;
    for (let i = 800; i < 15_200; i++) worst = Math.max(worst, Math.abs((out[i] ?? 0) - (expected[i] ?? 0)));
    assert.ok(worst < 0.01, `${rate} Hz: off by at most ${worst}`);
  }
});

test("a 10 kHz tone, past 16 kHz's 8 kHz limit, is filtered out rather than folded back", () => {
  const out = all(new Resampler(48_000), tone(10_000, 48_000, 1));
  assert.ok(rms(middle(out)) < 0.005, `left at ${rms(middle(out))} of an input at ${rms(tone(10_000, 48_000, 1))}`);
});

test("a constant stays the same constant", () => {
  const out = all(new Resampler(44_100), new Float32Array(44_100).fill(0.25));
  for (const s of middle(out)) assert.ok(Math.abs(s - 0.25) < 1e-6);
});

test("fed in pieces of any size, it gives exactly what it gives fed at once", () => {
  const input = tone(523, 44_100, 0.4);
  const whole = all(new Resampler(44_100), input);
  for (const piece of [128, 2048, 4097]) assert.deepEqual(all(new Resampler(44_100), input, piece), whole, `pieces of ${piece}`);
});

test("16 kHz goes through as it is", () => {
  const input = tone(300, 16_000, 0.1);
  assert.deepEqual(all(new Resampler(16_000), input, 512), input);
});

test("a rate that is no rate is refused", () => {
  assert.throws(() => new Resampler(0));
  assert.throws(() => new Resampler(Number.NaN));
});
