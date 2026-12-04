#!/usr/bin/env node
/*
 * Droppen UI audit — the executable half of `.claude/skills/ui-consistency`.
 *
 * Renders the fixture in `web/ui-audit/` with the real Vite/Tailwind setup and
 * the real production components, then measures computed styles and captures
 * screenshots with Playwright. It is a reporting tool by default; `--check`
 * turns the target invariants in `docs/ui-spec.md` into a pass/fail gate for
 * UI changes.
 *
 *   pnpm ui-audit                     # report + screenshots
 *   pnpm ui-audit --check             # fail on a spec violation
 *   pnpm ui-audit --url http://127.0.0.1:8700/settings
 *                                     # measure a running page (no fixture)
 *
 * Options:
 *   --out <dir>          where measurements/screenshots go (default /tmp/droppen-ui-audit-<date>)
 *   --theme <t>          light | dark | both (default both)
 *   --viewport <v>       desktop | mobile | both (default both)
 *   --channel <name>     Playwright browser channel, e.g. chrome (default: bundled Chromium)
 *   --fixture <f>        settings | devices | agents | new-chat | cloud-bar | connection-log | session-opening | no-copy | session-from-copy | welcome | desktop-app | updates | session-list | search-lazy-fold | acp-permission | tool-use | cross-session | mcp-notice | quota | accounts | both (default both: every fixture)
 *   --url <url>          skip the fixture and audit a running page
 *   --check              exit 1 if any target invariant fails
 *   --no-screenshots     skip writing PNG screenshots (all measurements and checks still run)
 *   --concurrency <n>    parallel theme×viewport workers (default 4)
 *   --dev                serve the fixture through Vite dev server instead of a prebuilt bundle
 */
import fs from "node:fs/promises";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { startStaticServer } from "../lib/static-server.mjs";
import { createSessionChecks } from "./checks/sessions.mjs";
import { createSettingsAndAccountsChecks } from "./checks/settings-and-accounts.mjs";
import { createShellAndCloudChecks } from "./checks/shell-and-cloud.mjs";
import { runPool } from "./lib/invariants.mjs";

const repo = path.resolve(fileURLToPath(new URL("../..", import.meta.url)));
const web = path.join(repo, "web");
const requireFromWeb = createRequire(path.join(web, "package.json"));
const requireFromE2e = createRequire(path.join(repo, "e2e/package.json"));

const argv = process.argv.slice(2);
const flag = (name, fallback) => {
  const i = argv.indexOf(`--${name}`);
  return i >= 0 && argv[i + 1] && !argv[i + 1].startsWith("--") ? argv[i + 1] : fallback;
};
const has = (name) => argv.includes(`--${name}`);
if (has("help")) {
  console.log(await fs.readFile(fileURLToPath(import.meta.url), "utf8").then((s) => s.split("*/")[0] + "*/"));
  process.exit(0);
}

const out = path.resolve(flag("out", `/tmp/droppen-ui-audit-${new Date().toISOString().slice(0, 10).replaceAll("-", "")}`));
const themes = flag("theme", "both") === "both" ? ["light", "dark"] : [flag("theme", "light")];
const VIEWPORTS = {
  desktop: { name: "desktop", width: 1440, height: 1000 },
  mobile: { name: "mobile", width: 390, height: 844 },
};
const viewportArg = flag("viewport", "both");
const views =
  viewportArg === "both"
    ? [VIEWPORTS.desktop, VIEWPORTS.mobile]
    : Object.hasOwn(VIEWPORTS, viewportArg)
      ? [VIEWPORTS[viewportArg]]
      : [];
if (!views.length) {
  console.error(`ui-audit: unknown --viewport "${viewportArg}" (desktop, mobile, or both)`);
  process.exit(2);
}
const channel = flag("channel", process.env.UI_AUDIT_CHANNEL ?? "");
const liveUrl = flag("url", "");
const check = has("check");
const screenshots = !has("no-screenshots");
const useDevServer = has("dev");
const concurrency = Math.max(1, Number.parseInt(flag("concurrency", "4"), 10) || 4);
const which = flag("fixture", "both");

await fs.mkdir(out, { recursive: true });

