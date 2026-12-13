// A field never focused since it was built has its cursor at the start only
// by default: a transcript goes at the end of its text, not before it. Once
// the reader has been in the field, a cursor at the start is theirs, and the
// transcript goes there. The microphone and the device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest } from "./voice-harness.js";

const voice = await bootVoiceTest();
const said = () => Response.json({ text: "the login", providerId: "openai" });

for (const [how, expected] of [
  ["never focused", "draft the login"],
  ["focused, the cursor put at the start", "the login draft"],
] as const) {
  test(`${how}: the transcript goes in as "${expected}"`, async (t) => {
    const mic = voice.microphone();
    const page = await voice.mount(voice.device([], said), <voice.Composer name="a" initial="draft" />);
    t.after(() => page.unmount());
    const field = voice.field()!;
    await React.act(async () => {
      if (how !== "never focused") field.focus();
      field.setSelectionRange(0, 0);
      if (how !== "never focused") field.blur();
    });
    await voice.record(mic, 1);
    await until("the transcript", () => voice.field()?.value.includes("the login") === true);
    assert.equal(voice.field()?.value, expected);
  });
}
