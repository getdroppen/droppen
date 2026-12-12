// Thrown away while the microphone is still opening (the permission prompt,
// the worklet loading): the opening is told at once (`signal`), so a stream
// already granted is let go then and there rather than when the opening
// ends; one granted later is stopped as it arrives. Cancel and the composer
// going both do this. The browser's own microphone is checked against this
// signal in `e2e/preview-tests/voice-capture-lifecycle.spec.ts`.
import assert from "node:assert/strict";
import test from "node:test";
import { setup, tick } from "./voice-fakes.js";

test("cancel while the microphone opens aborts the opening at once", async () => {
  const { recorder, mic } = setup();
  recorder.press();
  assert.equal(recorder.state.kind, "starting");
  const opening = mic.last();
  assert.equal(opening.signal.aborted, false);
  recorder.cancel();
  assert.equal(opening.signal.aborted, true, "told before the opening ends");
  assert.equal(recorder.state.kind, "idle");
  // Granted after all: stopped as it arrives, and never recording.
  mic.grant();
  await tick();
  assert.equal(opening.stopped, true);
  assert.equal(recorder.state.kind, "idle");
});

test("the composer going while the microphone opens aborts the opening at once", async () => {
  const { recorder, mic, states } = setup();
  recorder.press();
  recorder.dispose();
  assert.equal(mic.last().signal.aborted, true);
  mic.grant();
  await tick();
  assert.equal(mic.last().stopped, true);
  assert.deepEqual(states, ["starting"], "nothing reported after it went");
});

test("an opening that fails after the cancel says nothing", async () => {
  const { recorder, mic } = setup();
  recorder.press();
  recorder.cancel();
  mic.refuse("AbortError");
  await tick();
  assert.equal(recorder.state.kind, "idle");
});

test("a recording that opened is not aborted: its signal stays quiet, and a later cancel stops it directly", async () => {
  const { recorder, mic } = setup();
  recorder.press();
  mic.grant();
  await tick();
  assert.equal(recorder.state.kind, "recording");
  recorder.cancel();
  assert.equal(mic.last().signal.aborted, false, "the opening was over");
  assert.equal(mic.last().stopped, true);
});
