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
 *   --fixture <f>        settings | settings-view | devices | agents | new-chat | cloud-bar | connection-log | session-opening | no-copy | session-from-copy | welcome | desktop-app | updates | session-list | search-lazy-fold | acp-permission | tool-use | message-images | composer | queue-restart | transcript-cards | session-mobile | cross-session | mcp-notice | quota | accounts | voice | voice-recording | mcp | list | overlays | canvas | both (default both: every fixture)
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
import { createMcpCheck } from "./checks/mcp.mjs";
import { createListCheck } from "./checks/list.mjs";
import { createRailHintCheck } from "./checks/rail-hint.mjs";
import { createSessionChecks } from "./checks/sessions.mjs";
import { createSettingsAndAccountsChecks } from "./checks/settings-and-accounts.mjs";
import { createSettingsViewCheck } from "./checks/settings-view.mjs";
import { createShellAndCloudChecks } from "./checks/shell-and-cloud.mjs";
import { createVoiceRecordingCheck } from "./checks/voice-recording.mjs";
import { createOverlaysCheck } from "./checks/overlays.mjs";
import { createCanvasCheck } from "./checks/canvas.mjs";
import { createSessionFontScaleCheck } from "./checks/session-font-scale.mjs";
import { createSetupCornersCheck } from "./checks/setup-corners.mjs";
import { createQueuedListCheck } from "./checks/queued-list.mjs";
import { runPool } from "./lib/invariants.mjs";

const repo = path.resolve(fileURLToPath(new URL("../..", import.meta.url)));
const web = path.join(repo, "web");

export const VIEWPORTS = {
  desktop: { name: "desktop", width: 1440, height: 1000 },
  mobile: { name: "mobile", width: 390, height: 844 },
};

/** Extract a single-line error reason from any thrown value. */
export function formatErrorReason(err) {
  if (err instanceof Error) {
    const firstLine = (err.message || "").split("\n")[0]?.trim();
    if (firstLine) return firstLine;
    return err.name || "Error";
  }
  if (typeof err === "string") {
    const firstLine = err.split("\n")[0]?.trim();
    if (firstLine) return firstLine;
  }
  try {
    return JSON.stringify(err) ?? String(err);
  } catch {
    return String(err);
  }
}

/** Build a clear step identifier for crash diagnostics. */
export function formatStepName(fixture) {
  if (fixture.step) return fixture.step;
  const fnName = typeof fixture.run === "function" ? fixture.run.name : "";
  if (fnName && fnName !== "run" && fnName !== fixture.name) {
    return `${fixture.name} (${fnName})`;
  }
  return fixture.name;
}

function formatScope(entry) {
  if (entry.theme && entry.viewport) return ` [${entry.theme}/${entry.viewport}]`;
  if (entry.viewport) return ` [${entry.viewport}]`;
  if (entry.theme) return ` [${entry.theme}]`;
  return "";
}

/** Build the final summary lines written to `report.txt` and stdout. */
export function formatAuditSummary({ check, failures, errors, out }) {
  const lines = [];
  if (errors.length > 0) {
    const stepWord = errors.length === 1 ? "step" : "steps";
    if (check && failures.length > 0) {
      const failWord = failures.length === 1 ? "invariant failure" : "invariant failures";
      lines.push(`ui-audit: ERROR (${errors.length} ${stepWord} crashed, ${failures.length} ${failWord})`);
    } else {
      lines.push(`ui-audit: ERROR (${errors.length} ${stepWord} crashed)`);
    }
    for (const e of errors) {
      lines.push(`  ! ${e.step}${formatScope(e)}: ${e.reason}`);
    }
    if (check && failures.length > 0) {
      for (const f of failures) {
        lines.push(`  ✗ ${f.id} [${f.theme}/${f.viewport}] actual=${JSON.stringify(f.actual)} expected=${f.expected}`);
      }
    }
  } else if (check) {
    if (failures.length === 0) lines.push("ui-audit: PASS (all target invariants)");
    else {
      lines.push(`ui-audit: FAIL (${failures.length})`);
      for (const f of failures) {
        lines.push(`  ✗ ${f.id} [${f.theme}/${f.viewport}] actual=${JSON.stringify(f.actual)} expected=${f.expected}`);
      }
    }
  } else {
    lines.push("ui-audit: report only (pass --check to gate)");
  }
  lines.push(`ui-audit: ${out}`);
  return lines;
}

