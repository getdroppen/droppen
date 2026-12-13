// The recording modal closed on a phone (a coarse pointer), as on a desktop:
// the focus goes back to the field it was opened from, the cursor after the
// transcript, so that a second recording, the field not touched in between,
// goes in right after the first; cancel and Esc put the focus back with the
// selection as it was. (The composer used to leave a phone's field alone, to
// keep the keyboard down, and the next transcript went in at the end.) The
// microphone and the device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();

const modal = () => document.querySelector<HTMLElement>("[data-voice-dialog]");
const inModal = (selector: string) => modal()?.querySelector<HTMLElement>(selector) ?? undefined;
const said = () => Response.json({ text: "the login", providerId: "openai" });

/** Fields laid out on the page (jsdom lays nothing out), so that the focus can go back to one. */
Object.defineProperty(HTMLTextAreaElement.prototype, "getClientRects", {
  configurable: true,
  value(this: HTMLTextAreaElement) {
    return [this.getBoundingClientRect()];
  },
});

/** A phone: the pointer is coarse. */
const plainMatchMedia = window.matchMedia;
window.matchMedia = ((query: string) => ({ ...plainMatchMedia(query), matches: query === "(pointer: coarse)" })) as typeof window.matchMedia;

const caret = () => [voice.field()?.selectionStart, voice.field()?.selectionEnd];

test("on a phone the focus goes back to the field, after the transcript, and a second recording goes in right after the first", async (t) => {
  assert.ok(window.matchMedia("(pointer: coarse)").matches, "a coarse pointer");
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, said), <voice.Composer name="a" initial="draft OLD suffix" />);
  t.after(() => page.unmount());
  voice.field()!.setSelectionRange(6, 9);

  await voice.record(mic, 1);
  await until("the first transcript", () => voice.field()?.value === "draft the login suffix");
  await until("closed", () => !modal());
  await until("the focus back in the field", () => document.activeElement === voice.field());
  assert.deepEqual(caret(), [15, 15], "the cursor right after the transcript");

  // The field not touched: the next recording goes in where the cursor is.
  await voice.record(mic, 1);
  await until("the second transcript", () => voice.field()?.value === "draft the login the login suffix");
  await until("closed again", () => !modal());
  await until("the focus back again", () => document.activeElement === voice.field());
  assert.deepEqual(caret(), [25, 25]);
  assert.equal(sent.length, 2);
});

for (const how of ["cancel", "Esc"] as const) {
  test(`on a phone, ${how} puts the focus back in the field with the selection as it was`, async (t) => {
    const mic = voice.microphone();
    const page = await voice.mount(voice.device([], said), <voice.Composer name="a" initial="draft OLD suffix" />);
    t.after(() => page.unmount());
    voice.field()!.setSelectionRange(6, 9);
    await voice.press(voice.button());
    await until("recording", () => voice.voiceState() === "recording");
    await React.act(async () => mic.speak(1));
    if (how === "cancel") await voice.press(inModal("[data-voice-discard]"));
    else
      await React.act(async () => {
        (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        await new Promise((resolve) => setTimeout(resolve, 10));
      });
    await until("closed", () => !modal());
    await until("the focus back in the field", () => document.activeElement === voice.field());
    assert.equal(voice.field()?.value, "draft OLD suffix");
    assert.deepEqual(caret(), [6, 9], "the selection as it was");
  });
}
