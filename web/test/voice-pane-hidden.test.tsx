// A composer on a keep-alive screen that is switched away from stays mounted,
// only hidden (`PaneVisibilityProvider`): its recording must not go on out of
// sight. Hidden while recording, the microphone is let go and nothing is
// sent, however long it would have run; hidden while transcribing, the
// request is aborted and a late answer goes nowhere. Shown again, the button
// is at rest. The microphone is a synthetic one and the device a fake.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { PaneVisibilityProvider } = await import("../src/lib/pane-visibility.js");

let show: (visible: boolean) => void = () => undefined;

function Screen() {
  const [visible, setVisible] = React.useState(true);
  show = setVisible;
  return (
    <PaneVisibilityProvider visible={visible}>
      <voice.Composer name="a" initial="draft" />
    </PaneVisibilityProvider>
  );
}

const hide = () => voice.React.act(async () => show(false));
const unhide = () => voice.React.act(async () => show(true));

test("switched away while recording: the microphone is let go and nothing is ever sent", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => Response.json({ text: "never", providerId: "openai" })), <Screen />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await voice.React.act(async () => mic.speak(1.5));

  await hide();
  assert.equal(mic.state.stopped, 1, "the microphone is released as the screen is left");
  assert.equal(voice.voiceState(), "idle");
  // What the microphone would still have said, and time going by: none of it is kept or sent.
  await voice.React.act(async () => mic.speak(2));
  await voice.settle(100);
  assert.deepEqual(sent, [], "no upload");

  await unhide();
  assert.equal(voice.voiceState(), "idle", "back on screen, at rest");
  assert.equal(voice.field()?.value, "draft");
});

test("switched away while transcribing: the request is aborted and a late answer goes nowhere", async (t) => {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <Screen />);
  t.after(() => page.unmount());
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");
  assert.equal(sent.length, 1);

  await hide();
  assert.equal(sent[0]!.signal?.aborted, true, "the upload is aborted");
  assert.equal(voice.voiceState(), "idle");
  answer.resolve(Response.json({ text: "too late", providerId: "openai" }));
  await voice.settle(100);
  await unhide();
  assert.equal(voice.field()?.value, "draft", "the late transcript is not inserted");
});
