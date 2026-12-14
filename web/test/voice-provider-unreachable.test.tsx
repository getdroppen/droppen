// The device's provider list could not be read (a 503, and no copy of it):
// treated as unavailable, so the microphone button is not rendered. Once the
// list becomes reachable and is refetched, the button appears automatically and
// records. The microphone and the device are fakes.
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

test("the list not read: the microphone button is omitted; once reachable and refetched, it appears and records", async (t) => {
  const { state, transport } = flakyDevice();
  const mic = voice.microphone();
  const page = await voice.mount(transport, <voice.Composer name="a" initial="" />, false);
  t.after(() => page.unmount());
  await until("the failed read", () => state.reads >= 1);
  await voice.settle(50);
  assert.equal(voice.button(), undefined, "no button while provider list cannot be read");
  assert.equal(voice.notice(), undefined);
  assert.equal(mic.state.opened, 0);

  // Reachable: refetched, the button appears and records.
  state.reachable = true;
  await React.act(async () => void (await page.queryClient.invalidateQueries()));
  await until("the button appears", () => !!voice.button() && voice.voiceState() === "idle");
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.equal(mic.state.opened, 1);
});
