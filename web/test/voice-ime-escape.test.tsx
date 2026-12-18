// Esc throws a recording or a transcription away — unless it is the input
// method's Esc, the one that closes its candidate window. Chromium marks that
// one `isComposing`; Safari and the macOS app's WKWebView send it with
// `keyCode` 229, or end the composition first and deliver the key just after.
// None of those may cancel what the microphone has taken down.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const ime = await import("../src/lib/ime.js");

async function transcribing() {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <voice.Composer name="a" initial="" />);
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");
  return { page, answer };
}

/** An Escape keydown on the field, with the legacy `keyCode` the input method set. */
function escape(keyCode: number): KeyboardEvent {
  const event = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
  Object.defineProperty(event, "keyCode", { value: keyCode });
  return event;
}

test("the input method's Esc (keyCode 229) closes its candidates, not the transcription", async (t) => {
  const { page, answer } = await transcribing();
  t.after(() => page.unmount());
  const area = voice.field()!;
  await React.act(async () => void area.dispatchEvent(escape(229)));
  await voice.settle(30);
  assert.equal(voice.voiceState(), "transcribing", "still on its way");

  answer.resolve(Response.json({ text: "kept", providerId: "openai" }));
  await until("the transcript", () => voice.field()?.value === "kept");
});

test("an Esc just after the composition ended on the field is the input method's too; a later one cancels", async (t) => {
  const { page } = await transcribing();
  t.after(() => page.unmount());
  const area = voice.field()!;
  await React.act(async () => {
    area.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "" }));
    area.dispatchEvent(escape(27));
  });
  await voice.settle(30);
  assert.equal(voice.voiceState(), "transcribing", "the candidate window's Esc");

  await voice.settle(ime.COMPOSITION_END_GRACE_MS + 20);
  await React.act(async () => void area.dispatchEvent(escape(27)));
  await voice.settle(30);
  assert.equal(voice.voiceState(), "idle", "the reader's Esc throws it away");
});
