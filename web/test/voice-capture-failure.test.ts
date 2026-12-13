// The audio thread failing mid-recording (the worklet's `processorerror`) is
// a broken recording, not an ended one: the microphone is let go at once,
// nothing it gave is kept or sent, and the button says the microphone
// failed rather than staying on "recording" or later calling it too short.
// The browser's own worklet failing is in
// `e2e/preview-tests/voice-capture-lifecycle.spec.ts`.
import assert from "node:assert/strict";
import test from "node:test";
import { fakeMicrophone, setup, tick } from "./voice-fakes.js";

test("the audio thread fails while recording: the microphone is let go, nothing is sent, and it says so", async () => {
  const { recorder, mic, sent, inserted } = setup();
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(2);
  mic.last().failed();
  assert.deepEqual(recorder.state, { kind: "error", failure: { code: "microphone_failed" } });
  assert.equal(mic.last().stopped, true, "released at once");
  assert.equal(recorder.held, 0, "nothing it gave is kept");
  // Whatever else it hands over, and a press: no recording comes of it.
  mic.speak(1);
  await tick();
  assert.deepEqual(sent, []);
  assert.deepEqual(inserted, []);
});

test("the audio thread fails while the stop waits for its last piece: nothing is sent", async () => {
  const { recorder, mic, sent } = setup(fakeMicrophone({ holdFinish: true }));
  recorder.press();
  mic.grant();
  await tick();
  mic.speak(2);
  recorder.press();
  mic.last().failed();
  mic.release();
  await tick();
  assert.deepEqual(recorder.state, { kind: "error", failure: { code: "microphone_failed" } });
  assert.deepEqual(sent, [], "the recording that broke is not sent");
});

test("after a failure, pressing again records afresh", async () => {
  const { recorder, mic, sent } = setup();
  recorder.press();
  mic.grant();
  await tick();
  mic.last().failed();
  recorder.press();
  assert.equal(recorder.state.kind, "starting");
  mic.grant();
  await tick();
  mic.speak(1);
  recorder.press();
  await tick();
  await tick();
  assert.equal(sent.length, 1);
});
