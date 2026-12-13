// The recording modal's × pressed while an input method composes, with a
// transcript held for the composition (the modal's backdrop and focus trap
// keep a reader from starting one in a browser; the code still guards it):
// the press itself ends the composition (pointerdown, then compositionend
// and blur) and × goes before its click would come. The held transcript is
// thrown away on the press, so the composition's end lets nothing in. A
// right press cancels nothing: the transcript goes in after the
// composition. The microphone and the device are fakes; the events are
// the ones Chromium fires for a real press mid-composition (the browser run,
// the microphone pressed mid-composition, is in
// `e2e/preview-tests/voice-ime.spec.ts`).
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();

const cancelButton = () => voice.first((n) => n.hasAttribute?.("data-voice-cancel")) as HTMLElement | undefined;

test("× pressed mid-composition with a transcript held: the press ends the composition, and nothing goes in", async (t) => {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <voice.Composer name="a" initial="draft " />);
  t.after(() => page.unmount());
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");

  // Composing at the end of the field when the answer comes back: held.
  const area = voice.field()!;
  await React.act(async () => {
    area.focus();
    area.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, data: "" }));
    area.setRangeText("へんかん", area.value.length, area.value.length, "select");
    area.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true }));
  });
  answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
  await voice.settle(80);
  assert.equal(voice.voiceState(), "transcribing", "held, still on its way as far as the reader can tell");

  // The press: pointerdown on ×, then the composition ends and the field loses the focus; no click.
  const cancel = cancelButton();
  assert.ok(cancel, "× is on the page");
  const Pointer = (window as unknown as { PointerEvent?: typeof MouseEvent }).PointerEvent ?? MouseEvent;
  await React.act(async () => {
    cancel.dispatchEvent(new Pointer("pointerdown", { bubbles: true }));
    cancel.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    area.setSelectionRange(area.value.length, area.value.length);
    area.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "へんかん" }));
    area.blur();
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
  await voice.settle(80);
  assert.equal(voice.field()?.value, "draft へんかん", "only the composition: the held transcript was thrown away");
  assert.equal(voice.voiceState(), "idle");
});

test("× pressed with the right button mid-composition: nothing is cancelled, and the held transcript goes in after the composition", async (t) => {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <voice.Composer name="a" initial="draft " />);
  t.after(() => page.unmount());
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");

  const area = voice.field()!;
  await React.act(async () => {
    area.focus();
    area.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, data: "" }));
    area.setRangeText("へんかん", area.value.length, area.value.length, "select");
    area.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true }));
  });
  answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
  await voice.settle(80);
  assert.equal(voice.voiceState(), "transcribing", "held");

  // The right press: pointerdown and mousedown with button 2, the composition ends, the field loses
  // the focus, and the menu opens; no click.
  const cancel = cancelButton();
  assert.ok(cancel, "× is on the page");
  const Pointer = (window as unknown as { PointerEvent?: typeof MouseEvent }).PointerEvent ?? MouseEvent;
  await React.act(async () => {
    cancel.dispatchEvent(new Pointer("pointerdown", { bubbles: true, button: 2, buttons: 2 }));
    cancel.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 2, buttons: 2 }));
    area.setSelectionRange(area.value.length, area.value.length);
    area.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "へんかん" }));
    area.blur();
    cancel.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2 }));
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
  await until("the transcript in", () => voice.field()?.value === "draft へんかんthe login");
  await until("idle", () => voice.voiceState() === "idle");
});
