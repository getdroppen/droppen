// While the recording modal is open, the view behind it is held: the chords
// that change it (split a pane, a new session, find in the session) do
// nothing, and the layout keeps to its side of the phone breakpoint, so the
// composer its transcription goes into stays where it is. Held from the
// moment it opens until it has closed, through recording and transcribing;
// let go by cancel as by a transcript; a component reading the hold renders
// again as it comes and goes. The chords and the layout themselves, on the
// real pane tree, are in `e2e/preview-tests/voice-panes.spec.ts`. The
// microphone and the device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { holdView, useViewHeld, viewHeld } = await import("../src/lib/view-hold.js");

const modal = () => document.querySelector<HTMLElement>("[data-voice-dialog]");
const inModal = (selector: string) => modal()?.querySelector<HTMLElement>(selector) ?? undefined;

test("holds count, and letting one go twice lets it go once", () => {
  assert.equal(viewHeld(), false);
  const first = holdView();
  const second = holdView();
  first();
  first();
  assert.equal(viewHeld(), true, "the second hold is still on");
  second();
  assert.equal(viewHeld(), false);
});

test("a component reading the hold renders again as it comes and goes", async (t) => {
  const seen: boolean[] = [];
  function Reader() {
    seen.push(useViewHeld());
    return null;
  }
  const page = await voice.mount(voice.device([], () => Response.json({ text: "x", providerId: "openai" })), <Reader />, false);
  t.after(() => page.unmount());
  let release = () => undefined as void;
  await React.act(async () => void (release = holdView()));
  await React.act(async () => release());
  assert.deepEqual(seen.filter((held, i) => i === 0 || held !== seen[i - 1]), [false, true, false]);
});

test("the modal holds the view while it records and transcribes, and lets it go as it closes", async (t) => {
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => answer.promise), <voice.Composer name="a" initial="draft " />);
  t.after(() => page.unmount());
  assert.equal(viewHeld(), false, "not at rest");
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.equal(viewHeld(), true, "held while it records");
  await React.act(async () => mic.speak(1));
  await voice.press(inModal("[data-voice-stop]"));
  await until("transcribing", () => voice.voiceState() === "transcribing");
  assert.equal(viewHeld(), true, "held while it transcribes");
  answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
  await until("the transcript", () => voice.field()?.value.includes("the login") === true);
  await until("closed", () => !modal());
  assert.equal(viewHeld(), false, "let go once it has closed");
});

test("cancel lets the view go too", async (t) => {
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ text: "x", providerId: "openai" })), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  assert.equal(viewHeld(), true);
  await voice.press(inModal("[data-voice-discard]"));
  await until("closed", () => !modal());
  assert.equal(viewHeld(), false);
});