/** Start the fixture server (prebuilt static bundle by default; Vite dev server with `--dev`). */
let server = null;
let distDir = null;
let base = liveUrl;
if (!liveUrl) {
  if (useDevServer) {
    process.env.DROPPEN_DEV_PROXY ??= "http://127.0.0.1:9";
    const { createServer } = await import(pathToFileURL(requireFromWeb.resolve("vite")).href);
    server = await createServer({
      configFile: path.join(web, "vite.config.ts"),
      root: web,
      server: { host: "127.0.0.1", port: 0 },
    });
    await server.listen();
    const urls = server.resolvedUrls?.local ?? [];
    base = urls[0];
    if (!base) throw new Error("the Vite server did not report a local URL");
  } else {
    distDir = await fs.mkdtemp(path.join(os.tmpdir(), "droppen-ui-audit-dist-"));
    // Import sequentially: on Node 22, `@vitejs/plugin-react` (CJS) calls
    // `require("vite")` while `vite` (ESM) is still loading if `Promise.all`
    // races the two dynamic imports (`ERR_INTERNAL_ASSERTION`).
    const { build } = await import(pathToFileURL(requireFromWeb.resolve("vite")).href);
    const { default: react } = await import(pathToFileURL(requireFromWeb.resolve("@vitejs/plugin-react")).href);
    const { default: tailwindcss } = await import(pathToFileURL(requireFromWeb.resolve("@tailwindcss/vite")).href);
    await build({
      configFile: false,
      root: web,
      publicDir: path.join(web, "public"),
      plugins: [react(), tailwindcss()],
      worker: { format: "es" },
      resolve: { alias: [{ find: "@", replacement: path.join(web, "src") }] },
      build: {
        target: "esnext",
        outDir: distDir,
        emptyOutDir: true,
        rollupOptions: { input: path.join(web, "ui-audit/index.html") },
        minify: false,
        sourcemap: false,
        reportCompressedSize: false,
      },
      logLevel: "silent",
    });
    const staticServer = await startStaticServer(distDir);
    base = staticServer.base;
    server = staticServer;
  }
  console.log(`ui-audit: fixture at ${base}ui-audit/index.html`);
}

// The e2e workspace already pins Playwright; no second copy for an audit tool.
const { chromium } = requireFromE2e("@playwright/test");
const browser = await chromium.launch({ headless: true, ...(channel ? { channel } : {}) });

const results = [];
const failures = [];
const snap = (target, options) => (screenshots ? target.screenshot(options) : Promise.resolve());

const ctx = { base, out, results, failures, snap, liveUrl, browser };
const settingsChecks = createSettingsAndAccountsChecks(ctx);
const sessionChecks = createSessionChecks(ctx);
const shellChecks = createShellAndCloudChecks(ctx);

/** Declarative fixture schedule; `when` narrows a fixture to specific theme/viewport slices. */
const FIXTURES = [
  { name: "settings", run: settingsChecks.auditSettings },
  { name: "devices", run: settingsChecks.auditDevices },
  { name: "agents", run: settingsChecks.auditAgents },
  { name: "new-chat", run: sessionChecks.auditNewChat },
  { name: "cloud-bar", run: shellChecks.auditCloudBar },
  { name: "cloud-bar", run: shellChecks.auditCatchUp },
  { name: "connection-log", run: shellChecks.auditConnectionLog },
  { name: "session-opening", run: sessionChecks.auditSessionOpening },
  { name: "no-copy", run: sessionChecks.auditNoCopy },
  { name: "session-from-copy", run: sessionChecks.auditSessionFromCopy },
  { name: "welcome", run: shellChecks.auditWelcome },
  { name: "desktop-app", run: shellChecks.auditDesktopApp },
  { name: "session-list", run: sessionChecks.auditSessionList },
  { name: "updates", run: shellChecks.auditUpdates },
  { name: "acp-permission", run: sessionChecks.auditAcpPermission },
  { name: "tool-use", run: sessionChecks.auditToolUse },
  {
    name: "search-lazy-fold",
    when: (theme, view) => theme === "light" && view.name === "mobile",
    run: sessionChecks.auditSearchLazyFold,
  },
  { name: "cross-session", run: sessionChecks.auditCrossSession },
  { name: "mcp-notice", run: sessionChecks.auditMcpNotice },
  { name: "quota", run: settingsChecks.auditQuota },
  { name: "accounts", run: settingsChecks.auditAccounts },
];

try {
  if (liveUrl) {
    for (const view of views) await shellChecks.auditLive(view);
  } else {
    const selected = FIXTURES.filter((f) => which === "both" || which === f.name);
    const tasks = [];
    for (const theme of themes) {
      for (const view of views) {
        tasks.push(async () => {
          const context = await browser.newContext({
            viewport: { width: view.width, height: view.height },
            deviceScaleFactor: 1,
            hasTouch: view.name === "mobile",
            isMobile: view.name === "mobile",
          });
          try {
            for (const fixture of selected) {
              if (!fixture.when || fixture.when(theme, view)) {
                await fixture.run(theme, view, context);
              }
            }
          } finally {
            await context.close();
          }
        });
      }
    }
    await runPool(tasks, concurrency);
  }
} finally {
  await fs.writeFile(`${out}/measurements.json`, JSON.stringify(results, null, 2));
  const lines = [];
  if (check) {
    if (failures.length === 0) lines.push("ui-audit: PASS (all target invariants)");
    else {
      lines.push(`ui-audit: FAIL (${failures.length})`);
      for (const f of failures) lines.push(`  ✗ ${f.id} [${f.theme}/${f.viewport}] actual=${JSON.stringify(f.actual)} expected=${f.expected}`);
    }
  } else {
    lines.push("ui-audit: report only (pass --check to gate)");
  }
  lines.push(`ui-audit: ${out}`);
  await fs.writeFile(`${out}/report.txt`, lines.join("\n") + "\n");
  console.log(lines.join("\n"));
  await browser.close();
  if (server) await server.close();
  if (distDir) await fs.rm(distDir, { recursive: true, force: true });
  if (check && failures.length) process.exitCode = 1;
}
