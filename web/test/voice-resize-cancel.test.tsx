// The window crossing the phone breakpoint (768px) while voice input is under
// way: the layout is built anew there, so the recording or the transcription
// is thrown away — the microphone stopped once and nothing sent, or the
// request aborted and its answer never typed in — the draft left as it was,
// and one line says why, kept outside the composer and shown at the top of
// the box of the composer the reader is in. Whether the composer stays (here,
// with no layout around it), goes with the layout in the same change
// (`Layout`, which hears the change first, as the app's does) or is built
// anew. Across the real layout, in the preview:
// `e2e/preview-tests/voice-resize-cancel.spec.ts` and `voice-resize-notice.spec.ts`.
// It is read out from one region in the page, outside every composer, made
// empty before any crossing: a crossing only changes its words.
// The microphone, the device and the window's width are fakes.
import * as React from "react";
import { flushSync } from "react-dom";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { RESIZED, RESIZED_MS, announcer, dismissResizeCancel, noteResizeCancel, resizeCancelCount, resizeCancelNow } = await import(
  "../src/features/voice-input/cancel-notice.js"
);
const { PaneSeatContext } = await import("../src/app/pane-seat.js");
const { PaneVisibilityProvider } = await import("../src/lib/pane-visibility.js");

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
/** How many lines have been noted since `since`, and whether one is to be shown. */
const said = (since: number) => ({ lines: resizeCancelCount() - since, shown: resizeCancelNow() !== null });
/** The line in composer `name`, if it shows it. */
const line = (name = "a") => document.querySelector(`[data-test-composer="${name}"] [data-voice-cancelled]`);
/** None left over from a test before. */
const fresh = () => {
  dismissResizeCancel();
  return resizeCancelCount();
};

for (const from of [true, false]) {
  const way = from ? "narrowed" : "widened";

  test(`recording, the window ${way} past the breakpoint: the microphone stopped once, nothing sent, the draft as it was, one line`, async (t) => {
    wide = from;
    const since = fresh();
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
    assert.deepEqual(said(since), { lines: 1, shown: true });
    await until("the line", () => line()?.textContent === RESIZED);
    assert.ok(line()!.compareDocumentPosition(voice.field()!) & Node.DOCUMENT_POSITION_FOLLOWING, "above the field");
    assert.equal(announcer()?.textContent, RESIZED, "read out by the page's region");
    assert.ok(!line()!.closest("[role=status], [role=alert], [aria-live]"), "the line itself no live region: not read twice");

    // What the microphone would still hear goes nowhere.
    await React.act(async () => mic.speak(1));
    await voice.settle(200);
    assert.equal(mic.state.stopped, 1, "stopped once");
    assert.equal(sent.length, 0, "nothing sent");
    assert.equal(voice.field()?.value, "draft");
    assert.deepEqual(said(since), { lines: 1, shown: true }, "one line");
  });

  test(`transcribing, the window ${way} past the breakpoint: the request aborted, its answer never typed in, one line`, async (t) => {
    wide = from;
    const since = fresh();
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
    assert.deepEqual(said(since), { lines: 1, shown: true });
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
    const since = fresh();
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
    assert.deepEqual(said(since), { lines: 1, shown: true });
    await React.act(async () => mic.speak(1));
    answer.resolve(Response.json({ text: "the login", providerId: "openai" }));
    await voice.settle(200);
    assert.equal(sent.length, during === "recording" ? 0 : 1, "nothing (more) sent");
    if (during === "transcribing") assert.equal(sent[0].signal?.aborted, true, "the request aborted");
    assert.equal(mic.state.stopped, 1, "stopped once");
    assert.deepEqual(said(since), { lines: 1, shown: true }, "one line");
  });
}

test("a recording that ends before the window crosses: the transcript goes in, and crossing later says nothing", async (t) => {
  wide = true;
  const since = fresh();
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
  assert.deepEqual(said(since), { lines: 0, shown: false });
  assert.ok(!line());
});

