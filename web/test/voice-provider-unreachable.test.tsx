// The device's provider list could not be read (a 503, and no copy of it):
// whether the device can transcribe is not known, so pressing records
// nothing. The button is greyed, and pressing it says the list could not be
// read, with a retry; once the list is read, the button records. The
// microphone and the device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import type { Transport } from "../src/lib/transport/types.js";
import { until } from "./live-dom.js";
import { bootVoiceTest, PROVIDERS } from "./voice-harness.js";

const voice = await bootVoiceTest();

/** The device, its provider list failing until `reachable` is set. */
function flakyDevice() {
  const state = { reachable: false, reads: 0 };
  const device = voice.device([], () => Response.json({ text: "unused" }));
  const transport: Transport = {
    ...device,
    fetch: async (request, options) => {
      if (new URL(request.url).pathname !== "/api/voice/providers") return device.fetch(request, options);
      state.reads++;
      if (!state.reachable) return Response.json({ error: "unavailable" }, { status: 503 });
      return Response.json(PROVIDERS);
    },
  };
  return { state, transport };
}

const retryButton = () => voice.all().find((n) => n.nodeName === "BUTTON" && n.textContent === "retry") as HTMLElement | undefined;

test("the list not read: pressing records nothing and says so, with a retry; once read, it records", async (t) => {
  const { state, transport } = flakyDevice();
  const mic = voice.microphone();
  const page = await voice.mount(transport, <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await until("the list's failure", () => voice.voiceState() === "unavailable-unreachable");
  assert.equal(voice.button()?.getAttribute("aria-disabled"), "true", "greyed");

  await voice.press(voice.button());
  await voice.settle(50);
  assert.equal(mic.state.opened, 0, "the microphone is not opened");
  assert.equal(voice.notice()?.getAttribute("data-voice-notice"), "unreachable");
  assert.equal(voice.notice()?.getAttribute("role"), "alert", "a connection problem");
  assert.match(voice.notice()?.textContent ?? "", /The device’s voice providers could not be read: check the connection\./);
  assert.ok(retryButton(), "with a retry");

  // Still failing: the retry reads again, and nothing changes.
  const before = state.reads;
  await voice.press(retryButton());
  await until("read again", () => state.reads > before);
  await voice.settle(50);
  assert.equal(voice.voiceState(), "unavailable-unreachable");
  assert.equal(mic.state.opened, 0);

  // Reachable: the retry reads it, the reason goes, and the button records.
  state.reachable = true;
  await voice.press(retryButton());
  await until("the list in", () => voice.voiceState() === "idle");
  assert.ok(!voice.notice(), "the reason is gone");
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.equal(mic.state.opened, 1);
});
