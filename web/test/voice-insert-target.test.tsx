// A transcript goes only into the composer it was recorded in. The browser's
// own edit (`execCommand("insertText")`, kept for undo) lands wherever the
// focus is, so it is used only when the focus is in that composer's field,
// elsewhere in that composer, or nowhere; otherwise the composer's own text
// is updated and the focus is left where the reader put it. Two real
// composers side by side; `execCommand` is the browser's behaviour, stubbed:
// it edits the focused field. The microphone and the device are fakes.
// Elements are compared as booleans: a failing `assert.equal` on two jsdom
// elements walks the whole DOM to print them.
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { React } = voice;

/** Fields laid out on the page (jsdom lays nothing out): every field but the ones marked hidden. */
const hidden = new Set<Element>();
Object.defineProperty(HTMLTextAreaElement.prototype, "getClientRects", {
  configurable: true,
  value(this: HTMLTextAreaElement) {
    return hidden.has(this) ? [] : [this.getBoundingClientRect()];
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

let disableA: (disabled: boolean) => void = () => undefined;

function Two() {
  const [disabled, setDisabled] = React.useState(false);
  disableA = setDisabled;
  return (
    <>
      <voice.Composer name="a" initial="draft a" disabled={disabled} />
      <voice.Composer name="b" initial="new draft" />
    </>
  );
}

/** Record in composer a, and hold its transcription until the test answers. */
async function recordInA() {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <Two />);
  // The cursor at the end of composer a's text, where a reader would have left it.
  voice.field("a")!.setSelectionRange(7, 7);
  await voice.record(mic, 1, "a");
  await until("transcribing", () => voice.voiceState("a") === "transcribing");
  edits = 0;
  return { page, answer };
}

/** The reader goes to composer b and selects all of it. */
async function selectAllOfB() {
  const b = voice.field("b")!;
  await React.act(async () => {
    b.focus();
    b.setSelectionRange(0, b.value.length);
  });
  assert.ok(document.activeElement === b, "composer b has the focus");
}

const answered = (text: string) => Response.json({ text, providerId: "openai" });

test("its field disabled meanwhile, the focus and a selection in another composer: that composer is untouched", async (t) => {
  const { page, answer } = await recordInA();
  t.after(() => page.unmount());
  await React.act(async () => disableA(true));
  await selectAllOfB();
  answer.resolve(answered("the login"));
  await until("composer a's transcript", () => voice.field("a")?.value === "draft a the login");
  await voice.settle(50);
  assert.equal(voice.field("b")?.value, "new draft", "the other composer's text, selection and all, is kept");
  assert.ok(document.activeElement === voice.field("b"), "and so is its focus");
  assert.equal(edits, 0, "the browser's edit was not used: it would have landed in b");
});

test("its field on screen, the focus in another composer: its own text gets the transcript and the focus is not taken", async (t) => {
  const { page, answer } = await recordInA();
  t.after(() => page.unmount());
  await selectAllOfB();
  answer.resolve(answered("the login"));
  await until("composer a's transcript", () => voice.field("a")?.value === "draft a the login");
  await voice.settle(50);
  assert.ok(document.activeElement === voice.field("b"), "the focus stays where the reader put it");
  assert.equal(voice.field("b")?.value, "new draft");
});

test("its field hidden (its screen switched away from): the other composer is untouched", async (t) => {
  const { page, answer } = await recordInA();
  t.after(() => page.unmount());
  hidden.add(voice.field("a")!);
  t.after(() => hidden.clear());
  await selectAllOfB();
  answer.resolve(answered("the login"));
  await voice.settle(100);
  assert.equal(voice.field("b")?.value, "new draft");
  assert.ok(document.activeElement === voice.field("b"), "the focus is in composer b");
  assert.equal(edits, 0);
});

test("the focus nowhere else: typed in as the browser's own edit, into its own field", async (t) => {
  const { page, answer } = await recordInA();
  t.after(() => page.unmount());
  await React.act(async () => (document.activeElement as HTMLElement | null)?.blur());
  answer.resolve(answered("the login"));
  await until("composer a's transcript", () => voice.field("a")?.value === "draft a the login");
  assert.equal(edits, 1, "the browser's own edit, so that undo takes it out");
  assert.ok(document.activeElement === voice.field("a"), "the focus is in composer a");
  assert.equal(voice.field("b")?.value, "new draft");
});
