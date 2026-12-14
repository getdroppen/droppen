// Whether the composer renders a microphone button depends on the device's
// provider list. Before the list arrives (or when it is empty), no button is
// rendered. A list that becomes empty while recording does not interrupt the
// active recording; stopping lets transcription answer 409 and show its
// failure modal, and once dismissed the button disappears.
// `React` in scope: tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, PROVIDERS, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();

const transcript = () => Response.json({ text: "never", providerId: "openai" });

test("before the provider list is in, no button is rendered; once an available provider arrives, it appears and records", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const list = deferred<unknown>();
  const page = await voice.mount(voice.device(sent, transcript, () => list.promise), <voice.Composer name="a" initial="" />, false);
  t.after(() => page.unmount());
  await voice.settle(30);
  assert.equal(voice.button(), undefined, "no button before provider list settles");
  assert.equal(mic.state.opened, 0);

  list.resolve(PROVIDERS);
  await until("the button appears", () => !!voice.button() && voice.button()?.getAttribute("aria-disabled") === null);
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.equal(mic.state.opened, 1);
});

test("before the list is in, an empty one keeps the microphone button hidden", async (t) => {
  const mic = voice.microphone();
  const list = deferred<unknown>();
  const page = await voice.mount(voice.device([], transcript, () => list.promise), <voice.Composer name="a" initial="" />, false);
  t.after(() => page.unmount());
  assert.equal(voice.button(), undefined);
  list.resolve({ providers: [] });
  await voice.settle(50);
  assert.equal(voice.button(), undefined);
  assert.equal(voice.notice(), undefined);
  assert.equal(mic.state.opened, 0);
});

test("the list read again while recording comes back empty: recording continues, 409 shows the modal error, and closing hides the button", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  let providers: unknown = PROVIDERS;
  const page = await voice.mount(
    voice.device(
      sent,
      () => Response.json({ error: "voice_no_provider", hint: "no voice input provider is configured" }, { status: 409 }),
      () => providers,
    ),
    <voice.Composer name="a" initial="" />,
  );
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));

  providers = { providers: [] };
  await React.act(async () => void (await page.queryClient.invalidateQueries()));
  await voice.settle(50);
  assert.equal(mic.state.stopped, 0, "active recording is not cancelled by provider list refresh");
  assert.equal(voice.voiceState(), "recording");
  assert.ok(voice.button(), "button stays rendered while active");

  await voice.press(voice.stop());
  await until("409 error in modal", () => voice.first((n) => n.hasAttribute("data-voice-notice"))?.getAttribute("data-voice-notice") === "voice_no_provider");
  assert.equal(sent.length, 1);
  assert.ok(voice.all().some((n) => n.nodeName === "BUTTON" && (n.textContent ?? "").includes("Settings › voice input")));
  assert.equal(voice.first((n) => n.hasAttribute("data-voice-again")), undefined, "retry button is omitted when no provider is available");
  assert.ok(voice.first((n) => n.hasAttribute("data-voice-close")), "close button stays available");

  await voice.press(voice.first((n) => n.hasAttribute("data-voice-close")));
  await until("button hides after closing modal", () => voice.button() === undefined);
});

test("when a provider is still available, a transcription failure keeps the record-again button", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(
    voice.device(
      sent,
      () => Response.json({ error: "invalid_key", detail: "Incorrect API key provided" }, { status: 502 }),
      () => PROVIDERS,
    ),
    <voice.Composer name="a" initial="" />,
  );
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));

  await voice.press(voice.stop());
  await until("502 error in modal", () => voice.first((n) => n.hasAttribute("data-voice-notice"))?.getAttribute("data-voice-notice") === "invalid_key");
  const again = voice.first((n) => n.hasAttribute("data-voice-again"));
  assert.ok(again, "record again button stays rendered when a provider is available");
  assert.equal(again.textContent, "record again");
});
