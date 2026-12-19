// Fenced Markdown code blocks: wrapping of unbreakable long tokens (URLs,
// hashes, paths) without widening cards or bubbles, clipboard copy purity
// (no soft line breaks injected), and localized fallback header labels when
// no language info string is present.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, beforeEach } from "node:test";
import { installJsdom } from "./jsdom.js";
import { makeI18n } from "./render.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
type Root = import("react-dom/client").Root;
const { I18nextProvider } = await import("react-i18next");
const { Markdown } = await import("../src/components/markdown.js");
const { BubbleRun } = await import("../src/features/sessions/bubble-run.js");

const enI18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

let root: Root | null = null;
beforeEach(async () => {
  await act(async () => {
    root?.unmount();
  });
  root = null;
  container.innerHTML = "";
});

const UNBREAKABLE_URL =
  "https://artifacts.example.test/builds/2026/12/19/sha256-9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08/tokenizer-linux-x86_64.tar.gz";
const UNBREAKABLE_HASH =
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b8550123456789abcdef0123456789abcdef";
const UNBREAKABLE_PATH =
  "/workspace/services/ingestion/pipelines/tokenizer/benchmarks/fixtures/windows_crlf_boundary_regression_2026_12_19.txt";

test("fenced code blocks wrap unbreakable URLs, hashes, and paths cleanly inside cards and bubbles", async () => {
  const md = `\`\`\`text\n${UNBREAKABLE_URL}\n${UNBREAKABLE_HASH}\n${UNBREAKABLE_PATH}\n\`\`\``;
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={enI18n}>
        <BubbleRun role="assistant" model="Model A" timestamp={null}>
          <Markdown text={md} />
        </BubbleRun>
      </I18nextProvider>,
    );
  });

  const block = container.querySelector<HTMLElement>("[data-code-block]");
  const pre = block?.querySelector<HTMLElement>("pre");
  assert.ok(block && pre, "renders the rounded code block container and <pre>");
  assert.match(block.className, /\bmin-w-0\b/, "container shrinks inside flex/bubble cards");
  assert.match(block.className, /\brounded-md\b/, "code block takes the 6px radius token");
  assert.match(pre.className, /\bwhitespace-pre-wrap\b/, "preserves newlines while wrapping long lines");
  assert.match(pre.className, /\bbreak-words\b/, "wraps long words");
  assert.match(pre.className, /\[overflow-wrap:anywhere\]/, "wraps continuous strings without spaces inside flex cards");
  assert.doesNotMatch(pre.className, /\boverflow-x-auto\b/, "no horizontal scroll clipping on wrapped code blocks");
  assert.equal(pre.textContent, `${UNBREAKABLE_URL}\n${UNBREAKABLE_HASH}\n${UNBREAKABLE_PATH}\n`);
});

test("copying a wrapped long-line code block writes the unbroken raw source without soft newlines", async () => {
  const raw = `${UNBREAKABLE_URL}\n${UNBREAKABLE_HASH}`;
  const md = `\`\`\`bash\n${raw}\n\`\`\``;
  const copied: string[] = [];
  const origClipboard = Object.getOwnPropertyDescriptor(globalThis.navigator, "clipboard");
  Object.defineProperty(globalThis.navigator, "clipboard", {
    configurable: true,
    value: {
      writeText: async (value: string) => {
        copied.push(value);
      },
    },
  });

  try {
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nextProvider i18n={enI18n}>
          <Markdown text={md} />
        </I18nextProvider>,
      );
    });

    const copyBtn = container.querySelector<HTMLButtonElement>("[data-code-copy]");
    assert.ok(copyBtn, "code block renders a copy button");
    assert.match(copyBtn.className, /\brounded-copy\b/, "copy button uses concentric rounded-copy token");
    assert.match(copyBtn.className, /\bbg-transparent\b/, "copy button has transparent background at rest");
    assert.match(copyBtn.className, /\bhover:bg-hover\b/, "copy button tints only on hover");

    await act(async () => {
      copyBtn.click();
      await Promise.resolve();
    });

    assert.deepEqual(copied, [raw], "copied text matches the exact raw lines with zero inserted soft breaks");
    assert.equal(copied[0]!.split("\n").length, 2, "no extra line breaks introduced");
  } finally {
    if (origClipboard) Object.defineProperty(globalThis.navigator, "clipboard", origClipboard);
    else delete (globalThis.navigator as { clipboard?: unknown }).clipboard;
  }
});

test("fenced code blocks without a language show a localized fallback header label in every shipped language", async () => {
  const md = "```\nplain output line 1\nplain output line 2\n```";
  const cases = [
    ["en", {}, "code"],
    ["zh-CN", zhCN, "代码"],
    ["zh-TW", zhTW, "程式碼"],
    ["ja", ja, "コード"],
  ] as const;

  for (const [lng, table, expected] of cases) {
    const i18n = makeI18n({ lng, resources: { [lng]: { translation: table } } });
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nextProvider i18n={i18n}>
          <Markdown text={md} />
        </I18nextProvider>,
      );
    });

    const header = container.querySelector<HTMLElement>("[data-code-block] > div");
    const label = header?.querySelector<HTMLElement>("span");
    assert.ok(header && label, `${lng}: header and label are rendered`);
    assert.equal(label.textContent, expected, `${lng}: fallback label is localized`);
    assert.ok(header.querySelector("[data-code-copy]"), `${lng}: copy button remains present`);

    await act(async () => {
      root?.unmount();
    });
    root = null;
  }
});
