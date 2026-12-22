// Verifies that jsdom DOM nodes and windows stay cheap in both `util.inspect`
// and `node:assert` failure diffs — even with React fibers attached — and that
// every test in `web/test/` creates jsdom through `jsdom.ts`.
import * as React from "react";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import test, { after, afterEach } from "node:test";
import { fileURLToPath } from "node:url";
import { inspect } from "node:util";
import { createJsdom, installJsdom, jsdomFragment } from "./jsdom.js";

const { window, document, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

function DeepTree({ depth }: { depth: number }) {
  if (depth <= 0) {
    return (
      <button type="button" data-tray-summary="" data-signal="warn" className="inline-flex items-center gap-1">
        11%
      </button>
    );
  }
  return (
    <div data-level={depth}>
      <DeepTree depth={depth - 1} />
      <span data-sibling={depth}>s{depth}</span>
    </div>
  );
}

test("failed assert.equal / deepEqual on React-mounted jsdom nodes fail fast with short summaries", async () => {
  root = createRoot(container);
  await act(async () => {
    root!.render(<DeepTree depth={40} />);
  });
  const btn = container.querySelector<HTMLElement>("[data-tray-summary]")!;
  assert.ok(btn, "button mounted");
  assert.ok(
    Object.keys(btn).some((k) => k.startsWith("__reactFiber$")),
    "React attached enumerable fiber keys to the mounted element",
  );

  // Direct util.inspect uses Symbol.for("nodejs.util.inspect.custom").
  const inspectedBtn = inspect(btn);
  assert.ok(inspectedBtn.length < 300, `util.inspect(btn) stayed short (${inspectedBtn.length} chars)`);
  assert.match(inspectedBtn, /^<button\b/);
  assert.match(inspectedBtn, /data-tray-summary/);
  assert.doesNotMatch(inspectedBtn, /__reactFiber\$/);

  const inspectedWin = inspect(window);
  assert.match(inspectedWin, /^\[Window\b/);

  // assert.equal(el, null, msg) fails fast and produces a compact diff without walking fibers.
  const t0 = performance.now();
  let err: assert.AssertionError | null = null;
  try {
    assert.equal(btn, null, "expected chip to be absent");
  } catch (e) {
    err = e as assert.AssertionError;
  }
  const elapsedMs = performance.now() - t0;
  assert.ok(err instanceof assert.AssertionError, "throws AssertionError");
  assert.ok(elapsedMs < 500, `failed fast (${elapsedMs.toFixed(1)}ms)`);
  assert.ok(err.message.length < 1000, `error message stayed concise (${err.message.length} chars)`);
  assert.match(err.message, /expected chip to be absent/);
  assert.match(err.message, /<button\b/);
  assert.doesNotMatch(err.message, /__reactFiber\$/);
  assert.equal(typeof err.actual, "string", "err.actual is a compact summary string");
  assert.equal(err.expected, null);

  // Two distinct elements with identical markup still fail cleanly.
  const a = document.createElement("div");
  const b = document.createElement("div");
  assert.throws(
    () => assert.strictEqual(a, b),
    (e: unknown) => e instanceof assert.AssertionError && e.message.includes("<div>") && e.message.length < 1000,
  );

  // Passing DOM assertions still pass; notEqual on identical element fails cleanly.
  assert.equal(btn, btn);
  assert.notEqual(a, b);
  assert.throws(
    () => assert.notEqual(btn, btn),
    (e: unknown) => e instanceof assert.AssertionError && e.message.length < 1000 && !e.message.includes("__reactFiber$"),
  );

  // deepEqual containing DOM nodes summarizes them instead of expanding React fibers.
  assert.deepEqual([btn], [btn]);
  assert.throws(
    () => assert.deepEqual({ target: btn }, { target: null }),
    (e: unknown) => e instanceof assert.AssertionError && e.message.includes("<button") && !e.message.includes("__reactFiber$"),
  );

  // Custom Error instances passed as the assertion message are rethrown unchanged.
  const sentinel = new TypeError("custom failure");
  assert.throws(() => assert.equal(btn, null, sentinel), (e: unknown) => e === sentinel);

  // Window, Document, Text, and SVG elements also format cheaply without throwing.
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("class", "size-4");
  const text = document.createTextNode("hello world");
  for (const node of [window, document, svg, text] as unknown[]) {
    assert.throws(
      () => assert.equal(node, null),
      (e: unknown) => e instanceof assert.AssertionError && e.message.length < 1000,
    );
  }
});

test("createJsdom and jsdomFragment realms also get cheap DOM inspection", () => {
  const standalone = createJsdom("<!doctype html><span id='tag' data-role='chip'>ok</span>");
  const span = standalone.window.document.getElementById("tag")!;
  assert.match(inspect(span), /^<span#tag\b/);
  assert.throws(
    () => assert.equal(span, null),
    (e: unknown) => e instanceof assert.AssertionError && e.message.includes("<span#tag") && e.message.length < 1000,
  );
  standalone.window.close();

  const frag = jsdomFragment('<button data-flag="1">go</button>');
  const fragBtn = frag.querySelector("button")!;
  assert.match(inspect(frag), /^#document-fragment\(/);
  assert.match(inspect(fragBtn), /^<button\b/);
  assert.throws(
    () => assert.equal(fragBtn, null),
    (e: unknown) => e instanceof assert.AssertionError && e.message.includes("<button") && e.message.length < 1000,
  );
});

test("no test file under web/test imports jsdom directly outside jsdom.ts", () => {
  const testDir = dirname(fileURLToPath(import.meta.url));
  const offenders: string[] = [];
  for (const entry of readdirSync(testDir)) {
    if (entry === "jsdom.ts" || (!entry.endsWith(".ts") && !entry.endsWith(".tsx") && !entry.endsWith(".mjs"))) continue;
    const src = readFileSync(join(testDir, entry), "utf8");
    if (/from\s+["']jsdom["']|import\(\s*["']jsdom["']\s*\)|require\(\s*["']jsdom["']\s*\)/.test(src)) {
      offenders.push(entry);
    }
  }
  assert.deepEqual(offenders, [], "all jsdom tests should use ./jsdom.js so cheap DOM inspection is always installed");
});