/**
 * Execute all scheduled audit steps (live URL or fixture matrix), capture any
 * synchronous or asynchronous step crashes without falsely reporting PASS,
 * write `measurements.json` and `report.txt`, and return the exit status.
 */
export async function runAudit({
  out,
  themes,
  views,
  liveUrl = "",
  check = false,
  concurrency = 4,
  which = "both",
  browser,
  fixtures = [],
  auditLive,
  results = [],
  failures = [],
  log = console.log,
  errorLog = console.error,
}) {
  const errors = [];
  const recordError = (meta, err) => {
    errors.push({
      ...meta,
      reason: formatErrorReason(err),
      error: err,
    });
  };
  const runStep = async (meta, fn) => {
    try {
      await fn();
    } catch (err) {
      recordError(meta, err);
    }
  };

  try {
    if (liveUrl) {
      for (const view of views) {
        await runStep({ step: "live (auditLive)", viewport: view.name }, () => auditLive(view));
      }
    } else {
      const selected = fixtures.filter((f) => which === "both" || which === f.name);
      const tasks = [];
      for (const theme of themes) {
        for (const view of views) {
          tasks.push(async () => {
            let context;
            try {
              context = await browser.newContext({
                viewport: { width: view.width, height: view.height },
                deviceScaleFactor: 1,
                hasTouch: view.name === "mobile",
                isMobile: view.name === "mobile",
              });
            } catch (err) {
              recordError({ step: "browser.newContext", theme, viewport: view.name }, err);
              return;
            }
            try {
              for (const fixture of selected) {
                await runStep({ step: formatStepName(fixture), theme, viewport: view.name }, async () => {
                  if (!fixture.when || fixture.when(theme, view)) {
                    await fixture.run(theme, view, context);
                  }
                });
              }
            } finally {
              try {
                await context.close();
              } catch (err) {
                recordError({ step: "browser.context.close", theme, viewport: view.name }, err);
              }
            }
          });
        }
      }
      await runPool(tasks, concurrency);
    }
  } catch (err) {
    if (err instanceof AggregateError) {
      for (const inner of err.errors) recordError({ step: "runner" }, inner);
    } else {
      recordError({ step: "runner" }, err);
    }
  } finally {
    await fs.writeFile(`${out}/measurements.json`, JSON.stringify(results, null, 2));
    const lines = formatAuditSummary({ check, failures, errors, out });
    await fs.writeFile(`${out}/report.txt`, lines.join("\n") + "\n");
    log(lines.join("\n"));
    for (const e of errors) {
      const detail = e.error instanceof Error && e.error.stack ? e.error.stack : e.reason;
      errorLog(`ui-audit: ERROR in ${e.step}${formatScope(e)}: ${detail}`);
    }
  }

  const exitCode = errors.length > 0 || (check && failures.length > 0) ? 1 : 0;
  return { results, failures, errors, exitCode };
}

