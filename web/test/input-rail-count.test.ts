// The count a cap of the rail of a session's inputs shows for the inputs past
// its end: one short line, `+N` under a thousand, whole thousands under a
// million and whole millions from there.
// The exact number is in the cap's title and label (`input-rail-dom.test.tsx`).
import assert from "node:assert/strict";
import test from "node:test";
import { capCount } from "../src/features/sessions/input-index.js";

test("under a thousand, the number itself", () => {
  assert.equal(capCount(1), "+1");
  assert.equal(capCount(5), "+5");
  assert.equal(capCount(999), "+999");
});

test("from a thousand on, whole thousands without a decimal", () => {
  assert.equal(capCount(1000), "+1K");
  assert.equal(capCount(12_345), "+12K");
});

test("from a million on, whole millions", () => {
  assert.equal(capCount(1_000_000), "+1M");
  assert.equal(capCount(12_345_678), "+12M");
});

test("rounded down, so it never says more than there are", () => {
  assert.equal(capCount(1049), "+1K");
  assert.equal(capCount(1999), "+1K");
  assert.equal(capCount(999_999), "+999K");
  assert.equal(capCount(1_999_999), "+1M");
});
