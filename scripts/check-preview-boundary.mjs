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
import { existsSync, lstatSync, readdirSync, readFileSync, statSync } from "node:fs";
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

  // 4. Preview Wrangler config must stay strictly isolated (assets-only, no routes/bindings/vars).
  const wranglerConfigPath = join(root, "web/wrangler.preview.jsonc");
  if (existsSync(wranglerConfigPath)) {
    for (const err of validatePreviewWranglerConfig(readFileSync(wranglerConfigPath, "utf8"))) {
      problems.push(`web/wrangler.preview.jsonc: ${err}`);
    }
  } else if (existsSync(join(previewDir, "vite.preview.config.ts"))) {
    problems.push("web/wrangler.preview.jsonc: missing isolated preview Worker configuration");
  }

  return problems;
}

const ALLOWED_WRANGLER_KEYS = new Set([
  "name",
  "compatibility_date",
  "workers_dev",
  "preview_urls",
  "assets",
  "previews",
]);

const ALLOWED_ASSETS_KEYS = new Set(["directory", "not_found_handling"]);

function isPlainObject(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Strip `//` and `/* *\/` comments from JSONC while preserving string literals. */
function stripJsoncComments(text) {
  let out = "";
  let i = 0;
  let inString = false;
  while (i < text.length) {
    const ch = text[i];
    const next = text[i + 1];
    if (inString) {
      out += ch;
      if (ch === "\\" && i + 1 < text.length) {
        out += next;
        i += 2;
        continue;
      }
      if (ch === '"') inString = false;
      i += 1;
      continue;
    }
    if (ch === '"') {
      inString = true;
      out += ch;
      i += 1;
      continue;
    }
    if (ch === "/" && next === "/") {
      while (i < text.length && text[i] !== "\n") i += 1;
      continue;
    }
    if (ch === "/" && next === "*") {
      i += 2;
      while (i < text.length && !(text[i] === "*" && text[i + 1] === "/")) i += 1;
      i += 2;
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

/**
 * Validate `wrangler.preview.jsonc` against a strict allowlist:
 * - Worker `name` MUST be `"droppen-preview"`
 * - NO `routes`, `route`, `custom_domain`, `main`, `env`, `vars`, secrets, or bindings
 * - `assets` MUST be static-only (`directory: "./dist-preview"`, SPA fallback, no `binding`)
 * - `previews` MUST be `{}` (no overrides or bindings)
 */
export function validatePreviewWranglerConfig(rawJsonc) {
  const problems = [];
  let config;
  try {
    config = JSON.parse(stripJsoncComments(rawJsonc));
  } catch (err) {
    return [`invalid JSONC: ${err instanceof Error ? err.message : String(err)}`];
  }
  if (!isPlainObject(config)) {
    return ["root value must be a JSON object"];
  }

  for (const key of Object.keys(config)) {
    if (!ALLOWED_WRANGLER_KEYS.has(key)) {
      problems.push(`disallowed key "${key}" (preview Worker forbids routes, bindings, vars, secrets, and scripts)`);
    }
  }

  if (config.name !== "droppen-preview") {
    problems.push(`"name" must be "droppen-preview" (got ${JSON.stringify(config.name)})`);
  }
  if (typeof config.compatibility_date !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(config.compatibility_date)) {
    problems.push(`"compatibility_date" must be a YYYY-MM-DD date string`);
  }
  if (config.workers_dev !== true) {
    problems.push(`"workers_dev" must be true`);
  }
  if (config.preview_urls !== true) {
    problems.push(`"preview_urls" must be true`);
  }

  if (!isPlainObject(config.assets)) {
    problems.push(`"assets" must be an object`);
  } else {
    for (const key of Object.keys(config.assets)) {
      if (!ALLOWED_ASSETS_KEYS.has(key)) {
        problems.push(`disallowed "assets.${key}" (preview Worker forbids asset bindings and custom routing)`);
      }
    }
    if (config.assets.directory !== "./dist-preview") {
      problems.push(`"assets.directory" must be "./dist-preview" (got ${JSON.stringify(config.assets.directory)})`);
    }
    if (config.assets.not_found_handling !== "single-page-application") {
      problems.push(
        `"assets.not_found_handling" must be "single-page-application" (got ${JSON.stringify(config.assets.not_found_handling)})`,
      );
    }
  }

  if (!isPlainObject(config.previews) || Object.keys(config.previews).length !== 0) {
    problems.push(`"previews" must be an empty object {}`);
  }

  return problems;
}

const ALLOWED_DIST_ROOT_FILES = new Set(["index.html", "_headers", "robots.txt", "favicon.svg"]);
const ALLOWED_DIST_ROOT_DIRS = new Set(["assets"]);
const ALLOWED_DIST_ASSET_EXTENSIONS = new Set([
  ".js",
  ".mjs",
  ".css",
  ".woff2",
  ".svg",
  ".png",
  ".webp",
  ".jpg",
  ".jpeg",
  ".gif",
  ".ico",
]);

const FORBIDDEN_DIST_NAMES = new Set([
  "sw.js",
  "manifest.webmanifest",
  ".well-known",
  ".assetsignore",
  "_redirects",
  "_routes.json",
  "_worker.js",
  "tour",
  "splash",
  "og.png",
  "wrangler.toml",
  "wrangler.json",
  "wrangler.jsonc",
]);

const EXPECTED_PREVIEW_CSP = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "font-src 'self' data:",
  "connect-src 'self'",
  "worker-src 'self' blob:",
  "manifest-src 'none'",
  "frame-src 'none'",
  "frame-ancestors 'none'",
  "base-uri 'self'",
  "form-action 'self'",
  "object-src 'none'",
].join("; ");

export const EXPECTED_PREVIEW_HEADERS = [
  "/*",
  `  Content-Security-Policy: ${EXPECTED_PREVIEW_CSP}`,
  "  X-Robots-Tag: noindex, nofollow",
  "  Permissions-Policy: publickey-credentials-get=(), publickey-credentials-create=()",
  "  Referrer-Policy: no-referrer",
  "  Strict-Transport-Security: max-age=31536000; includeSubDomains",
  "  X-Content-Type-Options: nosniff",
  "",
].join("\n");

export const EXPECTED_PREVIEW_ROBOTS = "User-agent: *\nDisallow: /\n";

/**
 * Best-effort HTML tag attribute tokenizer into a lowercase-keyed map. Only
 * exact attribute names are recorded (so `data-src="x"` maps to `"data-src"`,
 * never `"src"`). Used as defense-in-depth linting only; the actual security
 * boundary is the byte-exact `_headers` CSP enforced by Cloudflare.
 */
export function parseHtmlAttributes(rawAttrs) {
  const attrs = new Map();
  const token = /(?:^|[\s/])([a-zA-Z_:][a-zA-Z0-9_.:-]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
  for (const m of rawAttrs.matchAll(token)) {
    const name = m[1].toLowerCase();
    const value = m[2] ?? m[3] ?? m[4] ?? "";
    if (!attrs.has(name)) attrs.set(name, value);
  }
  return attrs;
}

/**
 * Validate a built preview directory (`web/dist-preview` for `profile: "app"`,
 * `web/dist-preview-www` for `profile: "www"`) against a strict allowlist:
 * - For `profile: "app"` (default, 100% unchanged): only `index.html`,
 *   `_headers`, `robots.txt`, `favicon.svg`, and `assets/` are permitted at the
 *   root (blocking `_redirects`, `_routes.json`, `_worker.js`, `.assetsignore`,
 *   dotfiles, `sw.js`, `manifest.webmanifest`, `tour/`, `splash/`, `og.png`,
 *   and any unexpected files/directories).
 * - For `profile: "www"`: additionally allows a top-level `tour/` directory
 *   containing ONLY flat `.webp` regular files (no subdirectories, dotfiles,
 *   underscore files, symlinks, or other extensions). Every other rule matches
 *   the app profile.
 * - Inside `assets/`, only known static asset extensions are permitted;
 *   symlinks, dotfiles (`.*`), underscore control files (`_*`), and forbidden
 *   filenames are rejected anywhere in the tree.
 * - `_headers` and `robots.txt` must match `EXPECTED_PREVIEW_HEADERS` and
 *   `EXPECTED_PREVIEW_ROBOTS` byte-for-byte (same policy as the deploy gate).
 * - `index.html` undergoes a best-effort defense-in-depth regex/attribute scan
 *   for `<script>` `src`, `<meta http-equiv="refresh">`, hub meta, `<base>`,
 *   `<iframe>`, and `noindex, nofollow`. Because regex HTML scanning can be
 *   bypassed by HTML entities or comment tricks, the real enforcement boundary
 *   is the byte-exact `_headers` CSP (`script-src 'self'`, `connect-src 'self'`,
 *   `base-uri 'self'`) enforced by Cloudflare and verified live via curl.
 */
export function validatePreviewDist(distDir, options = {}) {
  const profile = options?.profile ?? "app";
  if (profile !== "app" && profile !== "www") {
    return [`unknown preview dist profile: ${String(profile)}`];
  }

  const problems = [];
  if (!existsSync(distDir) || !lstatSync(distDir).isDirectory()) {
    return [`preview dist directory does not exist: ${distDir}`];
  }

  const walkAssets = (dir) => {
    for (const entry of readdirSync(dir)) {
      const full = join(dir, entry);
      const rel = relative(distDir, full).replaceAll("\\", "/");
      const st = lstatSync(full);
      if (st.isSymbolicLink()) {
        problems.push(`${rel}: symlinks are forbidden in preview dist`);
        continue;
      }
      if (FORBIDDEN_DIST_NAMES.has(entry.toLowerCase())) {
        problems.push(`${rel}: forbidden file or directory in preview dist`);
        continue;
      }
      if (entry.startsWith(".")) {
        problems.push(`${rel}: dotfiles are forbidden in preview dist`);
        continue;
      }
      if (entry.startsWith("_")) {
        problems.push(`${rel}: underscore control files are forbidden under assets/`);
        continue;
      }
      if (st.isDirectory()) {
        walkAssets(full);
      } else if (!st.isFile()) {
        problems.push(`${rel}: non-regular file is forbidden in preview dist`);
      } else {
        const dot = entry.lastIndexOf(".");
        const ext = dot >= 0 ? entry.slice(dot).toLowerCase() : "";
        if (!ALLOWED_DIST_ASSET_EXTENSIONS.has(ext)) {
          problems.push(`${rel}: disallowed asset file extension "${ext || "(none)"}" in preview dist`);
        }
      }
    }
  };

  const walkTour = (dir) => {
    for (const entry of readdirSync(dir)) {
      const full = join(dir, entry);
      const rel = relative(distDir, full).replaceAll("\\", "/");
      const st = lstatSync(full);
      if (st.isSymbolicLink()) {
        problems.push(`${rel}: symlinks are forbidden in preview dist`);
        continue;
      }
      if (FORBIDDEN_DIST_NAMES.has(entry.toLowerCase())) {
        problems.push(`${rel}: forbidden file or directory in preview dist`);
        continue;
      }
      if (entry.startsWith(".")) {
        problems.push(`${rel}: dotfiles are forbidden in preview dist`);
        continue;
      }
      if (entry.startsWith("_")) {
        problems.push(`${rel}: underscore control files are forbidden under tour/`);
        continue;
      }
      if (st.isDirectory()) {
        problems.push(`${rel}: subdirectories are forbidden under tour/ (only flat .webp files allowed)`);
        continue;
      }
      if (!st.isFile()) {
        problems.push(`${rel}: non-regular file is forbidden in preview dist`);
        continue;
      }
      const dot = entry.lastIndexOf(".");
      const ext = dot >= 0 ? entry.slice(dot).toLowerCase() : "";
      if (ext !== ".webp") {
        problems.push(`${rel}: disallowed extension "${ext || "(none)"}" under tour/ (only .webp allowed)`);
      }
    }
  };

  for (const entry of readdirSync(distDir)) {
    const full = join(distDir, entry);
    const st = lstatSync(full);
    if (st.isSymbolicLink()) {
      problems.push(`${entry}: symlinks are forbidden in preview dist`);
      continue;
    }
    const isAllowedWwwTourDir = profile === "www" && entry === "tour" && st.isDirectory();
    if (!isAllowedWwwTourDir && FORBIDDEN_DIST_NAMES.has(entry.toLowerCase())) {
      problems.push(`${entry}: forbidden file or directory in preview dist`);
      continue;
    }
    if (entry.startsWith(".")) {
      problems.push(`${entry}: dotfiles are forbidden in preview dist`);
      continue;
    }
    if (st.isDirectory()) {
      if (isAllowedWwwTourDir) {
        walkTour(full);
        continue;
      }
      if (!ALLOWED_DIST_ROOT_DIRS.has(entry)) {
        problems.push(
          `${entry}: disallowed top-level directory in preview dist (only ${profile === "www" ? "assets/ and tour/" : "assets/"} is allowed)`,
        );
        continue;
      }
      walkAssets(full);
    } else if (st.isFile()) {
      if (!ALLOWED_DIST_ROOT_FILES.has(entry)) {
        problems.push(`${entry}: disallowed top-level file in preview dist`);
      }
    } else {
      problems.push(`${entry}: non-regular file is forbidden in preview dist`);
    }
  }

  const indexPath = join(distDir, "index.html");
  if (!existsSync(indexPath)) {
    problems.push("missing index.html");
  } else {
    const html = readFileSync(indexPath, "utf8");
    const htmlNoComments = html.replace(/<!--[\s\S]*?-->/g, "");

    let hasNoindexMeta = false;
    for (const match of htmlNoComments.matchAll(/<meta\b([^>]*)>/gi)) {
      const attrs = parseHtmlAttributes(match[1] ?? "");
      const name = (attrs.get("name") ?? "").trim().toLowerCase();
      const httpEquiv = (attrs.get("http-equiv") ?? "").trim().toLowerCase();
      const content = (attrs.get("content") ?? "").trim().toLowerCase();
      if (name === "droppen-hub" || name === "rh-hub") {
        problems.push("index.html must not contain a droppen-hub or rh-hub meta tag");
      }
      if (httpEquiv === "refresh") {
        problems.push('index.html must not contain <meta http-equiv="refresh">');
      }
      if (name === "robots" && /^noindex\s*,\s*nofollow$/.test(content)) {
        hasNoindexMeta = true;
      }
    }
    if (!hasNoindexMeta) {
      problems.push('index.html must include <meta name="robots" content="noindex, nofollow" />');
    }

    if (/<(?:base|iframe)\b/i.test(htmlNoComments)) {
      problems.push("index.html must not contain <base> or <iframe> tags");
    }

    let scriptPairCount = 0;
    for (const match of htmlNoComments.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script\s*>/gi)) {
      scriptPairCount += 1;
      const attrs = parseHtmlAttributes(match[1] ?? "");
      const body = (match[2] ?? "").trim();
      const src = attrs.get("src")?.trim() ?? "";
      if (!attrs.has("src") || !src) {
        problems.push("index.html must not contain inline <script> tags without a src attribute");
      } else if (!/^(?:\.?\/)?assets\/[a-zA-Z0-9._/-]+$/.test(src) || src.includes("..")) {
        problems.push(`index.html <script> src must be a local assets/ path (got "${src}")`);
      }
      if (body.length > 0) {
        problems.push("index.html <script> tags must not contain inline body content");
      }
    }
    const openScriptCount = [...htmlNoComments.matchAll(/<script\b[^>]*>/gi)].length;
    if (openScriptCount !== scriptPairCount) {
      problems.push("index.html contains an unclosed or malformed <script> tag");
    }
  }

  const headersPath = join(distDir, "_headers");
  if (!existsSync(headersPath)) {
    problems.push("missing _headers");
  } else {
    const headers = readFileSync(headersPath, "utf8");
    if (headers !== EXPECTED_PREVIEW_HEADERS) {
      problems.push("_headers does not match the exact preview security policy");
    }
  }

  const robotsPath = join(distDir, "robots.txt");
  if (!existsSync(robotsPath)) {
    problems.push("missing robots.txt");
  } else {
    const robots = readFileSync(robotsPath, "utf8");
    if (robots !== EXPECTED_PREVIEW_ROBOTS) {
      problems.push("robots.txt does not match the exact preview crawler policy");
    }
  }

  return problems;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const args = process.argv.slice(2);
  const distIdx = args.indexOf("--dist");
  if (distIdx !== -1) {
    const targetDir = args[distIdx + 1];
    if (!targetDir) {
      console.error("usage: check-preview-boundary.mjs --dist <dir> [--profile app|www]");
      process.exit(2);
    }
    let profile = "app";
    const profileIdx = args.indexOf("--profile");
    if (profileIdx !== -1) {
      const value = args[profileIdx + 1];
      if (value !== "app" && value !== "www") {
        console.error(`invalid --profile "${value ?? ""}" (expected "app" or "www")`);
        process.exit(2);
      }
      profile = value;
    }
    const problems = validatePreviewDist(resolve(targetDir), { profile });
    if (problems.length) {
      console.error(problems.join("\n"));
      console.error(`\n${problems.length} preview dist (${profile}) violation(s).`);
      process.exit(1);
    }
    console.log(`preview dist (${profile}): ok`);
    process.exit(0);
  }

  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const problems = checkPreviewBoundary(root);
  if (problems.length) {
    console.error(problems.join("\n"));
    console.error(`\n${problems.length} preview boundary violation(s).`);
    process.exit(1);
  }
  console.log("preview boundary: ok");
}
