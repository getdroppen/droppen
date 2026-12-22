// Verifies that jsdom DOM nodes and windows stay cheap in both `util.inspect`
// and `node:assert` failure diffs — even with React fibers attached — without
// altering native `node:assert` semantics or stack traces, and that every test
// in `web/test/` creates jsdom through `jsdom.ts`.
import * as React from "react";
import assertLegacy from "node:assert";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import test, { after, afterEach } from "node:test";
import { fileURLToPath } from "node:url";
import { inspect } from "node:util";
import { createJsdom, installJsdom, jsdomFragment } from "./jsdom.js";

// Snapshot native methods before `installJsdom()` patches `node:assert` so we
// can compare patched behavior directly against native Node semantics.
type AnyAssertFn = (...args: unknown[]) => unknown;
const nativeStrict: Record<string, AnyAssertFn> = {
  equal: assert.equal as AnyAssertFn,
  strictEqual: assert.strictEqual as AnyAssertFn,
  notEqual: assert.notEqual as AnyAssertFn,
  notStrictEqual: assert.notStrictEqual as AnyAssertFn,
  deepEqual: assert.deepEqual as AnyAssertFn,
  deepStrictEqual: assert.deepStrictEqual as AnyAssertFn,
  notDeepEqual: assert.notDeepEqual as AnyAssertFn,
  notDeepStrictEqual: assert.notDeepStrictEqual as AnyAssertFn,
  throws: assert.throws as AnyAssertFn,
  doesNotThrow: assert.doesNotThrow as AnyAssertFn,
};
const nativeLegacy: Record<string, AnyAssertFn> = {
  equal: assertLegacy.equal as AnyAssertFn,
  strictEqual: assertLegacy.strictEqual as AnyAssertFn,
  notEqual: assertLegacy.notEqual as AnyAssertFn,
  notStrictEqual: assertLegacy.notStrictEqual as AnyAssertFn,
  deepEqual: assertLegacy.deepEqual as AnyAssertFn,
  deepStrictEqual: assertLegacy.deepStrictEqual as AnyAssertFn,
  notDeepEqual: assertLegacy.notDeepEqual as AnyAssertFn,
  notDeepStrictEqual: assertLegacy.notDeepStrictEqual as AnyAssertFn,
  throws: assertLegacy.throws as AnyAssertFn,
  doesNotThrow: assertLegacy.doesNotThrow as AnyAssertFn,
};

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

function captureOutcome(fn: () => unknown): { threw: boolean; code?: unknown; name?: string } {
  try {
    fn();
    return { threw: false };
  } catch (err) {
    const e = err as { code?: unknown; name?: string };
    return { threw: true, code: e?.code, name: e?.name };
  }
}

