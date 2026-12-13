// The recording modal (`voice-modal.tsx`) on a real composer: pressing the
// microphone opens it and records, with the focus on the stop button; the
// waveform draws what the microphone hears; the transcript goes in where the
// cursor was, the focus back right after it; Esc and × throw the recording
// away and close it, the focus back in the field; a press on the backdrop
// does not close it; a failure stays in it, with "record again" and
// "close", and the message is kept; the last 15 s say how long is left; with
// less motion asked for, a level bar stands in for the waveform. The
// microphone and the device are fakes; the browser's focus trap and Tab are
// in `e2e/preview-tests/voice-modal.spec.ts`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();

/** The recording modal, while it is on the page (closing included). */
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

/** What `window.matchMedia` answers, query by query: none match unless the test says so. */
const matching = new Set<string>();
const plainMatchMedia = window.matchMedia;
window.matchMedia = ((query: string) => ({ ...plainMatchMedia(query), matches: matching.has(query) })) as typeof window.matchMedia;

test("pressing the microphone opens the modal and records, with the focus on the stop button", async (t) => {
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], said), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  assert.ok(!modal(), "no modal at rest");
  assert.equal(voice.button()?.getAttribute("aria-haspopup"), "dialog", "the button says it opens one");
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.equal(mic.state.opened, 1);
  assert.equal(modal()?.getAttribute("role"), "dialog");
  assert.equal(modal()?.getAttribute("data-voice-state"), "recording");
  assert.equal(voice.button()?.getAttribute("aria-controls"), modal()?.id, "the button names what it opened");
  await until("the focus on stop", () => document.activeElement === inModal("[data-voice-stop]"));
});

test("the waveform draws what the microphone hears: a bar per 50 ms, the newest at the right", async (t) => {
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], said), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  const waveform = () => inModal("[data-voice-waveform]");
  assert.equal(waveform()?.getAttribute("data-bars"), "0", "nothing heard yet");
  await React.act(async () => mic.speak(1));
  assert.equal(waveform()?.getAttribute("data-bars"), "20", "1 s: 20 bars");
  const bars = [...(waveform()?.children ?? [])] as HTMLElement[];
  assert.equal(bars.length, 64, "64 places");
  assert.equal(bars[0]!.style.height, "2px", "a place not heard yet is a line");
  assert.match(bars.at(-1)!.style.height, /^max\(2px, \d+%\)$/, "the newest bar, as loud as it was");
  assert.notEqual(bars.at(-1)!.style.height, "max(2px, 0%)", "a tone is not silence");
});

test("the transcript goes in where the cursor was before the modal opened, and the focus goes back right after it", async (t) => {
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], said), <voice.Composer name="a" initial="draft the bug" />);
  t.after(() => page.unmount());
  // The composer's own text, set while the focus is in the modal: the field's cursor goes to the end.
  assert.ok(typeof (document as { execCommand?: unknown }).execCommand !== "function", "no browser edit here");
  voice.field()!.setSelectionRange(5, 5);
  await voice.record(mic, 1);
  await until("the transcript", () => voice.field()?.value === "draft the login the bug");
  await until("closed", () => !modal());
  await until("the focus back in the field", () => document.activeElement === voice.field());
  assert.equal(voice.field()?.selectionStart, "draft the login".length, "the cursor right after the transcript");
  assert.equal(voice.field()?.selectionEnd, "draft the login".length);
});

test("× throws the recording away: nothing sent, the modal closed, the focus back in the field", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, said), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  await voice.press(inModal("[data-voice-cancel]"));
  await until("closed", () => !modal());
  assert.equal(voice.voiceState(), "idle");
  assert.equal(mic.state.stopped, 1, "the microphone is released");
  await voice.settle(50);
  assert.deepEqual(sent, [], "no upload");
  assert.equal(voice.field()?.value, "draft");
  assert.ok(document.activeElement === voice.field(), "the focus is back in the field");
});