test("the line goes on its ×, and as a new recording starts", async (t) => {
  wide = true;
  fresh();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ text: "the login", providerId: "openai" })), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  for (const how of ["×", "a new recording"] as const) {
    await voice.press(voice.button());
    await until("recording", () => voice.voiceState() === "recording");
    await React.act(async () => mic.speak(1));
    await React.act(async () => resize(!wide));
    await until("the line", () => line()?.textContent === RESIZED);
    if (how === "×") await voice.press(line()!.querySelector("button") as HTMLElement);
    else {
      await voice.press(voice.button());
      await until("recording", () => voice.voiceState() === "recording");
    }
    // At once, not by its own clock.
    await voice.settle(30);
    assert.ok(!line(), how);
    assert.equal(resizeCancelNow(), null, how);
  }
  await React.act(async () => mic.speak(1));
  await voice.press(voice.stop());
  await until("the transcript", () => voice.field()?.value === "draft the login");
});

/** A layout that, as the window crosses, builds the composer anew in the same change. */
function Rebuilt() {
  const [round, setRound] = React.useState(0);
  React.useEffect(() => {
    const query = window.matchMedia(WIDE);
    const rebuild = () => flushSync(() => setRound((was) => was + 1));
    query.addEventListener("change", rebuild);
    return () => query.removeEventListener("change", rebuild);
  }, []);
  return <voice.Composer key={round} name="a" initial="draft" />;
}

test("a composer built anew with the layout shows the line the one recorded in left", async (t) => {
  wide = true;
  const since = fresh();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ text: "the login", providerId: "openai" })), <Rebuilt />);
  t.after(() => page.unmount());
  const before = voice.field();
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  await React.act(async () => resize(false));
  assert.ok(voice.field() && voice.field() !== before, "built anew");
  await until("the line, in the new composer", () => line()?.textContent === RESIZED);
  assert.equal(mic.state.stopped, 1);
  assert.deepEqual(said(since), { lines: 1, shown: true });
});

test("only the composer the reader is in shows it, not one in a pane that is not the current one", async (t) => {
  wide = true;
  fresh();
  const mic = voice.microphone();
  const elsewhere = { attentive: false, reportAtBottom: () => undefined };
  const page = await voice.mount(
    voice.device([], () => Response.json({ text: "the login", providerId: "openai" })),
    <>
      <PaneSeatContext.Provider value={elsewhere}>
        <voice.Composer name="b" initial="other" />
      </PaneSeatContext.Provider>
      <voice.Composer name="a" initial="draft" />
    </>,
  );
  t.after(() => page.unmount());
  await voice.press(voice.button("a"));
  await until("recording", () => voice.voiceState("a") === "recording");
  await React.act(async () => mic.speak(1));
  await React.act(async () => resize(false));
  await until("the line", () => line("a")?.textContent === RESIZED);
  await voice.settle(50);
  assert.ok(!line("b"));
});

test("a line older than its few seconds is not shown by a composer built later", async (t) => {
  fresh();
  const now = Date.now;
  noteResizeCancel();
  Date.now = () => now() + RESIZED_MS + 1;
  t.after(() => void (Date.now = now));
  voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ text: "x", providerId: "openai" })), <voice.Composer name="a" initial="draft" />);
  t.after(() => page.unmount());
  await until("let go", () => resizeCancelNow() === null);
  assert.ok(!line());
});

test("the reader in a pane with no composer: the first composer on screen shows it, and only that one", async (t) => {
  wide = true;
  fresh();
  voice.microphone();
  const elsewhere = { attentive: false, reportAtBottom: () => undefined };
  const page = await voice.mount(
    voice.device([], () => Response.json({ text: "the login", providerId: "openai" })),
    <PaneSeatContext.Provider value={elsewhere}>
      <voice.Composer name="a" initial="draft" />
      <voice.Composer name="b" initial="other" />
    </PaneSeatContext.Provider>,
  );
  t.after(() => page.unmount());
  // Recording there needs its pane current; the line is what is checked here.
  await React.act(async () => noteResizeCancel());
  await until("the line", () => line("a")?.textContent === RESIZED);
  await voice.settle(50);
  assert.ok(!line("b"));
  assert.equal(document.querySelectorAll("[data-voice-cancelled]").length, 1);
});

