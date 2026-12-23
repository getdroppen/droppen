// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { bootLiveTest } from "./live-harness.js";

const { container, createRoot } = await bootLiveTest({ act: true });
const { act } = await import("react");
const { useWidthChange } = await import("../src/lib/use-width-change.js");

test("only another width is told, never the first one, a height, or that the element is hidden", async (t) => {
  let resized = () => {};
  let watching = 0;
  const before = globalThis.ResizeObserver;
  globalThis.ResizeObserver = class {
    constructor(told: ResizeObserverCallback) {
      resized = () => told([], this as unknown as ResizeObserver);
    }
    observe() {
      watching++;
    }
    unobserve() {}
    disconnect() {
      watching--;
    }
  } as unknown as typeof ResizeObserver;
  t.after(() => {
    globalThis.ResizeObserver = before;
  });

  const size = { width: 390, height: 40 };
  const told: string[] = [];
  function Field({ name, there = true }: { name: string; there?: boolean }) {
    const ref = React.useRef<HTMLDivElement>(null);
    // Sets the height itself, as a field that grows with its text does.
    useWidthChange(ref, () => {
      told.push(`${name} ${size.width}`);
      size.height += 20;
    }, there);
    if (!there) return null;
    return (
      <div
        ref={(el) => {
          ref.current = el;
          if (el) Object.defineProperties(el, { offsetWidth: { configurable: true, get: () => size.width }, offsetHeight: { configurable: true, get: () => size.height } });
        }}
      />
    );
  }
  const root = createRoot(container);
  await act(async () => root.render(<Field name="first" />));
  const at = (width: number, height = size.height) => {
    Object.assign(size, { width, height });
    resized();
    return told.splice(0);
  };

  assert.equal(watching, 1);
  assert.deepEqual(at(390), [], "a browser reports the size it begins with");
  assert.deepEqual(at(844), ["first 844"]);
  assert.deepEqual(at(844), [], "the height it was given then");
  assert.deepEqual(at(844, 200), [], "another height");
  assert.deepEqual(at(0, 0), [], "hidden");
  assert.deepEqual(at(844, 60), ["first 844"], "there again: it may have missed something");
  await act(async () => root.render(<Field name="second" />));
  assert.equal(watching, 1, "drawn again, it is not watched twice");
  assert.deepEqual(at(390), ["second 390"], "what is called is the latest");
  await act(async () => root.render(<Field name="second" there={false} />));
  assert.equal(watching, 0, "gone");
  await act(async () => root.render(<Field name="second" />));
  assert.deepEqual([watching, at(844)], [1, ["second 844"]], "one that came later");
  await act(async () => root.unmount());
  assert.equal(watching, 0);
});
