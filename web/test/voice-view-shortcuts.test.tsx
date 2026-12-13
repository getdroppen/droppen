// While the recording modal is open, the chords that change what is behind it
// (split a pane, a new session, find in the session) are held: the composer
// its transcription goes into stays where it is. Held from the moment it
// opens until it has closed, through recording and transcribing; let go by
// cancel as by a transcript. The chords themselves, on the real pane tree,
// are in `e2e/preview-tests/voice-panes.spec.ts`. The microphone and the
// device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { holdViewShortcuts, viewShortcutsHeld } = await import("../src/lib/view-shortcuts.js");

const modal = () => document.querySelector<HTMLElement>("[data-voice-dialog]");
const inModal = (selector: string) => modal()?.querySelector<HTMLElement>(selector) ?? undefined;

test("holds count, and letting one go twice lets it go once", () => {
  assert.equal(viewShortcutsHeld(), false);
  const first = holdViewShortcuts();
  const second = holdViewShortcuts();
  first();
  first();
  assert.equal(viewShortcutsHeld(), true, "the second hold is still on");
  second();
  assert.equal(viewShortcutsHeld(), false);
});

test("the modal holds the chords while it records and transcribes, and lets them go as it closes", async (t) => {
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => answer.promise), <voice.Composer name="a" initial="draft " />);
  t.after(() => page.unmount());
  assert.equal(viewShortcutsHeld(), false, "not at rest");
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.equal(viewShortcutsHeld(), true, "held while it records");
  await React.act(async () => mic.speak(1));
  await voice.press(inModal("[data-voice-stop]"));
  await until("transcribing", () => voice.voiceState() === "transcribing");
  assert.equal(viewShortcutsHeld(), true, "held while it transcribes");
  answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
  await until("the transcript", () => voice.field()?.value.includes("the login") === true);
  await until("closed", () => !modal());
  assert.equal(viewShortcutsHeld(), false, "let go once it has closed");
});

test("cancel lets the chords go too", async (t) => {
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ text: "x", providerId: "openai" })), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  assert.equal(viewShortcutsHeld(), true);
  await voice.press(inModal("[data-voice-discard]"));
  await until("closed", () => !modal());
  assert.equal(viewShortcutsHeld(), false);
});