async function main(argv = process.argv.slice(2)) {
  const flag = (name, fallback) => {
    const i = argv.indexOf(`--${name}`);
    return i >= 0 && argv[i + 1] && !argv[i + 1].startsWith("--") ? argv[i + 1] : fallback;
  };
  const has = (name) => argv.includes(`--${name}`);
  if (has("help")) {
    console.log(await fs.readFile(fileURLToPath(import.meta.url), "utf8").then((s) => s.split("*/")[0] + "*/"));
    return;
  }

  const out = path.resolve(flag("out", `/tmp/droppen-ui-audit-${new Date().toISOString().slice(0, 10).replaceAll("-", "")}`));
  const themes = flag("theme", "both") === "both" ? ["light", "dark"] : [flag("theme", "light")];
  const viewportArg = flag("viewport", "both");
  const views =
    viewportArg === "both"
      ? [VIEWPORTS.desktop, VIEWPORTS.mobile]
      : Object.hasOwn(VIEWPORTS, viewportArg)
        ? [VIEWPORTS[viewportArg]]
        : [];
  if (!views.length) {
    console.error(`ui-audit: unknown --viewport "${viewportArg}" (desktop, mobile, or both)`);
    process.exitCode = 2;
    return;
  }
  const channel = flag("channel", process.env.UI_AUDIT_CHANNEL ?? "");
  const liveUrl = flag("url", "");
  const check = has("check");
  const screenshots = !has("no-screenshots");
  const useDevServer = has("dev");
  const concurrency = Math.max(1, Number.parseInt(flag("concurrency", "4"), 10) || 4);
  const which = flag("fixture", "both");

  await fs.mkdir(out, { recursive: true });

  const requireFromWeb = createRequire(path.join(web, "package.json"));
  const requireFromE2e = createRequire(path.join(repo, "e2e/package.json"));

  /** Start the fixture server (prebuilt static bundle by default; Vite dev server with `--dev`). */
  let server = null;
  let distDir = null;
  let browser = null;
  let base = liveUrl;

  try {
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
    browser = await chromium.launch({ headless: true, ...(channel ? { channel } : {}) });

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
      { name: "settings-view", run: createSettingsViewCheck(ctx) },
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
      { name: "permission-pending", run: sessionChecks.auditPermissionPending },
      { name: "tool-use", run: sessionChecks.auditToolUse },
      { name: "message-images", run: sessionChecks.auditMessageImages },
      { name: "composer", run: sessionChecks.auditComposerLayout },
      { name: "queue-restart", run: sessionChecks.auditQueueRestart },
      { name: "queued-list", run: createQueuedListCheck(ctx) },
      { name: "transcript-cards", run: sessionChecks.auditTranscriptCards },
      { name: "session-mobile", run: sessionChecks.auditSessionMobile },
      {
        name: "search-lazy-fold",
        when: (theme, view) => theme === "light" && view.name === "mobile",
        run: sessionChecks.auditSearchLazyFold,
      },
      { name: "cross-session", run: sessionChecks.auditCrossSession },
      { name: "mcp-notice", run: sessionChecks.auditMcpNotice },
      { name: "quota", run: settingsChecks.auditQuota },
      { name: "accounts", run: settingsChecks.auditAccounts },
      { name: "voice", run: settingsChecks.auditVoice },
      { name: "voice-recording", run: createVoiceRecordingCheck(ctx) },
      { name: "mcp", run: createMcpCheck(ctx) },
      { name: "list", run: createListCheck(ctx) },
      // A hover hint belongs to the desktop rail; a phone has no hover.
      { name: "rail-hint", when: (theme, view) => view.name === "desktop", run: createRailHintCheck(ctx) },
      { name: "overlays", run: createOverlaysCheck(ctx) },
      { name: "canvas", run: createCanvasCheck(ctx) },
      { name: "session-font-scale", run: createSessionFontScaleCheck(ctx) },
      { name: "setup-corners", run: createSetupCornersCheck(ctx) },
      { name: "sidebar-groups", run: sessionChecks.auditSidebarGroups },
    ];

    const { exitCode } = await runAudit({
      out,
      themes,
      views,
      liveUrl,
      check,
      concurrency,
      which,
      browser,
      fixtures: FIXTURES,
      auditLive: shellChecks.auditLive,
      results,
      failures,
    });
    if (exitCode !== 0) process.exitCode = exitCode;
  } finally {
    const cleanupErrors = [];
    if (browser) {
      try {
        await browser.close();
      } catch (err) {
        cleanupErrors.push(["browser.close", err]);
      }
    }
    if (server) {
      try {
        await server.close();
      } catch (err) {
        cleanupErrors.push(["server.close", err]);
      }
    }
    if (distDir) {
      try {
        await fs.rm(distDir, { recursive: true, force: true });
      } catch (err) {
        cleanupErrors.push(["distDir.rm", err]);
      }
    }
    for (const [step, err] of cleanupErrors) {
      const detail = err instanceof Error && err.stack ? err.stack : formatErrorReason(err);
      console.error(`ui-audit: ERROR in ${step}: ${detail}`);
      process.exitCode = 1;
    }
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  main().catch((err) => {
    const detail = err instanceof Error && err.stack ? err.stack : formatErrorReason(err);
    console.error(`ui-audit: ERROR in startup: ${detail}`);
    process.exitCode = 1;
  });
}
