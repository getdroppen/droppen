// The composer going while it records (its pane closed, its session left): the
// microphone is stopped once, what it hears after is not sent, the modal goes
// with it and lets the view go. The microphone and the device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { viewHeld } = await import("../src/lib/view-hold.js");

const modal = () => document.querySelector("[data-voice-dialog]");

let show: (on: boolean) => void = () => undefined;
/** The composer, until the test takes it off the page. */
function Shown() {
  const [on, setOn] = React.useState(true);
  show = setOn;
  return on ? <voice.Composer name="a" initial="draft" /> : null;
}

test("the composer going while it records: the microphone stopped once, nothing sent, the view let go", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => Response.json({ text: "the login", providerId: "openai" })), <Shown />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  assert.equal(viewHeld(), true);

  await React.act(async () => show(false));
  assert.ok(!voice.field(), "the composer is gone");
  assert.equal(mic.state.stopped, 1, "the microphone stopped");
  await until("the modal gone", () => !modal());
  assert.equal(viewHeld(), false, "the view let go");

  // What the microphone would still hear goes nowhere.
  await React.act(async () => mic.speak(1));
  await voice.settle(200);
  assert.equal(mic.state.stopped, 1, "stopped once");
  assert.equal(sent.length, 0, "nothing sent");
});
