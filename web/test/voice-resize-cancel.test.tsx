// The window crossing the phone breakpoint (768px) while voice input is under
// way: the layout is built anew there, so the recording or the transcription
// is thrown away — the microphone stopped once and nothing sent, or the
// request aborted and its answer never typed in — the draft left as it was,
// and one line says why, outside the composer. Whether the composer stays
// (here, with no layout around it) or goes with the layout in the same change
// (`Layout`, which hears the change first, as the app's does). Across the
// real layout, in the preview: `e2e/preview-tests/voice-resize-cancel.spec.ts`.
// The microphone, the device and the window's width are fakes.
import * as React from "react";
import { flushSync } from "react-dom";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { RESIZED } = await import("../src/features/voice-input/use-voice-input.js");
const { setupToastNow, showSetupToast } = await import("../src/features/setup/toast.js");

const WIDE = "(min-width: 768px)";

/** The window's width as media queries see it: wide or not, and told when that changes. */
let wide = true;
const heard = new Set<() => void>();
window.matchMedia = ((query: string) => ({
  get matches() {
    return query === WIDE ? wide : false;
  },
  media: query,
  onchange: null,
  addEventListener: (type: string, listener: () => void) => void (query === WIDE && type === "change" && heard.add(listener)),
  removeEventListener: (type: string, listener: () => void) => void (type === "change" && heard.delete(listener)),
  addListener: () => undefined,
  removeListener: () => undefined,
  dispatchEvent: () => false,
})) as unknown as Window["matchMedia"];
/** The window resized across the breakpoint: each listener in the order it came, none taken off meanwhile. */
function resize(to: boolean) {
  wide = to;
  for (const listener of [...heard]) if (heard.has(listener)) listener();
}

const modal = () => document.querySelector("[data-voice-dialog]");
/** The line on screen now, and how many have been shown since `since`. */
const said = (since: number) => ({ text: setupToastNow()?.text, lines: (setupToastNow()?.id ?? since) - since });

for (const from of [true, false]) {
  const way = from ? "narrowed" : "widened";

  test(`recording, the window ${way} past the breakpoint: the microphone stopped once, nothing sent, the draft as it was, one line`, async (t) => {
    wide = from;
    const since = showSetupToast("before").id;
    const sent: Sent[] = [];
    const mic = voice.microphone();
    const page = await voice.mount(voice.device(sent, () => Response.json({ text: "the login", providerId: "openai" })), <voice.Composer name="a" initial="draft" />);
    t.after(() => page.unmount());
    await voice.press(voice.button());
    await until("recording", () => voice.voiceState() === "recording");
    await React.act(async () => mic.speak(1));

    await React.act(async () => resize(!from));
    assert.equal(mic.state.stopped, 1, "the microphone stopped");
    await until("the modal gone", () => !modal());
    assert.deepEqual(said(since), { text: RESIZED, lines: 1 });

    // What the microphone would still hear goes nowhere.
    await React.act(async () => mic.speak(1));
    await voice.settle(200);
    assert.equal(mic.state.stopped, 1, "stopped once");
    assert.equal(sent.length, 0, "nothing sent");
    assert.equal(voice.field()?.value, "draft");
    assert.deepEqual(said(since), { text: RESIZED, lines: 1 }, "one line");
  });

  test(`transcribing, the window ${way} past the breakpoint: the request aborted, its answer never typed in, one line`, async (t) => {
    wide = from;
    const since = showSetupToast("before").id;
    const sent: Sent[] = [];
    const answer = deferred<Response>();
    const mic = voice.microphone();
    const page = await voice.mount(voice.device(sent, () => answer.promise), <voice.Composer name="a" initial="draft" />);
    t.after(() => page.unmount());
    await voice.press(voice.button());
    await until("recording", () => voice.voiceState() === "recording");
    await React.act(async () => mic.speak(1));
    await voice.press(voice.stop());
    await until("sent", () => sent.length === 1);
    assert.equal(sent[0].signal?.aborted, false);

    await React.act(async () => resize(!from));
    assert.equal(sent[0].signal?.aborted, true, "the request aborted");
    await until("the modal gone", () => !modal());
    answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
    await voice.settle(200);
    assert.equal(voice.field()?.value, "draft", "nothing typed in");
    assert.equal(sent.length, 1);
    assert.deepEqual(said(since), { text: RESIZED, lines: 1 });
  });
}

/** A layout that, as the app's, hears the window first and builds the composer's place anew at once. */
function Layout() {
  const [on, setOn] = React.useState(true);
  React.useEffect(() => {
    const query = window.matchMedia(WIDE);
    const rebuild = () => flushSync(() => setOn(false));
    query.addEventListener("change", rebuild);
    return () => query.removeEventListener("change", rebuild);
  }, []);
  return on ? <voice.Composer name="a" initial="draft" /> : null;
}

for (const during of ["recording", "transcribing"] as const) {
  test(`${during}, the composer going with the layout as the window crosses the breakpoint: thrown away all the same, one line`, async (t) => {
    wide = true;
    const since = showSetupToast("before").id;
    const sent: Sent[] = [];
    const answer = deferred<Response>();
    const mic = voice.microphone();
    const page = await voice.mount(voice.device(sent, () => answer.promise), <Layout />);
    t.after(() => page.unmount());
    await voice.press(voice.button());
    await until("recording", () => voice.voiceState() === "recording");
    await React.act(async () => mic.speak(1));
    if (during === "transcribing") {
      await voice.press(voice.stop());
      await until("sent", () => sent.length === 1);
    }

    await React.act(async () => resize(false));
    assert.ok(!voice.field(), "the composer is gone");
    assert.equal(mic.state.stopped, 1, "the microphone stopped once");
    assert.deepEqual(said(since), { text: RESIZED, lines: 1 });
    await React.act(async () => mic.speak(1));
    answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
    await voice.settle(200);
    assert.equal(sent.length, during === "recording" ? 0 : 1, "nothing (more) sent");
    if (during === "transcribing") assert.equal(sent[0].signal?.aborted, true, "the request aborted");
    assert.equal(mic.state.stopped, 1, "stopped once");
    assert.deepEqual(said(since), { text: RESIZED, lines: 1 }, "one line");
  });
}

test("a recording that ends before the window crosses: the transcript goes in, and crossing later says nothing", async (t) => {
  wide = true;
  const since = showSetupToast("before").id;
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ text: "the login", providerId: "openai" })), <voice.Composer name="a" initial="draft " />);
  t.after(() => page.unmount());
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  await voice.press(voice.stop());
  await until("the transcript", () => voice.field()?.value === "draft the login");
  await until("the modal gone", () => !modal());
  await React.act(async () => resize(false));
  await voice.settle(100);
  assert.deepEqual(said(since), { text: "before", lines: 0 });
});
