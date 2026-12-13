// The recording modal's "cancel" button, beside "stop and transcribe" while
// the microphone is asked for, while recording and while transcribing: it
// does what Esc and × do. The microphone is let go (or its opening called
// off), nothing is sent, a transcription on its way is thrown away, the modal
// closes, the focus goes back to the field and the message is as it was.
// Pressed mid-composition, it drops a transcript held for the composition as
// × does. A failure keeps "close" instead. The microphone and the device are
// fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { replaceVoiceMicrophone } = await import("../src/features/voice-input/microphone.js");

/** The recording modal, while it is on the page (closing included). */
const modal = () => document.querySelector<HTMLElement>("[data-voice-dialog]");
const inModal = (selector: string) => modal()?.querySelector<HTMLElement>(selector) ?? undefined;
const discard = () => inModal("[data-voice-discard]");
const said = () => Response.json({ text: "the login", providerId: "openai" });

/** Fields laid out on the page (jsdom lays nothing out), so that the focus can go back to one. */
Object.defineProperty(HTMLTextAreaElement.prototype, "getClientRects", {
  configurable: true,
  value(this: HTMLTextAreaElement) {
    return [this.getBoundingClientRect()];
  },
});

/** A microphone whose permission is still being asked for until the test grants it. */
function askingMicrophone() {
  const grant = deferred<void>();
  const state = { opened: 0, stopped: 0, aborted: false };
  replaceVoiceMicrophone({
    support: () => "ok",
    open: async (_sink, signal) => {
      state.opened++;
      signal.addEventListener("abort", () => (state.aborted = true), { once: true });
      await grant.promise;
      if (signal.aborted) throw new DOMException("The recording was cancelled", "AbortError");
      return {
        finish: async () => undefined,
        stop() {
          state.stopped++;
        },
      };
    },
  });
  return { state, grant };
}

/** Cancel and stop, side by side, in that order; both there. */
function bothButtons() {
  const footer = [...(modal()?.querySelectorAll("button") ?? [])];
  const cancel = footer.indexOf(discard()!);
  const stop = footer.indexOf(inModal("[data-voice-stop]")!);
  assert.ok(cancel >= 0, "cancel is there");
  assert.ok(stop >= 0, "stop is there");
  assert.equal(stop, cancel + 1, "cancel, then stop");
  assert.equal(discard()?.textContent, "cancel");
}

test("cancel while recording: the microphone let go, nothing sent, the modal closed, the focus back in the field", async (t) => {
  const sent: Sent[] = [];
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, said), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  bothButtons();
  await until("the focus on stop", () => document.activeElement === inModal("[data-voice-stop]"));

  await voice.press(discard());
  await until("closed", () => !modal());
  assert.equal(voice.voiceState(), "idle");
  assert.equal(mic.state.stopped, 1, "the microphone is released");
  await React.act(async () => mic.speak(1));
  await voice.settle(80);
  assert.deepEqual(sent, [], "no upload");
  assert.equal(voice.field()?.value, "draft");
  assert.ok(document.activeElement === voice.field(), "the focus is back in the field");
});

test("cancel while the microphone is asked for: the opening is called off, and a permission granted afterwards records nothing", async (t) => {
  const sent: Sent[] = [];
  const mic = askingMicrophone();
  const page = await voice.mount(voice.device(sent, said), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("asking", () => modal()?.getAttribute("data-voice-state") === "starting");
  bothButtons();

  await voice.press(discard());
  await until("closed", () => !modal());
  assert.ok(mic.state.aborted, "the opening was called off");
  assert.equal(voice.voiceState(), "idle");
  await React.act(async () => mic.grant.resolve());
  await voice.settle(80);
  assert.equal(voice.voiceState(), "idle", "granted too late: nothing records");
  assert.deepEqual(sent, []);
  assert.equal(voice.field()?.value, "draft");
  assert.ok(document.activeElement === voice.field(), "the focus is back in the field");
});

test("cancel while transcribing: the transcription is thrown away, nothing goes in, the focus back in the field", async (t) => {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await voice.record(mic, 1);
  await until("transcribing", () => modal()?.getAttribute("data-voice-state") === "transcribing");
  bothButtons();
  assert.equal(inModal("[data-voice-stop]")?.getAttribute("aria-disabled"), "true", "stop waits; cancel does not");

  await voice.press(discard());
  await until("closed", () => !modal());
  assert.equal(voice.voiceState(), "idle");
  assert.ok(sent[0]?.signal?.aborted, "the request is called off");
  answer.resolve(said());
  await voice.settle(80);
  assert.equal(voice.field()?.value, "draft", "nothing typed in");
  assert.equal(sent.length, 1, "the one recording, and nothing after it");
  assert.ok(document.activeElement === voice.field(), "the focus is back in the field");
});

test("a failure keeps close, not cancel", async (t) => {
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ error: "out_of_credit" }, { status: 402 })), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await voice.record(mic, 1);
  await until("the failure", () => !!inModal("[data-voice-notice]"));
  assert.ok(!discard(), "no cancel");
  assert.ok(inModal("[data-voice-close]"));
});

test("cancel pressed mid-composition with a transcript held: the press ends the composition, and nothing goes in", async (t) => {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <voice.Composer name="a" initial="draft " />);
  t.after(() => page.unmount());
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");

  // Composing at the end of the field when the answer comes back: held.
  const area = voice.field()!;
  await React.act(async () => {
    area.focus();
    area.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, data: "" }));
    area.setRangeText("へんかん", area.value.length, area.value.length, "select");
    area.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true }));
  });
  answer.resolve(said());
  await voice.settle(80);
  assert.equal(voice.voiceState(), "transcribing", "held");

  // The press: pointerdown on cancel, then the composition ends and the field loses the focus; no click.
  const cancel = discard();
  assert.ok(cancel);
  const Pointer = (window as unknown as { PointerEvent?: typeof MouseEvent }).PointerEvent ?? MouseEvent;
  await React.act(async () => {
    cancel.dispatchEvent(new Pointer("pointerdown", { bubbles: true, button: 0 }));
    cancel.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    area.setSelectionRange(area.value.length, area.value.length);
    area.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "へんかん" }));
    area.blur();
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
  await voice.settle(80);
  assert.equal(voice.field()?.value, "draft へんかん", "only the composition: the held transcript was thrown away");
  assert.equal(voice.voiceState(), "idle");
});
