import assert from "node:assert/strict";
import test from "node:test";
import { buildBaseline, checkSizes, countRustProdLoc, countWebLoc } from "./check-module-size.mjs";

test("countRustProdLoc stops before inline #[cfg(test)] mod tests", () => {
  const src = [
    "pub fn a() {}",
    "pub fn b() {}",
    "",
    "#[cfg(test)]",
    "mod tests {",
    "    #[test] fn t() {}",
    "    // many lines",
    "}",
    "",
  ].join("\n");
  assert.equal(countRustProdLoc(src), 3);
});

test("countRustProdLoc keeps code after test-only constants before mod tests", () => {
  const src = [
    "#[cfg(test)]",
    "const FOO: usize = 1;",
    "pub fn real() {}",
    "#[cfg(test)]",
    "pub(crate) mod tests {",
    "    fn x() {}",
    "}",
  ].join("\n");
  assert.equal(countRustProdLoc(src), 3);
});

test("countRustProdLoc stops before inline #[cfg(test)] mod tests with opening brace on next line", () => {
  const src = [
    "pub fn a() {}",
    "#[cfg(test)]",
    "mod tests",
    "{",
    "    #[test] fn t() {}",
    "}",
    "",
  ].join("\n");
  assert.equal(countRustProdLoc(src), 1);
});

test("countRustProdLoc does not stop at #[cfg(test)] mod tests; declaration in middle of file", () => {
  const src = [
    "mod sub;",
    "#[cfg(test)]",
    "mod tests;",
    "",
    "pub fn a() {}",
    "pub fn b() {}",
    "",
  ].join("\n");
  assert.equal(countRustProdLoc(src), 6);
});

test("countRustProdLoc does not stop at #[cfg(test)] mod tests; declaration at end of file", () => {
  const src = [
    "pub fn a() {}",
    "pub fn b() {}",
    "",
    "#[cfg(test)]",
    "mod tests;",
    "",
  ].join("\n");
  assert.equal(countRustProdLoc(src), 5);
});

test("countRustProdLoc ignores visibility-qualified and commented mod tests; declarations", () => {
  const src = [
    "#[cfg(test)]",
    "pub(crate) mod tests; // {",
    "pub fn real() {}",
    "",
  ].join("\n");
  assert.equal(countRustProdLoc(src), 3);
});

test("countWebLoc counts lines accurately", () => {
  assert.equal(countWebLoc(""), 0);
  assert.equal(countWebLoc("a\nb\nc\n"), 3);
  assert.equal(countWebLoc("a\nb"), 2);
});

test("checkSizes enforces ceiling, rejects new oversized files, and flags stale entries", () => {
  const counts = {
    "crates/a/src/ok.rs": 500,
    "crates/a/src/grandfathered.rs": 1200,
    "crates/a/src/grew.rs": 1205,
    "crates/a/src/new_big.rs": 1001,
    "web/src/shrunk.tsx": 950,
  };
  const baseline = {
    "crates/a/src/grandfathered.rs": 1200,
    "crates/a/src/grew.rs": 1200,
    "web/src/shrunk.tsx": 1100,
    "web/src/deleted.tsx": 1050,
  };
  const problems = checkSizes(counts, baseline, 1000);
  assert.equal(problems.length, 4, problems.join("\n"));
  assert.ok(problems.some((p) => p.includes("new_big.rs") && p.includes("exceeds 1000")));
  assert.ok(problems.some((p) => p.includes("grew.rs") && p.includes("grew past baseline")));
  assert.ok(problems.some((p) => p.includes("shrunk.tsx") && p.includes("remove from")));
  assert.ok(problems.some((p) => p.includes("deleted.tsx") && p.includes("stale baseline")));

  const clean = buildBaseline({ "crates/a/src/ok.rs": 500, "crates/a/src/big.rs": 1100 }, 1000);
  assert.deepEqual(clean, { "crates/a/src/big.rs": 1100 });
  assert.deepEqual(checkSizes({ "crates/a/src/ok.rs": 500, "crates/a/src/big.rs": 1100 }, clean, 1000), []);
});
