// Whether the device can transcribe is its provider list, read once and
// read again later. Before it is in, the button starts nothing (nothing is
// known yet). A list that turns out empty while recording throws the
// recording away, lets the microphone go and says why, rather than leave a
// stop button that only explains. The microphone and the device are fakes.
// `React` in scope: tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, PROVIDERS, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();

const transcript = () => Response.json({ text: "never", providerId: "openai" });

test("before the provider list is in, pressing starts nothing; once it is, it records", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const list = deferred<unknown>();
  const page = await voice.mount(voice.device(sent, transcript, () => list.promise), <voice.Composer name="a" initial="" />, false);
  t.after(() => page.unmount());
  await until("the button", () => !!voice.button());
  assert.equal(voice.button()?.getAttribute("aria-disabled"), "true", "not pressable yet");
  await voice.press(voice.button());
  assert.equal(mic.state.opened, 0, "no microphone asked for before the list is known");
  assert.equal(voice.voiceState(), "idle");

  list.resolve(PROVIDERS);
  await until("the list", () => voice.button()?.getAttribute("aria-disabled") === null);
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.equal(mic.state.opened, 1);
});

test("before the list is in, an empty one: nothing was started, and the button then says where to add a provider", async (t) => {
  const mic = voice.microphone();
  const list = deferred<unknown>();
  const page = await voice.mount(voice.device([], transcript, () => list.promise), <voice.Composer name="a" initial="" />, false);
  t.after(() => page.unmount());
  await until("the button", () => !!voice.button());
  await voice.press(voice.button());
  list.resolve({ providers: [] });
  await until("no provider", () => voice.voiceState() === "unavailable-no_provider");
  assert.equal(mic.state.opened, 0);
});

test("the list read again while recording comes back empty: the recording is thrown away, the microphone let go, the reason shown", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  let providers: unknown = PROVIDERS;
  const page = await voice.mount(voice.device(sent, transcript, () => providers), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));

  providers = { providers: [] };
  await React.act(async () => void (await page.queryClient.invalidateQueries()));
  await until("the reason", () => voice.notice()?.getAttribute("data-voice-notice") === "no_provider");
  assert.equal(mic.state.stopped, 1, "the microphone is let go");
  assert.equal(voice.voiceState(), "unavailable-no_provider");
  assert.ok(voice.settingsLink(), "and the way to Settings");
  await voice.settle(50);
  assert.deepEqual(sent, [], "nothing sent");
});
