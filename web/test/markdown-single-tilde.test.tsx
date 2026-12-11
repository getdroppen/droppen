// A lone `~` is a range or "about", not a strikethrough.
//
// The bug: remark-gfm strikes the text between two single tildes by default,
// so a paragraph with two ranges in it (`20 hours~7 days … 12~15 days`) was
// drawn with everything between the two tildes struck through. What is
// pinned here, for every Markdown view (an agent's reply, a typed message
// with its line breaks, a streaming reply, the update page's notes, and the
// shared GFM config they all use): single tildes stay as typed and nothing is
// struck; `~~double~~` still strikes; mixed in one paragraph, only the double
// pair strikes; and tables, task lists and autolinks still render.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown from "react-markdown";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { I18nextProvider } from "react-i18next";
import type { UpdateStatus } from "../src/app/desktop-update.js";
import { Markdown } from "../src/components/markdown.js";
import { gfm } from "../src/components/markdown-gfm.js";
import { UpdatesPage } from "../src/features/updates/updates-view.js";
import { makeI18n } from "./render.js";

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

function draw(node: React.ReactNode): string {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <QueryClientProvider client={client}>{node}</QueryClientProvider>
    </I18nextProvider>,
  );
  client.clear();
  return html;
}

/**
 * The notes part of the update page with `text` as the notes of the version it
 * offers, in the notes' language; the page's own facts table stays out.
 */
function updateNotes(text: string): string {
  const chinese = /\p{Script=Han}/u.test(text);
  const status: UpdateStatus = {
    current: "0.2.130",
    state: "ready",
    release: { version: "0.2.131", notes: "https://github.com/getdroppen/droppen/releases/tag/v0.2.131" },
    percent: null,
    place: "updatable",
    lastChecked: new Date().toISOString(),
    problem: null,
    notes: { version: "0.2.131", english: chinese ? "" : text, chinese: chinese ? text : "" },
  };
  const html = draw(
    <UpdatesPage
      status={status}
      dismissed={null}
      onDismiss={() => undefined}
      onRestart={() => undefined}
      onCheck={() => undefined}
      language={chinese ? "zh-CN" : "en"}
    />,
  );
  const start = html.indexOf('data-testid="updates-notes-body"');
  const end = html.indexOf('data-testid="updates-facts"');
  assert.ok(start >= 0 && end > start, html);
  return html.slice(start, end);
}

const VIEWS: { name: string; render: (text: string) => string }[] = [
  { name: "an agent's reply", render: (text) => draw(<Markdown text={text} />) },
  { name: "a typed message (line breaks)", render: (text) => draw(<Markdown text={text} lineBreaks />) },
  { name: "a streaming reply", render: (text) => draw(<Markdown text={text} streaming />) },
  { name: "the update page's notes", render: updateNotes },
  { name: "the shared GFM config", render: (text) => draw(<ReactMarkdown remarkPlugins={[gfm]}>{text}</ReactMarkdown>) },
];

const struck = (html: string): string[] => [...html.matchAll(/<del>(.*?)<\/del>/g)].map((m) => m[1]);

/** Paragraphs with two or more single tildes, and the text each must keep as typed. */
const RANGES: { text: string; kept: string[] }[] = [
  {
    text: "Retention window: 20 hours~7 days, cleanup every 12~15 days.",
    kept: ["20 hours~7 days, cleanup every 12~15 days."],
  },
  {
    text: "Latency went from ~100ms to ~200ms, then settled at 150~180ms.",
    kept: ["from ~100ms to ~200ms, then settled at 150~180ms."],
  },
  {
    text: "保留 20 小时~7 天……每 12~15 天清理一次。",
    kept: ["保留 20 小时~7 天……每 12~15 天清理一次。"],
  },
];

for (const view of VIEWS) {
  test(`${view.name}: single tildes stay as typed, nothing is struck`, () => {
    for (const { text, kept } of RANGES) {
      const html = view.render(text);
      assert.deepEqual(struck(html), [], `${text}\n${html}`);
      assert.equal((html.match(/<del\b/g) ?? []).length, 0, html);
      for (const piece of kept) assert.ok(html.includes(piece), `${piece}\n${html}`);
    }
  });

  test(`${view.name}: a double-tilde pair still strikes`, () => {
    const html = view.render("This option was ~~removed~~ in the new release.");
    assert.deepEqual(struck(html), ["removed"], html);
    assert.ok(html.includes("This option was <del>removed</del> in the new release."), html);
  });

  test(`${view.name}: single and double tildes in one paragraph strike only the double pair`, () => {
    const html = view.render("Timings: 20~30ms, ~~legacy~~, 12~15 days.");
    assert.deepEqual(struck(html), ["legacy"], html);
    assert.ok(html.includes("Timings: 20~30ms, <del>legacy</del>, 12~15 days."), html);
  });

  test(`${view.name}: tables, task lists and autolinks still render`, () => {
    const html = view.render(
      [
        "| Window | Range |",
        "| --- | --- |",
        "| short | 1~3 days |",
        "| long | 7~14 days |",
        "",
        "- [x] ship the fix",
        "- [ ] write the notes",
        "",
        "See https://github.com/getdroppen/droppen/releases for more.",
      ].join("\n"),
    );
    assert.match(html, /<table[\s>]/);
    assert.equal((html.match(/<th[\s>]/g) ?? []).length, 2, html);
    assert.equal((html.match(/<td[\s>]/g) ?? []).length, 4, html);
    assert.ok(html.includes("1~3 days") && html.includes("7~14 days"), html);
    assert.equal((html.match(/<input[^>]*type="checkbox"/g) ?? []).length, 2, html);
    assert.equal((html.match(/<input[^>]*checked=""/g) ?? []).length, 1, html);
    assert.match(html, /<a [^>]*href="https:\/\/github\.com\/getdroppen\/droppen\/releases"/);
    assert.equal((html.match(/<del\b/g) ?? []).length, 0, html);
  });
}
