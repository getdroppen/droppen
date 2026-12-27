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
  t.mock.timers.enable({ apis: ["Date", "setTimeout"] });
  const hostStream = container.appendChild(document.createElement("div"));
  const hostSingle = container.appendChild(document.createElement("div"));
  const rootStream = createRoot(hostStream);
  const rootSingle = createRoot(hostSingle);
  t.after(async () => {
    await React.act(async () => {
      rootStream.unmount();
      rootSingle.unmount();
    });
    t.mock.timers.reset();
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

  // All 120 row commits arrive within the same mocked timestamp (0ms elapsed):
  // rows 1..37 stay under LARGE_STREAM_TAIL_LINES (40 total lines) and parse immediately;
  // rows 38..120 exceed the threshold and are throttled to 0 extra reparses during the burst.
  for (let i = 2; i < allLines.length; i++) {
    acc += `\n${allLines[i]}`;
    await renderStream(acc, true);
    const currentRows = hostStream.querySelectorAll("tbody tr").length;
    if (currentRows !== lastRowCount) {
      tableReparses++;
      lastRowCount = currentRows;
    }
  }

  assert.equal(
    tableReparses,
    37,
    `expected exact deterministic reparse count (37 before 40-line threshold, 0 during 0ms burst), got ${tableReparses}`,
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
  t.mock.timers.enable({ apis: ["Date", "setTimeout"] });
  const host = container.appendChild(document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await React.act(async () => root.unmount());
    t.mock.timers.reset();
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
  // Initial render already has 40 body rows (42 total lines >= LARGE_STREAM_TAIL_LINES).
  let acc = lines.slice(0, 42).join("\n");
  await render(acc, true);
  assert.equal(host.querySelectorAll("tbody tr").length, 40, "initial oversized render shows 40 rows");

  // Stream 20 more rows at mocked t=0: all 20 are throttled.
  for (let i = 42; i < 62; i++) {
    acc += `\n${lines[i]}`;
    await render(acc, true);
  }
  assert.equal(host.querySelectorAll("tbody tr").length, 40, "burst rows stay throttled before throttle window elapses");

  // Advancing to 1ms before the throttle window keeps the throttled snapshot.
  await React.act(async () => {
    t.mock.timers.tick(LARGE_STREAM_TAIL_THROTTLE_MS - 1);
  });
  assert.equal(host.querySelectorAll("tbody tr").length, 40, "still throttled 1ms before window expires");

  // Advancing the final 1ms fires the trailing timer and catches up to all 60 rows while still streaming.
  await React.act(async () => {
    t.mock.timers.tick(1);
  });
  assert.equal(host.querySelectorAll("tbody tr").length, 60, "trailing timer catches up at exact throttle boundary");

  // Stream 30 more rows at the same mocked timestamp (throttled at 60 rows), then close the table
  // with a following paragraph: closing the block must immediately flush all 90 rows at 0ms elapsed.
  for (let i = 62; i < lines.length; i++) {
    acc += `\n${lines[i]}`;
    await render(acc, true);
  }
  assert.equal(host.querySelectorAll("tbody tr").length, 60, "burst rows are throttled before block closes");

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

  // Non-append replacement resets cleanly, including after single-block fallback triggered at offset 0.
  const split = createMarkdownBlockSplitter();
  split("Para A\n\nPara B\n");
  assert.deepEqual(split("Completely different\n\nDoc\n"), splitMarkdownBlocks("Completely different\n\nDoc\n"));

  const refFallbackSplit = createMarkdownBlockSplitter();
  assert.deepEqual(refFallbackSplit("[x]: http://example.test\nfoo"), ["[x]: http://example.test\nfoo"]);
  assert.deepEqual(
    refFallbackSplit("a\n\nb"),
    splitMarkdownBlocks("a\n\nb"),
    "non-append rewrite after ref-def fallback at offset 0 resumes normal splitting",
  );

  const htmlFallbackSplit = createMarkdownBlockSplitter();
  assert.deepEqual(htmlFallbackSplit("<pre>\nraw\n</pre>\n"), ["<pre>\nraw\n</pre>\n"]);
  assert.deepEqual(
    htmlFallbackSplit("first\n\nsecond"),
    splitMarkdownBlocks("first\n\nsecond"),
    "non-append rewrite after multiline HTML fallback at offset 0 resumes normal splitting",
  );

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

test("splitMarkdownBlocks handles deeply nested blockquotes without catastrophic backtracking", () => {
  const buildCases = (depth: number): Array<[string, string]> => {
    const deepQuote = `${"> ".repeat(depth)}x`;
    return [
      // Plain line outside protected blocks: exercises FENCE_RE and HTML_MULTILINE_OPEN_RE.
      ["plain deep quote", `${deepQuote}\n\nNext paragraph`],
      // Inside an open code fence: exercises FENCE_RE closer check.
      ["deep quote inside fence", `\`\`\`\n${deepQuote}\n\nstill in fence\n\`\`\``],
      // Inside an open display math block: exercises DOLLAR_MATH_LINE_RE closer check.
      ["deep quote inside display math", `$$\n${deepQuote}\n\nstill in math\n$$`],
      // Deep quote starting with a non-multiline HTML tag: exercises HTML_MULTILINE_OPEN_RE.
      ["deep quote with inline tag", `${"> ".repeat(depth)}<div>\n\nNext paragraph`],
    ];
  };

  // Run a bounded canary first so a backtracking regression fails this assertion in a few
  // seconds instead of hanging the 200-layer stress cases until the job times out.
  for (const [label, doc] of buildCases(28)) {
    const t0 = performance.now();
    splitMarkdownBlocks(doc);
    const ms = performance.now() - t0;
    assert.ok(ms < 1000, `${label} (28 layers) took ${ms.toFixed(1)}ms, expected < 1000ms`);
  }

  const deepQuote = `${"> ".repeat(200)}x`;
  const cases = buildCases(200);
  const startedAt = performance.now();
  const results = cases.map(([label, doc]) => ({ label, doc, blocks: splitMarkdownBlocks(doc) }));
  const elapsedMs = performance.now() - startedAt;

  assert.ok(elapsedMs < 1000, `expected deeply nested quotes (200 layers) to split within 1000ms, took ${elapsedMs.toFixed(1)}ms`);
  assert.deepEqual(results[0]!.blocks, [deepQuote, "Next paragraph"], results[0]!.label);
  assert.deepEqual(results[1]!.blocks, [results[1]!.doc], results[1]!.label);
  assert.deepEqual(results[2]!.blocks, [results[2]!.doc], results[2]!.label);
  assert.deepEqual(results[3]!.blocks, [`${"> ".repeat(200)}<div>`, "Next paragraph"], results[3]!.label);

  // Preserve exact blockquote-fence indent and multiline HTML fallback semantics.
  assert.deepEqual(splitMarkdownBlocks("> > ```\n> > a\n\n> > b\n> > ```\n\nAfter"), [
    "> > ```\n> > a\n\n> > b\n> > ```",
    "After",
  ]);
  assert.deepEqual(splitMarkdownBlocks("> > $$\n> > a\n\n> > b\n> > $$\n\nAfter"), [
    "> > $$\n> > a\n\n> > b\n> > $$",
    "After",
  ]);
  assert.deepEqual(splitMarkdownBlocks("> > <pre>\n> > a\n\n> > b\n> > </pre>\n\nAfter"), [
    "> > <pre>\n> > a\n\n> > b\n> > </pre>\n\nAfter",
  ]);
  // A tab after `>` counts as 4 columns of indent (beyond the 3-space fence limit),
  // whereas a single space after `>` is part of the blockquote prefix (0 indent).
  assert.deepEqual(splitMarkdownBlocks("> \t```\ninside?\n\nAfter"), ["> \t```\ninside?", "After"]);
  assert.deepEqual(splitMarkdownBlocks(">     ```\ninside?\n\nAfter"), [">     ```\ninside?", "After"]);
  assert.deepEqual(splitMarkdownBlocks(">    ```\ninside\n\nstill inside\n> ```\n\nAfter"), [
    ">    ```\ninside\n\nstill inside\n> ```",
    "After",
  ]);
});
