#!/usr/bin/env node
/**
 * Module-size ratchet for Rust (`crates/`, `desktop/`) and Web (`web/src/`).
 *
 * Enforces a 1,000-LOC production ceiling on every new file while locking
 * existing oversized files at their recorded baseline in
 * `scripts/module-size-baseline.json` (no file may grow past its ceiling, and
 * entries for deleted or shrunk files must be removed so the ratchet tightens).
 */
import { readFileSync, readdirSync, statSync, writeFileSync, existsSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_MAX_LOC = 1000;
const BASELINE_REL = "scripts/module-size-baseline.json";

const SKIP_DIRS = new Set(["target", "node_modules", ".git", "dist", "dist-preview", "dist-preview-www"]);
const RUST_TEST_FILE_RE = /(?:^|\/)(?:tests\.rs|test_harness\.rs|test_support\.rs|link_sim\.rs|vectors\.rs|v3_regressions\.rs|provider_tests\/.*|tests\/.*|[^/]+_tests\.rs)$/;
const WEB_EXEMPT_RE = /^web\/src\/(?:api\/.*schema\.d\.ts|i18n\/.*)$/;

function walkFiltered(dir, match) {
  if (!existsSync(dir)) return [];
  const out = [];
  for (const name of readdirSync(dir)) {
    if (SKIP_DIRS.has(name)) continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) out.push(...walkFiltered(path, match));
    else if (match(name, path)) out.push(path);
  }
  return out;
}

/** Count Rust production lines (stopping before an inline top-level `#[cfg(test)] mod tests { ... }` block). */
export function countRustProdLoc(source) {
  const match = /^#\[cfg\(test\)\]\s*\r?\n(?:pub(?:\([^)]*\))?\s+)?mod\s+tests\s*\{/m.exec(source);
  const prod = match ? source.slice(0, match.index) : source;
  return prod.length === 0 ? 0 : prod.replace(/\r?\n$/, "").split(/\r?\n/).length;
}

/** Count lines in a TypeScript/TSX file. */
export function countWebLoc(source) {
  return source.length === 0 ? 0 : source.replace(/\r?\n$/, "").split(/\r?\n/).length;
}

/** Measure all tracked production files under `root`, returning `{ relPath -> loc }`. */
export function measureRepo(root) {
  const counts = {};

  for (const dir of ["crates", "desktop"]) {
    const abs = join(root, dir);
    if (!existsSync(abs)) continue;
    for (const file of walkFiltered(abs, (name) => name.endsWith(".rs"))) {
      const rel = relative(root, file).replaceAll("\\", "/");
      if (RUST_TEST_FILE_RE.test(rel)) continue;
      counts[rel] = countRustProdLoc(readFileSync(file, "utf8"));
    }
  }

  const webSrc = join(root, "web/src");
  if (existsSync(webSrc)) {
    for (const file of walkFiltered(webSrc, (name) => name.endsWith(".ts") || name.endsWith(".tsx"))) {
      const rel = relative(root, file).replaceAll("\\", "/");
      if (WEB_EXEMPT_RE.test(rel)) continue;
      counts[rel] = countWebLoc(readFileSync(file, "utf8"));
    }
  }

  return counts;
}

/**
 * Validate `counts` against `baseline` and `maxLoc`.
 * Returns an array of human-readable problem strings (empty means pass).
 */
export function checkSizes(counts, baseline, maxLoc = DEFAULT_MAX_LOC) {
  const problems = [];

  for (const [rel, loc] of Object.entries(counts).sort(([a], [b]) => a.localeCompare(b))) {
    if (loc <= maxLoc) continue;
    if (!(rel in baseline)) {
      problems.push(`${rel}: ${loc} LOC exceeds ${maxLoc}-LOC limit (split before merging; do not add new baseline entries)`);
    } else if (loc > baseline[rel]) {
      problems.push(`${rel}: ${loc} LOC grew past baseline ceiling ${baseline[rel]} (+${loc - baseline[rel]} LOC)`);
    }
  }

  for (const [rel, ceiling] of Object.entries(baseline).sort(([a], [b]) => a.localeCompare(b))) {
    if (!(rel in counts)) {
      problems.push(`${rel}: stale baseline entry (file removed — delete from ${BASELINE_REL})`);
    } else if (counts[rel] <= maxLoc) {
      problems.push(`${rel}: now ${counts[rel]} LOC (<= ${maxLoc}) — remove from ${BASELINE_REL} to lock in the improvement`);
    } else if (ceiling <= maxLoc) {
      problems.push(`${rel}: invalid baseline ceiling ${ceiling} <= ${maxLoc}`);
    }
  }

  return problems;
}

/** Build a fresh sorted baseline object for all files currently above `maxLoc`. */
export function buildBaseline(counts, maxLoc = DEFAULT_MAX_LOC) {
  const out = {};
  for (const [rel, loc] of Object.entries(counts).sort(([a], [b]) => a.localeCompare(b))) {
    if (loc > maxLoc) out[rel] = loc;
  }
  return out;
}

const isMain = process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const root = resolve(fileURLToPath(import.meta.url), "../..");
  const baselinePath = join(root, BASELINE_REL);
  const counts = measureRepo(root);

  if (process.argv.includes("--write-baseline")) {
    const data = {
      maxLoc: DEFAULT_MAX_LOC,
      files: buildBaseline(counts, DEFAULT_MAX_LOC),
    };
    writeFileSync(baselinePath, `${JSON.stringify(data, null, 2)}\n`);
    console.log(`module-size baseline written: ${Object.keys(data.files).length} file(s) > ${DEFAULT_MAX_LOC} LOC`);
    process.exit(0);
  }

  if (!existsSync(baselinePath)) {
    console.error(`module-size: missing ${BASELINE_REL}`);
    process.exit(1);
  }
  const parsed = JSON.parse(readFileSync(baselinePath, "utf8"));
  const maxLoc = typeof parsed.maxLoc === "number" ? parsed.maxLoc : DEFAULT_MAX_LOC;
  const baseline = parsed.files ?? {};
  const problems = checkSizes(counts, baseline, maxLoc);
  if (problems.length > 0) {
    console.error(`module-size: ${problems.length} violation(s):`);
    for (const p of problems) console.error(`  - ${p}`);
    process.exit(1);
  }
  console.log(
    `module-size: ok (${Object.keys(counts).length} production files checked, ${Object.keys(baseline).length} grandfathered > ${maxLoc} LOC)`,
  );
}
