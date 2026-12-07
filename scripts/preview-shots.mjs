#!/usr/bin/env node
/**
 * One-command preview screenshot runner (`pnpm preview:shots`).
 *
 * Captures clean screenshots across a scenario × theme × viewport matrix using
 * real Playwright browser viewports (`1440×1000` desktop and `390×844` mobile,
 * never framed CSS emulation) and writes PNGs strictly outside the repository
 * tree so working copies never accumulate binary artifacts.
 *
 * Usage:
 *   pnpm preview:shots [--scenario id[,id]] [--group name[,name]]
 *                      [--theme light|dark|all] [--viewport desktop|mobile|all]
 *                      [--lang en|zh-CN|zh-TW|ja] [--chrome]
 *                      [--out /path/outside/repo] [--workers 1..4]
 *                      [--skip-build] [--url http://127.0.0.1:5181]
 */
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
export const REPO_ROOT = path.resolve(__dirname, "..");

export const VIEWPORT_PRESETS = {
  desktop: { width: 1440, height: 1000 },
  mobile: { width: 390, height: 844 },
};

export const VALID_THEMES = ["light", "dark"];
export const VALID_VIEWPORTS = ["desktop", "mobile"];
export const VALID_LANGS = ["en", "zh-CN", "zh-TW", "ja"];

const STRICT_PREVIEW_CSP = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "font-src 'self' data:",
  "connect-src 'self'",
  "frame-src 'none'",
  "frame-ancestors 'none'",
].join("; ");

const MIME_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".webp": "image/webp",
  ".woff2": "font/woff2",
  ".json": "application/json; charset=utf-8",
};

/**
 * Parse scenario `{ id, group, cloud }` records directly from
 * `web/fixtures/scenarios/meta.ts` so this CLI needs no build/transpile step.
 */
export function loadScenarioCatalog(repoRoot = REPO_ROOT) {
  const metaPath = path.join(repoRoot, "web/fixtures/scenarios/meta.ts");
  const source = fs.readFileSync(metaPath, "utf8");
  const entries = [];
  const blockRe = /\{\s*id:\s*"([^"]+)"[\s\S]*?group:\s*"([^"]+)"[\s\S]*?\}/g;
  for (const match of source.matchAll(blockRe)) {
    const id = match[1];
    const group = match[2];
    const block = match[0];
    entries.push({ id, group, cloud: /\bcloud:\s*true\b/.test(block) });
  }
  return entries;
}

