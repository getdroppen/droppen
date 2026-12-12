// Two refusals share the code `invalid_key` and mean different things: the
// device's own 409 (no key is saved for the provider, nothing was sent) and
// the provider's 502 (it refused the key it was sent). Each says its own
// sentence, both with the way to Settings › Voice input (in every language
// the app speaks: `voice-key-wording.test.ts`). The microphone and the
// device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest } from "./voice-harness.js";

const voice = await bootVoiceTest();

async function refusedWith(status: number) {
  const mic = voice.microphone();
  const answer = () =>
    Response.json(
      status === 409
        ? { error: "invalid_key", hint: "no API key is saved for this provider" }
        : { error: "invalid_key", detail: "Incorrect API key provided: sk-…[redacted]" },
      { status },
    );
  const page = await voice.mount(voice.device([], answer), <voice.Composer name="a" initial="" />);
  await voice.record(mic, 1);
  return page;
}

test("the device's 409: no key saved, nothing sent; said so, with the way to Settings", async (t) => {
  const page = await refusedWith(409);
  t.after(() => page.unmount());
  await until("the refusal", () => voice.notice()?.getAttribute("data-voice-notice") === "missing_key");
  assert.match(voice.notice()?.textContent ?? "", /No API key is saved for the voice provider\./);
  assert.doesNotMatch(voice.notice()?.textContent ?? "", /refused/, "not the provider refusing it");
  assert.ok(voice.settingsLink());
});

test("the provider's 502: it refused the key; said so, with its words and the way to Settings", async (t) => {
  const page = await refusedWith(502);
  t.after(() => page.unmount());
  await until("the refusal", () => voice.notice()?.getAttribute("data-voice-notice") === "invalid_key");
  assert.match(voice.notice()?.textContent ?? "", /The voice provider refused its API key\./);
  assert.match(voice.notice()?.textContent ?? "", /Incorrect API key provided/);
  assert.ok(voice.settingsLink());
});
