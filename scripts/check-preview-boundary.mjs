#!/usr/bin/env node
/**
 * Preview isolation & hygiene gate (`pnpm check:preview`).
 *
 * Enforces three invariants so the standalone frontend preview can never leak
 * into the production web bundle, bypass OpenAPI schema checking, or introduce
 * non-synthetic user data into the open-source repository:
 *
 * 1. Production isolation: nothing under `web/src/**` may import from
 *    `web/fixtures/**` or `web/preview/**` (static import/export, dynamic
 *    `import()`, or `require()`).
 * 2. Strict typing under `web/fixtures/**`: no `as any`, `as unknown as`,
 *    `@ts-ignore`, or `@ts-nocheck` escape hatches that could mask OpenAPI
 *    schema drift. (`@ts-expect-error` is permitted only in `*.typecheck.ts`.)
 * 3. Synthetic email hygiene under `web/fixtures/**` and `web/preview/**`:
 *    every email literal must use a reserved synthetic domain
 *    (`.example`, `.example.com`, `.example.org`, `.example.net`,
 *    `.example.test`, or `.test`).
 */
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const IMPORT =
  /(?:^|[\s;])(?:import|export)\s[^'"`]*?from\s*["']([^"']+)["']|(?:^|[\s;(=,!])import\s*\(\s*["']([^"']+)["']\s*\)|(?:^|[\s;])import\s*["']([^"']+)["']|(?:^|[^\w$.])require(?:\.resolve)?\s*\(\s*["']([^"']+)["']\s*\)/gm;

const EMAIL = /\b[a-zA-Z0-9._%+-]+@([a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+)\b/g;

const SYNTHETIC_EMAIL_SUFFIXES = [
  ".example",
  ".example.com",
  ".example.org",
  ".example.net",
  ".example.test",
  ".test",
];

const SYNTHETIC_EMAIL_EXACT = new Set([
  "example.com",
  "example.org",
  "example.net",
  "example.test",
]);

function walkFiles(dir, pattern = /\.(ts|tsx|mts|js|mjs)$/) {
  if (!existsSync(dir)) return [];
  const out = [];
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) out.push(...walkFiles(full, pattern));
    else if (pattern.test(name)) out.push(full);
  }
  return out;
}

function stripComments(text) {
  return text
    .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, " "))
    .replace(/(?<![:\\])\/\/[^\n]*/g, "");
}

function importsIn(text) {
  const cleaned = stripComments(text);
  return [...cleaned.matchAll(IMPORT)].map((m) => m[1] ?? m[2] ?? m[3] ?? m[4]);
}

const inside = (path, dir) => path === dir || path.startsWith(dir + sep);

function isSyntheticDomain(domain) {
  const lower = domain.toLowerCase();
  if (SYNTHETIC_EMAIL_EXACT.has(lower)) return true;
  return SYNTHETIC_EMAIL_SUFFIXES.some((suffix) => lower.endsWith(suffix));
}

function lineNumber(text, index) {
  return text.slice(0, index).split("\n").length;
}

/** Return every preview boundary or hygiene violation under `root`, as readable lines. */
export function checkPreviewBoundary(root) {
  const problems = [];
  const fixturesDir = join(root, "web/fixtures");
  const previewDir = join(root, "web/preview");

  // 1. web/src must never import web/fixtures or web/preview.
  for (const file of walkFiles(join(root, "web/src"))) {
    const raw = readFileSync(file, "utf8");
    for (const spec of importsIn(raw)) {
      const target = spec.startsWith(".") ? resolve(dirname(file), spec) : null;
      const forbiddenTarget =
        target !== null && (inside(target, fixturesDir) || inside(target, previewDir));
      const forbiddenBare =
        /(?:^|\/)(?:fixtures|preview)(?:\/|$)/.test(spec) &&
        !spec.startsWith("@/") &&
        (spec.includes("../fixtures") ||
          spec.includes("../preview") ||
          spec.startsWith("web/fixtures") ||
          spec.startsWith("web/preview"));
      if (forbiddenTarget || forbiddenBare) {
        problems.push(
          `${relative(root, file)}: imports "${spec}" — production web/src must not depend on web/fixtures or web/preview`,
        );
      }
    }
  }

  // 2. No type-checking escape hatches under web/fixtures.
  for (const file of walkFiles(fixturesDir)) {
    const raw = readFileSync(file, "utf8");
    const rel = relative(root, file);
    const cleaned = stripComments(raw);
    for (const m of cleaned.matchAll(/\bas\s+any\b/g)) {
      problems.push(`${rel}:${lineNumber(cleaned, m.index)}: forbidden "as any" in web/fixtures`);
    }
    for (const m of cleaned.matchAll(/\bas\s+unknown\s+as\b/g)) {
      problems.push(`${rel}:${lineNumber(cleaned, m.index)}: forbidden "as unknown as" in web/fixtures`);
    }
    for (const m of raw.matchAll(/@ts-(ignore|nocheck)\b/g)) {
      problems.push(`${rel}:${lineNumber(raw, m.index)}: forbidden "${m[0]}" in web/fixtures`);
    }
    if (!rel.endsWith(".typecheck.ts")) {
      for (const m of raw.matchAll(/@ts-expect-error\b/g)) {
        problems.push(
          `${rel}:${lineNumber(raw, m.index)}: "@ts-expect-error" is allowed only in *.typecheck.ts files`,
        );
      }
    }
  }

  // 3. Email literals in web/fixtures and web/preview must use synthetic domains.
  for (const dir of [fixturesDir, previewDir]) {
    for (const file of walkFiles(dir, /\.(ts|tsx|mts|js|mjs|json|html)$/)) {
      const raw = readFileSync(file, "utf8");
      const rel = relative(root, file);
      for (const m of raw.matchAll(EMAIL)) {
        const domain = m[1];
        if (!isSyntheticDomain(domain)) {
          problems.push(
            `${rel}:${lineNumber(raw, m.index)}: non-synthetic email "${m[0]}" — use *.example.test or *.example.com`,
          );
        }
      }
    }
  }

  return problems;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const problems = checkPreviewBoundary(root);
  if (problems.length) {
    console.error(problems.join("\n"));
    console.error(`\n${problems.length} preview boundary violation(s).`);
    process.exit(1);
  }
  console.log("preview boundary: ok");
}