test("failed assert.equal / deepEqual on React-mounted jsdom nodes fail fast with short summaries", async () => {
  // Probe with an unmounted plain element FIRST (no React fibers attached, so
  // even an unguarded AssertionError is cheap). If the assert wrapper is not
  // active, fail immediately instead of running the React tree assertion.
  const probe = document.createElement("span");
  probe.setAttribute("data-probe", "1");
  let probeErr: assert.AssertionError | null = null;
  try {
    assert.equal(probe, null, "probe wrapper");
  } catch (e) {
    probeErr = e as assert.AssertionError;
  }
  if (
    !(probeErr instanceof assert.AssertionError) ||
    typeof probeErr.actual !== "string" ||
    !/^<span\b/.test(probeErr.actual)
  ) {
    assert.fail(
      `node:assert DOM wrapper is inactive (actual=${typeof probeErr?.actual}); aborting before React-mounted DOM assertion`,
    );
  }
  let deepProbeErr: assert.AssertionError | null = null;
  try {
    assert.deepEqual([probe], [null]);
  } catch (e) {
    deepProbeErr = e as assert.AssertionError;
  }
  if (
    !(deepProbeErr instanceof assert.AssertionError) ||
    !Array.isArray(deepProbeErr.actual) ||
    typeof deepProbeErr.actual[0] !== "string" ||
    !/^<span\b/.test(deepProbeErr.actual[0])
  ) {
    assert.fail("node:assert deepEqual DOM wrapper is inactive; aborting before React-mounted DOM assertion");
  }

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

test("wrapped node:assert methods match native semantics for non-DOM, missing-arg, NaN, and throws cases", () => {
  const compareMethods = [
    "equal",
    "strictEqual",
    "notEqual",
    "notStrictEqual",
    "deepEqual",
    "deepStrictEqual",
    "notDeepEqual",
    "notDeepStrictEqual",
  ] as const;

  const modules: Array<{
    label: string;
    patched: Record<string, AnyAssertFn>;
    native: Record<string, AnyAssertFn>;
  }> = [
    { label: "strict", patched: assert as unknown as Record<string, AnyAssertFn>, native: nativeStrict },
    { label: "legacy", patched: assertLegacy as unknown as Record<string, AnyAssertFn>, native: nativeLegacy },
  ];

  // Missing-argument calls must continue to throw ERR_MISSING_ARGS across every comparison method,
  // including when the sole argument is a DOM element.
  const domArg = document.createElement("div");
  for (const { label, patched, native } of modules) {
    for (const method of compareMethods) {
      for (const args of [[], [undefined], [1], [null], [domArg]]) {
        const expected = captureOutcome(() => native[method]!(...args));
        const actual = captureOutcome(() => patched[method]!(...args));
        assert.deepEqual(actual, expected, `${label}.${method}(${args.length} arg) matches native`);
        assert.equal(actual.code, "ERR_MISSING_ARGS", `${label}.${method} with ${args.length} arg(s) throws ERR_MISSING_ARGS`);
      }
    }
  }

  // Objects whose property reads throw (throwing Proxy traps / throwing getters)
  // must behave identically to native node:assert rather than throwing in DOM probes.
  const throwingProxy = new Proxy(
    {},
    {
      get() {
        throw new RangeError("proxy property read");
      },
    },
  );
  const throwingGetter = Object.defineProperty({}, "boom", {
    enumerable: true,
    get() {
      throw new RangeError("getter read");
    },
  });

  // Table of strict and non-strict equality, NaN, deep equality, throwing objects, and throws cases.
  const cases: Array<{
    desc: string;
    mod: "strict" | "legacy";
    method: string;
    args: unknown[];
    expectCode?: string;
  }> = [
    { desc: "strict equal(throwingProxy, throwingProxy) passes", mod: "strict", method: "equal", args: [throwingProxy, throwingProxy] },
    { desc: "legacy equal(throwingProxy, throwingProxy) passes", mod: "legacy", method: "equal", args: [throwingProxy, throwingProxy] },
    { desc: "strict notEqual(throwingProxy, 1) passes", mod: "strict", method: "notEqual", args: [throwingProxy, 1] },
    { desc: "legacy notEqual(throwingProxy, 1) passes", mod: "legacy", method: "notEqual", args: [throwingProxy, 1] },
    { desc: "strict deepEqual(throwingGetter, throwingGetter) passes", mod: "strict", method: "deepEqual", args: [throwingGetter, throwingGetter] },
    { desc: "legacy deepStrictEqual(throwingGetter, throwingGetter) passes", mod: "legacy", method: "deepStrictEqual", args: [throwingGetter, throwingGetter] },
    { desc: "strict deepEqual(throwingProxy, throwingProxy) passes", mod: "strict", method: "deepEqual", args: [throwingProxy, throwingProxy] },
    { desc: "strict notEqual(NaN, NaN) throws", mod: "strict", method: "notEqual", args: [Number.NaN, Number.NaN], expectCode: "ERR_ASSERTION" },
    { desc: "legacy notEqual(NaN, NaN) throws", mod: "legacy", method: "notEqual", args: [Number.NaN, Number.NaN], expectCode: "ERR_ASSERTION" },
    { desc: "strict notStrictEqual(NaN, NaN) throws", mod: "strict", method: "notStrictEqual", args: [Number.NaN, Number.NaN], expectCode: "ERR_ASSERTION" },
    { desc: "legacy notStrictEqual(NaN, NaN) throws", mod: "legacy", method: "notStrictEqual", args: [Number.NaN, Number.NaN], expectCode: "ERR_ASSERTION" },
    { desc: "strict equal(NaN, NaN) passes", mod: "strict", method: "equal", args: [Number.NaN, Number.NaN] },
    { desc: "legacy equal(NaN, NaN) passes", mod: "legacy", method: "equal", args: [Number.NaN, Number.NaN] },
    { desc: "strict equal(0, -0) throws", mod: "strict", method: "equal", args: [0, -0], expectCode: "ERR_ASSERTION" },
    { desc: "legacy equal(1, '1') passes", mod: "legacy", method: "equal", args: [1, "1"] },
    { desc: "strict equal(1, '1') throws", mod: "strict", method: "equal", args: [1, "1"], expectCode: "ERR_ASSERTION" },
    { desc: "legacy notEqual(1, '1') throws", mod: "legacy", method: "notEqual", args: [1, "1"], expectCode: "ERR_ASSERTION" },
    { desc: "strict equal(null, undefined) throws", mod: "strict", method: "equal", args: [null, undefined], expectCode: "ERR_ASSERTION" },
    { desc: "legacy equal(null, undefined) passes", mod: "legacy", method: "equal", args: [null, undefined] },
    { desc: "strict deepEqual({a:1}, {a:1}) passes", mod: "strict", method: "deepEqual", args: [{ a: 1 }, { a: 1 }] },
    { desc: "strict deepEqual({a:1}, {a:'1'}) throws", mod: "strict", method: "deepEqual", args: [{ a: 1 }, { a: "1" }], expectCode: "ERR_ASSERTION" },
    { desc: "legacy deepEqual({a:1}, {a:'1'}) passes", mod: "legacy", method: "deepEqual", args: [{ a: 1 }, { a: "1" }] },
    { desc: "strict notDeepEqual([1], [1]) throws", mod: "strict", method: "notDeepEqual", args: [[1], [1]], expectCode: "ERR_ASSERTION" },
    { desc: "strict throws matches thrown error", mod: "strict", method: "throws", args: [() => { throw new RangeError("bad"); }, /bad/] },
    { desc: "strict throws fails when fn does not throw", mod: "strict", method: "throws", args: [() => undefined], expectCode: "ERR_ASSERTION" },
    { desc: "legacy throws matches thrown error", mod: "legacy", method: "throws", args: [() => { throw new Error("boom"); }, /boom/] },
    { desc: "strict doesNotThrow fails when fn throws", mod: "strict", method: "doesNotThrow", args: [() => { throw new Error("oops"); }], expectCode: "ERR_ASSERTION" },
  ];

  for (const c of cases) {
    const pair = c.mod === "strict" ? modules[0]! : modules[1]!;
    const expected = captureOutcome(() => pair.native[c.method]!(...c.args));
    const actual = captureOutcome(() => pair.patched[c.method]!(...c.args));
    assert.deepEqual(actual, expected, c.desc);
    if (c.expectCode) {
      assert.equal(actual.code, c.expectCode, `${c.desc} (expected code ${c.expectCode})`);
    }
  }
});

test("non-DOM assertion failures keep the test line as the top stack frame and preserve custom Error stacks", () => {
  for (const run of [
    () => assert.equal(1, 2),
    () => assert.deepEqual({ a: 1 }, { a: 2 }),
    () => assert.notEqual(3, 3),
    () => assertLegacy.notEqual(Number.NaN, Number.NaN),
  ]) {
    let caught: Error | null = null;
    try {
      run();
    } catch (e) {
      caught = e as Error;
    }
    assert.ok(caught instanceof Error, "assertion threw");
    const firstFrame = caught.stack?.split("\n").find((line) => line.trim().startsWith("at ")) ?? "";
    assert.match(firstFrame, /jsdom-inspect\.test\.tsx:/, `top stack frame points to test file (got: ${firstFrame})`);
    assert.doesNotMatch(firstFrame, /jsdom\.ts:/, `top stack frame omits jsdom.ts wrapper (got: ${firstFrame})`);
  }

  // Caller-supplied Error passed as message retains its own stack trace.
  const custom = new TypeError("keep-my-stack");
  const originalStack = custom.stack;
  let caughtCustom: unknown = null;
  try {
    assert.equal(1, 2, custom);
  } catch (e) {
    caughtCustom = e;
  }
  assert.equal(caughtCustom, custom);
  assert.equal((caughtCustom as Error).stack, originalStack);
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
