// Voice input lost with the page, and the recorder that does not load.
//
// A recording or a transcription under way marks the tab (`sessionStorage`),
// and the mark goes when it ends however it ends: typed in, thrown away, or
// its composer gone. A page of the tab that finds the mark when voice input
// loads shows the composer's cancel line saying what was lost, for the line's
// few seconds counted from when a composer first shows it. Across a real
// reload, in the preview: `e2e/preview-tests/voice-reload.spec.ts`.
//
// The microphone gets ready as soon as its button is offered (the browser's
// fetches its worklet), and a recorder that cannot load says so, not that the
// microphone failed. The browser's own worklet: `voice-capture-load.spec.ts`.
// The microphone and the device are fakes.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { RELOADED, RESIZED_MS, announcer, dismissResizeCancel, noteReloadCancel, resizeCancelNow } = await import(
  "../src/features/voice-input/cancel-notice.js"
);
const { INTERRUPTED_KEY } = await import("../src/features/voice-input/interrupted.js");
const { replaceVoiceMicrophone } = await import("../src/features/voice-input/microphone.js");

const marked = () => sessionStorage.getItem(INTERRUPTED_KEY) !== null;
const line = (name = "a") => document.querySelector(`[data-test-composer="${name}"] [data-voice-cancelled]`);
const fresh = () => {
  dismissResizeCancel();
  sessionStorage.clear();
};

test("recording and transcribing mark the tab; the transcript typed in unmarks it", async (t) => {
  fresh();
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  assert.equal(marked(), false, "at rest: no mark");
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.equal(marked(), true, "recording");
  await React.act(async () => mic.speak(1));
  await voice.press(voice.stop());
  await until("transcribing", () => voice.voiceState() === "transcribing");
  assert.equal(marked(), true, "transcribing");
  answer.resolve(Response.json({ text: "the login page", providerId: "openai" }));
  await until("typed in", () => voice.field()?.value === "the login page");
  await voice.settle();
  assert.equal(marked(), false);
});

for (const how of ["thrown away", "its composer gone", "refused"] as const) {
  test(`a recording ${how}: the mark goes with it`, async (t) => {
    fresh();
    const sent: Sent[] = [];
    const mic = voice.microphone();
    const page = await voice.mount(
      voice.device(sent, () => Response.json({ error: "invalid_key" }, { status: 502 })),
      <voice.Composer name="a" initial="" />,
    );
    let gone = false;
    t.after(() => gone || page.unmount());
    await voice.press(voice.button());
    await until("recording", () => voice.voiceState() === "recording");
    assert.equal(marked(), true);
    if (how === "thrown away") {
      await React.act(async () => void window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
    } else if (how === "its composer gone") {
      await React.act(async () => page.unmount());
      gone = true;
    } else {
      await React.act(async () => mic.speak(1));
      await voice.press(voice.stop());
      await until("refused", () => voice.voiceState() === "error");
    }
    await voice.settle();
    assert.equal(marked(), false);
  });
}

test("the page found the mark: the composer's line says the recording or transcription was lost, from when it shows", async (t) => {
  fresh();
  noteReloadCancel();
  const realNow = Date.now;
  t.after(() => {
    Date.now = realNow;
  });
  // The page takes a while to have a composer: the line's seconds have not started.
  const start = realNow();
  Date.now = () => start + RESIZED_MS + 5_000;
  const sent: Sent[] = [];
  voice.microphone();
  const page = await voice.mount(voice.device(sent, () => Response.json({ text: "" })), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await until("the line", () => line()?.textContent === RELOADED);
  assert.equal(line()?.getAttribute("data-voice-cancelled"), "reloaded");
  assert.equal(announcer()?.textContent, RELOADED, "read out by the page's region");
  assert.equal(voice.field()?.value, "draft", "the draft as it was");
  // Its seconds counted from there.
  Date.now = () => start + 2 * RESIZED_MS + 5_000 + 1;
  await voice.settle(50);
  await until("let go", () => resizeCancelNow() === null && !line());
});

test("a new recording takes the line away", async (t) => {
  fresh();
  noteReloadCancel();
  const sent: Sent[] = [];
  voice.microphone();
  const page = await voice.mount(voice.device(sent, () => Response.json({ text: "" })), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await until("the line", () => line()?.textContent === RELOADED);
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.ok(!line(), "gone");
  assert.equal(resizeCancelNow(), null);
});

test("the microphone gets ready once its button is offered, and not where it cannot record", async (t) => {
  fresh();
  for (const [support, expected] of [["ok", true], ["insecure", false]] as const) {
    let prepared = 0;
    replaceVoiceMicrophone({
      support: () => support,
      open: async () => {
        throw new Error("not opened here");
      },
      prepare: () => void prepared++,
    });
    const sent: Sent[] = [];
    const page = await voice.mount(voice.device(sent, () => Response.json({ text: "" })), <voice.Composer name="a" initial="" />);
    await voice.settle();
    assert.equal(prepared > 0, expected, support);
    await React.act(async () => page.unmount());
  }
  let prepared = 0;
  replaceVoiceMicrophone({ support: () => "ok", open: async () => Promise.reject(new Error("no")), prepare: () => void prepared++ });
  const sent: Sent[] = [];
  // No provider: no button, nothing readied.
  const page = await voice.mount(voice.device(sent, () => Response.json({ text: "" }), () => ({ providers: [], defaultId: null })), <voice.Composer name="a" initial="" />, false);
  t.after(() => page.unmount());
  await voice.settle(60);
  assert.equal(voice.button(), undefined);
  assert.equal(prepared, 0);
});

test("the recorder not loading is said as that, not as the microphone", async (t) => {
  fresh();
  const sent: Sent[] = [];
  voice.microphone("ok", "CaptureLoadError");
  const page = await voice.mount(voice.device(sent, () => Response.json({ text: "" })), <voice.Composer name="a" initial="" />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("the failure", () => voice.voiceState() === "error");
  const words = voice.dialog()?.textContent ?? "";
  assert.match(words, /The recorder could not be loaded: check the connection and try again, or reload the page\./);
  assert.doesNotMatch(words, /microphone could not be started/);
  assert.equal(marked(), false, "nothing was under way");
});
