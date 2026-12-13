// A transcript that comes back while an input method is still composing
// (a Japanese or Chinese candidate not yet chosen) waits: the composition's
// text is the reader's, not a selection to replace. Once the composition
// ends, the transcript goes in at the cursor, after the committed text.
// Thrown away meanwhile (Esc, ×), it never goes in. The microphone and the
// device are fakes; the composition is the events an input method fires.
// A real Chromium input method is in `e2e/preview-tests/voice-ime.spec.ts`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();

/** An input method starts composing `text` at the end of the field, selected as it would be. */
async function compose(text: string) {
  const area = voice.field()!;
  await React.act(async () => {
    area.focus();
    area.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, data: "" }));
    const start = area.value.length;
    area.setRangeText(text, start, start, "select");
    area.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true }));
  });
}

/** The candidate is chosen: the composition ends with its text in place. */
async function commit() {
  const area = voice.field()!;
  await React.act(async () => {
    area.setSelectionRange(area.value.length, area.value.length);
    area.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "" }));
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
}

async function transcribingWithText(initial: string) {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <voice.Composer name="a" initial={initial} />);
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");
  return { page, answer };
}

test("a transcript that comes back mid-composition waits for it, then goes in after the committed text", async (t) => {
  const { page, answer } = await transcribingWithText("メモ ");
  t.after(() => page.unmount());
  await compose("変換");
  answer.resolve(Response.json({ text: "ログイン画面", providerId: "openai" }));
  await voice.settle(80);
  assert.equal(voice.field()?.value, "メモ 変換", "the composition is not replaced or added to while it runs");
  assert.equal(voice.voiceState(), "transcribing", "still on its way until the composition ends");

  await commit();
  await until("the transcript", () => voice.field()?.value === "メモ 変換ログイン画面");
  assert.equal(voice.voiceState(), "idle");
});

test("held for the composition, it still shows as transcribing; Esc throws it away and it never goes in", async (t) => {
  const { page, answer } = await transcribingWithText("");
  t.after(() => page.unmount());
  await compose("へんかん");
  answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
  await voice.settle(80);
  assert.equal(voice.voiceState(), "transcribing", "on its way, as far as the reader can tell");
  await React.act(async () => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
  });
  assert.equal(voice.voiceState(), "idle");
  await commit();
  await voice.settle(50);
  assert.equal(voice.field()?.value, "へんかん", "only the composition");
});