function splitList(raw) {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

function resolveRealPathPreservingMissing(targetPath) {
  const abs = path.resolve(targetPath);
  const missingSegments = [];
  let cursor = abs;
  while (true) {
    if (fs.existsSync(cursor)) {
      const realExisting = fs.realpathSync(cursor);
      return missingSegments.length > 0
        ? path.join(realExisting, ...missingSegments.reverse())
        : realExisting;
    }
    const parent = path.dirname(cursor);
    if (parent === cursor) return abs;
    missingSegments.push(path.basename(cursor));
    cursor = parent;
  }
}

function isRelativeInside(baseDir, candidateDir) {
  const rel = path.relative(baseDir, candidateDir);
  return rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
}

/**
 * Return true if `candidatePath` is inside (or equal to) `repoRoot`, checking
 * both the lexical path and the symlink-resolved realpath so symlink escapes
 * into the repository are rejected.
 */
export function isPathInsideRepo(candidatePath, repoRoot = REPO_ROOT) {
  const lexicalRepo = path.resolve(repoRoot);
  const lexicalCandidate = path.resolve(candidatePath);
  if (isRelativeInside(lexicalRepo, lexicalCandidate)) return true;

  const realRepo = resolveRealPathPreservingMissing(lexicalRepo);
  const realCandidate = resolveRealPathPreservingMissing(lexicalCandidate);
  return isRelativeInside(realRepo, realCandidate);
}

/**
 * Validate a captured page's errors, external requests, and preview diagnostics.
 * Throws a descriptive error listing every finding so `preview:shots` fails
 * non-zero whenever any mock gap or blocked request occurs.
 */
export function assertCleanCapture({ errors = [], externalRequests = [], diagnostics = [] }) {
  const problems = [];
  if (externalRequests.length > 0) {
    problems.push(`External requests detected: ${externalRequests.join(", ")}`);
  }
  if (diagnostics.length > 0) {
    const formatted = diagnostics.map(
      (d) => `[${d.kind ?? "diagnostic"}] ${d.detail ?? d.message ?? String(d)} (${d.message ?? ""})`,
    );
    problems.push(`Preview diagnostics detected (${diagnostics.length}): ${formatted.join(" | ")}`);
  }
  if (errors.length > 0) {
    problems.push(`Console/page errors: ${errors.join(" | ")}`);
  }
  if (problems.length > 0) {
    throw new Error(problems.join(" ; "));
  }
}

/**
 * Resolve output directory and reject any path inside the repository root.
 * When `requested` is omitted, creates a fresh directory under `os.tmpdir()`.
 */
export function resolveOutDir(requested, repoRoot = REPO_ROOT) {
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const target = requested
    ? path.resolve(requested)
    : path.join(os.tmpdir(), `droppen-preview-shots-${stamp}`);
  if (isPathInsideRepo(target, repoRoot)) {
    throw new Error(
      `Refusing --out inside repository (${target}). Pass a directory outside ${path.resolve(repoRoot)} (e.g. /tmp/preview-shots).`,
    );
  }
  return target;
}

export function parsePreviewShotsArgs(argv, catalog = loadScenarioCatalog()) {
  const scenarioSet = new Set();
  const groupSet = new Set();
  const themes = [];
  const viewports = [];
  let lang = "en";
  let chrome = false;
  let out = null;
  let workers = 2;
  let skipBuild = false;
  let url = null;
  let help = false;

  const takeValue = (flag, idx) => {
    const next = argv[idx + 1];
    if (!next || next.startsWith("--")) {
      throw new Error(`Missing value for ${flag}`);
    }
    return next;
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") {
      help = true;
      continue;
    }
    if (arg === "--chrome") {
      chrome = true;
      continue;
    }
    if (arg === "--skip-build") {
      skipBuild = true;
      continue;
    }
    if (arg === "--scenario") {
      for (const id of splitList(takeValue(arg, i))) scenarioSet.add(id);
      i += 1;
      continue;
    }
    if (arg.startsWith("--scenario=")) {
      for (const id of splitList(arg.slice("--scenario=".length))) scenarioSet.add(id);
      continue;
    }
    if (arg === "--group") {
      for (const g of splitList(takeValue(arg, i))) groupSet.add(g);
      i += 1;
      continue;
    }
    if (arg.startsWith("--group=")) {
      for (const g of splitList(arg.slice("--group=".length))) groupSet.add(g);
      continue;
    }
    if (arg === "--theme") {
      themes.push(...splitList(takeValue(arg, i)));
      i += 1;
      continue;
    }
    if (arg.startsWith("--theme=")) {
      themes.push(...splitList(arg.slice("--theme=".length)));
      continue;
    }
    if (arg === "--viewport") {
      viewports.push(...splitList(takeValue(arg, i)));
      i += 1;
      continue;
    }
    if (arg.startsWith("--viewport=")) {
      viewports.push(...splitList(arg.slice("--viewport=".length)));
      continue;
    }
    if (arg === "--lang") {
      lang = takeValue(arg, i);
      i += 1;
      continue;
    }
    if (arg.startsWith("--lang=")) {
      lang = arg.slice("--lang=".length);
      continue;
    }
    if (arg === "--out") {
      out = takeValue(arg, i);
      i += 1;
      continue;
    }
    if (arg.startsWith("--out=")) {
      out = arg.slice("--out=".length);
      continue;
    }
    if (arg === "--workers") {
      workers = Number.parseInt(takeValue(arg, i), 10);
      i += 1;
      continue;
    }
    if (arg.startsWith("--workers=")) {
      workers = Number.parseInt(arg.slice("--workers=".length), 10);
      continue;
    }
    if (arg === "--url") {
      url = takeValue(arg, i);
      i += 1;
      continue;
    }
    if (arg.startsWith("--url=")) {
      url = arg.slice("--url=".length);
      continue;
    }
    throw new Error(`Unknown option: ${arg}`);
  }

  if (help) {
    return { help: true };
  }

  const validScenarioIds = new Set(catalog.map((c) => c.id));
  const validGroups = new Set(catalog.map((c) => c.group));

  for (const id of scenarioSet) {
    if (!validScenarioIds.has(id)) {
      throw new Error(`Unknown --scenario "${id}". Valid scenarios: ${[...validScenarioIds].join(", ")}`);
    }
  }
  for (const g of groupSet) {
    if (!validGroups.has(g)) {
      throw new Error(`Unknown --group "${g}". Valid groups: ${[...validGroups].join(", ")}`);
    }
  }

  let scenarios;
  if (scenarioSet.size === 0 && groupSet.size === 0) {
    scenarios = catalog.map((c) => c.id);
  } else {
    const picked = new Set(scenarioSet);
    for (const item of catalog) {
      if (groupSet.has(item.group)) picked.add(item.id);
    }
    scenarios = catalog.map((c) => c.id).filter((id) => picked.has(id));
  }

  const resolvedThemes =
    themes.length === 0 || themes.includes("all") ? [...VALID_THEMES] : [...new Set(themes)];
  for (const t of resolvedThemes) {
    if (!VALID_THEMES.includes(t)) {
      throw new Error(`Invalid --theme "${t}". Expected light, dark, or all.`);
    }
  }

  const resolvedViewports =
    viewports.length === 0 || viewports.includes("all")
      ? [...VALID_VIEWPORTS]
      : [...new Set(viewports)];
  for (const v of resolvedViewports) {
    if (!VALID_VIEWPORTS.includes(v)) {
      throw new Error(`Invalid --viewport "${v}". Expected desktop, mobile, or all.`);
    }
  }

  if (!VALID_LANGS.includes(lang)) {
    throw new Error(`Invalid --lang "${lang}". Expected one of: ${VALID_LANGS.join(", ")}`);
  }

  if (!Number.isInteger(workers) || workers < 1 || workers > 4) {
    throw new Error(`Invalid --workers "${workers}". Expected an integer between 1 and 4.`);
  }

  return {
    help: false,
    scenarios,
    themes: resolvedThemes,
    viewports: resolvedViewports,
    lang,
    chrome,
    out,
    workers,
    skipBuild,
    url,
  };
}

