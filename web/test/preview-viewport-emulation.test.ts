import assert from "node:assert/strict";
import test from "node:test";
import { rewriteMediaQueryForWidth } from "../preview/viewport-emulation";

test("rewriteMediaQueryForWidth leaves non-width media queries untouched", () => {
  assert.equal(rewriteMediaQueryForWidth("(prefers-color-scheme: dark)", 390), null);
  assert.equal(rewriteMediaQueryForWidth("(prefers-reduced-motion: reduce)", 390), null);
  assert.equal(rewriteMediaQueryForWidth("(hover: hover)", 1440), null);
  assert.equal(rewriteMediaQueryForWidth("print", 390), null);
});

test("rewriteMediaQueryForWidth evaluates Tailwind v4 range syntax", () => {
  // md: (48rem = 768px)
  assert.equal(rewriteMediaQueryForWidth("(width >= 48rem)", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("(width >= 48rem)", 768), "all");
  assert.equal(rewriteMediaQueryForWidth("(width >= 48rem)", 1440), "all");

  // max-md:
  assert.equal(rewriteMediaQueryForWidth("(width < 48rem)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("(width < 48rem)", 768), "not all");
  assert.equal(rewriteMediaQueryForWidth("(width < 48rem)", 1440), "not all");

  // max-[480px]:
  assert.equal(rewriteMediaQueryForWidth("(width < 480px)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("(width < 480px)", 600), "not all");

  // min-[480px]:max-md: (both compound and double-bound forms)
  assert.equal(rewriteMediaQueryForWidth("(width >= 480px) and (width < 48rem)", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("(width >= 480px) and (width < 48rem)", 600), "all");
  assert.equal(rewriteMediaQueryForWidth("(width >= 480px) and (width < 48rem)", 1440), "not all");

  assert.equal(rewriteMediaQueryForWidth("(480px <= width < 48rem)", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("(480px <= width < 48rem)", 600), "all");
  assert.equal(rewriteMediaQueryForWidth("(480px <= width < 48rem)", 1440), "not all");
});

test("rewriteMediaQueryForWidth evaluates classic min-width / max-width and not queries", () => {
  assert.equal(rewriteMediaQueryForWidth("(min-width: 768px)", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("(min-width: 768px)", 1440), "all");
  assert.equal(rewriteMediaQueryForWidth("(max-width: 767px)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("(max-width: 767px)", 1440), "not all");

  // Tailwind / LightningCSS negated queries
  assert.equal(rewriteMediaQueryForWidth("not all and (min-width: 48rem)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("not all and (min-width: 48rem)", 1440), "not all");
  assert.equal(rewriteMediaQueryForWidth("not (width >= 48rem)", 390), "all");
  assert.equal(rewriteMediaQueryForWidth("not (width >= 48rem)", 1440), "not all");
});

test("rewriteMediaQueryForWidth preserves non-width clauses and comma lists", () => {
  assert.equal(
    rewriteMediaQueryForWidth("screen and (min-width: 768px) and (prefers-reduced-motion: reduce)", 390),
    "not all",
  );
  assert.equal(
    rewriteMediaQueryForWidth("screen and (min-width: 768px) and (prefers-reduced-motion: reduce)", 1440),
    "screen and (prefers-reduced-motion: reduce)",
  );
  assert.equal(rewriteMediaQueryForWidth("(min-width: 768px), print", 390), "print");
  assert.equal(rewriteMediaQueryForWidth("(min-width: 768px), print", 1440), "all");
  assert.equal(rewriteMediaQueryForWidth("((width >= 48rem))", 390), "not all");
  assert.equal(rewriteMediaQueryForWidth("((width >= 48rem))", 1440), "all");
});
