// The app's own yes/no question and one-line prompt (`components/confirm-dialog.tsx`),
// which stand where `window.confirm` and `window.prompt` were: the macOS
// app's WKWebView implements neither and cancels both without showing a
// thing. Driven the way a person does: Enter, Esc, a double press, an input
// method's Enter.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true });
const { act } = await import("react");
const { ConfirmHost, requestConfirm, requestPrompt } = await import("../src/components/confirm-dialog.js");
const { COMPOSITION_END_GRACE_MS } = await import("../src/lib/ime.js");

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]');
const buttons = () => [...(dialog()?.querySelectorAll<HTMLButtonElement>("button") ?? [])];
const button = (text: string) => buttons().find((b) => b.textContent === text) ?? null;
function key(target: Element, name: string, init: { keyCode?: number; repeat?: boolean } = {}): KeyboardEvent {
  const event = new window.KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true, repeat: init.repeat ?? false });
  if (init.keyCode !== undefined) Object.defineProperty(event, "keyCode", { value: init.keyCode });
  target.dispatchEvent(event);
  return event;
}
const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
function type(field: HTMLInputElement, value: string) {
  setValue.call(field, value);
  field.dispatchEvent(new window.Event("input", { bubbles: true }));
}

async function host(t: test.TestContext) {
  // Inside `act`, so the host is listening before the first question: with
  // none, the browser's own dialog is asked.
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<ConfirmHost />, { withRouter: false });
  });
  t.after(() => page.unmount());
}

/** Ask, and let the dialog draw and take the focus. */
async function asked<T>(question: () => Promise<T>): Promise<{ answer: Promise<T>; settled: () => boolean }> {
  let done = false;
  let answer!: Promise<T>;
  await act(async () => {
    answer = question();
    void answer.then(() => (done = true));
  });
  await until("the dialog drawn", () => dialog() !== null);
  await settle();
  return { answer, settled: () => done };
}

test("a question is the app's dialog: its message, cancel and confirm, the focus on confirm; Enter there is yes", async (t) => {
  await host(t);
  const { answer } = await asked(() => requestConfirm("Archive all 3 sessions?", { title: "archive all (3)", confirmLabel: "archive", danger: true }));
  assert.ok(dialog(), "drawn in the page");
  assert.match(dialog()!.textContent ?? "", /archive all \(3\)/);
  assert.match(dialog()!.textContent ?? "", /Archive all 3 sessions\?/);
  const yes = button("archive")!;
  assert.ok(yes, "the confirm button says what it does");
  assert.equal(yes.getAttribute("data-variant"), "danger", "a destructive action is drawn as one");
  assert.ok(document.activeElement === yes, "focus starts on confirm, so Enter answers");
  await act(async () => {
    // A button's Enter activates it: the browser's default action, a click.
    if (!key(yes, "Enter").defaultPrevented) click(yes);
  });
  assert.equal(await answer, true);
  await settle();
  assert.equal(dialog(), null, "and it goes");
});

test("Esc, the ×, or cancel is no", async (t) => {
  await host(t);
  for (const how of ["escape", "close", "cancel"] as const) {
    const { answer } = await asked(() => requestConfirm("Stop it?"));
    await act(async () => {
      if (how === "escape") key(document.activeElement ?? document.body, "Escape");
      else if (how === "close") click(dialog()!.querySelector('[aria-label="cancel"]')!);
      else click(button("cancel")!);
    });
    assert.equal(await answer, false, how);
    await settle();
  }
});

test("a double press answers its own question once, never the next one waiting behind it", async (t) => {
  await host(t);
  let first!: Promise<boolean>;
  let second!: Promise<boolean>;
  let secondAnswered = false;
  await act(async () => {
    first = requestConfirm("first?");
    second = requestConfirm("second?");
    void second.then(() => (secondAnswered = true));
  });
  await settle();
  assert.match(dialog()!.textContent ?? "", /first\?/);
  const yes = button("confirm")!;
  await act(async () => {
    click(yes);
    click(yes);
  });
  assert.equal(await first, true);
  await settle();
  assert.equal(secondAnswered, false, "the second question is still asked");
  assert.match(dialog()?.textContent ?? "", /second\?/, "and on screen now");
  // A held Enter on the next one's button is one press too.
  const next = button("confirm")!;
  const repeat = key(next, "Enter", { repeat: true });
  assert.ok(repeat.defaultPrevented, "a key repeat is not a press");
  await act(async () => void click(button("cancel")!));
  assert.equal(await second, false);
});

test("a prompt: the field starts with the value and the focus, Enter gives the trimmed text, an empty one cannot be confirmed", async (t) => {
  await host(t);
  const { answer, settled } = await asked(() => requestPrompt("terminal name:", { value: "build", title: "rename terminal", confirmLabel: "rename" }));
  const field = dialog()!.querySelector<HTMLInputElement>("input")!;
  assert.ok(field, "a field");
  assert.equal(field.value, "build");
  assert.ok(document.activeElement === field, "focused");
  assert.match(dialog()!.querySelector(`label[for="${field.id}"]`)?.textContent ?? "", /terminal name:/, "and named by the question");

  await act(async () => void type(field, "   "));
  assert.equal(button("rename")!.disabled, true, "nothing to rename to");
  await act(async () => {
    const enter = key(field, "Enter");
    if (!enter.defaultPrevented) field.form?.requestSubmit();
  });
  await settle();
  assert.equal(settled(), false, "Enter on an empty field does nothing");

  await act(async () => void type(field, "  deploy logs  "));
  await act(async () => {
    const enter = key(field, "Enter");
    if (!enter.defaultPrevented) field.form?.requestSubmit();
  });
  assert.equal(await answer, "deploy logs");
});

test("a prompt's Enter that confirms an input method's candidate is not the answer; Esc is null", async (t) => {
  await host(t);
  const { answer, settled } = await asked(() => requestPrompt("terminal name:", { value: "" }));
  const field = dialog()!.querySelector<HTMLInputElement>("input")!;
  await act(async () => void type(field, "日志"));
  const submit = (event: KeyboardEvent) => {
    if (!event.defaultPrevented) field.form?.requestSubmit();
  };
  await act(async () => void submit(key(field, "Enter", { keyCode: 229 })));
  await act(async () => {
    field.dispatchEvent(new window.CompositionEvent("compositionend", { bubbles: true, data: "日志" }));
    submit(key(field, "Enter"));
  });
  await act(async () => void key(field, "Escape", { keyCode: 229 }));
  await settle();
  assert.equal(settled(), false, "the input method's keys neither answer nor cancel");
  assert.ok(dialog(), "still asking");
  await settle(COMPOSITION_END_GRACE_MS + 20);
  await act(async () => void key(field, "Escape"));
  assert.equal(await answer, null);
});

test("with no dialog host on the page, the browser's own is asked", async () => {
  const confirm = window.confirm;
  const prompt = window.prompt;
  window.confirm = () => true;
  window.prompt = () => "  from the browser ";
  try {
    assert.equal(await requestConfirm("yes?"), true);
    assert.equal(await requestPrompt("name:"), "from the browser");
  } finally {
    window.confirm = confirm;
    window.prompt = prompt;
  }
});