export function buildCaptureMatrix(parsed) {
  const jobs = [];
  for (const scenario of parsed.scenarios) {
    for (const theme of parsed.themes) {
      for (const viewport of parsed.viewports) {
        jobs.push({
          scenario,
          theme,
          viewport,
          lang: parsed.lang,
          chrome: parsed.chrome,
          filename: `${scenario}-${theme}-${viewport}.png`,
        });
      }
    }
  }
  return jobs;
}

function printHelp(catalog) {
  const groups = [...new Set(catalog.map((c) => c.group))].join(", ");
  console.log(`Usage: pnpm preview:shots [options]

Options:
  --scenario <id[,id]>     Scenario ID(s) to capture (repeatable; default: all ${catalog.length} scenarios)
  --group <name[,name]>    Capture all scenarios in group(s): ${groups}
  --theme <light|dark|all> Color theme(s) (default: all -> light + dark)
  --viewport <desktop|mobile|all>
                           Real Playwright viewport(s): desktop 1440x1000, mobile 390x844 (default: all)
  --lang <en|zh-CN|zh-TW|ja>
                           UI language (default: en)
  --chrome                 Keep the floating PreviewBar visible (default: hidden via chrome=0)
  --out <dir>              Output directory OUTSIDE this repo (default: /tmp/droppen-preview-shots-<ts>)
  --workers <1..4>         Parallel browser contexts (default: 2, max: 4)
  --skip-build             Reuse existing web/dist-preview without rebuilding
  --url <baseUrl>          Capture against an already-running preview URL
  -h, --help               Show this help`);
}

