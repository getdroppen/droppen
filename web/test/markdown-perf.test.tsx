// Regression tests for linear-time math scanning on unfenced command logs
// and throttled / incremental streaming Markdown parsing on long GFM tables.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { installLiveDom } from "./live-dom.js";

const container = installLiveDom({ act: true });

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
const { I18nextProvider } = await import("react-i18next");
const { installMath, LARGE_STREAM_TAIL_THROTTLE_MS, Markdown, MathRendering } = await import("../src/components/markdown.js");
const { createMarkdownBlockSplitter, splitMarkdownBlocks } = await import("../src/components/markdown-blocks.js");
const mathKit = await import("../src/components/markdown-math.js");
installMath(mathKit);

const { prepareMath } = mathKit;

function makeCommandLog(lines: number): string {
  return Array.from({ length: lines }, (_, i) => `$ echo step-${i}`).join("\n");
}

function countNewlineIndexOfScans(fn: () => string): { out: string; newlineScans: number } {
  const orig = String.prototype.indexOf;
  let newlineScans = 0;
  String.prototype.indexOf = function (searchString: string, position?: number) {
    if (searchString === "\n") newlineScans++;
    return orig.call(this, searchString, position);
  };
  try {
    const out = fn();
    return { out, newlineScans };
  } finally {
    String.prototype.indexOf = orig;
  }
}

test("prepareMath scans unfenced '$ ' command logs in linear time with identical output", () => {
  const n = 200;
  const log = makeCommandLog(n);
  const { out, newlineScans } = countNewlineIndexOfScans(() => prepareMath(log));

  // Every `$ ` except the last has a following `$` in the paragraph and fails isInlineMath,
  // so the first n - 1 are escaped and the final `$` has nothing to pair with.
  const expected = Array.from({ length: n }, (_, i) => `${i < n - 1 ? "\\$" : "$"} echo step-${i}`).join("\n");
  assert.equal(out, expected, "output matches exact escaping rules");
  assert.ok(
    newlineScans <= n * 3,
    `expected linear newline scans (<= ${n * 3}), got ${newlineScans} (quadratic scan regression)`,
  );
});

test("prepareMath preserves exact output across multi-paragraph logs, inline math, prices, code spans, and fences", () => {
  const cases: Array<[string, string]> = [
    ["$ echo a\n$ echo b\n\n$ echo c\n$ echo d", "\\$ echo a\n$ echo b\n\n\\$ echo c\n$ echo d"],
    ["$ echo a\n$ echo b\n$x^2$", "\\$ echo a\n\\$ echo b\n$x^2$"],
    ["$ echo a\n$x^2$\n$ echo b\n$ echo c", "\\$ echo a\n$x^2$\n\\$ echo b\n$ echo c"],
    ["$5 and $10\n$ echo hi\n\n$E = mc^2$", "\\$5 and \\$10\n$ echo hi\n\n$E = mc^2$"],
    ["$ echo `nested $cmd`\n$ echo end", "\\$ echo `nested $cmd`\n$ echo end"],
    ["```\n$ echo fenced\n$ echo two\n```\n$ echo a\n$ echo b", "```\n$ echo fenced\n$ echo two\n```\n\\$ echo a\n$ echo b"],
    ["$ a\n>\n$ b", "$ a\n>\n$ b"],
    ["$ a\n  \n$ b\n$ c", "$ a\n  \n\\$ b\n$ c"],
    ["$a$\n\n$b$", "$a$\n\n$b$"],
    ["trailing $\n\nnext $", "trailing $\n\nnext $"],
  ];
  for (const [input, expected] of cases) {
    assert.equal(prepareMath(input), expected, `case: ${JSON.stringify(input)}`);
  }
});

function makeTableRows(rows: number): string[] {
  const header = ["| Key | Value | Notes |", "| --- | ---: | --- |"];
  const body = Array.from({ length: rows }, (_, i) => `| item-${i + 1} | ${i * 10} | row description ${i + 1} |`);
  return [...header, ...body];
}

test("streaming an oversized unclosed GFM table throttles re-parses and matches single-pass DOM exactly on finish", async (t) => {
  const hostStream = container.appendChild(document.createElement("div"));
  const hostSingle = container.appendChild(document.createElement("div"));
  const rootStream = createRoot(hostStream);
  const rootSingle = createRoot(hostSingle);
  t.after(async () => {
    await React.act(async () => {
      rootStream.unmount();
      rootSingle.unmount();
    });
    hostStream.remove();
    hostSingle.remove();
  });

  const allLines = makeTableRows(120);
  const renderStream = async (text: string, streaming: boolean) => {
    await React.act(async () => {
      rootStream.render(
        <I18nextProvider i18n={i18next}>
          <MathRendering.Provider value={true}>
            <Markdown text={text} streaming={streaming} />
          </MathRendering.Provider>
        </I18nextProvider>,
      );
    });
  };

  let acc = `${allLines[0]}\n${allLines[1]}`;
  await renderStream(acc, true);

  let tableReparses = 0;
  let lastRowCount = hostStream.querySelectorAll("tbody tr").length;

  for (let i = 2; i < allLines.length; i++) {
    acc += `\n${allLines[i]}`;
    await renderStream(acc, true);
    const currentRows = hostStream.querySelectorAll("tbody tr").length;
    if (currentRows !== lastRowCount) {
      tableReparses++;
      lastRowCount = currentRows;
    }
  }

  // While streaming rapidly, an oversized unclosed table must not re-parse on every single row commit.
  assert.ok(
    tableReparses < 70,
    `expected oversized streaming table to throttle re-parses (< 70 across 120 row commits), got ${tableReparses}`,
  );
  // While still streaming, the rendered table stays a real GFM table (never falls back to plain text).
  assert.ok(hostStream.querySelector("table"), "oversized streaming table remains a rendered HTML table");

  // Once streaming finishes, the final DOM must be node-for-node identical to single-pass Markdown.
  await renderStream(acc, false);
  await React.act(async () => {
    rootSingle.render(
      <I18nextProvider i18n={i18next}>
        <MathRendering.Provider value={true}>
          <Markdown text={acc} />
        </MathRendering.Provider>
      </I18nextProvider>,
    );
  });

  assert.equal(hostStream.querySelectorAll("tbody tr").length, 120, "all 120 rows rendered once stream ends");
  const normalize = (html: string) => html.replace(/>\s+</g, "><");
  assert.equal(
    normalize(hostStream.innerHTML),
    normalize(hostSingle.innerHTML),
    "final streaming output matches single-pass Markdown node-for-node",
  );
});

