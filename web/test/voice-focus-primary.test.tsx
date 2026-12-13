// The recording modal's focus where Safari leaves it: a press there does not
// focus the button pressed, and the focus falls back on the modal's box,
// where Enter and Space do nothing. A failure gives it to "record again", a
// recording begun again to "stop"; a control the reader moved to (×) keeps
// it. jsdom's click moves no focus either, so the box is focused by hand, as
// Safari leaves it. The microphone and the device are fakes; Enter and Space
// themselves are in `e2e/preview-tests/voice-focus.spec.ts`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();

const modal = () => document.querySelector<HTMLElement>("[data-voice-dialog]");
const inModal = (selector: string) => modal()?.querySelector<HTMLElement>(selector) ?? undefined;
const refused = () => Response.json({ error: "out_of_credit" }, { status: 402 });

/** Where Safari leaves the focus after a press in the modal. */
const onTheBox = () => React.act(async () => modal()!.focus());

test("left on the modal's box, the focus goes to record again on a failure, and to stop once it records again", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, refused), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));

  await onTheBox();
  assert.ok(document.activeElement === modal(), "the box can hold the focus");
  await voice.press(inModal("[data-voice-stop]"));
  await until("the failure", () => inModal("[data-voice-notice]")?.getAttribute("data-voice-notice") === "out_of_credit");
  await until("the focus on record again", () => document.activeElement === inModal("[data-voice-again]"));

  await onTheBox();
  await voice.press(inModal("[data-voice-again]"));
  await until("recording again", () => modal()?.getAttribute("data-voice-state") === "recording");
  await until("the focus on stop", () => document.activeElement === inModal("[data-voice-stop]"));
  assert.equal(mic.state.opened, 2);
  assert.equal(sent.length, 1);
});

test("a control the reader moved to keeps the focus through a failure", async (t) => {
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], refused), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  const close = inModal("[data-voice-cancel]")!;
  await React.act(async () => close.focus());
  await voice.press(inModal("[data-voice-stop]"));
  await until("the failure", () => inModal("[data-voice-notice]")?.getAttribute("data-voice-notice") === "out_of_credit");
  await voice.settle();
  assert.ok(document.activeElement === close, "× keeps it");
});