function loadPlaywright(repoRoot = REPO_ROOT) {
  const candidates = [
    path.join(repoRoot, "e2e/package.json"),
    path.join(repoRoot, "web/package.json"),
    path.join(repoRoot, "package.json"),
  ];
  for (const pkgJson of candidates) {
    if (!fs.existsSync(pkgJson)) continue;
    const req = createRequire(pkgJson);
    for (const modName of ["@playwright/test", "playwright"]) {
      try {
        const mod = req(modName);
        if (mod?.chromium) return mod.chromium;
      } catch {
        // try next
      }
    }
  }
  throw new Error(
    "Could not resolve Playwright (@playwright/test or playwright). Run `pnpm install` inside a Playwright-enabled environment or CI.",
  );
}

function startStaticServer(distDir) {
  const server = http.createServer((req, res) => {
    const rawPath = (req.url || "/").split("?", 1)[0];
    let safeRel;
    try {
      safeRel = decodeURIComponent(rawPath);
    } catch {
      res.writeHead(400);
      res.end("bad request");
      return;
    }
    const candidate = path.resolve(distDir, safeRel === "/" ? "index.html" : safeRel.replace(/^\/+/, ""));
    const rel = path.relative(distDir, candidate);
    let filePath =
      rel.startsWith("..") || path.isAbsolute(rel) || !fs.existsSync(candidate) || fs.statSync(candidate).isDirectory()
        ? path.join(distDir, "index.html")
        : candidate;
    if (!fs.existsSync(filePath)) {
      res.writeHead(404);
      res.end("not found");
      return;
    }
    const ext = path.extname(filePath).toLowerCase();
    res.writeHead(200, {
      "content-type": MIME_TYPES[ext] || "application/octet-stream",
      "content-security-policy": STRICT_PREVIEW_CSP,
      "cache-control": "no-store",
    });
    fs.createReadStream(filePath).pipe(res);
  });
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") {
        reject(new Error("Failed to bind preview static server"));
        return;
      }
      resolve({ server, baseUrl: `http://127.0.0.1:${addr.port}` });
    });
  });
}

