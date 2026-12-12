// The recorder keeps the audio only as long as it needs it: a recording
// thrown away (cancel, or the composer going) drops its samples and what the
// resampler holds at once, not at the next recording; one that is sent or
// refused as too short keeps nothing after. The microphone and the clock are
// fakes.
import assert from "node:assert/strict";
import test from "node:test";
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