test("Esc throws the recording away and closes the modal", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, said), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  await React.act(async () => {
    (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
  await until("closed", () => !modal());
  assert.equal(mic.state.stopped, 1);
  assert.deepEqual(sent, []);
});

test("a press on the backdrop does not close the modal: the recording goes on", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, said), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  voice.field()!.setSelectionRange(5, 5);
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  const backdrop = document.querySelector<HTMLElement>("[data-voice-backdrop]");
  assert.ok(backdrop, "the backdrop is on the page");
  const Pointer = (window as unknown as { PointerEvent?: typeof MouseEvent }).PointerEvent ?? MouseEvent;
  await React.act(async () => {
    backdrop.dispatchEvent(new Pointer("pointerdown", { bubbles: true, button: 0 }));
    backdrop.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    backdrop.dispatchEvent(new Pointer("pointerup", { bubbles: true, button: 0 }));
    backdrop.dispatchEvent(new MouseEvent("mouseup", { bubbles: true, button: 0 }));
    backdrop.click();
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
  await voice.settle(50);
  assert.ok(modal(), "still open");
  assert.equal(voice.voiceState(), "recording");
  assert.equal(mic.state.stopped, 0, "the microphone is still live");
  await React.act(async () => mic.speak(1));
  await voice.press(inModal("[data-voice-stop]"));
  await until("the transcript", () => voice.field()?.value === "draft the login");
  assert.equal(sent.length, 1);
});

test("a failure stays in the modal: the message is kept; record again records anew; close closes it", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(
    voice.device(sent, () => Response.json({ error: "out_of_credit" }, { status: 402 })),
    <voice.Composer name="a" initial="keep every word of this" />,
  );
  t.after(() => page.unmount());
  await voice.record(mic, 1);
  await until("the failure", () => inModal("[data-voice-notice]")?.getAttribute("data-voice-notice") === "out_of_credit");
  assert.equal(inModal("[data-voice-notice]")?.getAttribute("role"), "alert");
  assert.match(inModal("[data-voice-notice]")?.textContent ?? "", /out of credit/);
  assert.equal(voice.field()?.value, "keep every word of this");
  assert.equal(inModal("[data-voice-again]")?.textContent, "record again");
  assert.ok(inModal("[data-voice-close]"), "and close");

  await voice.press(inModal("[data-voice-again]"));
  await until("recording again", () => modal()?.getAttribute("data-voice-state") === "recording");
  assert.equal(mic.state.opened, 2, "the microphone opened anew");
  assert.equal(inModal("[data-voice-waveform]")?.getAttribute("data-bars"), "0", "the waveform starts anew");
  await React.act(async () => mic.speak(1));
  await voice.press(inModal("[data-voice-stop]"));
  await until("refused again", () => inModal("[data-voice-notice]")?.getAttribute("data-voice-notice") === "out_of_credit");
  assert.equal(sent.length, 2);

  await voice.press(inModal("[data-voice-close]"));
  await until("closed", () => !modal());
  assert.equal(voice.voiceState(), "idle");
  assert.equal(voice.field()?.value, "keep every word of this");
});

test("the last 15 s say how long is left before it stops by itself", async (t) => {
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], said), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  const realNow = Date.now;
  t.after(() => {
    Date.now = realNow;
  });
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.ok(!inModal("[data-voice-ending]"), "not at the start");
  assert.match(modal()?.textContent ?? "", /Up to 2:00/);
  void mic;

  const start = realNow();
  Date.now = () => start + 106_000;
  await until("the last seconds", () => !!inModal("[data-voice-ending]"), 3_000);
  assert.match(inModal("[data-voice-ending]")?.textContent ?? "", /^0:1[34] left: the recording stops at 2:00/);
  assert.match(inModal("[data-voice-clock]")?.textContent ?? "", /^1:4[56] \/ 2:00$/);
});

test("with less motion asked for, a level bar stands in for the scrolling waveform", async (t) => {
  matching.add("(prefers-reduced-motion: reduce)");
  t.after(() => matching.clear());
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], said), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  assert.ok(!inModal("[data-voice-waveform]"), "no scrolling waveform");
  const meter = inModal("[data-voice-meter]");
  assert.ok(meter, "a level bar");
  assert.equal(meter.getAttribute("role"), "meter");
  assert.ok(Number(meter.getAttribute("aria-valuenow")) > 0, "at the level last heard");
});