test("oversized streaming table catches up after throttle window and flushes immediately when block closes", async (t) => {
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await React.act(async () => root.unmount());
    host.remove();
  });

  const render = async (text: string, streaming = true) => {
    await React.act(async () => {
      root.render(
        <I18nextProvider i18n={i18next}>
          <MathRendering.Provider value={true}>
            <Markdown text={text} streaming={streaming} />
          </MathRendering.Provider>
        </I18nextProvider>,
      );
    });
  };

  const lines = makeTableRows(90);
  // Render up to 60 rows quickly so the tail becomes oversized and throttled.
  let acc = lines.slice(0, 42).join("\n");
  await render(acc, true);
  for (let i = 42; i < 62; i++) {
    acc += `\n${lines[i]}`;
    await render(acc, true);
  }
  const rowsDuringThrottle = host.querySelectorAll("tbody tr").length;
  assert.ok(rowsDuringThrottle < 60, `expected throttled tail (< 60 rows), got ${rowsDuringThrottle}`);

  // Waiting past the throttle interval catches up even while streaming remains true.
  await React.act(async () => {
    await new Promise((r) => setTimeout(r, LARGE_STREAM_TAIL_THROTTLE_MS + 60));
  });
  assert.equal(host.querySelectorAll("tbody tr").length, 60, "trailing timer catches up while still streaming");

  // Stream 30 more rows rapidly (throttled), then close the table with a following paragraph:
  // closing the block must immediately flush all 90 rows without waiting for the timer.
  for (let i = 62; i < lines.length; i++) {
    acc += `\n${lines[i]}`;
    await render(acc, true);
  }
  assert.ok(host.querySelectorAll("tbody tr").length < 90, "burst rows are throttled before block closes");

  acc += "\n\nSummary paragraph after table.";
  await render(acc, true);
  assert.equal(host.querySelectorAll("tbody tr").length, 90, "closing the table flushes all rows immediately");
  assert.ok(host.textContent?.includes("Summary paragraph after table."), "following paragraph rendered immediately");
});

test("createMarkdownBlockSplitter matches splitMarkdownBlocks on every chunk and scans linearly", () => {
  const docs = [
    [
      "# Title",
      "",
      "| A | B |",
      "| --- | --- |",
      "| 1 | 2 |",
      "| 3 | 4 |",
      "",
      "1. First",
      "",
      "   Indented continuation",
      "",
      "2. Second",
      "",
      "> Quote 1",
      ">",
      "> Quote 2",
      "",
      "```ts",
      "const a = 1;",
      "",
      "const b = 2;",
      "```",
      "",
      "$$",
      "x + y",
      "",
      "= z",
      "$$",
      "",
      "<!-- comment",
      "",
      "still comment -->",
      "",
      "Final line",
    ].join("\n"),
    "Lead\n\nSee [ref][r]\n\n[r]: https://example.com\n\nAfter",
    "Lead\n\n<pre>\nraw\n\nblock\n</pre>\n\nAfter",
    "\n\nLeading blank\r\n\r\nSecond CRLF\r\n\r\n",
  ];

  for (const doc of docs) {
    const split = createMarkdownBlockSplitter();
    // Feed in small irregular chunks (including mid-line and mid-boundary splits).
    for (let end = 1; end <= doc.length; end += end < 40 ? 1 : 3) {
      const prefix = doc.slice(0, end);
      assert.deepEqual(split(prefix), splitMarkdownBlocks(prefix), `parity mismatch at prefix len ${end}`);
    }
    assert.deepEqual(split(doc), splitMarkdownBlocks(doc), "parity mismatch at full doc");
  }

  // Non-append replacement resets cleanly.
  const split = createMarkdownBlockSplitter();
  split("Para A\n\nPara B\n");
  assert.deepEqual(split("Completely different\n\nDoc\n"), splitMarkdownBlocks("Completely different\n\nDoc\n"));

  // Linear scan complexity across 200 streaming commits of a growing table.
  const tableLines = makeTableRows(200);
  const incSplit = createMarkdownBlockSplitter();
  const orig = String.prototype.indexOf;
  let nlScans = 0;
  String.prototype.indexOf = function (search: string, pos?: number) {
    if (search === "\n") nlScans++;
    return orig.call(this, search, pos);
  };
  try {
    let acc = `${tableLines[0]}\n${tableLines[1]}\n`;
    incSplit(acc);
    for (let i = 2; i < tableLines.length; i++) {
      acc += `${tableLines[i]}\n`;
      const res = incSplit(acc);
      assert.equal(res.length, 1);
    }
  } finally {
    String.prototype.indexOf = orig;
  }
  assert.ok(nlScans <= 800, `expected linear newline scans across 200 commits (<= 800), got ${nlScans}`);
});
