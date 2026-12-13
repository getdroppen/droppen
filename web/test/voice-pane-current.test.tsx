// Beside other panes, a recording goes on only while its pane is the current
// one (`PaneSeatContext`'s `attentive`, set by the pane tree). Another pane
// taken up while recording: the microphone is let go and nothing is sent, as
// Esc does. Another pane taken up while transcribing: the transcript still
// goes into its own composer, but takes neither the focus nor the pane back,
// not as it goes in and not as the recording modal closes. The pane tree is
// stood in for by the seat alone, so that the pane changes without its
// composer being built anew (a split of the recording's own pane builds it
// anew, which throws the recording away by itself). `execCommand` is the
// browser's behaviour, stubbed: it edits the focused field. The microphone
// and the device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { PaneSeatContext } = await import("../src/app/pane-seat.js");

/** Fields laid out on the page (jsdom lays nothing out). */
Object.defineProperty(HTMLTextAreaElement.prototype, "getClientRects", {
  configurable: true,
  value(this: HTMLTextAreaElement) {
    return [this.getBoundingClientRect()];
  },
});
/** The browser's `insertText`: into whatever field has the focus. */
let edits = 0;
Object.defineProperty(document, "execCommand", {
  configurable: true,
  value(command: string, _ui: boolean, text: string) {
    const focused = document.activeElement;
    if (command !== "insertText" || !(focused instanceof HTMLTextAreaElement)) return false;
    edits++;
    focused.setRangeText(text, focused.selectionStart, focused.selectionEnd, "end");
    focused.dispatchEvent(new InputEvent("input", { bubbles: true }));
    return true;
  },
});

let seat: (attentive: boolean) => void = () => undefined;
/** The recording modal, while it is on the page (closing included). */
const modal = () => document.querySelector("[data-voice-dialog]");

/** One pane of several: the current one until the test says otherwise. */
function Pane() {
  const [attentive, setAttentive] = React.useState(true);
  seat = setAttentive;
  const value = React.useMemo(() => ({ attentive, reportAtBottom: () => undefined }), [attentive]);
  return (
    <PaneSeatContext.Provider value={value}>
      <voice.Composer name="a" initial="draft" />
    </PaneSeatContext.Provider>
  );
}

/** Another pane taken up: this one is no longer current, and the focus is in none of its fields. */
const leave = () =>
  React.act(async () => {
    seat(false);
    (document.activeElement as HTMLElement | null)?.blur();
  });

test("another pane taken up while recording: the microphone is let go and nothing is sent", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => Response.json({ text: "never", providerId: "openai" })), <Pane />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));

  await leave();
  assert.equal(mic.state.stopped, 1, "the microphone is released");
  assert.equal(voice.voiceState(), "idle");
  await until("the modal closed", () => !modal());
  await React.act(async () => mic.speak(1));
  await voice.settle(100);
  assert.deepEqual(sent, [], "no upload");
  assert.equal(voice.field()?.value, "draft");
});

test("another pane taken up while transcribing: the transcript goes into its own composer, and the focus stays out", async (t) => {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <Pane />);
  t.after(() => page.unmount());
  voice.field()!.setSelectionRange(5, 5);
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");

  await leave();
  edits = 0;
  answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
  await until("the transcript in its own composer", () => voice.field()?.value === "draft the login");
  await until("the modal closed", () => !modal());
  await voice.settle(50);
  assert.equal(edits, 0, "not the browser's edit: it would have taken the focus");
  assert.ok(document.activeElement !== voice.field(), "the focus is not taken back");
});

test("still the current pane while transcribing: the focus goes back to the field, after the transcript", async (t) => {
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => answer.promise), <Pane />);
  t.after(() => page.unmount());
  voice.field()!.setSelectionRange(5, 5);
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");

  answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
  await until("the transcript", () => voice.field()?.value === "draft the login");
  await until("the modal closed", () => !modal());
  await voice.settle(50);
  assert.ok(document.activeElement === voice.field(), "the focus is back in the field");
  assert.equal(voice.field()?.selectionStart, "draft the login".length);
});
