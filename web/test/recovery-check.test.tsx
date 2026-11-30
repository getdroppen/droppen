// The recovery words' check (`features/cloud/recovery.tsx`): a few words
// typed back before the page goes on. A word is judged once it is left — on
// blur, or Enter pressed while something is still wrong — never under a word
// still being typed, which would say "does not match" from the first letter.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { domTree, installLiveDom, propsOf, until } from "./live-dom.js";

const container = installLiveDom({ act: true });
const { all, first } = domTree(container);

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});

const { createRoot } = await import("react-dom/client");
const { RecoveryWords } = await import("../src/features/cloud/recovery.js");

const WORDS = ["abandon", "ability", "able", "about", "above", "absent", "absorb", "abstract", "absurd", "abuse", "access", "accident"];

const inputs = () => all().filter((n) => n.nodeName === "INPUT") as HTMLInputElement[];
/** The position (0-based) each input asks for, read off its label. */
const asked = () =>
  inputs().map((input) => Number(/word (\d+)/.exec(input.closest("label")?.textContent ?? "")?.[1]) - 1);
const mismatches = () => all().filter((n) => n.getAttribute("data-signal") === "failed").map((n) => n.textContent);
const act = (fn: () => void) => React.act(async () => {
  fn();
  await new Promise((resolve) => setTimeout(resolve, 10));
});
const type = (i: number, value: string) => act(() => propsOf(inputs()[i]).onChange!({ target: { value } }));
const leave = (i: number) => act(() => propsOf(inputs()[i]).onBlur!({}));

test("a mismatch is said once the word is left, not while it is typed, and goes as soon as it is retyped", async (t) => {
  const page = createRoot(container as never);
  t.after(() => page.unmount());
  let done = 0;
  await act(() => page.render(<RecoveryWords words={WORDS} onDone={() => void (done += 1)} />));
  await act(() => (first((n) => n.textContent === "I have written them down") as HTMLElement).click());
  await until("the check", () => inputs().length > 0);
  const positions = asked();
  assert.ok(positions.every((p) => p >= 0 && p < WORDS.length), "every input names the word it asks for");

  // Half a word is not a wrong word.
  await type(0, WORDS[positions[0]!]!.slice(0, 2));
  assert.deepEqual(mismatches(), [], "nothing said while the word is still being typed");
  await type(0, "zzz");
  assert.deepEqual(mismatches(), [], "nor for a wrong one until it is left");
  assert.equal(inputs()[0]!.getAttribute("aria-invalid"), "false");

  await leave(0);
  assert.deepEqual(mismatches(), [`does not match word ${positions[0]! + 1}`], "said once the field is left");
  assert.equal(inputs()[0]!.getAttribute("aria-invalid"), "true");

  await type(0, "zz");
  assert.deepEqual(mismatches(), [], "typing again is a new attempt");
  await type(0, WORDS[positions[0]!]!);
  await leave(0);
  assert.deepEqual(mismatches(), [], "the right word, left, is quiet");

  // Enter with a wrong answer submits nothing, so it says which one.
  await type(1, "nope");
  assert.deepEqual(mismatches(), []);
  const form = first((n) => n.nodeName === "FORM");
  await act(() => propsOf(form).onKeyDown!({ key: "Enter", keyCode: 13, nativeEvent: { isComposing: false } }));
  assert.deepEqual(mismatches(), [`does not match word ${positions[1]! + 1}`]);
  assert.equal(done, 0, "and the check is not passed");
});
