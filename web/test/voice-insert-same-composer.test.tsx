// A transcript never takes the focus from another field in its own composer:
// the instant chat's model id sits in the same composer as the message. With
// the focus there, the message gets the transcript as the composer's own text
// and the model id keeps the focus; the browser's own edit (kept for undo)
// still goes in when the focus is on the composer's recording modal (its ×,
// after stop). One real composer with a model id field in its chips; `execCommand`
// is the browser's behaviour, stubbed: it edits the focused field. The
// microphone and the device are fakes. Elements are compared as booleans: a
// failing `assert.equal` on two jsdom elements walks the whole DOM to print
// them.
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootVoiceTest, deferred, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { React, ComposerBox } = voice;
const { useComposerAttachments } = await import("../src/features/sessions/composer-box.js");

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
    if (command !== "insertText" || !(focused instanceof HTMLTextAreaElement || focused instanceof HTMLInputElement)) return false;
    edits++;
    focused.setRangeText(text, focused.selectionStart ?? 0, focused.selectionEnd ?? 0, "end");
    focused.dispatchEvent(new InputEvent("input", { bubbles: true }));
    return true;
  },
});

/** The instant chat's composer: the message, and a model id in the chips. */
function ChatComposer() {
  const attachments = useComposerAttachments();
  const [text, setText] = React.useState("draft");
  const [model, setModel] = React.useState("openai/gpt-5.5");
  return (
    <div data-test-composer="a">
      <ComposerBox
        attachments={attachments}
        text={text}
        onText={setText}
        placeholder="message"
        onSubmit={() => undefined}
        send={{ disabled: false, label: "send", busy: false }}
        chips={<input data-test-model="" aria-label="model" value={model} onChange={(e) => setModel(e.target.value)} />}
      />
    </div>
  );
}

const modelField = () => voice.first((n) => n.hasAttribute?.("data-test-model")) as HTMLInputElement | undefined;
const answered = (text: string) => Response.json({ text, providerId: "openai" });

/** Record, and hold the transcription until the test answers. */
async function transcribing() {
  const sent: Sent[] = [];
  const answer = deferred<Response>();
  const mic = voice.microphone();
  const page = await voice.mount(voice.device(sent, () => answer.promise), <ChatComposer />);
  voice.field()!.setSelectionRange(5, 5);
  await voice.record(mic, 1);
  await until("transcribing", () => voice.voiceState() === "transcribing");
  edits = 0;
  return { page, answer };
}

test("the focus on the model id in the same composer: the message gets the transcript, the model id keeps the focus", async (t) => {
  const { page, answer } = await transcribing();
  t.after(() => page.unmount());
  const model = modelField()!;
  await React.act(async () => {
    model.focus();
    model.setSelectionRange(0, model.value.length);
  });
  assert.ok(document.activeElement === model, "the model id has the focus");

  answer.resolve(answered("the login"));
  await until("the transcript in the message", () => voice.field()?.value === "draft the login");
  await voice.settle(50);
  assert.ok(document.activeElement === model, "the focus stays on the model id");
  assert.equal(model.value, "openai/gpt-5.5", "and the model id is as it was");
  assert.equal(edits, 0, "the browser's edit was not used: it would have moved the focus");
});

test("the focus on the recording modal's ×: the transcript goes in as the browser's own edit, into the message", async (t) => {
  const { page, answer } = await transcribing();
  t.after(() => page.unmount());
  const cancel = voice.first((n) => n.hasAttribute?.("data-voice-cancel")) as HTMLElement | undefined;
  assert.ok(cancel, "× is on the page");
  await React.act(async () => cancel.focus());

  answer.resolve(answered("the login"));
  await until("the transcript in the message", () => voice.field()?.value === "draft the login");
  assert.equal(edits, 1, "the browser's own edit, so that undo takes it out");
  assert.ok(document.activeElement === voice.field(), "the focus is in the message");
});
