// The recorder keeps the audio only as long as it needs it: a recording
// thrown away (cancel, or the composer going) drops its samples and what the
// resampler holds at once, not at the next recording; one that is sent or
// refused as too short keeps nothing after. What is held is counted from the
// kept arrays themselves, and a recording after a thrown-away one sends only
// its own audio, byte for byte. The microphone and the clock are fakes.
import assert from "node:assert/strict";
import test from "node:test";
import { encodeWav, toPcm16 } from "../src/features/voice-input/wav.js";
import { setup, tick } from "./voice-fakes.js";

async function recording() {
  const run = setup();
  run.recorder.press();
  run.mic.grant();
  await tick();
  run.mic.speak(1);
  assert.ok(run.recorder.held > 15_000, `a second of audio held (${run.recorder.held})`);
  return run;
}

test("cancelled while recording: nothing is held", async () => {
  const { recorder } = await recording();
  recorder.cancel();
  assert.equal(recorder.held, 0);
});

test("the composer going while recording: nothing is held", async () => {
  const { recorder } = await recording();
  recorder.dispose();
  assert.equal(recorder.held, 0);
});

test("sent: nothing is held once the file is made", async () => {
  const { recorder, sent } = await recording();
  recorder.press();
  await tick();
  assert.equal(sent.length, 1);
  assert.equal(recorder.held, 0);
});

test("refused as too short: nothing is held", async () => {
  const run = setup();
  run.recorder.press();
  run.mic.grant();
  await tick();
  run.mic.speak(0.2);
  run.recorder.press();
  await tick();
  assert.equal(run.recorder.state.kind, "error");
  assert.equal(run.recorder.held, 0);
});

test("thrown away, then another: only the second recording is sent, byte for byte", async () => {
  const run = setup();
  run.recorder.press();
  run.mic.grant();
  await tick();
  // A: a second of tone, at the rate it is sent at (nothing to resample), thrown away.
  run.mic.speak(1, 16_000);
  run.recorder.cancel();
  assert.equal(run.recorder.held, 0);

  run.recorder.press();
  run.mic.grant();
  await tick();
  // B: a second of a sawtooth, in the worklet's pieces.
  const b = Float32Array.from({ length: 16_000 }, (_, i) => ((i % 80) - 40) / 64);
  for (let at = 0; at < b.length; at += 128) run.mic.last().take(b.subarray(at, at + 128), 16_000);
  run.recorder.press();
  await tick();

  assert.equal(run.sent.length, 1);
  const want = encodeWav(toPcm16(b));
  const got = run.sent[0]!;
  assert.ok(Buffer.compare(Buffer.from(got), Buffer.from(want)) === 0, `only B was sent: ${got.length} bytes, B alone is ${want.length}`);
  assert.equal(run.recorder.held, 0);
});
