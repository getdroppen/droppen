// The recorder's own file not loading (`CaptureLoadError`: the capture
// worklet not fetched) is a failure of its own, worded as that: not a
// microphone that would not start, and not a refused one. The browser's own
// worklet blocked: `e2e/preview-tests/voice-capture-load.spec.ts`.
import assert from "node:assert/strict";
import test from "node:test";
import { CaptureLoadError } from "../src/features/voice-input/microphone.js";
import { microphoneFailure } from "../src/features/voice-input/recorder.js";
import { voiceFailureText } from "../src/features/voice-input/voice-text.js";
import { fakeMicrophone, setup, tick } from "./voice-fakes.js";

const t = ((key: string) => key) as Parameters<typeof voiceFailureText>[1];

test("a recorder that cannot load is its own failure, whatever the browser's error under it", () => {
  for (const cause of [new TypeError("Load failed"), new DOMException("Unable to load a worklet's module.", "AbortError"), "offline"]) {
    const error = new CaptureLoadError(cause);
    assert.equal(error.name, "CaptureLoadError");
    assert.equal(error.cause, cause);
    assert.deepEqual(microphoneFailure(error), { code: "capture_load_failed" });
  }
  // What it was before: the browser's error alone still reads as the microphone.
  assert.deepEqual(microphoneFailure(new DOMException("Unable to load a worklet's module.", "AbortError")), { code: "microphone_failed" });
});

test("it is worded as the recorder not loading, with what to do", () => {
  assert.equal(
    voiceFailureText({ code: "capture_load_failed" }, t),
    "The recorder could not be loaded: check the connection and try again, or reload the page.",
  );
  assert.equal(voiceFailureText({ code: "microphone_failed" }, t), "The microphone could not be started.");
});

test("a recording whose recorder cannot load fails as that, and the next press tries again", async () => {
  const mic = fakeMicrophone();
  const { recorder, sent } = setup(mic);
  recorder.press();
  mic.refuse("CaptureLoadError");
  await tick();
  assert.deepEqual(recorder.state, { kind: "error", failure: { code: "capture_load_failed" } });
  recorder.press();
  mic.grant();
  await tick();
  assert.equal(recorder.state.kind, "recording");
  assert.deepEqual(sent, []);
});