test("a composer off screen (a keep-alive view switched away from) never shows it", async (t) => {
  fresh();
  voice.microphone();
  const page = await voice.mount(
    voice.device([], () => Response.json({ text: "x", providerId: "openai" })),
    <>
      <PaneVisibilityProvider visible={false}>
        <voice.Composer name="b" initial="other" />
      </PaneVisibilityProvider>
      <voice.Composer name="a" initial="draft" />
    </>,
  );
  t.after(() => page.unmount());
  await React.act(async () => noteResizeCancel());
  await until("the line", () => line("a")?.textContent === RESIZED);
  assert.ok(!line("b"));
});

test("read out from one region in the page, there before the crossing and kept across the composer built anew, its words put in once", async (t) => {
  wide = true;
  fresh();
  // None left in the page by a test before: this composer's own.
  document.querySelector("[data-voice-cancelled-announce]")?.remove();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ text: "the login", providerId: "openai" })), <Rebuilt />);
  t.after(() => page.unmount());
  const region = document.querySelector("[data-voice-cancelled-announce]");
  assert.ok(region, "in the page with the first composer");
  assert.equal(region.getAttribute("role"), "status");
  assert.equal(region.getAttribute("aria-live"), "polite");
  assert.equal(region.textContent, "", "empty until there is something to say");
  // Each time words are put in, as they were put in.
  const put: string[] = [];
  const watch = new MutationObserver((records) => {
    for (const record of records) {
      if (record.type === "characterData") put.push(record.target.textContent ?? "");
      for (const node of record.addedNodes) put.push(node.textContent ?? "");
    }
  });
  watch.observe(region, { childList: true, characterData: true, subtree: true });
  t.after(() => watch.disconnect());

  const before = voice.field();
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  await React.act(async () => mic.speak(1));
  await React.act(async () => resize(false));
  assert.ok(voice.field() && voice.field() !== before, "built anew");
  await until("the line", () => line()?.textContent === RESIZED);
  await voice.settle(30);
  assert.ok(document.querySelector("[data-voice-cancelled-announce]") === region && region.isConnected, "the same region");
  assert.ok(!region.closest("[data-test-composer]"), "outside every composer");
  assert.deepEqual(put, [RESIZED], "its words put in once");

  await voice.press(line()!.querySelector("button") as HTMLElement);
  assert.equal(region.textContent, "", "emptied as the line goes");
});

let moveTo: (pane: "a" | "b" | "c") => void = () => undefined;
/** Panes A and B with a composer each, and C with none; the reader in `at`. */
function ThreePanes() {
  const [at, setAt] = React.useState<"a" | "b" | "c">("a");
  moveTo = setAt;
  const seat = (pane: string) => ({ attentive: at === pane, reportAtBottom: () => undefined });
  return (
    <>
      <PaneSeatContext.Provider value={seat("a")}>
        <voice.Composer name="a" initial="draft" />
      </PaneSeatContext.Provider>
      <PaneSeatContext.Provider value={seat("b")}>
        <voice.Composer name="b" initial="other" />
      </PaneSeatContext.Provider>
    </>
  );
}

test("the reader moving from pane A to pane C with no composer: the line stays in A, not B; to B, it goes with the reader", async (t) => {
  fresh();
  voice.microphone();
  const page = await voice.mount(voice.device([], () => Response.json({ text: "x", providerId: "openai" })), <ThreePanes />);
  t.after(() => page.unmount());
  await React.act(async () => noteResizeCancel());
  await until("the line in A", () => line("a")?.textContent === RESIZED);
  // C has no composer: the first on screen, A, whichever pane the reader was in before.
  for (const [pane, shows] of [["c", "a"], ["a", "a"], ["c", "a"], ["b", "b"], ["c", "a"]] as const) {
    await React.act(async () => moveTo(pane));
    await voice.settle(30);
    const other = shows === "a" ? "b" : "a";
    assert.ok(line(shows) && !line(other), `the reader in ${pane}: in ${shows.toUpperCase()} only`);
  }
});
