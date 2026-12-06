#!/usr/bin/env node
/**
 * Preview isolation & hygiene gate (`pnpm check:preview`).
 *
 * Enforces three invariants so the standalone frontend preview can never leak
 * into the production web bundle, bypass OpenAPI schema checking, or introduce
 * non-synthetic user data into the open-source repository:
 *
 * 1. Production isolation: nothing under `web/src/**` (TS/JS/JSX/MTS/CTS/CJS/MJS
 *    or CSS) may reference `web/fixtures/**` or `web/preview/**` via relative
 *    imports, `@/` alias traversal, Vite root-absolute paths, dynamic/template
 *    `import()`, `require()`, `import.meta.glob()`, `new URL(..., import.meta.url)`,
 *    or CSS `@import` / `@source` / `url()` (excluding `@source not`).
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

const STATIC_OR_DYNAMIC_IMPORT =
  /(?:^|[\s;])(?:import|export)\s[^'"`]*?from\s*["']([^"']+)["']|(?:^|[\s;(=,!])import\s*\(\s*["'`]([^"'`]+)["'`]\s*(?:,|\))|(?:^|[\s;])import\s*["']([^"']+)["']|(?:^|[^\w$.])require(?:\.resolve)?\s*\(\s*["'`]([^"'`]+)["'`]\s*\)/gm;

const IMPORT_META_GLOB = /\bimport\.meta\.glob\s*\(\s*(\[[\s\S]*?\]|["'`][^"'`]+["'`])/gm;
const NEW_URL_IMPORT_META = /\bnew\s+URL\s*\(\s*["'`]([^"'`]+)["'`]\s*,\s*import\.meta\.url\s*,?\s*\)/gm;
const STRING_LITERAL = /["'`]([^"'`]+)["'`]/g;

const CSS_IMPORT = /@import\s+(?:url\(\s*)?(?:["']([^"']+)["']|([^)"'\s;]+))\s*\)?/gm;
const CSS_SOURCE = /@source\s+(?!not\b)["']([^"']+)["']/gm;
const CSS_URL = /\burl\(\s*(?:["']([^"']+)["']|([^)"'\s]+))\s*\)/gm;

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

function walkFiles(dir, pattern = /\.(ts|tsx|mts|cts|js|jsx|mjs|cjs)$/) {
  if (!existsSync(dir)) return [];
  const out = [];
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) out.push(...walkFiles(full, pattern));
    else if (pattern.test(name)) out.push(full);
  }
  return out;
}

/** Strip `//` and `/* *\/` comments while keeping string and template literals intact (e.g. globs like `"../fixtures/**\/*.ts"`). */
function stripJsComments(text) {
  let out = "";
  let i = 0;
  const n = text.length;
  while (i < n) {
    const ch = text[i];
    const next = text[i + 1];
    if (ch === "'" || ch === '"' || ch === "`") {
      const quote = ch;
      out += ch;
      i += 1;
      while (i < n) {
        const c = text[i];
        out += c;
        if (c === "\\" && i + 1 < n) {
          out += text[i + 1];
          i += 2;
          continue;
        }
        i += 1;
        if (c === quote) break;
      }
      continue;
    }
    if (ch === "/" && next === "/") {
      while (i < n && text[i] !== "\n") {
        out += " ";
        i += 1;
      }
      continue;
    }
    if (ch === "/" && next === "*") {
      out += "  ";
      i += 2;
      while (i < n && !(text[i] === "*" && text[i + 1] === "/")) {
        out += text[i] === "\n" ? "\n" : " ";
        i += 1;
      }
      if (i + 1 < n) {
        out += "  ";
        i += 2;
      }
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

function stripCssComments(text) {
  return text.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, " "));
}

function referencesInJs(text) {
  const cleaned = stripJsComments(text);
  const specs = [];
  for (const m of cleaned.matchAll(STATIC_OR_DYNAMIC_IMPORT)) {
    specs.push(m[1] ?? m[2] ?? m[3] ?? m[4]);
  }
  for (const m of cleaned.matchAll(IMPORT_META_GLOB)) {
    const firstArg = m[1] ?? "";
    for (const lit of firstArg.matchAll(STRING_LITERAL)) {
      specs.push(lit[1]);
    }
  }
  for (const m of cleaned.matchAll(NEW_URL_IMPORT_META)) {
    specs.push(m[1]);
  }
  return specs;
}

function referencesInCss(text) {
  const cleaned = stripCssComments(text);
  const specs = new Set();
  for (const m of cleaned.matchAll(CSS_IMPORT)) {
    specs.add(m[1] ?? m[2]);
  }
  for (const m of cleaned.matchAll(CSS_SOURCE)) {
    specs.add(m[1]);
  }
  for (const m of cleaned.matchAll(CSS_URL)) {
    specs.add(m[1] ?? m[2]);
  }
  return [...specs];
}

/** Expand a single level of `{a,b}` glob brace alternatives for static path checks. */
function expandBraces(spec) {
  const match = /\{([^{}]+)\}/.exec(spec);
  if (!match) return [spec];
  const prefix = spec.slice(0, match.index);
  const suffix = spec.slice(match.index + match[0].length);
  return match[1].split(",").flatMap((alt) => expandBraces(`${prefix}${alt.trim()}${suffix}`));
}

const inside = (path, dir) => path === dir || path.startsWith(dir + sep);

function resolveSpecifierTargets(rawSpec, filePath, root) {
  const webRoot = join(root, "web");
  const webSrcDir = join(root, "web/src");
  const trimmed = rawSpec.trim().replace(/^!+/, "");
  if (!trimmed) return [];
  if (/^(?:data:|https?:|mailto:|blob:|#)/i.test(trimmed)) return [];

  const noQuery = trimmed.split(/[?#]/, 1)[0] ?? "";
  if (!noQuery) return [];
  const normalizedExpr = noQuery.replace(/\$\{[^}]*\}/g, "__expr__");

  const targets = [];
  for (const variant of expandBraces(normalizedExpr)) {
    if (variant.startsWith("@/")) {
      targets.push(resolve(webSrcDir, variant.slice(2)));
    } else if (variant.startsWith("/")) {
      targets.push(resolve(webRoot, variant.slice(1)));
    } else if (variant.startsWith(".")) {
      targets.push(resolve(dirname(filePath), variant));
    } else if (variant.startsWith("web/fixtures") || variant.startsWith("web/preview")) {
      targets.push(resolve(root, variant));
    }
  }
  return targets;
}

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

  // 1. web/src (code and CSS) must never reference web/fixtures or web/preview.
  for (const file of walkFiles(join(root, "web/src"), /\.(ts|tsx|mts|cts|js|jsx|mjs|cjs|css)$/)) {
    const raw = readFileSync(file, "utf8");
    const specs = file.endsWith(".css") ? referencesInCss(raw) : referencesInJs(raw);
    for (const spec of specs) {
      const targets = resolveSpecifierTargets(spec, file, root);
      const violates = targets.some((target) => inside(target, fixturesDir) || inside(target, previewDir));
      if (violates) {
        problems.push(
          `${relative(root, file)}: references "${spec}" — production web/src must not depend on web/fixtures or web/preview`,
        );
      }
    }
  }

  // 2. No type-checking escape hatches under web/fixtures.
  for (const file of walkFiles(fixturesDir)) {
    const raw = readFileSync(file, "utf8");
    const rel = relative(root, file);
    const cleaned = stripJsComments(raw);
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
    for (const file of walkFiles(dir, /\.(ts|tsx|mts|cts|js|jsx|mjs|cjs|json|html)$/)) {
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
