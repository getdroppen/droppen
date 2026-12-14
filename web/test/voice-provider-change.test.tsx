// Whether the composer renders a microphone button depends on the device's
// provider list. Before the list arrives (or when it is empty), no button is
// rendered. A list that becomes empty while recording throws the recording
// away, lets the microphone go, and hides the button without sending anything.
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

test("the list read again while recording comes back empty: the recording is thrown away, the microphone let go, and the button disappears", async (t) => {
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
  await until("the button disappears", () => voice.button() === undefined);
  assert.equal(mic.state.stopped, 1, "the microphone is let go");
  assert.equal(voice.notice(), undefined);
  assert.equal(voice.dialog(), null);
  await voice.settle(50);
  assert.deepEqual(sent, [], "nothing sent");
});