async function runCli(argv) {
  const catalog = loadScenarioCatalog();
  const parsed = parsePreviewShotsArgs(argv, catalog);
  if (parsed.help) {
    printHelp(catalog);
    return;
  }

  const outDir = resolveOutDir(parsed.out, REPO_ROOT);
  const jobs = buildCaptureMatrix(parsed);
  if (jobs.length === 0) {
    throw new Error("No capture jobs matched the given filters.");
  }

  let baseUrl = parsed.url ? parsed.url.replace(/\/+$/, "") : null;
  let staticServer = null;

  if (!baseUrl) {
    const distDir = path.join(REPO_ROOT, "web/dist-preview");
    if (!parsed.skipBuild || !fs.existsSync(path.join(distDir, "index.html"))) {
      console.log("[preview:shots] building web/dist-preview...");
      const build = spawnSync("pnpm", ["build:preview"], {
        cwd: REPO_ROOT,
        stdio: "inherit",
      });
      if (build.status !== 0) {
        throw new Error(`pnpm build:preview failed with exit code ${build.status ?? 1}`);
      }
    }
    const started = await startStaticServer(distDir);
    staticServer = started.server;
    baseUrl = started.baseUrl;
  }

  fs.mkdirSync(outDir, { recursive: true });
  const chromium = loadPlaywright(REPO_ROOT);
  const browser = await chromium.launch();
  const results = new Array(jobs.length);
  const failures = [];
  let cursor = 0;

  const captureOne = async (job) => {
    const t0 = Date.now();
    const size = VIEWPORT_PRESETS[job.viewport];
    const context = await browser.newContext({
      viewport: size,
      deviceScaleFactor: 2,
      colorScheme: job.theme,
    });
    const page = await context.newPage();
    const errors = [];
    const externalRequests = [];

    page.on("pageerror", (err) => {
      // `error-boundary` intentionally throws to exercise AppErrorBoundary
      if (job.scenario === "error-boundary" && String(err?.message).includes("AppErrorBoundary")) return;
      errors.push(`pageerror: ${err?.message ?? String(err)}`);
    });
    page.on("console", (msg) => {
      if (msg.type() !== "error") return;
      const text = msg.text();
      if (job.scenario === "error-boundary" && text.includes("AppErrorBoundary")) return;
      errors.push(`console.error: ${text}`);
    });
    page.on("request", (req) => {
      const reqUrl = req.url();
      if (
        !reqUrl.startsWith(baseUrl) &&
        !reqUrl.startsWith("data:") &&
        !reqUrl.startsWith("blob:")
      ) {
        externalRequests.push(reqUrl);
      }
    });

    try {
      const targetUrl = `${baseUrl}/?scenario=${encodeURIComponent(job.scenario)}&theme=${job.theme}&lang=${encodeURIComponent(job.lang)}&chrome=${job.chrome ? 1 : 0}`;
      await page.goto(targetUrl, { waitUntil: "networkidle", timeout: 30_000 });
      await page.waitForFunction(
        () => (document.getElementById("root")?.textContent?.trim().length ?? 0) > 0,
        { timeout: 15_000 },
      );
      await page.evaluate(() => (document.fonts ? document.fonts.ready : Promise.resolve()));
      await page.waitForTimeout(350);

      const pageDiagnostics = await page.evaluate(() => {
        const raw = document.documentElement.dataset.previewDiagnostics;
        if (!raw) return [];
        try {
          const parsed = JSON.parse(raw);
          return Array.isArray(parsed) ? parsed : [{ kind: "diagnostic", detail: raw, message: raw }];
        } catch {
          return [{ kind: "diagnostic", detail: raw, message: raw }];
        }
      });

      assertCleanCapture({
        errors,
        externalRequests,
        diagnostics: pageDiagnostics,
      });

      const filePath = path.join(outDir, job.filename);
      await page.screenshot({ path: filePath });
      const elapsedMs = Date.now() - t0;
      console.log(
        `[preview:shots] ok ${job.filename} (${size.width}x${size.height}, ${job.theme}, ${elapsedMs}ms)`,
      );
      return {
        scenario: job.scenario,
        theme: job.theme,
        viewport: job.viewport,
        width: size.width,
        height: size.height,
        file: filePath,
        elapsedMs,
        externalRequests: 0,
      };
    } finally {
      await context.close();
    }
  };

  try {
    const workerCount = Math.min(parsed.workers, jobs.length);
    await Promise.all(
      Array.from({ length: workerCount }, async () => {
        while (cursor < jobs.length) {
          const index = cursor++;
          const job = jobs[index];
          try {
            results[index] = await captureOne(job);
          } catch (err) {
            const message = err instanceof Error ? err.message : String(err);
            console.error(`[preview:shots] FAIL ${job.filename}: ${message}`);
            failures.push({ job: job.filename, message });
          }
        }
      }),
    );
  } finally {
    await browser.close();
    staticServer?.close();
  }

  const manifest = {
    generatedAt: new Date().toISOString(),
    outDir,
    total: jobs.length,
    passed: jobs.length - failures.length,
    failed: failures.length,
    captures: results.filter(Boolean),
    failures,
  };
  fs.writeFileSync(path.join(outDir, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`, "utf8");

  console.log(
    `[preview:shots] done: ${manifest.passed}/${manifest.total} screenshots written to ${outDir}`,
  );
  if (failures.length > 0) {
    throw new Error(`${failures.length} screenshot capture(s) failed`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  runCli(process.argv.slice(2)).catch((err) => {
    console.error(`[preview:shots] error: ${err instanceof Error ? err.message : String(err)}`);
    process.exitCode = 1;
  });
}
