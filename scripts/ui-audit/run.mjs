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
 *   --fixture <f>        settings | devices | agents | new-chat | cloud-bar | connection-log | session-opening | no-copy | session-from-copy | welcome | desktop-app | updates | session-list | search-lazy-fold | acp-permission | tool-use | cross-session | quota | accounts | both (default both: every fixture)
 *   --url <url>          skip the fixture and audit a running page
 *   --check              exit 1 if any target invariant fails
 *   --no-screenshots     skip writing PNG screenshots (all measurements and checks still run)
 *   --concurrency <n>    parallel theme×viewport workers (default 4)
 *   --dev                serve the fixture through Vite dev server instead of a prebuilt bundle
 */
import { createRequire } from "node:module";
import { createServer as createHttpServer } from "node:http";
import { fileURLToPath, pathToFileURL } from "node:url";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";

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
const runSettings = which === "both" || which === "settings";
const runDevices = which === "both" || which === "devices";
const runAgents = which === "both" || which === "agents";
const runNewChat = which === "both" || which === "new-chat";
const runCloudBar = which === "both" || which === "cloud-bar";
const runConnectionLog = which === "both" || which === "connection-log";
const runSessionOpening = which === "both" || which === "session-opening";
const runNoCopy = which === "both" || which === "no-copy";
const runSessionFromCopy = which === "both" || which === "session-from-copy";
const runWelcome = which === "both" || which === "welcome";
const runDesktopApp = which === "both" || which === "desktop-app";
const runSessionList = which === "both" || which === "session-list";
const runSearchLazyFold = which === "both" || which === "search-lazy-fold";
const runUpdates = which === "both" || which === "updates";
const runAcpPermission = which === "both" || which === "acp-permission";
const runToolUse = which === "both" || which === "tool-use";
const runCrossSession = which === "both" || which === "cross-session";
const runQuota = which === "both" || which === "quota";
const runAccounts = which === "both" || which === "accounts";

await fs.mkdir(out, { recursive: true });

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".ico": "image/x-icon",
  ".woff2": "font/woff2",
  ".woff": "font/woff",
  ".ttf": "font/ttf",
  ".txt": "text/plain; charset=utf-8",
};

/** Start a minimal in-memory cached static file server for the prebuilt fixture. */
async function startStaticServer(rootDir) {
  const fileCache = new Map();
  const httpServer = createHttpServer(async (req, res) => {
    try {
      const urlPath = new URL(req.url ?? "/", "http://127.0.0.1").pathname;
      const rel = decodeURIComponent(urlPath).replace(/^\/+/, "");
      const filePath = path.resolve(rootDir, rel);
      if (!filePath.startsWith(rootDir + path.sep) && filePath !== rootDir) {
        res.statusCode = 403;
        res.end();
        return;
      }
      let entry = fileCache.get(filePath);
      if (!entry) {
        const body = await fs.readFile(filePath);
        const type = MIME[path.extname(filePath).toLowerCase()] ?? "application/octet-stream";
        entry = { body, type };
        fileCache.set(filePath, entry);
      }
      res.setHeader("Content-Type", entry.type);
      res.setHeader("Cache-Control", "public, max-age=3600");
      res.end(entry.body);
    } catch {
      res.statusCode = 404;
      res.end();
    }
  });
  await new Promise((resolve, reject) => {
    httpServer.once("error", reject);
    httpServer.listen(0, "127.0.0.1", resolve);
  });
  const addr = httpServer.address();
  return {
    base: `http://127.0.0.1:${addr.port}/`,
    close: () => new Promise((resolve) => httpServer.close(resolve)),
  };
}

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

/** Capture a screenshot unless `--no-screenshots` was passed (measurements still run). */
const snap = (target, options) => (screenshots ? target.screenshot(options) : Promise.resolve());

/** Run async tasks with bounded concurrency. */
async function runPool(tasks, limit) {
  let next = 0;
  const workers = Array.from({ length: Math.min(limit, tasks.length) }, async () => {
    while (next < tasks.length) {
      const i = next++;
      await tasks[i]();
    }
  });
  await Promise.all(workers);
}

/** Everything measured on one page load. */
async function measure(page) {
  return page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const style = (e) => {
      if (!e) return null;
      const s = getComputedStyle(e);
      return {
        font: s.fontFamily,
        size: s.fontSize,
        weight: s.fontWeight,
        line: s.lineHeight,
        color: s.color,
        bg: s.backgroundColor,
        border: s.borderColor,
        borderW: s.borderWidth,
        radius: s.borderRadius,
        padding: s.padding,
        outline: `${s.outlineWidth} ${s.outlineStyle} ${s.outlineColor}`,
        outlineColor: s.outlineColor,
        outlineOffset: s.outlineOffset,
        shadow: s.boxShadow,
        transition: s.transition,
        transform: s.transform,
        opacity: s.opacity,
      };
    };
    const root = document.querySelector("[data-audit-row]")?.closest("body") ?? document.body;
    const rows = [...document.querySelectorAll("[data-audit-row]")].map((r) => ({
      id: r.dataset.auditRow,
      rect: rect(r),
      label: style(r.querySelector("[data-audit-label] > div")),
      hint: style(r.querySelector("[data-audit-label] > div:nth-child(2)")),
      control: rect(r.querySelector("[data-audit-control]")),
    }));
    const trigger = document.querySelector('[data-audit-row="model"] button');
    const effort = document.querySelector('[data-audit-row="effort"] button');
    const empty = document.querySelector('[data-audit-row="empty"] button');
    const input = document.querySelector('[data-audit-row="name"] input');
    const activeTab = document.querySelector('[data-audit-row="grouping"] [data-active]');
    const visible = (e) => e && e.getBoundingClientRect().width > 0;
    const borders = [...root.querySelectorAll("button,input,[role=tab],[role=listbox],[role=option]")]
      .filter(visible)
      .map((e) => ({ tag: e.tagName, radius: getComputedStyle(e).borderRadius, shadow: getComputedStyle(e).boxShadow }))
      .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !x.shadow.includes("inset")));
    return {
      rows,
      header: rect(document.querySelector("header")),
      sectionTitle: rect(document.querySelector("h2")),
      trigger: { rect: rect(trigger), style: style(trigger) },
      effort: { style: style(effort) },
      input: { rect: rect(input), style: style(input) },
      activeTab: { rect: rect(activeTab), style: style(activeTab), focus: activeTab?.matches(":focus-visible") ?? null },
      switchTrack: rect(document.querySelector("[data-audit-switch-track]")),
      switchButton: rect(document.querySelector("[data-audit-switch]")),
      checkboxBox: rect(document.querySelector("[data-audit-checkbox]")),
      checkboxBoxStyle: style(document.querySelector("[data-audit-checkbox]")),
      checkboxCheck: (() => {
        const svg = document.querySelector("[data-audit-checkbox] svg");
        return svg ? { opacity: getComputedStyle(svg).opacity, color: getComputedStyle(svg).color } : null;
      })(),
      pageBg: getComputedStyle(document.body).backgroundColor,
      triggerAttrs: trigger ? Object.fromEntries([...trigger.attributes].map((a) => [a.name, a.value])) : null,
      chevronClass: trigger?.querySelector("svg")?.getAttribute("class") ?? null,
      invalidBorders: borders,
    };
  });
}

async function auditSettings(theme, view, context) {
  const page = await context.newPage();
  await page.goto(`${base}ui-audit/index.html?fixture=settings&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(200);

  // Keyboard focus, as a keyboard user gets it.
  await page.locator('[data-audit-row="name"] input').focus();
  const inputFocus = await page.evaluate(() => {
    const e = document.querySelector('[data-audit-row="name"] input');
    const s = getComputedStyle(e);
    return { focusVisible: e.matches(":focus-visible"), width: s.outlineWidth, style: s.outlineStyle, color: s.outlineColor, offset: s.outlineOffset };
  });
  await page.locator('[data-audit-row="grouping"] [data-active]').focus();
  const tabFocus = await page.evaluate(() => {
    const e = document.querySelector('[data-audit-row="grouping"] [data-active]');
    const s = getComputedStyle(e);
    return { focusVisible: e.matches(":focus-visible"), width: s.outlineWidth, style: s.outlineStyle, color: s.outlineColor, offset: s.outlineOffset, bg: s.backgroundColor };
  });
  await page.locator('[data-audit-row="checkbox"] [data-audit-checkbox]').focus();
  await page.waitForTimeout(200);
  const checkboxFocus = await page.evaluate(() => {
    const box = document.querySelector('[data-audit-row="checkbox"] [data-audit-checkbox]');
    const s = box ? getComputedStyle(box) : null;
    return {
      focusVisible: box?.matches(":focus-visible") ?? null,
      width: s?.outlineWidth ?? null,
      style: s?.outlineStyle ?? null,
      color: s?.outlineColor ?? null,
      offset: s?.outlineOffset ?? null,
    };
  });

  const before = await measure(page);

  const trigger = page.locator('[data-audit-row="model"] button');
  const baseBorder = await trigger.evaluate((e) => getComputedStyle(e).borderColor);
  await trigger.hover();
  await page.waitForTimeout(200);
  const hoverBorder = await trigger.evaluate((e) => getComputedStyle(e).borderColor);
  await trigger.click();
  await page.waitForTimeout(250);
  // Move the highlight off the selected row: a selected row must stay
  // distinguishable from an unhighlighted normal one, not only while focused.
  await page.keyboard.press("ArrowDown");
  await page.waitForTimeout(150);
  const open = await page.evaluate(() => {
    const style = (e) => {
      const s = getComputedStyle(e);
      return { font: s.fontFamily, size: s.fontSize, color: s.color, bg: s.backgroundColor, padding: s.padding, radius: s.borderRadius, transform: s.transform, borderLeft: `${s.borderLeftWidth} ${s.borderLeftColor}` };
    };
    const rect = (e) => {
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const lists = [...document.querySelectorAll('[role="listbox"]')];
    const list = lists.at(-1);
    const options = [...(list?.querySelectorAll('[role="option"]') ?? [])];
    const selected = options.find((o) => o.hasAttribute("data-selected"));
    const normal = options.find((o) => !o.hasAttribute("data-selected") && !o.hasAttribute("data-highlighted"));
    const chevron = document.querySelector('[data-audit-row="model"] button svg');
    // The rotation lives on the icon's wrapper (`[&>svg]:size-…`), not on the
    // Phosphor `<svg>` itself.
    const chevronIcon = chevron?.parentElement;
    const trigger = document.querySelector('[data-audit-row="model"] button');
    return {
      list: { rect: rect(list), style: style(list), text: (list?.innerText ?? "").trim() },
      options: options.map((o) => ({ text: o.textContent?.trim(), rect: rect(o), style: style(o) })),
      selected: selected ? { style: style(selected), check: !!selected.querySelector("svg") } : null,
      normal: normal ? { style: style(normal) } : null,
      // Tailwind v4 turns `rotate-180` into the individual `rotate` property,
      // so `transform` stays "none" on a rotated element.
      chevron: chevron && chevronIcon ? { transform: getComputedStyle(chevronIcon).transform, rotate: getComputedStyle(chevronIcon).rotate, class: chevronIcon.getAttribute("class") } : null,
      triggerAttrs: trigger ? Object.fromEntries([...trigger.attributes].map((a) => [a.name, a.value])) : null,
    };
  });
  await snap(page, { path: `${out}/select-open-${theme}-${view.name}.png` });
  await page.keyboard.press("Escape");
  await page.waitForTimeout(350);
  await page.waitForFunction(() => !document.querySelector('[role="listbox"]'), undefined, { timeout: 2000 }).catch(() => undefined);

  // The empty state: open the select with no options.
  await page.locator('[data-audit-row="empty"] button').click();
  await page.waitForTimeout(250);
  const empty = await page.evaluate(() => {
    const lists = [...document.querySelectorAll('[role="listbox"]')];
    const list = lists.at(-1);
    return { text: (list?.innerText ?? "").trim(), html: (list?.innerHTML ?? "").trim(), open: lists.length > 0 };
  });
  await snap(page, { path: `${out}/select-empty-${theme}-${view.name}.png` });
  await page.keyboard.press("Escape");

  await snap(page, { path: `${out}/settings-${theme}-${view.name}.png` });

  const record = { mode: "fixture", theme, viewport: view.name, inputFocus, tabFocus, checkboxFocus, before, select: { baseBorder, hoverBorder, open }, empty };
  results.push(record);

  // ---- target invariants (docs/ui-spec.md) ----
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, id, actual, expected });
  const desktop = view.name === "desktop";
  const fieldH = desktop ? 32 : 40;
  const rowH = desktop ? 32 : 44;
  const focusVisible = (f) => f.style !== "none" && parseFloat(f.width) >= 2 && f.color !== "rgba(0, 0, 0, 0)";
  if (!focusVisible(inputFocus)) fail("focus.input", inputFocus, "2px visible outline");
  // A ring outside the element sits on the page, not on the element's own
  // ink fill: compare it against the page background when it is offset out.
  const tabRingVisible =
    tabFocus.style !== "none" &&
    parseFloat(tabFocus.width) >= 2 &&
    (parseFloat(tabFocus.offset) >= 0 ? tabFocus.color !== before.pageBg : tabFocus.color !== tabFocus.bg);
  if (!tabRingVisible) fail("focus.tab", tabFocus, "visible ring outside the ink fill");
  const switchTrack = before.switchTrack;
  if (!switchTrack || Math.round(switchTrack.w) !== 24 || Math.round(switchTrack.h) !== 14) {
    fail("choice.switch-track", switchTrack, "24 x 14 px");
  }
  if (!desktop && (!before.switchButton || before.switchButton.h < 36)) fail("choice.switch-touch", before.switchButton?.h, ">= 36px on a coarse pointer");
  const wantBox = desktop ? 14 : 16;
  if (!before.checkboxBox || before.checkboxBox.w < wantBox - 1 || before.checkboxBox.h < wantBox - 1) {
    fail("choice.checkbox", before.checkboxBox, `${wantBox} x ${wantBox} px`);
  }
  if (!before.checkboxBoxStyle || before.checkboxBoxStyle.bg === "rgba(0, 0, 0, 0)" || before.checkboxCheck?.opacity !== "1") {
    fail("choice.checkbox-checked", { bg: before.checkboxBoxStyle?.bg, check: before.checkboxCheck }, "an ink box with a visible check when chosen");
  }
  if (checkboxFocus.focusVisible && (checkboxFocus.style === "none" || parseFloat(checkboxFocus.width) < 2 || checkboxFocus.color === before.pageBg)) {
    fail("choice.checkbox-focus", checkboxFocus, "a visible 2px ring on the box");
  }
  if (before.trigger.rect.h < fieldH) fail("size.trigger", before.trigger.rect.h, `>= ${fieldH}px`);
  if (before.input.rect.h < fieldH) fail("size.input", before.input.rect.h, `>= ${fieldH}px`);
  if (parseFloat(before.effort.style.size) < 13) fail("type.value", before.effort.style.size, ">= 13px");
  if (/mono|Menlo|Consolas|SFMono/i.test(before.effort.style.font)) fail("type.value-family", before.effort.style.font, "sans for a plain value");
  if (desktop) {
    const widths = before.rows.filter((r) => r.control).map((r) => r.control.w);
    const spread = Math.max(...widths) - Math.min(...widths);
    if (spread > 1) fail("layout.control-widths", widths, "one control column, spread <= 1px");
  }
  // A coarse pointer has no hover: the phone's state is open/pressed instead.
  if (desktop && baseBorder === hoverBorder) fail("select.hover", hoverBorder, "a border change on hover");
  const chevronTurned = open.chevron && (open.chevron.rotate === "180deg" || /matrix\(-1/.test(open.chevron.transform));
  if (!chevronTurned) fail("select.chevron", open.chevron, "rotated ~180deg while open");
  if (!open.options.length) fail("select.options", 0, "at least one option");
  const itemH = open.options[0]?.rect.h ?? 0;
  if (itemH < rowH) fail("select.row-height", itemH, `>= ${rowH}px`);
  const selected = open.selected?.style;
  const normal = open.normal?.style;
  if (!selected || !normal) fail("select.selected", null, "a selected and a normal option");
  else if (selected.bg === normal.bg && selected.weight === normal.weight && selected.color === normal.color && selected.borderLeft === normal.borderLeft) {
    fail("select.selected", { bg: selected.bg, weight: selected.weight }, "a selected row that stays distinct from an unhighlighted normal one");
  }
  if (!open.selected?.check) fail("select.check", null, "a check on the selected row");
  if (!empty.open || !empty.text) fail("select.empty", empty, "an open list with a sentence when there are no options");
  if (before.invalidBorders.length) fail("visual.radius-shadow", before.invalidBorders, "no radius, no drop shadow");
  await page.close();
}

/**
 * The element the page scrolls, and its size. The app keeps `body` fixed and
 * scrolls a container inside it; a plain page scrolls the window instead.
 * `fullPage` cannot see that container — it leaves everything below the first
 * viewport blank — so the live screenshots walk it in viewport-sized steps.
 */
async function liveScroller(page) {
  const handle = await page.evaluateHandle(() => {
    const scrollers = [...document.querySelectorAll("*")].filter((e) => {
      const style = getComputedStyle(e);
      return /(auto|scroll)/.test(style.overflowY) && e.scrollHeight > e.clientHeight + 1;
    });
    // The outermost scroller is the page's; a nested one is a panel inside it.
    return scrollers.find((e) => !scrollers.some((other) => other !== e && other.contains(e))) ?? null;
  });
  const element = handle.asElement();
  const size = element
    ? await element.evaluate((e) => ({ height: e.scrollHeight, viewport: e.clientHeight }))
    : await page.evaluate(() => ({ height: document.body.scrollHeight, viewport: window.innerHeight }));
  // Sticky bars (the header, and the security page's contents bar) cover the
  // top of every scrolled viewport. Step by less than a viewport so what they
  // hide was already visible at the previous slice's bottom.
  const overlap = await page.evaluate(() => {
    const sticky = [...document.querySelectorAll("*")].filter((e) => {
      if (e === document.body || e === document.documentElement) return false;
      const style = getComputedStyle(e);
      const rect = e.getBoundingClientRect();
      const top = parseFloat(style.top);
      // The header sticks at 0, a second bar at 56: both are at their own top.
      const stuck = rect.top <= 1 || (Number.isFinite(top) && Math.abs(rect.top - top) <= 1);
      return (
        (style.position === "sticky" || style.position === "fixed") &&
        stuck &&
        rect.height > 0 &&
        // Not the fixed body or a full-height rail: a top bar is short and wide.
        rect.height < window.innerHeight &&
        rect.width >= window.innerWidth / 2
      );
    });
    // Stacked bars (the header and the security page's contents bar) add up;
    // overlapping ones count once. Summing heights would double a nested bar.
    const spans = sticky
      .map((e) => {
        const rect = e.getBoundingClientRect();
        return [Math.max(0, rect.top), Math.min(window.innerHeight, rect.bottom)];
      })
      .filter(([top, bottom]) => bottom > top)
      .sort((a, b) => a[0] - b[0]);
    let total = 0;
    let end = 0;
    for (const [top, bottom] of spans) {
      const from = Math.max(top, end);
      if (bottom > from) total += bottom - from;
      end = Math.max(end, bottom);
    }
    return total;
  });
  return { handle, element, ...size, overlap };
}

/** Scroll the page's own scroller (or the window) to `top` and let it paint. */
async function scrollLive(page, scroller, top) {
  if (scroller) await scroller.evaluate((e, top) => (e.scrollTop = top), top);
  else await page.evaluate((top) => window.scrollTo(0, top), top);
  await page.waitForTimeout(100);
}

async function auditLive(view) {
  const page = await browser.newPage({ viewport: { width: view.width, height: view.height }, deviceScaleFactor: 1 });
  await page.goto(liveUrl, { waitUntil: "networkidle" });
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(300);
  const { handle, element, height, viewport, overlap } = await liveScroller(page);
  // Measure and capture the same initial state, even when the URL has a hash.
  await scrollLive(page, element, 0);
  const snapshot = await page.evaluate(() => {
    const rect = (e) => {
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const style = (e) => {
      const s = getComputedStyle(e);
      return { size: s.fontSize, weight: s.fontWeight, color: s.color, bg: s.backgroundColor, border: s.borderColor, radius: s.borderRadius, padding: s.padding, shadow: s.boxShadow, outline: `${s.outlineWidth} ${s.outlineStyle} ${s.outlineColor}` };
    };
    return [...document.querySelectorAll("button,input,select,textarea,[role=tab],[role=combobox],h1,h2")].filter((e) => e.getBoundingClientRect().width > 0).map((e) => ({
      tag: e.tagName,
      role: e.getAttribute("role"),
      text: (e.innerText || e.getAttribute("placeholder") || "").trim().replace(/\s+/g, " ").slice(0, 80),
      rect: rect(e),
      style: style(e),
    }));
  });
  results.push({ mode: "live", url: liveUrl, viewport: view.name, controls: snapshot });
  // One image per viewport, from the top: a `fullPage` image of this app is
  // 1440×20602 and mostly blank, because the scroll container inside the fixed
  // body never paints below the fold, and it is too tall for a model to accept.
  try {
    await snap(page, { path: `${out}/live-${view.name}.png` });
    const step = Math.max(64, viewport - Math.ceil(overlap));
    if (height > viewport && viewport > 0) {
      let part = 2;
      for (let top = step; top < height; top += step) {
        await scrollLive(page, element, Math.min(top, height - viewport));
        await snap(page, { path: `${out}/live-${view.name}-${part}.png` });
        part += 1;
      }
    }
  } finally {
    await handle.dispose();
  }
  await page.close();
}

async function auditDevices(theme, view, context) {
  const page = await context.newPage();
  await page.goto(`${base}ui-audit/index.html?fixture=devices&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(250);

  const snapshot = () =>
    page.evaluate(() => {
      const rect = (e) => {
        if (!e) return null;
        const r = e.getBoundingClientRect();
        return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
      };
      const cs = (e) => (e ? getComputedStyle(e) : null);
      const list = document.querySelector('[data-testid="device-list"]');
      const card = document.querySelector('li[data-testid^="device-"]');
      const summary = card?.querySelector("summary");
      const name = card?.querySelector('[data-testid^="name-"]');
      return {
        list: { rect: rect(list), columns: cs(list)?.gridTemplateColumns ?? "", gap: cs(list)?.gap ?? "" },
        count: document.querySelectorAll('li[data-testid^="device-"]').length,
        card: card
          ? {
              rect: rect(card),
              borderW: cs(card).borderTopWidth,
              border: cs(card).borderTopColor,
              padding: cs(card).padding,
              radius: cs(card).borderRadius,
              bg: cs(card).backgroundColor,
            }
          : null,
        summary: summary ? { rect: rect(summary), bg: cs(summary).backgroundColor } : null,
        name: name ? { decoration: cs(name).textDecorationLine } : null,
        heads: [...document.querySelectorAll('li[data-testid^="device-"]')]
          .filter((c) => c.dataset.status === "active")
          .map((c) => {
            const headName = c.querySelector('[data-testid^="name-"]');
            const group = c.querySelector('[data-testid="row-badges"]');
            const box = group?.getBoundingClientRect() ?? null;
            return {
              name: (headName?.textContent ?? "").trim(),
              nameWidth: headName?.clientWidth ?? 0,
              nameFull: headName ? headName.scrollWidth <= headName.clientWidth + 1 : true,
              badges: group
                ? [...group.children]
                    .filter((b) => b.getBoundingClientRect().width > 0)
                    .map((b) => {
                      const r = b.getBoundingClientRect();
                      return { text: (b.textContent ?? "").trim(), width: +r.width.toFixed(1), whole: box ? r.left >= box.left - 0.5 && r.right <= box.right + 0.5 && r.top >= box.top - 0.5 && r.bottom <= box.bottom + 0.5 : true };
                    })
                : [],
            };
          }),
        cards: [...document.querySelectorAll('li[data-testid^="device-"]')].map((c) => rect(c)),
        overflow: {
          doc: document.documentElement.scrollWidth,
          win: window.innerWidth,
          listScroll: list?.scrollWidth ?? 0,
          listClient: list?.clientWidth ?? 0,
        },
        pageBg: cs(document.body).backgroundColor,
        root: (() => {
          const r = document.querySelector("[data-fixture-root]");
          const s = r ? getComputedStyle(r) : null;
          return r ? { w: r.getBoundingClientRect().width, type: s.containerType, name: s.containerName } : null;
        })(),
        cardClass: card?.className ?? null,
      };
    });

  const before = await snapshot();
  await snap(page, { path: `${out}/devices-${theme}-${view.name}.png` });
  await page.locator('li[data-testid^="device-"] summary').first().hover();
  await page.waitForTimeout(200);
  const hover = await snapshot();
  await snap(page, { path: `${out}/devices-hover-${theme}-${view.name}.png` });
  results.push({ mode: "devices", theme, viewport: view.name, before, hover });

  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "devices", id, actual, expected });
  const desktop = view.name === "desktop";
  const columns = before.list.columns.split(/\s+/).filter(Boolean).length;
  if (!before.card || before.count < 2) fail("devices.cards", before.count, "the five fixture devices");
  if (desktop) {
    if (columns < 2) fail("devices.columns", before.list.columns, ">= 2 card columns");
    if (before.card?.borderW !== "1px") fail("devices.card-frame", before.card?.borderW, "a 1px card frame");
    if (before.card?.padding !== "16px") fail("devices.card-padding", before.card?.padding, "16px");
    if (parseFloat(before.card?.radius ?? "1") !== 0) fail("devices.card-radius", before.card?.radius, "0");
    if ((before.card?.rect.h ?? 0) < 88) fail("devices.card-height", before.card?.rect.h, ">= 88px");
    if (!(before.cards[0]?.h > before.cards[1]?.h)) {
      fail("devices.card-self-start", before.cards.slice(0, 3), "a taller card does not stretch its row");
    }
    if (before.cards[0]?.y !== before.cards[1]?.y) fail("devices.card-top", before.cards.slice(0, 2), "cards in a row start together");
    if (before.card?.border === hover.card?.border) fail("devices.hover-frame", hover.card?.border, "a border change on hover");
    if (hover.summary?.bg !== before.summary?.bg) fail("devices.hover-fill", hover.summary?.bg, "no row-wide fill on hover");
    if (hover.name?.decoration !== "underline") fail("devices.hover-name", hover.name?.decoration, "an underlined name on hover");
    for (const head of before.heads) {
      if (!head.nameFull) fail("devices.head-name", { name: head.name, width: head.nameWidth }, "the name fits its head, not truncated");
      for (const badge of head.badges) if (!badge.whole) fail("devices.head-badge", badge, "the badge is drawn whole inside the head");
    }
  }
  if (before.overflow.doc > before.overflow.win + 1 || before.overflow.listScroll > before.overflow.listClient + 1) {
    fail("devices.overflow", before.overflow, "no horizontal overflow");
  }
  if (!desktop) {
    if (columns !== 1) fail("devices.mobile-columns", before.list.columns, "one column");
    if (before.card?.borderW !== "0px") fail("devices.mobile-row", before.card?.borderW, "no card frame below 44rem");
    if (Math.round(before.summary?.rect.h ?? 0) !== 56) fail("devices.mobile-row-height", before.summary?.rect.h, "56px");
  }
  await page.close();
}

/**
 * The instant-chat home (`features/chat/chat-home.tsx`, docs/ui-spec.md §3):
 * the new-session layout — the question about the middle on a desktop, the
 * composer pinned to the bottom on a phone, one 48rem column — with the
 * backend switch above the composer and the warnings beside it. Six states
 * are captured: claude selected, the api backend with no provider, the
 * signed-out local login, the desktop `/chat` beside the list, claude with
 * one picture and one file attached (uploaded into the fixture through the
 * composer's own file inputs), and the refusal of a binary file the fixture's
 * chat start answers `400` for. The api tab is clicked, because no query
 * selects a backend.
 */
async function auditNewChat(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "new-chat", id, actual, expected });
  const snapshots = {};
  for (const state of ["claude", "api", "signed-out", "list", "attached", "refused"]) {
    await page.goto(`${base}ui-audit/index.html?fixture=new-chat&state=${state}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    // The form is drawn once the accounts' and composer's answers are in; the
    // list, once its chats are.
    await page.waitForSelector("textarea", { timeout: 5_000 });
    await page.waitForFunction(() => (document.body.textContent ?? "").includes("Release notes for 0.6"), undefined, { timeout: 5_000 }).catch(() => undefined);
    await page.waitForTimeout(200);
    if (state === "api") {
      await page.getByRole("tab", { name: "api" }).click();
      await page.waitForTimeout(200);
    }
    if (state === "attached") {
      // The composer's own inputs, the way a picker would fill them: one text
      // file and one picture drawn in the page (a synthetic photo, no asset).
      await page.evaluate(async () => {
        const attach = (input, file) => {
          const transfer = new DataTransfer();
          transfer.items.add(file);
          input.files = transfer.files;
          input.dispatchEvent(new Event("change", { bubbles: true }));
        };
        const inputs = [...document.querySelectorAll("[data-composer] input[type=file]")];
        const canvas = document.createElement("canvas");
        canvas.width = 96;
        canvas.height = 96;
        const ctx = canvas.getContext("2d");
        const gradient = ctx.createLinearGradient(0, 0, 96, 96);
        gradient.addColorStop(0, "#7aa7ff");
        gradient.addColorStop(1, "#1b3a67");
        ctx.fillStyle = gradient;
        ctx.fillRect(0, 0, 96, 96);
        ctx.fillStyle = "#fff";
        ctx.font = "600 14px sans-serif";
        ctx.fillText("chart", 24, 54);
        const blob = await new Promise((resolve) => canvas.toBlob(resolve, "image/png"));
        attach(inputs[0], new File(["release notes\n"], "release-notes.txt", { type: "text/plain" }));
        attach(inputs[1], new File([blob], "chart.png", { type: "image/png" }));
      });
      await page.waitForSelector('[data-attachment="image"]', { timeout: 5_000 });
      await page.waitForSelector('[data-attachment="file"]', { timeout: 5_000 });
      await page.waitForTimeout(250);
    }
    if (state === "refused") {
      // A binary file: uploaded, then refused by the chat start, and the
      // server's own sentence is the notice the state is about.
      await page.evaluate(() => {
        const input = document.querySelector("[data-composer] input[type=file]");
        const transfer = new DataTransfer();
        transfer.items.add(new File([new Uint8Array([0xff, 0xfe, 0x00])], "binary.bin", { type: "application/octet-stream" }));
        input.files = transfer.files;
        input.dispatchEvent(new Event("change", { bubbles: true }));
      });
      await page.waitForSelector('[data-attachment="file"]', { timeout: 5_000 });
      await page.locator("[data-composer] textarea").fill("take this");
      await page.waitForFunction(() => !document.querySelector('[data-variant="primary"]')?.hasAttribute("disabled"), undefined, {
        timeout: 5_000,
      });
      await page.locator('[data-variant="primary"]').click();
      await page.waitForSelector('[data-chat-new-column] [data-signal="failed"]', { timeout: 5_000 });
      await page.waitForTimeout(250);
    }
    snapshots[state] = await page.evaluate(() => {
      const rect = (e) => {
        if (!e) return null;
        const r = e.getBoundingClientRect();
        return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
      };
      const cs = (e) => (e ? getComputedStyle(e) : null);
      const composer = document.querySelector("[data-composer]");
      const region = document.querySelector("[data-chat-new-composer]");
      const column = document.querySelector("[data-chat-new-column]");
      const tabs = document.querySelector('[role="tablist"]');
      const send = document.querySelector('[data-variant="primary"]');
      const warnings = [...document.querySelectorAll('[data-signal="warn"]')].map((e) => (e.textContent ?? "").trim());
      return {
        composer: composer
          ? { rect: rect(composer), borderW: cs(composer).borderTopWidth, radius: cs(composer).borderRadius, shadow: cs(composer).boxShadow }
          : null,
        region: region ? { rect: rect(region) } : null,
        column: column ? { rect: rect(column) } : null,
        tabs: tabs ? { rect: rect(tabs), radius: cs(tabs).borderTopLeftRadius } : null,
        send: send ? { rect: rect(send), bg: cs(send).backgroundColor, radius: cs(send).borderRadius } : null,
        textarea: rect(document.querySelector("[data-composer] textarea")),
        attachments: [...document.querySelectorAll("[data-attachment]")].map((e) => e.getAttribute("data-attachment")),
        failed: [...document.querySelectorAll('[data-chat-new-column] [data-signal="failed"]')].map((e) => (e.textContent ?? "").trim()),
        hint: (document.querySelector("[data-attachment-hint]")?.textContent ?? "").trim(),
        warnings,
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
      };
    });
    await snap(page, { path: `${out}/new-chat-${state}-${theme}-${view.name}.png` });
  }
  results.push({ mode: "new-chat", theme, viewport: view.name, snapshots });

  const claude = snapshots.claude;
  if (!claude.composer) fail("new-chat.composer", null, "the composer box");
  else {
    if (claude.composer.borderW !== "1px") fail("new-chat.composer-border", claude.composer.borderW, "1px");
    if (parseFloat(claude.composer.radius) !== 0) fail("new-chat.composer-radius", claude.composer.radius, "0");
    if (claude.composer.shadow !== "none") fail("new-chat.composer-shadow", claude.composer.shadow, "none");
  }
  if (!claude.textarea) fail("new-chat.textarea", null, "a textarea inside the composer");
  if (!claude.tabs || Math.round(claude.tabs.rect.h) !== 32) fail("new-chat.segmented-height", claude.tabs?.rect.h, "32px");
  if (parseFloat(claude.tabs?.radius ?? "1") !== 0) fail("new-chat.segmented-radius", claude.tabs?.radius, "0");
  if (!claude.send || Math.round(claude.send.rect.w) !== 26 || Math.round(claude.send.rect.h) !== 26) {
    fail("new-chat.send-size", claude.send?.rect, "26 x 26 px");
  }
  if (parseFloat(claude.send?.radius ?? "1") !== 0) fail("new-chat.send-radius", claude.send?.radius, "0");
  if (claude.overflow.doc > claude.overflow.win + 1) fail("new-chat.overflow", claude.overflow, "no horizontal overflow");
  if (view.name === "desktop") {
    if (!claude.column || claude.column.rect.w > 768.5) fail("new-chat.column", claude.column?.rect, "<= 48rem");
  } else {
    // The composer region is the last thing in the view: its bottom is the viewport's.
    if (!claude.region || Math.abs(claude.region.rect.y + claude.region.rect.h - view.height) > 1) {
      fail("new-chat.pinned", claude.region?.rect, "the composer at the bottom of the view");
    }
  }
  if (!snapshots.api.warnings.some((text) => /no API provider configured/.test(text))) {
    fail("new-chat.api-warning", snapshots.api.warnings, "the no-provider warning on the api backend");
  }
  if (!snapshots["signed-out"].warnings.some((text) => /signed out/.test(text))) {
    fail("new-chat.signed-out-warning", snapshots["signed-out"].warnings, "the signed-out local login warning");
  }
  // The attachments are the session composer's own chips, one of each kind,
  // and the untouched states have none.
  const attached = [...(snapshots.attached?.attachments ?? [])].sort().join(",");
  if (attached !== "file,image") fail("new-chat.attachments", snapshots.attached?.attachments, "one file and one image chip");
  if ((snapshots.claude.attachments ?? []).length !== 0) {
    fail("new-chat.no-attachments", snapshots.claude.attachments, "no chips before anything is attached");
  }
  // A claude chat says what it takes before the picker is used; the api
  // backend has no attachments at all and shows no hint.
  if (!/PNG\/JPEG\/GIF\/WebP/.test(snapshots.claude.hint ?? "")) {
    fail("new-chat.attachment-hint", snapshots.claude.hint, "the claude chat's accepted-file note");
  }
  if ((snapshots.api.hint ?? "") !== "") fail("new-chat.api-hint", snapshots.api.hint, "no attachment note on the api backend");
  // And a refused file is the server's sentence, in the failed notice style.
  if (!(snapshots.refused?.failed ?? []).some((text) => /not a UTF-8 text file/.test(text))) {
    fail("new-chat.refused", snapshots.refused?.failed, "the refusal notice for a binary file");
  }
  await page.close();
}

/**
 * Settings › Agents & accounts (`?fixture=agents`): the unified page header
 * (with combined red/amber signals and sole `+ add` primary button, no legacy
 * tab strip); the lower provider section headers (ACP and Instant chat); the
 * ACP card grid — three columns on a desktop sheet, one on a phone — with the
 * text kept to the 48rem column; the details dialog with its error well; the
 * empty state's preset cards.
 */
async function auditAgents(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "agents", id, actual, expected });
  const desktop = view.name === "desktop";
  const snapshot = () =>
    page.evaluate(() => {
      const rect = (e) => {
        if (!e) return null;
        const r = e.getBoundingClientRect();
        return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
      };
      const cs = (e) => (e ? getComputedStyle(e) : null);
      const root = document.querySelector("[data-fixture-root]");
      const legacyTabs = document.querySelectorAll('[role="tablist"], [role="tab"]').length;
      const pageHeaderEl = document.querySelector("[data-agents-header]");
      const pageHeading = pageHeaderEl?.querySelector("h2") ?? null;
      const addEntry = pageHeaderEl?.querySelector("[data-add-entry]") ?? null;
      const pageHeader = pageHeaderEl
        ? {
            rect: rect(pageHeaderEl),
            headingRect: rect(pageHeading),
            addRect: rect(addEntry),
            bg: cs(pageHeaderEl).backgroundColor,
            borderBottom: cs(pageHeaderEl).borderBottomWidth,
            headingSize: pageHeading ? cs(pageHeading).fontSize : null,
            headingWeight: pageHeading ? Number(cs(pageHeading).fontWeight) : null,
            addPrimary: addEntry?.getAttribute("data-variant") === "primary",
            dangerText: pageHeaderEl.querySelector('[data-signal="failed"]')?.textContent?.trim() ?? null,
            warnText: pageHeaderEl.querySelector('[data-signal="warn"]')?.textContent?.trim() ?? null,
          }
        : null;
      const headers = [...document.querySelectorAll("[data-provider-header]")].map((h) => {
        const heading = h.querySelector("h2");
        return {
          id: h.getAttribute("data-provider-header"),
          rect: rect(h),
          bg: cs(h).backgroundColor,
          borderBottom: cs(h).borderBottomWidth,
          headingSize: heading ? cs(heading).fontSize : null,
          headingWeight: heading ? Number(cs(heading).fontWeight) : null,
          dangerText: h.querySelector('[data-signal="failed"]')?.textContent?.trim() ?? null,
          warnText: h.querySelector('[data-signal="warn"]')?.textContent?.trim() ?? null,
        };
      });
      const grid = document.querySelector("[data-acp-grid]") ?? document.querySelector("[data-acp-preset]")?.closest("ul");
      const cards = [...document.querySelectorAll("[data-acp-card], [data-acp-preset] > button, [data-add-card]")];
      const card = document.querySelector("[data-acp-card]") ?? document.querySelector("[data-acp-preset] > button");
      // The ACP section's lead: a `SettingsHint` in the panel's `SettingsColumn`.
      const hint = document.querySelector('[data-provider-panel="acp"] > div:first-child > p');
      const visible = (e) => e && e.getBoundingClientRect().width > 0;
      const invalid = [...(root ?? document.body).querySelectorAll("button,a,input,[role=tab],li,pre,dl")]
        .filter(visible)
        .map((e) => ({ tag: e.tagName, radius: getComputedStyle(e).borderRadius, shadow: getComputedStyle(e).boxShadow }))
        .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !x.shadow.includes("inset")));
      const details = document.querySelector("[data-acp-details]");
      const well = details?.querySelector('pre[data-signal="failed"]');
      return {
        legacyTabs,
        pageHeader,
        headers,
        grid: grid ? { rect: rect(grid), columns: cs(grid).gridTemplateColumns } : null,
        cards: cards.map((c) => rect(c)),
        card: card ? { borderW: cs(card).borderTopWidth, border: cs(card).borderTopColor, radius: cs(card).borderRadius, padding: cs(card).padding } : null,
        hint: rect(hint),
        details: details ? { rect: rect(details.closest('[role="dialog"]') ?? details), well: well ? { color: cs(well).color, font: cs(well).fontFamily } : null } : null,
        presets: document.querySelectorAll("[data-acp-preset]").length,
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        invalid,
      };
    });
  for (const which of ["cards", "details", "empty"]) {
    await page.goto(`${base}ui-audit/index.html?fixture=agents&view=${which}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForTimeout(250);
    const before = await snapshot();
    await snap(page, { path: `${out}/agents-${which}-${theme}-${view.name}.png` });
    results.push({ mode: "agents", view: which, theme, viewport: view.name, before });
    if (which === "cards") {
      if (before.legacyTabs !== 0) fail("agents.no-tab-strip", before.legacyTabs, "0 tablist/tab roles on the unified single page");
      const ph = before.pageHeader;
      const phAddFlushRight =
        ph?.rect &&
        ph?.headingRect &&
        ph?.addRect &&
        ph.rect.x + ph.rect.w - (ph.addRect.x + ph.addRect.w) <= 16 &&
        Math.abs(ph.addRect.y - ph.headingRect.y) <= 12 &&
        ph.addRect.x >= ph.headingRect.x + ph.headingRect.w - 1;
      if (
        !ph ||
        ph.borderBottom !== "1px" ||
        ph.bg !== "rgba(0, 0, 0, 0)" ||
        (ph.rect?.h ?? 0) < 44 ||
        ph.headingSize !== "14px" ||
        (ph.headingWeight ?? 0) < 600 ||
        !ph.addPrimary ||
        !phAddFlushRight ||
        !ph.dangerText ||
        !ph.warnText
      ) {
        fail(
          "agents.page-header",
          { ...ph, phAddFlushRight },
          "transparent 1px-ruled page header (>= 44px, 14px semibold h2, primary + add flush right on row 1, combined red & amber signals)",
        );
      }
      if (
        before.headers.map((h) => h.id).join(",") !== "acp,chat" ||
        before.headers.some((h) => h.borderBottom !== "1px" || h.bg !== "rgba(0, 0, 0, 0)" || (h.rect?.h ?? 0) < 40 || h.headingSize !== "14px" || (h.headingWeight ?? 0) < 600)
      ) {
        fail("agents.section-headers", before.headers, "two transparent 1px-ruled lower section headers (acp, chat; >= 40px, 14px semibold h2)");
      }
      const [acpH, chatH] = before.headers;
      if (!acpH?.dangerText || acpH?.warnText || chatH?.dangerText || chatH?.warnText) {
        fail("agents.section-signals", before.headers, "ACP shows red signal, Chat shows none");
      }
      const columns = before.grid?.columns.split(/\s+/).filter(Boolean).length ?? 0;
      if (desktop && columns < 3) fail("agents.columns", before.grid?.columns, ">= 3 card columns on a desktop sheet");
      if (!desktop && columns !== 1) fail("agents.mobile-columns", before.grid?.columns, "one column on a phone");
      if (before.card?.borderW !== "1px") fail("agents.card-frame", before.card?.borderW, "a 1px card frame");
      if (parseFloat(before.card?.radius ?? "1") !== 0) fail("agents.card-radius", before.card?.radius, "0");
      const firstRow = before.cards.filter((c) => c && Math.abs(c.y - before.cards[0].y) < 1);
      if (new Set(firstRow.map((c) => Math.round(c.h))).size > 1) fail("agents.card-height", firstRow, "one height per row");
      if (!before.hint || before.hint.w > 768.5) fail("agents.text-column", before.hint?.w ?? null, "the ACP lead, within 48rem");
      if (desktop) {
        await page.locator("[data-acp-card]").first().hover();
        await page.waitForTimeout(200);
        const hover = await snapshot();
        if (hover.card?.border === before.card?.border) fail("agents.hover-frame", hover.card?.border, "a border change on hover");
      }
    }
    if (which === "details") {
      if (!before.details?.well) fail("agents.details-error", before.details, "the failed check's error in a well");
      else if (!/mono|Menlo|Consolas|SFMono/i.test(before.details.well.font)) fail("agents.details-error-font", before.details.well.font, "monospaced");
      if ((before.details?.rect.w ?? 0) > 512.5) fail("agents.details-width", before.details?.rect.w, "<= 32rem");
    }
    if (which === "empty") {
      if (before.presets < 2) fail("agents.presets", before.presets, "the built-in presets as start cards");
      const acpHeader = before.headers.find((h) => h.id === "acp");
      if (acpHeader?.dangerText || acpHeader?.warnText) fail("agents.empty-signals", acpHeader, "no ACP failure signal when empty");
    }
    if (before.overflow.doc > before.overflow.win + 1) fail("agents.overflow", before.overflow, "no horizontal overflow");
    if (before.invalid.length) fail("agents.radius-shadow", before.invalid, "no radius, no drop shadow");
  }
  await page.close();
}

/**
 * The cloud bar (`features/cloud/cloud-bar.tsx`) in each state of its
 * connection, in every language the app ships: one 28px strip, with the
 * device switcher drawn (an account of two devices, as most are); every
 * state's words and the device's name whole, with no ellipsis, at a phone's
 * width as on a desktop (the fixture draws each state at its widest: two-digit
 * countdowns, the longest relay city); between tries, a countdown that is a
 * real button with a name and the 2px focus ring, never "0 s", and whole in
 * the strip before the buttons; while a channel is opened, the step in words;
 * live, the path indicator and no words — a slow hub path said as slow
 * ("slow · ≥10 s", whole), never as a round trip. Captured: the whole fixture in each
 * language, and in English each state's strip on its own and the focused
 * countdown. Each state's free space (the strip's spacer) is in
 * measurements.json.
 */
const CLOUD_BAR_LANGS = ["en", "zh-CN", "zh-TW", "ja"];
/** The English words the bar says for each fixture state. */
const CLOUD_BAR_WORDS = {
  hub: "reaching the hub…",
  "hub-retry": "no hub",
  presence: "finding the device…",
  relay: "Tokyo relay…",
  "relay-long": "San Francisco relay…",
  handshake: "handshake…",
  connecting: "connecting…",
  "device-retry": "no reply",
  offline: "device offline",
  refused: "refuses this browser",
  unconfirmed: "confirmation pending",
  unsaved: "access not saved",
};
/** A slow hub path in each language, as the `live-slow` state draws it (a probe out 10 s), never a round trip in ms. */
const CLOUD_BAR_SLOW = {
  en: /^slow · ≥10 s$/,
  "zh-CN": /^慢 · ≥10 秒$/,
  "zh-TW": /^慢 · ≥10 秒$/,
  ja: /^低速 · ≥10 秒$/,
};
/** The countdown in each language: a whole number of seconds, at least 1. */
const CLOUD_BAR_COUNTDOWN = {
  en: /^retry [1-9]\d* s$/,
  "zh-CN": /^[1-9]\d* 秒后重试$/,
  "zh-TW": /^[1-9]\d* 秒後重試$/,
  ja: /^[1-9]\d* 秒で再試行$/,
};

/**
 * What the cloud-bar fixture's page draws, state by state (`[data-audit-row]`):
 * the strip and its parts — the device's name and the words, each with
 * whether it is cut short; the switcher; the countdown; the strip's free
 * space — and, for the catch-up states, the catch-up's words wherever they are
 * drawn (in the offline notice, in the strip, or on a line of their own under
 * it) with the box that would cut them.
 */
function cloudBarSnapshot(page) {
  return page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1), right: +r.right.toFixed(1) };
    };
    // Cut short by its box: an ellipsis (`truncate`) or a clip. The text's
    // own width (a range over it) and the box's scroll width both say so.
    const cut = (e) => {
      if (!e) return null;
      const range = document.createRange();
      range.selectNodeContents(e);
      const natural = range.getBoundingClientRect().width;
      const shown = e.getBoundingClientRect().width;
      return { natural: +natural.toFixed(1), shown: +shown.toFixed(1), truncated: e.scrollWidth > e.clientWidth || natural > shown + 0.5 };
    };
    const visible = (e) => e && e.getBoundingClientRect().width > 0;
    return {
      states: [...document.querySelectorAll("[data-audit-row]")].map((section) => {
        const bar = section.querySelector("[data-cloud-bar]");
        const label = bar?.querySelector("[data-connection]");
        const words = label?.querySelector(".truncate");
        const button = bar?.querySelector('[data-testid="retry-now"]');
        const next = bar?.querySelector('[data-testid="my-devices"]');
        // The catch-up's words: the notice has them in its line at desktop width and on a line of their own below it,
        // the strip after its words at desktop width and on a line under it below that — the one drawn.
        const catchUp = [...section.querySelectorAll('[data-testid="catch-up"]')].find(visible) ?? null;
        const clip = catchUp?.closest(".truncate") ?? null;
        const box = catchUp?.closest("[data-catch-up]") ?? null;
        const spacer = bar?.querySelector(":scope > .flex-1");
        // What the words' line has left after them: in the strip, its spacer; on a line of their own, up to its padding; in
        // the notice's line, up to its end (the read-only sentence after them gives way first).
        const after = () => {
          const end = catchUp.getBoundingClientRect().right;
          if (box?.dataset.catchUp === "bar") return spacer?.getBoundingClientRect().width ?? 0;
          if (box?.dataset.catchUp === "line") return box.getBoundingClientRect().right - parseFloat(getComputedStyle(box).paddingRight) - end;
          return (clip?.getBoundingClientRect().right ?? end) - end;
        };
        return {
          name: section.dataset.auditRow,
          bar: rect(bar),
          device: cut(bar?.querySelector('[data-testid="bar-machine-name"]')),
          switcher: rect(bar?.querySelector('[data-testid="machine-switcher"]')),
          label: label ? { kind: label.dataset.connection, rect: rect(label), text: (words?.textContent ?? "").trim(), words: cut(words) } : null,
          // What the strip has left over: nothing had to give way while it is above 0.
          free: +(bar?.querySelector(":scope > .flex-1")?.getBoundingClientRect().width ?? 0).toFixed(1),
          path: bar?.querySelector("[data-path]")?.getAttribute("data-path") ?? null,
          latency: (() => {
            const e = bar?.querySelector("[data-path] [data-latency]");
            return e ? { text: (e.textContent ?? "").trim(), slow: e.hasAttribute("data-slow"), ...cut(e) } : null;
          })(),
          button: button
            ? { tag: button.tagName, type: button.getAttribute("type"), name: button.getAttribute("aria-label"), text: (button.textContent ?? "").trim(), rect: rect(button) }
            : null,
          next: rect(next),
          catchUp: catchUp
            ? {
                where: box?.getAttribute("data-catch-up") ?? null,
                text: (catchUp.textContent ?? "").trim(),
                title: catchUp.getAttribute("title"),
                rect: rect(catchUp),
                clip: rect(clip),
                // A line of its own, or the strip's span: nothing else in its box, so the box must not be cut either.
                cut: clip && clip.textContent.trim() === (catchUp.textContent ?? "").trim() ? cut(clip) : null,
                free: +after().toFixed(1),
              }
            : null,
        };
      }),
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
      invalid: [...document.querySelectorAll("[data-cloud-bar] button")]
        .filter(visible)
        .map((e) => ({ text: (e.textContent ?? "").trim(), radius: getComputedStyle(e).borderRadius, shadow: getComputedStyle(e).boxShadow }))
        .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !x.shadow.includes("inset"))),
    };
  });
}

/**
 * The checks every state of the strip passes, whatever else it shows: 28px;
 * the switcher drawn; the device's name and the state's words whole; live,
 * the path indicator and no words; a countdown only between tries (`-retry`
 * states), a real button, its words in the language, whole in the strip
 * before the buttons.
 */
function checkCloudBarState(state, where, view, fail) {
  if (Math.round(state.bar?.h ?? 0) !== 28) fail("cloud-bar.height", { ...where, h: state.bar?.h }, "a 28px strip");
  if (!state.switcher || state.switcher.w < 1) fail("cloud-bar.switcher", { ...where, switcher: state.switcher }, "the device switcher drawn, as for an account of two devices");
  if (state.device?.truncated) fail("cloud-bar.name-truncated", { ...where, ...state.device }, "the device's name whole, no ellipsis");
  if (state.name === "live" || state.name.startsWith("live-")) {
    if (state.label) fail("cloud-bar.live-words", { ...where, label: state.label }, "no words while live");
    if (state.path !== "relay") fail("cloud-bar.live-path", { ...where, path: state.path }, "the path indicator");
    if (state.latency?.truncated) fail("cloud-bar.latency-truncated", { ...where, ...state.latency }, "the indicator's round trip (or slowness) whole");
    const slow = state.name === "live-slow";
    if (slow !== Boolean(state.latency?.slow)) fail("cloud-bar.live-slow", { ...where, latency: state.latency }, slow ? "a slow path said as slow" : "a round trip, not slowness");
    if (slow && !CLOUD_BAR_SLOW[where.lang].test(state.latency?.text ?? "")) fail("cloud-bar.slow-words", { ...where, text: state.latency?.text }, `${CLOUD_BAR_SLOW[where.lang]}`);
    return;
  }
  if (!state.label) {
    fail("cloud-bar.label", where, "words for the state");
    return;
  }
  if (state.label.words?.truncated) fail("cloud-bar.words-truncated", { ...where, text: state.label.text, ...state.label.words }, "the state's words whole, no ellipsis");
  if (where.lang === "en" && CLOUD_BAR_WORDS[state.name] && state.label.text !== CLOUD_BAR_WORDS[state.name]) {
    fail("cloud-bar.words", { ...where, text: state.label.text }, CLOUD_BAR_WORDS[state.name]);
  }
  const waits = /(^|-)retry$/.test(state.name);
  if (!waits) {
    if (state.button) fail("cloud-bar.no-retry", where, "no countdown while a try is under way");
    return;
  }
  const b = state.button;
  if (!b || b.tag !== "BUTTON" || b.type !== "button" || !b.name) fail("cloud-bar.retry-button", { ...where, button: b }, "a <button type=button> with an aria-label");
  if (!b) return;
  if (!CLOUD_BAR_COUNTDOWN[where.lang].test(b.text)) fail("cloud-bar.countdown", { ...where, text: b.text }, `${CLOUD_BAR_COUNTDOWN[where.lang]}`);
  const inside = b.rect.x >= (state.bar?.x ?? 0) - 0.5 && b.rect.right <= Math.min(state.next?.x ?? Infinity, view.width) + 0.5;
  if (!inside || b.rect.w < 1) fail("cloud-bar.countdown-visible", { ...where, button: b.rect, next: state.next }, "the whole countdown in the strip, before the buttons");
}

/** Load the cloud-bar fixture (`states`: another set of its states) in `lang`, as tall as it is, and measure it. */
async function loadCloudBar(page, view, theme, lang, states = null) {
  await page.goto(`${base}ui-audit/index.html?fixture=cloud-bar${states ? `&states=${states}` : ""}&lang=${lang}&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  if (states) await page.waitForSelector("[data-fixture-root]");
  // Every state in one image: the page as tall as the fixture, since the
  // body is fixed and nothing below the fold paints. Only the width lays
  // the strip out.
  const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
  if (tall > view.height) await page.setViewportSize({ width: view.width, height: tall });
  await page.waitForTimeout(250);
  return cloudBarSnapshot(page);
}

async function auditCloudBar(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "cloud-bar", id, actual, expected });

  for (const lang of CLOUD_BAR_LANGS) {
    const before = await loadCloudBar(page, view, theme, lang);
    await snap(page, { path: `${out}/cloud-bar${lang === "en" ? "" : `-${lang}`}-${theme}-${view.name}.png` });
    let focus = null;
    if (lang === "en") {
      for (const state of before.states) {
        await snap(page.locator(`[data-audit-row="${state.name}"] [data-cloud-bar]`), { path: `${out}/cloud-bar-${state.name}-${theme}-${view.name}.png` });
      }
      // Keyboard focus on the countdown, as a keyboard user gets it.
      const retry = page.locator('[data-audit-row="device-retry"] [data-testid="retry-now"]');
      await retry.focus();
      focus = await retry.evaluate((e) => {
        const s = getComputedStyle(e);
        return { focusVisible: e.matches(":focus-visible"), width: s.outlineWidth, style: s.outlineStyle, color: s.outlineColor, offset: s.outlineOffset };
      });
      await snap(page.locator('[data-audit-row="device-retry"] [data-cloud-bar]'), { path: `${out}/cloud-bar-focus-${theme}-${view.name}.png` });
      if (!focus.focusVisible || focus.style === "none" || parseFloat(focus.width) < 2) fail("cloud-bar.focus", focus, "2px visible outline on the countdown");
    }
    results.push({ mode: "cloud-bar", lang, theme, viewport: view.name, before, focus });

    for (const state of before.states) checkCloudBarState(state, { lang, state: state.name }, view, fail);
    if (before.overflow.doc > before.overflow.win + 1) fail("cloud-bar.overflow", { lang, ...before.overflow }, "no horizontal overflow");
    if (before.invalid.length) fail("cloud-bar.radius-shadow", { lang, invalid: before.invalid }, "no radius, no drop shadow");
  }
  await page.close();
}

/** The catch-up's words for each kind of catch-up state, in every language the app ships. */
const CATCH_UP_WORDS = {
  en: { index: "updating from hub · session list", sessions: "updating from hub · sessions 3/7", pages: "updating from hub · sessions 3/7 · 42%" },
  "zh-CN": { index: "正在从云端更新 · 会话列表", sessions: "正在从云端更新 · 会话 3/7", pages: "正在从云端更新 · 会话 3/7 · 42%" },
  "zh-TW": { index: "正在從雲端更新 · 工作階段清單", sessions: "正在從雲端更新 · 工作階段 3/7", pages: "正在從雲端更新 · 工作階段 3/7 · 42%" },
  ja: { index: "ハブから更新中 · セッション一覧", sessions: "ハブから更新中 · セッション 3/7", pages: "ハブから更新中 · セッション 3/7 · 42%" },
};

/**
 * The cloud bar while the offline copy catches up from the hub
 * (`?fixture=cloud-bar&states=catch-up`), drawn as the connection's states
 * are (the switcher, two devices) and held to the same checks, in every
 * language the app ships — and its words whole, with no ellipsis, at a
 * phone's width as on a desktop: in the offline notice after the copy's time
 * at desktop width and on a line of their own at a phone's; with no notice,
 * after the strip's words at desktop width and on a line of their own under
 * the strip at a phone's (where the strip's words leave them no room); the
 * retry countdown beside them whole. Captured: the whole fixture in each
 * language, and in English and Chinese each state's strip with what is under
 * it. Each state's words' free space in their line is in measurements.json.
 */
async function auditCatchUp(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "cloud-bar-catch-up", id, actual, expected });
  for (const lang of CLOUD_BAR_LANGS) {
    const before = await loadCloudBar(page, view, theme, lang, "catch-up");
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/cloud-bar-catch-up${tag}-${theme}-${view.name}.png` });
    if (lang === "en" || lang === "zh-CN") {
      for (const state of before.states) {
        await snap(page.locator(`[data-audit-row="${state.name}"] [data-catch-up-shot]`), { path: `${out}/cloud-bar-${state.name}${tag}-${theme}-${view.name}.png` });
      }
    }
    results.push({ mode: "cloud-bar-catch-up", lang, theme, viewport: view.name, before });
    for (const state of before.states) {
      const where = { lang, state: state.name };
      checkCloudBarState(state, where, view, fail);
      const kind = state.name.endsWith("index") ? "index" : state.name.endsWith("sessions") ? "sessions" : "pages";
      const noticed = !state.name.includes("-bar-") && state.name !== "catch-up-retry";
      const expectedWhere = noticed ? "notice" : view.name === "mobile" ? "line" : "bar";
      const c = state.catchUp;
      if (!c || c.where !== expectedWhere) {
        fail("catch-up.where", { ...where, where: c?.where ?? null }, expectedWhere);
        continue;
      }
      if (c.text !== CATCH_UP_WORDS[lang][kind]) fail("catch-up.words", { ...where, text: c.text }, CATCH_UP_WORDS[lang][kind]);
      const whole = c.clip && c.rect.x >= c.clip.x - 0.5 && c.rect.right <= c.clip.right + 0.5 && !c.cut?.truncated;
      if (!whole) fail("catch-up.truncated", { ...where, text: c.text, words: c.rect, clip: c.clip, cut: c.cut }, "the catch-up's words whole, no ellipsis");
      if (kind !== "index" && !c.title) fail("catch-up.title", where, "a tooltip saying what the counts are");
    }
    if (before.overflow.doc > before.overflow.win + 1) fail("catch-up.overflow", { lang, ...before.overflow }, "no horizontal overflow");
  }
  await page.close();
}

/** The connection log's views, word for word, in every language the app ships. */
const CONNECTION_LOG_FILTERS = {
  en: ["all", "events", "problems"],
  "zh-CN": ["全部", "事件", "问题"],
  "zh-TW": ["全部", "事件", "問題"],
  ja: ["すべて", "イベント", "問題"],
};

/**
 * The connection log (`?fixture=connection-log`, `features/cloud/connection-log.tsx`)
 * open over 「这台设备」's rows: a shared dialog (§3) widened for a log, inside
 * the viewport with its 16px margin at either width; the segmented views at
 * 32px with their words whole, word for word; the dialog's actions at 28px
 * (§2), their words whole and inside the dialog (the toolbar wraps on a
 * phone); every line mono at 11px, wrapping inside the list (no sideways
 * scroll); square corners and no drop shadow (V1, V2); colour only on a
 * level that is a signal (V4); and, closed (`&view=setting`), the row under
 * 「这台设备」 with its 28px action (36px on touch). Captured:
 * `connection-log[-<lang>]-<theme>-<viewport>.png` and
 * `connection-log-setting-<theme>-<viewport>.png`.
 */
async function auditConnectionLog(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "connection-log", id, actual, expected });
  for (const lang of ["en", "zh-CN", "zh-TW", "ja"]) {
    await page.goto(`${base}ui-audit/index.html?fixture=connection-log&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-testid='connection-log-list'] li[data-event]");
    // The list scrolls itself to the newest line after it is drawn.
    await page.waitForTimeout(50);
    const seen = await page.evaluate(() => {
      const rect = (e) => {
        if (!e) return null;
        const r = e.getBoundingClientRect();
        return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1), right: +r.right.toFixed(1), bottom: +r.bottom.toFixed(1) };
      };
      const whole = (e) => !!e && e.scrollWidth <= e.clientWidth + 1;
      const dialog = document.querySelector("[role='dialog']");
      const list = document.querySelector("[data-testid='connection-log-list']");
      const rows = [...document.querySelectorAll("[data-testid='connection-log-list'] li[data-event]")];
      // The neutral tokens as this theme computes them (`index.css`: the ink is a near-black, not a pure grey):
      // a colour is neutral when it is grey or one of them, at any opacity.
      const probe = document.body.appendChild(document.createElement("span"));
      const tokens = new Set(
        ["bg", "panel", "raised", "hover", "border", "border-strong", "fg", "muted", "faint", "mark"].map((name) => {
          probe.style.color = `var(--color-${name})`;
          return /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)/.exec(getComputedStyle(probe).color)?.slice(1, 4).join(",") ?? "";
        }),
      );
      probe.remove();
      const gray = (c) => {
        const m = /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)/.exec(c);
        if (!m || (m[4] !== undefined && Number(m[4]) === 0)) return true;
        const [r, g, b] = [Number(m[1]), Number(m[2]), Number(m[3])];
        return Math.max(r, g, b) - Math.min(r, g, b) < 3 || tokens.has(`${m[1]},${m[2]},${m[3]}`);
      };
      const all = dialog ? [dialog, ...dialog.querySelectorAll("*")] : [];
      return {
        dialog: rect(dialog),
        win: { w: window.innerWidth, h: window.innerHeight },
        tabs: rect(document.querySelector("[data-testid='connection-log'] [role='tablist']")),
        tabWords: [...document.querySelectorAll("[data-testid^='connection-log-filter-']")].map((e) => ({ text: (e.textContent ?? "").trim(), whole: whole(e) })),
        buttons: ["copy", "download", "clear"].map((name) => {
          const e = document.querySelector(`[data-testid='connection-log-${name}']`);
          return { name, rect: rect(e), whole: whole(e), text: (e?.textContent ?? "").trim() };
        }),
        list: list ? { rect: rect(list), sideways: list.scrollWidth > list.clientWidth + 1, scrolled: list.scrollTop > 0 || list.scrollHeight <= list.clientHeight } : null,
        rows: rows.length,
        rowStyle: rows.slice(0, 3).map((e) => ({ size: getComputedStyle(e).fontSize, mono: /mono|Menlo|Monaco|Consolas/i.test(getComputedStyle(e).fontFamily) })),
        pages: document.querySelectorAll("[data-testid='connection-log-page']").length,
        invalid: all
          .filter((e) => e.getBoundingClientRect().width > 0 && !e.closest("[data-shape]"))
          .map((e) => ({ tag: e.tagName, id: e.getAttribute("data-testid") ?? e.getAttribute("data-event"), radius: getComputedStyle(e).borderRadius, shadow: getComputedStyle(e).boxShadow }))
          .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !/inset/.test(x.shadow) && !/0px 0px 0px 0px/.test(x.shadow))),
        colour: all
          .filter((e) => e.getBoundingClientRect().width > 0 && !e.closest("[data-signal]"))
          .filter((e) => {
            const s = getComputedStyle(e);
            return !gray(s.color) || !gray(s.backgroundColor) || !gray(s.borderTopColor);
          })
          .map((e) => ({ tag: e.tagName, text: (e.textContent ?? "").slice(0, 40), color: getComputedStyle(e).color })),
        signals: [...document.querySelectorAll("[data-testid='connection-log-list'] [data-signal]")].map((e) => e.getAttribute("data-signal")),
      };
    });
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/connection-log${tag}-${theme}-${view.name}.png`, animations: "disabled" });
    results.push({ mode: "connection-log", lang, theme, viewport: view.name, ...seen });
    const where = { lang };
    const d = seen.dialog;
    if (!d) {
      fail("connection-log.dialog", where, "the dialog open");
      continue;
    }
    if (d.x < 15 || d.right > seen.win.w - 15 || d.y < 15 || d.bottom > seen.win.h - 15) fail("connection-log.inside", { ...where, dialog: d, win: seen.win }, "the dialog inside the viewport, 16px from its edges");
    if (view.name === "desktop" && d.w < 800) fail("connection-log.wide", { ...where, w: d.w }, "a dialog wide enough for a log (56rem at desktop width)");
    if (Math.round(seen.tabs?.h ?? 0) !== 32) fail("connection-log.tabs", { ...where, tabs: seen.tabs }, "the segmented views at 32px");
    const words = seen.tabWords.map((w) => w.text);
    if (JSON.stringify(words) !== JSON.stringify(CONNECTION_LOG_FILTERS[lang])) fail("connection-log.tab-words", { ...where, words }, CONNECTION_LOG_FILTERS[lang].join(" · "));
    if (seen.tabWords.some((w) => !w.whole)) fail("connection-log.tab-whole", { ...where, words: seen.tabWords }, "every view's word whole");
    for (const b of seen.buttons) {
      if (Math.round(b.rect?.h ?? 0) !== 28) fail("connection-log.button", { ...where, button: b }, "a 28px dialog action");
      if (!b.whole || !b.rect || b.rect.x < d.x || b.rect.right > d.right) fail("connection-log.button-whole", { ...where, button: b, dialog: d }, "the action's words whole, inside the dialog");
    }
    if (!seen.list || seen.list.sideways) fail("connection-log.wrap", { ...where, list: seen.list }, "lines wrap inside the list, no sideways scroll");
    if (seen.list && !seen.list.scrolled) fail("connection-log.newest", { ...where, list: seen.list }, "the list at its newest line");
    if (seen.rows < 10) fail("connection-log.rows", { ...where, rows: seen.rows }, "the fixture's lines drawn");
    if (seen.rowStyle.some((s) => s.size !== "11px" || !s.mono)) fail("connection-log.type", { ...where, rows: seen.rowStyle }, "every line mono at 11px");
    if (seen.pages !== 2) fail("connection-log.pages", { ...where, pages: seen.pages }, "the page before a reload and this page, each under a line of its own");
    if (seen.invalid.length) fail("connection-log.radius-shadow", { ...where, invalid: seen.invalid.slice(0, 5) }, "no radius, no drop shadow");
    if (seen.colour.length) fail("connection-log.colour", { ...where, colour: seen.colour.slice(0, 5) }, "colour only on a level that is a signal");
    if (!seen.signals.includes("failed") || !seen.signals.includes("warn")) fail("connection-log.signals", { ...where, signals: seen.signals }, "errors and warnings marked as signals");
  }
  // Closed: the row under 「这台设备」 that opens it.
  await page.goto(`${base}ui-audit/index.html?fixture=connection-log&view=setting&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-testid='connection-log-setting']");
  const row = await page.evaluate(() => {
    const r = (e) => {
      const b = e?.getBoundingClientRect();
      return b ? { x: +b.x.toFixed(1), w: +b.width.toFixed(1), h: +b.height.toFixed(1), right: +b.right.toFixed(1) } : null;
    };
    const button = document.querySelector("[data-testid='connection-log-setting-open']");
    return { row: r(document.querySelector("[data-testid='connection-log-setting']")), direct: r(document.querySelector("[data-testid='direct-connections']")), button: r(button), radius: button ? getComputedStyle(button).borderRadius : null };
  });
  await snap(page, { path: `${out}/connection-log-setting-${theme}-${view.name}.png`, animations: "disabled" });
  results.push({ mode: "connection-log-setting", theme, viewport: view.name, ...row });
  const want = view.name === "mobile" ? 36 : 28;
  if (Math.round(row.button?.h ?? 0) !== want) fail("connection-log.setting-button", row, `a ${want}px action (§2: 28px, 36px on touch)`);
  if (!row.row || !row.direct || row.row.x !== row.direct.x || row.row.w !== row.direct.w) fail("connection-log.setting-row", row, "the same edges as the direct-connection row above it");
  if (parseFloat(row.radius ?? "0") > 0) fail("connection-log.setting-radius", row, "a square action");
  await page.close();
}

/** The line under the spinner for each stage of the session-opening fixture, in every language the app ships. */
const SESSION_OPENING_WORDS = {
  en: { connecting: "connecting…", loading: "loading session…", "copy-pages": "from hub · 128/256", copy: "from hub…", retrying: "cannot open · retrying" },
  "zh-CN": { connecting: "连接中…", loading: "读取会话…", "copy-pages": "从云端下载 · 128/256", copy: "从云端下载…", retrying: "打不开会话 · 重试中" },
  "zh-TW": { connecting: "連線中…", loading: "讀取工作階段…", "copy-pages": "從雲端下載 · 128/256", copy: "從雲端下載…", retrying: "無法開啟工作階段 · 重試中" },
  ja: { connecting: "接続中…", loading: "セッションを読み込み中…", "copy-pages": "ハブから取得 · 128/256", copy: "ハブから取得中…", retrying: "セッションを開けません · 再試行中" },
};

/**
 * What the session-opening fixture draws, stage by stage (`[data-audit-row]`):
 * the view, its spinner, the line under it — its words, type, and the room
 * the view's padding leaves beside it — and the bar.
 */
function sessionOpeningSnapshot(page) {
  return page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1), right: +r.right.toFixed(1) };
    };
    return {
      states: [...document.querySelectorAll("[data-audit-row]")].map((section) => {
        const opening = section.querySelector("[data-session-opening]");
        const line = section.querySelector("[data-opening-line]");
        const bar = section.querySelector("[data-opening-bar]");
        // The room the line has: the view, inside its own padding.
        const box = opening?.getBoundingClientRect();
        const pad = opening ? parseFloat(getComputedStyle(opening).paddingLeft) : 0;
        const room = box ? { left: box.left + pad, right: box.right - pad } : null;
        let words = null;
        if (line && room) {
          const r = line.getBoundingClientRect();
          const range = document.createRange();
          range.selectNodeContents(line);
          const natural = range.getBoundingClientRect().width;
          const s = getComputedStyle(line);
          words = {
            text: (line.textContent ?? "").trim(),
            rect: rect(line),
            size: s.fontSize,
            font: s.fontFamily,
            // Cut short (an ellipsis or a clip) or out of the view's padded box.
            cut: line.scrollWidth > line.clientWidth || natural > r.width + 0.5,
            inside: r.left >= room.left - 0.5 && r.right <= room.right + 0.5,
            free: +(room.right - room.left - r.width).toFixed(1),
          };
        }
        return {
          name: section.dataset.auditRow,
          stage: opening?.getAttribute("data-session-opening") ?? null,
          view: rect(section.querySelector("[data-session-view]")),
          spinner: rect(opening?.querySelector("svg")),
          words,
          bar: bar ? { rect: rect(bar), radius: getComputedStyle(bar).borderRadius, fill: rect(bar.firstElementChild) } : null,
        };
      }),
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
}

/**
 * A session opening with nothing to show yet (`?fixture=session-opening`), in
 * each stage of its wait, in every language the app ships: the spinner where
 * it always was, in the middle of the view; under it, one line in mono at
 * 11px saying the stage's words, whole (no ellipsis, no clip) inside the
 * view's padding at a phone's width as on a desktop; and the thin bar, 2px
 * tall and square, only where there is a total (the copy's pages), filled to
 * its share. Captured: the whole fixture in each language, and in English
 * and Chinese each stage's view on its own (the spinner held still). Each
 * stage's free space beside its line is in measurements.json.
 */
async function auditSessionOpening(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "session-opening", id, actual, expected });
  for (const lang of CLOUD_BAR_LANGS) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=session-opening&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-fixture-root]");
    // The line is said only once the wait has gone on for a moment (`OPENING_DELAY_MS`).
    await page.waitForFunction(() => document.querySelectorAll("[data-opening-line]").length === document.querySelectorAll("[data-audit-row]").length);
    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    if (tall > view.height) await page.setViewportSize({ width: view.width, height: tall });
    await page.waitForTimeout(250);
    const before = await sessionOpeningSnapshot(page);
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/session-opening${tag}-${theme}-${view.name}.png`, animations: "disabled" });
    if (lang === "en" || lang === "zh-CN") {
      for (const state of before.states) {
        await snap(page.locator(`[data-audit-row="${state.name}"] [data-session-view]`), { path: `${out}/session-opening-${state.name}${tag}-${theme}-${view.name}.png`, animations: "disabled" });
      }
    }
    results.push({ mode: "session-opening", lang, theme, viewport: view.name, before });
    for (const state of before.states) {
      const where = { lang, state: state.name };
      const stage = state.name.startsWith("copy") ? "copy" : state.name;
      if (state.stage !== stage) fail("session-opening.stage", { ...where, stage: state.stage }, stage);
      // The spinner in the middle of the view, the line or none: it does not move when the words come.
      const centred = state.spinner && state.view
        && Math.abs(state.spinner.x + state.spinner.w / 2 - (state.view.x + state.view.w / 2)) <= 1
        && Math.abs(state.spinner.y + state.spinner.h / 2 - (state.view.y + state.view.h / 2)) <= 1;
      if (!centred) fail("session-opening.spinner", { ...where, spinner: state.spinner, view: state.view }, "the spinner in the middle of the view");
      const w = state.words;
      if (!w) {
        fail("session-opening.line", where, "a line under the spinner");
        continue;
      }
      if (w.text !== SESSION_OPENING_WORDS[lang][state.name]) fail("session-opening.words", { ...where, text: w.text }, SESSION_OPENING_WORDS[lang][state.name]);
      if (w.size !== "11px" || !/mono/i.test(w.font)) fail("session-opening.type", { ...where, size: w.size, font: w.font }, "mono 11px (text-2xs)");
      if (w.cut || !w.inside) fail("session-opening.truncated", { ...where, text: w.text, words: w.rect, free: w.free }, "the line whole, inside the view's padding");
      const bottom = Math.max(w.rect.y + w.rect.h, state.bar ? state.bar.rect.y + state.bar.rect.h : 0);
      if (state.view && bottom > state.view.y + state.view.h + 0.5) fail("session-opening.below", { ...where, bottom, view: state.view }, "the line and the bar inside the view");
      if (state.name === "copy-pages") {
        const b = state.bar;
        if (!b || Math.round(b.rect.h) !== 2 || parseFloat(b.radius) > 0) fail("session-opening.bar", { ...where, bar: b }, "a 2px square bar");
        else if (Math.abs(b.fill.w - b.rect.w / 2) > 0.5) fail("session-opening.bar-fill", { ...where, bar: b }, "filled to 128 of 256");
      } else if (state.bar) {
        fail("session-opening.no-bar", { ...where, bar: state.bar }, "no bar without a total");
      }
    }
    if (before.overflow.doc > before.overflow.win + 1) fail("session-opening.overflow", { lang, ...before.overflow }, "no horizontal overflow");
  }
  await page.close();
}

/** The reason a session with no copy here gives, by state, in every language the app ships (`offlineMessages`). */
const NO_COPY_WORDS = {
  en: { offline: "the device is offline, and there is no copy of this session here yet", "no-copy": "there is no copy of this session on this device yet" },
  "zh-CN": { offline: "设备离线，这台设备上还没有这个会话的副本", "no-copy": "这台设备上还没有这个会话的副本" },
  "zh-TW": { offline: "裝置離線，本裝置上還沒有這個工作階段的副本", "no-copy": "這台裝置上還沒有這個工作階段的副本" },
  ja: { offline: "デバイスはオフラインで、ここにはまだこのセッションのコピーがありません", "no-copy": "このデバイスにはまだこのセッションのコピーがありません" },
};

/**
 * The foot of a session with no copy on this device yet
 * (`?fixture=no-copy`): the session composer's box, read-only, the reason
 * its placeholder — the device offline (the hub says so), or only the copy
 * missing (online, or not said yet) — in every language the app ships.
 * Checked: the words themselves, the box disabled, its 1px square frame, and
 * the reason whole in the box at either width — on as many lines as it takes
 * (a phone sets form text at 16px), none of them cut off: the words laid out
 * in the textarea's font and width are no taller than the room inside its
 * padding. Captured: `no-copy[-<lang>]-<theme>-<viewport>.png`, the fixture
 * alone.
 */
async function auditNoCopy(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "no-copy", id, actual, expected });
  for (const [lang, words] of Object.entries(NO_COPY_WORDS)) {
    await page.goto(`${base}ui-audit/index.html?fixture=no-copy&lang=${lang}&theme=${theme}`);
    await page.waitForSelector("[data-fixture-root] textarea");
    await page.evaluate(() => document.fonts.ready);
    await page.waitForTimeout(250);
    const before = await page.evaluate(() => ({
      rows: [...document.querySelectorAll("[data-audit-row]")].map((row) => {
        const area = row.querySelector("textarea");
        const box = row.querySelector("[data-composer]");
        const cs = area ? getComputedStyle(area) : null;
        const bs = box ? getComputedStyle(box) : null;
        // The placeholder can be neither selected nor measured: the same words, laid out as the textarea lays them out.
        let text = null;
        if (area && cs) {
          const probe = document.createElement("div");
          const width = area.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
          Object.assign(probe.style, { position: "absolute", visibility: "hidden", width: `${width}px`, font: cs.font, lineHeight: cs.lineHeight, letterSpacing: cs.letterSpacing, whiteSpace: "pre-wrap", overflowWrap: "break-word" });
          probe.textContent = area.placeholder;
          document.body.append(probe);
          const height = probe.getBoundingClientRect().height;
          probe.remove();
          const lineHeight = parseFloat(cs.lineHeight);
          text = { lines: Math.round(height / lineHeight), height: +height.toFixed(1), room: +(area.clientHeight - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom)).toFixed(1), fontSize: cs.fontSize, width: +width.toFixed(1) };
        }
        return {
          name: row.getAttribute("data-audit-row"),
          placeholder: area?.placeholder ?? null,
          disabled: area?.disabled ?? null,
          text,
          box: bs ? { borderW: bs.borderTopWidth, radius: bs.borderRadius, shadow: bs.boxShadow } : null,
        };
      }),
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    }));
    await snap(page.locator("[data-fixture-root]"), { path: `${out}/no-copy${lang === "en" ? "" : `-${lang}`}-${theme}-${view.name}.png` });
    results.push({ mode: "no-copy", lang, theme, viewport: view.name, before });
    for (const [name, text] of Object.entries(words)) {
      const row = before.rows.find((r) => r.name === name);
      const where = { lang, state: name };
      if (row?.placeholder !== text) fail("no-copy.words", { ...where, text: row?.placeholder ?? null }, text);
      if (row?.disabled !== true) fail("no-copy.read-only", where, "a disabled composer");
      if (!row?.box || row.box.borderW !== "1px" || parseFloat(row.box.radius) !== 0 || row.box.shadow !== "none") fail("no-copy.box", { ...where, box: row?.box ?? null }, "a 1px square frame, no shadow");
      if (!row?.text || row.text.height > row.text.room + 0.5) fail("no-copy.whole", { ...where, text: row?.text ?? null }, "the reason whole in the box, no line cut off");
    }
    if (before.overflow.doc > before.overflow.win + 1) fail("no-copy.overflow", { lang, ...before.overflow }, "no horizontal overflow");
  }
  await page.close();
}

/** The banner over a session drawn from the device's copy, in the two languages its screenshots are taken in. */
const COPY_BANNER_WORDS = {
  en: "showing the copy saved on this device — updating…",
  "zh-CN": "正在显示这台设备上保存的副本 — 更新中…",
};
/** What the composer says while it waits for the machine's state, which it needs before it sends anything (#571's words). */
const COPY_COMPOSER_WORDS = { en: "loading session…", "zh-CN": "读取会话…" };
/** What the read-only composer says while the page is on the copy, the machine away: the copy's own reason. */
const COPY_OFFLINE_WORDS = { en: "the device is offline — this is a read-only copy", "zh-CN": "设备离线 — 这是只读副本" };
/** The session the fixture draws from its copy: its first and last items' words. */
const COPY_FIRST_WORDS = "The relay drops idle sockets after a minute.";
const COPY_LAST_WORDS = "three beats go unanswered";
/**
 * What the composer's pickers and gauges would say over the copy without the
 * machine's state: the list's first model, its default effort, the CLI's
 * default permission, the local login's quota. None of it is the session's.
 * The same in every language: an effort and a permission are the CLI's own
 * values, never translated.
 */
const COPY_DEFAULT_WORDS = ["fable", "medium", "acceptEdits", "88%", "64%"];
/** What they say under the machine's own state: the session's model, effort and permission, its account's quota, its context. */
const COPY_OWN_WORDS = ["sonnet", "low", "plan", "37%", "21%", "42%"];
/** Han or kana: nothing in the composer's row is in the page's language, so none of it may be in Chinese or Japanese. */
const CJK = /[\u3040-\u30ff\u3400-\u9fff\uf900-\ufaff]/;
/** The account the session runs on, which only the machine's state names, and what the header's badge says of a session bound to none. */
const COPY_ACCOUNT_WORDS = "work";
const COPY_UNBOUND_WORDS = { en: "no account", "zh-CN": "无账号" };
/** The name other agents message the session by, which only the machine's state says, and the chip's tooltip. */
const COPY_AGENT_NAME = "droppen-e1";
const COPY_AGENT_HINT = {
  en: "other agent sessions can message this session by this name",
  "zh-CN": "其他 agent 会话可以用这个名称给这个会话发消息",
};

/**
 * droppen.app on the machine itself, opening a session from the device's copy
 * (`?fixture=session-from-copy`): the real session view drawn at once, the
 * transcript from its first item to its last, under the banner that says it
 * is the copy saved on this device — its existing words, mono at 11px, whole
 * (no ellipsis, no clip) at a phone's width as on a desktop — and no loading
 * line anywhere. Under it the composer waits for the machine's state: the
 * text editable, the send button disabled, and the box saying it is loading
 * the session, not that the session is busy. Nothing the machine's state
 * alone can say is shown in the meantime: no model, effort or permission
 * picker, no quota and no context in the composer's row, and no account in
 * the header — nor the agent name the copy's row still holds. Then the same
 * session once the machine has answered (`&state=live`): the banner gone,
 * and those showing the session's own values, the agent name its running CLI
 * goes by on a 20px mono chip in the header's metadata row, whole, with the
 * tooltip that says what it is for. How far the composer and the header's
 * metadata moved between the two is in measurements.json (`shift`). And the same session with the
 * machine away and the page on its copy (`&state=offline`): the transcript
 * the copy serves, the composer read-only with the copy's reason, and again
 * nothing only the machine's state can say — no model, effort or permission
 * (which would be the static fallback list's), no quota (the local login's)
 * and no context in the row, nothing there to press or open, and no account
 * in the header. Captured in English and Chinese.
 */
async function auditSessionFromCopy(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "session-from-copy", id, actual, expected });
  for (const lang of Object.keys(COPY_BANNER_WORDS)) {
    const drawn = {};
    for (const variant of ["copy", "live", "offline"]) {
      await page.goto(`${base}ui-audit/index.html?fixture=session-from-copy&lang=${lang}&theme=${theme}${variant === "copy" ? "" : `&state=${variant}`}`);
      await page.evaluate(() => document.fonts.ready);
      if (variant === "live") {
        await page.waitForFunction(
          (waiting) => {
            const box = document.querySelector("[data-session-view] textarea");
            return !!box && box.getAttribute("placeholder") !== waiting && !document.querySelector('[data-session-view] [data-signal="reconnecting"]');
          },
          COPY_COMPOSER_WORDS[lang],
        );
      } else if (variant === "offline") {
        await page.waitForFunction((reason) => document.querySelector("[data-session-view] textarea")?.getAttribute("placeholder") === reason, COPY_OFFLINE_WORDS[lang]);
      } else {
        await page.waitForSelector('[data-session-view] [data-signal="reconnecting"]');
      }
      await page.waitForFunction((words) => document.body.innerText.includes(words), COPY_LAST_WORDS);
      await page.waitForTimeout(250);
      drawn[variant] = await auditSessionFromCopyState(page, theme, view, lang, variant, fail);
    }
    const { copy, live } = drawn;
    // Where the state coming in moved things: the composer's top edge (the
    // transcript's bottom), its row of chips, and the header's metadata row
    // and the first thing after the account in it (the git branch).
    const shift = (a, b, key) => (a && b ? +(b[key] - a[key]).toFixed(1) : null);
    results.push({
      mode: "session-from-copy-shift",
      lang,
      theme,
      viewport: view.name,
      shift: {
        composerTop: shift(copy.composerBox, live.composerBox, "y"),
        chipsRowHeight: shift(copy.chips?.rect, live.chips?.rect, "h"),
        metadataRowHeight: shift(copy.metadata?.rect, live.metadata?.rect, "h"),
        branchX: shift(copy.metadata?.branch, live.metadata?.branch, "x"),
      },
    });
  }
  await page.close();
}

/**
 * One state of the session-from-copy fixture, measured, captured and checked:
 * drawn from the copy while the machine is asked (`copy`), once it has
 * answered (`live`), or on the copy while the machine is away (`offline`).
 * Returns the boxes the shift between the first two is read from.
 */
async function auditSessionFromCopyState(page, theme, view, lang, variant, fail) {
  const live = variant === "live";
  const state = await page.evaluate(() => {
    const rect = (e) => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return { x: +r.x.toFixed(1), y: +r.y.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
    };
    const banner = document.querySelector('[data-session-view] [data-signal="reconnecting"]');
    let words = null;
    if (banner) {
      const s = getComputedStyle(banner);
      const range = document.createRange();
      range.selectNodeContents(banner);
      const natural = range.getBoundingClientRect();
      const box = banner.getBoundingClientRect();
      words = {
        text: (banner.textContent ?? "").trim(),
        rect: rect(banner),
        size: s.fontSize,
        font: s.fontFamily,
        cut: banner.scrollWidth > banner.clientWidth || natural.right > box.right - parseFloat(s.paddingRight) + 0.5,
        lines: Math.round(natural.height / parseFloat(s.lineHeight)),
      };
    }
    const box = document.querySelector("[data-session-view] textarea");
    const send = document.querySelector('[data-session-view] button[data-variant="primary"]');
    const composerBox = document.querySelector("[data-session-view] [data-composer]");
    // The composer's one toolbar row: attach, the chips, send.
    const chips = composerBox?.lastElementChild ?? null;
    // The header's second row: the session's source, account, branch, model drift and size.
    const metadata = document.querySelector("[data-session-view] header")?.children[1] ?? null;
    // The chip that copies the name other agents message the session by.
    const chip = document.querySelector("[data-session-view] header [data-agent-name]");
    let agentName = null;
    if (chip) {
      const s = getComputedStyle(chip);
      const name = chip.querySelector("span");
      agentName = {
        text: (chip.textContent ?? "").trim(),
        title: chip.getAttribute("title"),
        rect: rect(chip),
        size: s.fontSize,
        font: s.fontFamily,
        radius: s.borderRadius,
        inRow: !!metadata?.contains(chip),
        cut: !name || name.scrollWidth > name.clientWidth,
      };
    }
    return {
      agentName,
      banner: words,
      composer: box ? { placeholder: box.getAttribute("placeholder"), editable: !box.disabled, send: send ? !send.disabled : null } : null,
      composerBox: rect(composerBox),
      chips: chips
        ? {
            rect: rect(chips),
            text: chips.innerText.replace(/\s+/g, " ").trim(),
            // Every control in the row that opens something: a picker, a gauge's overview.
            openers: chips.querySelectorAll('[role="combobox"], [aria-haspopup], [aria-expanded]').length,
            // What in the row can still be pressed, and any mark it carries (the model list's fallback warning).
            enabled: [...chips.querySelectorAll("button")].filter((b) => !b.disabled).length,
            marks: chips.querySelectorAll("[data-signal]").length,
            // What the row holds, and where: a value arriving moves what comes after it.
            items: [...chips.children].map((e) => ({ text: e.innerText.trim(), ...rect(e) })).filter((e) => e.w > 1),
          }
        : null,
      metadata: metadata
        ? { rect: rect(metadata), text: metadata.innerText.replace(/\s+/g, " ").trim(), branch: rect(metadata.querySelector('[title="main"]')) }
        : null,
      opening: document.querySelectorAll("[data-session-opening]").length,
      text: document.body.innerText,
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
    };
  });
  const tag = `${variant === "copy" ? "" : `-${variant}`}${lang === "en" ? "" : `-${lang}`}`;
  await snap(page, { path: `${out}/session-from-copy${tag}-${theme}-${view.name}.png`, animations: "disabled" });
  const { text, ...measured } = state;
  results.push({ mode: `session-from-copy${variant === "copy" ? "" : `-${variant}`}`, lang, theme, viewport: view.name, ...measured });
  const where = { lang, state: variant };
  if (!text.includes(COPY_FIRST_WORDS) || !text.includes(COPY_LAST_WORDS)) fail("session-from-copy.transcript", where, "the copy's transcript drawn, first item to last");
  if (state.opening > 0) fail("session-from-copy.opening", { ...where, opening: state.opening }, "no loading line over a drawn transcript");
  if (state.overflow.doc > state.overflow.win + 1) fail("session-from-copy.overflow", { ...where, ...state.overflow }, "no horizontal overflow");
  const c = state.composer;
  const chipWords = state.chips?.text ?? "";
  const header = state.metadata?.text ?? "";
  // The agent name: the live machine's, on a 20px mono 11px chip in the
  // metadata row, whole, square, with its tooltip; never the copy's.
  const name = state.agentName;
  if (live) {
    if (
      !name ||
      name.text !== COPY_AGENT_NAME ||
      name.title !== COPY_AGENT_HINT[lang] ||
      !name.inRow ||
      name.size !== "11px" ||
      !/mono/i.test(name.font) ||
      Math.abs(name.rect.h - 20) > 0.5 ||
      parseFloat(name.radius) !== 0 ||
      name.cut
    ) {
      fail("session-from-copy.live-agent-name", { ...where, agentName: name }, `"${COPY_AGENT_NAME}" whole on a square 20px chip in the metadata row, mono 11px, titled "${COPY_AGENT_HINT[lang]}"`);
    }
  } else if (name) {
    fail("session-from-copy.agent-name", { ...where, agentName: name }, "no agent name while the header shows the copy: its CLI may be long gone");
  }
  if (variant === "offline") {
    if (!c || c.placeholder !== COPY_OFFLINE_WORDS[lang] || c.editable || c.send !== false) {
      fail("session-from-copy.offline-composer", { ...where, composer: c }, `a read-only box saying "${COPY_OFFLINE_WORDS[lang]}", its send button disabled`);
    }
    // The row as it is while the machine's state is not in, with attach (and
    // the camera, on a phone) and send disabled as the read-only box has them.
    const shownWords = [...COPY_DEFAULT_WORDS, ...COPY_OWN_WORDS].filter((w) => chipWords.includes(w));
    if (!state.chips || chipWords !== "" || state.chips.openers > 0 || state.chips.enabled > 0 || state.chips.marks > 0) {
      fail("session-from-copy.offline-chips", { ...where, chips: state.chips, shown: shownWords }, "no model, effort, permission, quota or context in the composer's row, no mark, and nothing there to press or open");
    }
    if (header.includes(COPY_ACCOUNT_WORDS) || header.includes(COPY_UNBOUND_WORDS[lang])) {
      fail("session-from-copy.offline-account", { ...where, header }, "no account in the header while the page is on the copy");
    }
    return state;
  }
  if (live) {
    if (state.banner) fail("session-from-copy.live-banner", { ...where, banner: state.banner.text }, "no banner once the machine has answered");
    if (!c || c.placeholder === COPY_COMPOSER_WORDS[lang] || !c.editable) {
      fail("session-from-copy.live-composer", { ...where, composer: c }, "an editable box that no longer waits for the session");
    }
    const missing = COPY_OWN_WORDS.filter((w) => !chipWords.includes(w));
    const defaults = COPY_DEFAULT_WORDS.filter((w) => chipWords.includes(w));
    if (missing.length || defaults.length || CJK.test(chipWords) || (state.chips?.openers ?? 0) < 3) {
      fail("session-from-copy.live-chips", { ...where, chips: state.chips, missing, defaults }, `the session's own ${COPY_OWN_WORDS.join(", ")}, untranslated, and its model, effort and permission pickers`);
    }
    if (!header.includes(COPY_ACCOUNT_WORDS)) fail("session-from-copy.live-account", { ...where, header }, `the account the session runs on, "${COPY_ACCOUNT_WORDS}"`);
    return state;
  }
  if (!state.banner) {
    fail("session-from-copy.banner", where, "the banner over a transcript drawn from the copy");
  } else {
    if (state.banner.text !== COPY_BANNER_WORDS[lang]) fail("session-from-copy.words", { ...where, text: state.banner.text }, COPY_BANNER_WORDS[lang]);
    if (state.banner.size !== "11px" || !/mono/i.test(state.banner.font)) fail("session-from-copy.type", { ...where, size: state.banner.size, font: state.banner.font }, "mono 11px (text-2xs)");
    if (state.banner.cut) fail("session-from-copy.truncated", { ...where, banner: state.banner }, "the banner's words whole");
  }
  if (!c || c.placeholder !== COPY_COMPOSER_WORDS[lang] || !c.editable || c.send !== false) {
    fail("session-from-copy.composer", { ...where, composer: c }, `an editable box saying "${COPY_COMPOSER_WORDS[lang]}", its send button disabled`);
  }
  // Neither the defaults nor anything else: the row holds attach and send alone.
  const shown = [...COPY_DEFAULT_WORDS, ...COPY_OWN_WORDS].filter((w) => chipWords.includes(w));
  if (!state.chips || chipWords !== "" || state.chips.openers > 0) {
    fail("session-from-copy.chips", { ...where, chips: state.chips, shown }, "no model, effort, permission, quota or context in the composer's row, and nothing there to pick");
  }
  if (header.includes(COPY_ACCOUNT_WORDS) || header.includes(COPY_UNBOUND_WORDS[lang])) {
    fail("session-from-copy.account", { ...where, header }, "no account in the header before the machine has named it");
  }
  return state;
}

/** The desktop app's guide screens and its server's setup page (`?fixture=welcome&screen=`). */
const WELCOME_SCREENS = ["welcome", "tools", "where", "first", "wrap", "setup"];
/**
 * Each system the app is built for, with what its window's bridge says of
 * Start at Login (both apps have it) and of a tray host (yes, except stock
 * GNOME without the AppIndicator extension), and an app that says it has
 * neither, on the screens that change for that.
 */
const WELCOME_SYSTEMS = [
  { name: "darwin", platform: "darwin", bridge: "1", tray: "1", screens: WELCOME_SCREENS, edition: { en: "Droppen for Mac", "zh-CN": "Droppen · Mac 版" } },
  { name: "linux", platform: "linux", bridge: "1", tray: "1", screens: WELCOME_SCREENS, edition: { en: "Droppen for Linux", "zh-CN": "Droppen · Linux 版" } },
  { name: "linux-no-login", platform: "linux", bridge: "0", tray: "1", screens: ["welcome", "wrap"], edition: { en: "Droppen for Linux", "zh-CN": "Droppen · Linux 版" } },
  { name: "linux-no-tray", platform: "linux", bridge: "1", tray: "0", screens: ["where", "wrap", "setup"], edition: { en: "Droppen for Linux", "zh-CN": "Droppen · Linux 版" } },
];
/** Start at Login named on the welcome page's line for step 04, in the languages captured. */
const START_AT_LOGIN_WORDS = /Start at login|登录时启动/;
/** What only a Mac has, in the languages captured: never on the Linux app's pages. */
const MAC_ONLY = /\bMacs?\b|macOS|menu.bar|Apple|xcode-select|菜单栏|访达/;
/** What a page with no tray host must not promise: the tray icon, or that closing keeps the app running. */
const NO_TRAY_WORDS = /system tray|系统托盘|系統匣|システムトレイ|closing the window doesn.t stop it|关掉窗口不会停止它|關掉視窗不會停止它|ウインドウを閉じても止まりません/;
/** What a page with no tray host says instead of the tray lines. */
const NO_TRAY_QUIT = /Closing the window quits Droppen|关掉窗口会退出 Droppen/;

/**
 * The desktop app's first-run guide and its server's setup page
 * (`?fixture=welcome`), as the app on each system shows them, from the
 * platform the server reports and the window's bridge: the welcome page names
 * the app's edition; the Linux app's pages never say Mac, macOS, the menu bar
 * or Apple's installer; step 04, and the welcome page's line for it, name
 * Start at Login only where the app offers it; and with no tray host the
 * pages promise neither the tray icon nor Open in Browser, and say that
 * closing the window quits. Captured: every screen on each system, in English
 * and Chinese.
 */
async function auditWelcome(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "welcome", id, actual, expected });
  for (const system of WELCOME_SYSTEMS) {
    for (const lang of ["en", "zh-CN"]) {
      for (const screen of system.screens) {
        await page.goto(`${base}ui-audit/index.html?fixture=welcome&screen=${screen}&platform=${system.platform}&bridge=${system.bridge}&tray=${system.tray}&lang=${lang}&theme=${theme}`);
        await page.evaluate(() => document.fonts.ready);
        await page.waitForSelector("[data-fixture-root] > *");
        const seen = await page.evaluate(() => ({
          text: document.querySelector("[data-fixture-root]")?.innerText ?? "",
          kicker: document.querySelector("[data-testid='welcome'] [data-label]")?.textContent ?? null,
          startAtLogin: document.querySelector("[data-testid='wrap-login']") !== null,
        }));
        const tag = lang === "en" ? "" : `-${lang}`;
        await snap(page, { path: `${out}/welcome-${screen}-${system.name}${tag}-${theme}-${view.name}.png`, animations: "disabled" });
        results.push({ mode: "welcome", screen, system: system.name, lang, theme, viewport: view.name, kicker: seen.kicker, startAtLogin: seen.startAtLogin });
        const where = { screen, system: system.name, lang };
        if (system.platform === "linux" && MAC_ONLY.test(seen.text)) fail("welcome.mac-words", { ...where, said: seen.text.match(MAC_ONLY)[0] }, "no Mac, macOS, menu bar or Apple on the Linux app's pages");
        if (system.tray === "0" && NO_TRAY_WORDS.test(seen.text)) fail("welcome.no-tray-words", { ...where, said: seen.text.match(NO_TRAY_WORDS)[0] }, "no tray icon, or closing that keeps the app running, where there is no tray host");
        if (system.tray === "0" && screen === "wrap" && !NO_TRAY_QUIT.test(seen.text)) fail("welcome.no-tray-quit", { ...where }, "closing the window quits Droppen");
        if (screen === "welcome" && seen.kicker?.trim() !== system.edition[lang]) fail("welcome.edition", { ...where, kicker: seen.kicker }, system.edition[lang]);
        if (screen === "welcome" && START_AT_LOGIN_WORDS.test(seen.text) !== (system.bridge === "1")) fail("welcome.summary-start-at-login", { ...where, text: seen.text.match(START_AT_LOGIN_WORDS)?.[0] ?? null }, system.bridge === "1" ? "step 04's line names Start at Login" : "step 04's line does not name Start at Login");
        if (screen === "wrap" && seen.startAtLogin !== (system.bridge === "1")) fail("welcome.start-at-login", { ...where, shown: seen.startAtLogin }, system.bridge === "1" ? "Start at Login, which the app offers" : "no Start at Login, which the app does not offer");
      }
    }
  }
  await page.close();
}

/** Settings → Desktop app (`?fixture=desktop-app`), on each system and in each Start at Login state. */
const DESKTOP_APP_CASES = [
  { name: "darwin-on", platform: "darwin", tray: "1", state: "on" },
  { name: "darwin-off", platform: "darwin", tray: "1", state: "off" },
  { name: "darwin-approval", platform: "darwin", tray: "1", state: "approval" },
  { name: "darwin-failed", platform: "darwin", tray: "1", state: "failed" },
  { name: "linux-on", platform: "linux", tray: "1", state: "on" },
  { name: "linux-no-tray", platform: "linux", tray: "0", state: "on" },
  { name: "linux-translocated", platform: "linux", tray: "1", state: "translocated" },
  { name: "linux-no-login", platform: "linux", tray: "1", state: "no-login" },
];
/** Start at Login is on for these; off for the rest (a failed turn-on leaves it off). */
const DESKTOP_APP_ON = new Set(["on", "approval"]);
const DESKTOP_APP_OPEN = { en: "Open in Browser", "zh-CN": "在浏览器中打开" };

/**
 * The app window's Settings → Desktop app section
 * (`?fixture=desktop-app`), as each system and Start at Login state shows it:
 * Open in Browser always; Start at Login with the app's own state, the Login
 * Items line when macOS waits for approval, and no row where the app offers
 * none. Desktop width only: the section is a settings page, never a phone's.
 * Captured: every case in English and Chinese, in each theme.
 */
async function auditDesktopApp(theme, view, context) {
  if (view.name !== "desktop") return;
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "desktop-app", id, actual, expected });
  for (const one of DESKTOP_APP_CASES) {
    for (const lang of ["en", "zh-CN"]) {
      await page.goto(`${base}ui-audit/index.html?fixture=desktop-app&platform=${one.platform}&tray=${one.tray}&state=${one.state}&lang=${lang}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-fixture-root] [data-testid='desktop-app-section']");
      const seen = await page.evaluate(() => {
        const section = document.querySelector("[data-testid='desktop-app-section']");
        const toggle = document.querySelector("[data-testid='desktop-start-at-login']");
        const rect = (element) => {
          if (!element) return null;
          const r = element.getBoundingClientRect();
          return { x: +r.x.toFixed(1), w: +r.width.toFixed(1), h: +r.height.toFixed(1) };
        };
        return {
          text: section?.innerText ?? "",
          open: document.querySelector("[data-testid='desktop-open-in-browser'] button")?.textContent?.trim() ?? null,
          loginRow: document.querySelector("[data-testid='desktop-start-at-login-row']") !== null,
          checked: toggle?.getAttribute("aria-checked") ?? null,
          blocked: toggle?.getAttribute("aria-disabled") ?? null,
          openRow: rect(document.querySelector("[data-audit-row='desktop-open']")),
          loginGeometry: rect(document.querySelector("[data-audit-row='desktop-login']")),
          button: rect(document.querySelector("[data-testid='desktop-open-in-browser'] button")),
        };
      });
      const tag = lang === "en" ? "" : `-${lang}`;
      await snap(page, { path: `${out}/desktop-app-${one.name}${tag}-${theme}.png`, animations: "disabled" });
      results.push({ mode: "desktop-app", ...one, lang, theme, ...seen });
      const where = { case: one.name, lang };
      const wantsLogin = one.state !== "no-login";
      if (seen.open !== DESKTOP_APP_OPEN[lang]) fail("desktop-app.open", { ...where, open: seen.open }, DESKTOP_APP_OPEN[lang]);
      if (seen.loginRow !== wantsLogin) fail("desktop-app.login-row", { ...where, shown: seen.loginRow }, wantsLogin ? "the Start at Login row" : "no Start at Login row");
      if (wantsLogin && seen.checked !== String(DESKTOP_APP_ON.has(one.state))) fail("desktop-app.checked", { ...where, checked: seen.checked }, String(DESKTOP_APP_ON.has(one.state)));
      if (seen.blocked !== (one.state === "translocated" ? "true" : null)) fail("desktop-app.blocked", { ...where, blocked: seen.blocked }, one.state === "translocated" ? "a blocked switch" : "an enabled switch");
      if (one.state === "approval" && !/Allow Droppen in Login Items|在登录项里允许 Droppen/.test(seen.text)) fail("desktop-app.approval", { ...where }, "the Login Items line");
      if (one.state === "failed" && !/Allow Droppen in Login Items|在登录项里允许 Droppen/.test(seen.text)) fail("desktop-app.failed", { ...where }, "the Login Items line");
      if (one.state === "translocated" && !/Move Droppen to Applications first|先把 Droppen 移到/.test(seen.text)) fail("desktop-app.translocated", { ...where }, "the move note");
      if (!wantsLogin && /Start Droppen at login|登录时启动 Droppen/.test(seen.text)) fail("desktop-app.no-login", { ...where }, "no Start at Login where the app offers none");
      // The shared skeleton's measurements (docs/ui-spec.md §3/§4): 28px
      // actions, 56px rows with a hint, both rows on the same column edges.
      if (seen.button?.h !== 28) fail("desktop-app.button", { ...where, button: seen.button }, "a 28px action");
      if (!seen.openRow || seen.openRow.h < 56) fail("desktop-app.row", { ...where, row: seen.openRow }, "a 56px row with its hint");
      if (seen.loginGeometry && seen.openRow && (seen.loginGeometry.x !== seen.openRow.x || seen.loginGeometry.w !== seen.openRow.w)) {
        fail("desktop-app.columns", { ...where, open: seen.openRow, login: seen.loginGeometry }, "the same label/control column edges");
      }
    }
  }
  await page.close();
}

/** The places where the app cannot update itself, as its update page says them (`?fixture=updates`). */
const UPDATE_PLACES = [
  { place: "translocated", linux: false },
  { place: "notABundle", linux: false },
  { place: "notWritable", linux: true },
  { place: "package", linux: true },
];
/** The Mac's way out of a place, in the app's languages: never on a Linux place's line. */
const MOVE_TO_APPLICATIONS = /Applications|应用程序|應用程式|アプリケーション/;

/**
 * The desktop app's update page where the app cannot update itself
 * (`?fixture=updates`): each place has its line, in each of the app's
 * languages, and no check to offer; Linux's places (an AppImage in a folder
 * this user cannot write, and the .deb) never point at Applications, and
 * each has a line of its own, not the Mac's or the generic one.
 */
async function auditUpdates(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "updates", id, actual, expected });
  for (const lang of ["en", "zh-CN", "zh-TW", "ja"]) {
    const lines = new Map();
    for (const { place, linux } of UPDATE_PLACES) {
      await page.goto(`${base}ui-audit/index.html?fixture=updates&place=${place}&lang=${lang}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForSelector("[data-fixture-root] > *");
      const seen = await page.evaluate(() => ({
        line: document.querySelector("[data-testid='updates-place']")?.textContent ?? null,
        check: document.querySelector("[data-testid='updates-check']") !== null,
      }));
      const tag = lang === "en" ? "" : `-${lang}`;
      await snap(page, { path: `${out}/updates-${place}${tag}-${theme}-${view.name}.png`, animations: "disabled" });
      results.push({ mode: "updates", place, lang, theme, viewport: view.name, line: seen.line });
      const where = { place, lang };
      if (!seen.line) fail("updates.place-line", where, "a line saying why it cannot update here");
      if (seen.check) fail("updates.no-check", where, "no check offered where the app cannot update");
      if (linux && MOVE_TO_APPLICATIONS.test(seen.line ?? "")) fail("updates.linux-words", { ...where, line: seen.line }, "no Applications folder on Linux");
      lines.set(place, seen.line);
    }
    if (lines.get("notWritable") === lines.get("translocated") || lines.get("package") === lines.get("notABundle"))
      fail("updates.own-lines", { lang, lines: Object.fromEntries(lines) }, "Linux's places say their own lines");
  }
  await page.close();
}

/**
 * The session sidebar grouped by directory (`?fixture=session-list`): the
 * headings keep the order work was started in while the quiet-but-newer
 * projects sit above the loud-older one, and only rows move inside a group.
 */
async function auditSessionList(theme, view, context) {
  const page = await context.newPage();
  await page.goto(`${base}ui-audit/index.html?fixture=session-list&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-audit-row='sidebar'] [data-label]");
  const headings = await page.evaluate(() =>
    [...document.querySelectorAll("[data-audit-row='sidebar'] [data-label]")].map((e) => e.textContent),
  );
  await snap(page.locator("[data-fixture-root]"), { path: `${out}/session-list-${theme}-${view.name}.png`, animations: "disabled" });
  results.push({ mode: "session-list", theme, viewport: view.name, headings });
  // beta started newest, then gamma; alpha is loudest but oldest.
  const expected = ["beta", "gamma", "alpha"];
  if (headings.join(",") !== expected.join(","))
    failures.push({ theme, viewport: view.name, fixture: "session-list", id: "session-list.headings", actual: headings, expected });
  await page.close();
}

/**
 * Real-browser verification of in-session search over lazy-mounted `<details>`
 * folds (1-level `ToolLine`, 2-level `StepGroup -> ToolLine`, and manual fold
 * expansion on an idle session). Runs both normal scheduling and a deterministic
 * rAF-before-commit race (rAF firing before React's MessageChannel commit) so
 * any regression back to rAF-based settling fails this audit gate.
 */
async function auditSearchLazyFold(theme, view, context) {
  const inspectHit = async (page, needle, rowTi) =>
    page.evaluate(
      ({ needle, rowTi }) => {
        const scroller = document.querySelector("[data-audit-scroller]");
        const row = document.querySelector(`[data-ti="${rowTi}"]`);
        const sg = document.querySelector("details[data-step-group]");
        const innerDetails = row?.querySelector("details");
        const scrollerRect = scroller.getBoundingClientRect();
        let hitRect = null;
        let foundText = false;
        if (row) {
          const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
          for (let n = walker.nextNode(); n; n = walker.nextNode()) {
            const idx = n.data.indexOf(needle);
            if (idx >= 0) {
              foundText = true;
              const range = document.createRange();
              range.setStart(n, idx);
              range.setEnd(n, idx + needle.length);
              const r = range.getBoundingClientRect();
              hitRect = { top: +r.top.toFixed(1), bottom: +r.bottom.toFixed(1), height: +r.height.toFixed(1) };
              break;
            }
          }
        }
        const activeSet = CSS.highlights?.get("rh-search-active");
        const activeTexts = activeSet ? [...activeSet].map((r) => r.toString()) : [];
        const inViewport =
          hitRect !== null &&
          hitRect.height > 0 &&
          hitRect.top >= scrollerRect.top - 2 &&
          hitRect.bottom <= scrollerRect.bottom + 2;
        const scrollerCenter = (scrollerRect.top + scrollerRect.bottom) / 2;
        const hitCenter = hitRect ? (hitRect.top + hitRect.bottom) / 2 : null;
        const centerOffsetPx = hitCenter !== null ? +Math.abs(hitCenter - scrollerCenter).toFixed(1) : null;
        return {
          stepGroupOpen: sg ? sg.open : null,
          innerDetailsOpen: innerDetails ? innerDetails.open : null,
          foundText,
          inViewport,
          centerOffsetPx,
          activeHighlighted: activeTexts.some((t) => t.includes(needle)),
        };
      },
      { needle, rowTi },
    );

  const runMode = async (mode, raceRaf) => {
    const page = await context.newPage();
    if (raceRaf) {
      await page.addInitScript(() => {
        const origRaf = window.requestAnimationFrame.bind(window);
        const origCancel = window.cancelAnimationFrame.bind(window);
        const cancelled = new Set();
        const nativeIds = new Map();
        let nextId = 1;
        let burst = 0;
        let resetScheduled = false;
        window.requestAnimationFrame = (cb) => {
          const id = nextId++;
          if (burst >= 8) {
            // Yield to real rAF if a loop schedules >8 frames in one macrotask
            // so recursive rAF callers cannot starve the event loop.
            const nativeId = origRaf((t) => {
              nativeIds.delete(id);
              if (!cancelled.delete(id)) cb(t);
            });
            nativeIds.set(id, nativeId);
            return id;
          }
          burst++;
          if (!resetScheduled) {
            resetScheduled = true;
            setTimeout(() => {
              burst = 0;
              resetScheduled = false;
            }, 0);
          }
          queueMicrotask(() => {
            if (cancelled.delete(id)) return;
            cb(performance.now());
          });
          return id;
        };
        window.cancelAnimationFrame = (id) => {
          cancelled.add(id);
          const nativeId = nativeIds.get(id);
          if (nativeId !== undefined) {
            nativeIds.delete(id);
            origCancel(nativeId);
          }
        };
      });
    }
    await page.goto(`${base}ui-audit/index.html?fixture=search-lazy-fold&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-audit-open-search]");

    const searchFor = async (query) => {
      await page.evaluate(() => {
        const s = document.querySelector("[data-audit-scroller]");
        s.scrollTop = s.scrollHeight;
      });
      const input = page.locator("input[data-session-search-input]");
      if ((await input.count()) === 0) await page.click("[data-audit-open-search]");
      await input.fill(query);
      await input.press("Enter");
    };

    const waitForLanded = async (needle, rowTi, requireStepGroup) => {
      await page
        .waitForFunction(
          ({ needle, rowTi, requireStepGroup }) => {
            const scroller = document.querySelector("[data-audit-scroller]");
            const row = document.querySelector(`[data-ti="${rowTi}"]`);
            if (!scroller || !row) return false;
            if (requireStepGroup) {
              const sg = document.querySelector("details[data-step-group]");
              if (!sg || !sg.open) return false;
            }
            const inner = row.querySelector("details");
            if (!inner || !inner.open) return false;
            const activeSet = CSS.highlights?.get("rh-search-active");
            const highlighted = activeSet ? [...activeSet].some((r) => r.toString().includes(needle)) : false;
            if (!highlighted) return false;
            const scrollerRect = scroller.getBoundingClientRect();
            const scrollerCenter = (scrollerRect.top + scrollerRect.bottom) / 2;
            const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
            for (let n = walker.nextNode(); n; n = walker.nextNode()) {
              const idx = n.data.indexOf(needle);
              if (idx >= 0) {
                const range = document.createRange();
                range.setStart(n, idx);
                range.setEnd(n, idx + needle.length);
                const r = range.getBoundingClientRect();
                const inViewport = r.height > 0 && r.top >= scrollerRect.top - 2 && r.bottom <= scrollerRect.bottom + 2;
                const centerOffset = Math.abs((r.top + r.bottom) / 2 - scrollerCenter);
                return inViewport && centerOffset <= 60;
              }
            }
            return false;
          },
          { needle, rowTi, requireStepGroup },
          { polling: 50, timeout: 3000 },
        )
        .catch(() => undefined);
    };

    await searchFor("AUDIT_SINGLE_LAYER_NEEDLE");
    await waitForLanded("AUDIT_SINGLE_LAYER_NEEDLE", 25, false);
    const single = await inspectHit(page, "AUDIT_SINGLE_LAYER_NEEDLE", 25);
    if (!single.innerDetailsOpen || !single.foundText || !single.inViewport || single.centerOffsetPx === null || single.centerOffsetPx > 60 || !single.activeHighlighted) {
      failures.push({ theme, viewport: view.name, fixture: "search-lazy-fold", id: `search-lazy-fold.${mode}.single`, actual: single, expected: "expanded, centered <=60px in viewport, rh-search-active highlighted" });
    }

    await searchFor("AUDIT_TWO_LAYER_NEEDLE");
    await waitForLanded("AUDIT_TWO_LAYER_NEEDLE", 32, true);
    const nested = await inspectHit(page, "AUDIT_TWO_LAYER_NEEDLE", 32);
    if (!nested.stepGroupOpen || !nested.innerDetailsOpen || !nested.foundText || !nested.inViewport || nested.centerOffsetPx === null || nested.centerOffsetPx > 60 || !nested.activeHighlighted) {
      failures.push({ theme, viewport: view.name, fixture: "search-lazy-fold", id: `search-lazy-fold.${mode}.nested`, actual: nested, expected: "StepGroup + inner ToolLine expanded, centered <=60px in viewport, rh-search-active highlighted" });
    }

    await searchFor("AUDIT_MANUAL_NEEDLE");
    await page
      .waitForFunction(
        () => [...(CSS.highlights?.get("rh-search-active") ?? [])].some((r) => r.toString().includes("AUDIT_MANUAL_NEEDLE")),
        undefined,
        { polling: 50, timeout: 3000 },
      )
      .catch(() => undefined);
    const beforeManualHits = await page.evaluate(() => CSS.highlights?.get("rh-search-hit")?.size ?? 0);
    await page.locator('[data-ti="40"] details > summary').click();
    await page
      .waitForFunction(() => (CSS.highlights?.get("rh-search-hit")?.size ?? 0) >= 1, undefined, { polling: 50, timeout: 3000 })
      .catch(() => undefined);
    const afterManualHits = await page.evaluate(() => CSS.highlights?.get("rh-search-hit")?.size ?? 0);
    if (beforeManualHits !== 0 || afterManualHits < 1) {
      failures.push({ theme, viewport: view.name, fixture: "search-lazy-fold", id: `search-lazy-fold.${mode}.manual-expand`, actual: { beforeManualHits, afterManualHits }, expected: { beforeManualHits: 0, afterManualHits: ">=1" } });
    }
    results.push({ mode: `search-lazy-fold-${mode}`, theme, viewport: view.name, single, nested, beforeManualHits, afterManualHits });
    await page.close();
  };

  await runMode("normal", false);
  await runMode("raf-race", true);
}

/** The languages the composer's pickers are drawn in, and each one's names for the two controls: words about the control, so translated. */
const PICKER_NAMES = {
  en: { effort: "effort", permission: "permission" },
  "zh-CN": { effort: "推理强度", permission: "权限模式" },
};
/** What Turbo's row says it does, and how the transcript says it came on: Droppen's own words, in the page's language. */
const TURBO_HINT_WORDS = { en: "restarts agent, skips all prompts", "zh-CN": "重启 agent，跳过所有确认" };
const TURBO_ON_WORDS = { en: "Turbo on", "zh-CN": "Turbo 已开启" };
/**
 * What the pickers list, the same in every language: an effort rung and a
 * CLI's permission mode are the identifiers the CLI takes, an ACP agent's
 * modes the labels it published, and Turbo is "Turbo". None is translated:
 * the owner's call after #724 ("权限和模型的推理等级应该是不需要i18n 的").
 */
const AGY_EFFORT = "high";
const AGY_PERMISSION_LABELS = ["Default", "Accept edits", "Auto", "Plan", "Turbo"];
const CLAUDE_EFFORT = "high";
const CLAUDE_EFFORTS = ["low", "medium", "high", "xhigh", "max", "ultra"];
const CLAUDE_PERMISSIONS = ["acceptEdits", "auto", "plan", "dontAsk", "bypassPermissions"];

/**
 * An ACP session's composer (`?fixture=acp-permission`), its permission picker
 * opened: the session in the agent's default and in Turbo. The picker's rows
 * keep the list's height and the list its width; Turbo is offered last, with
 * what it does beside its name, and a session in it draws the picker in the
 * danger colour, as a bypass does. In Turbo the transcript says the process
 * runs with the skip-all flag, in the danger colour too.
 *
 * Then a Claude Code session's (`&source=claude`): its effort and permission
 * pickers opened, and a bypass drawn in the danger colour. In English and in
 * Chinese, every row and every closed chip says the identifier itself.
 */
async function auditAcpPermission(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "acp-permission", id, actual, expected });
  const rowH = view.name === "desktop" ? 32 : 44;
  // The foot of the page, where the composer is and its lists open upward.
  const foot = { x: 0, y: view.height - 400, width: view.width, height: 400 };
  const chip = (name) => page.locator(`[data-audit-row="composer"] [role="combobox"][aria-label="${name}"]`);
  const closedOf = (trigger) => trigger.evaluate((el) => ({ text: el.textContent, signal: el.getAttribute("data-signal") }));
  // The list a chip opens, read whole: each row's name apart from the hint after it.
  const openList = async (trigger) => {
    await trigger.click();
    await page.waitForSelector('[role="listbox"] [role="option"]');
    await page.waitForTimeout(250);
    return page.evaluate(() => {
      const list = [...document.querySelectorAll('[role="listbox"]')].at(-1);
      const rows = [...(list?.querySelectorAll('[role="option"]') ?? [])];
      const box = list?.getBoundingClientRect();
      return {
        options: rows.map((row) => {
          const text = row.textContent ?? "";
          const hint = row.querySelector("[data-option-hint]")?.textContent ?? null;
          return { text, label: hint && text.endsWith(hint) ? text.slice(0, -hint.length) : text, h: row.getBoundingClientRect().height, hint };
        }),
        popup: box ? { w: box.width, h: box.height } : null,
      };
    });
  };
  const listShape = (open, where) => {
    for (const o of open.options) if (Math.round(o.h) !== rowH) fail("acp-permission.row-height", { ...where, ...o }, `${rowH}px`);
    if (!open.popup || open.popup.w > 320.5) fail("acp-permission.popup-width", { ...where, popup: open.popup }, "<= 20rem");
  };
  const sameList = (id, open, expected, where) => {
    const labels = open.options.map((o) => o.label);
    if (labels.join("\n") !== expected.join("\n")) fail(id, { ...where, labels }, expected.join(", "));
  };
  for (const lang of Object.keys(PICKER_NAMES)) {
    const names = PICKER_NAMES[lang];
    const tag = lang === "en" ? "" : `-${lang}`;
    for (const permission of ["", "turbo"]) {
      const state = permission || "default";
      const where = { state, lang };
      await page.goto(`${base}ui-audit/index.html?fixture=acp-permission${permission ? `&permission=${permission}` : ""}&lang=${lang}&theme=${theme}`);
      await page.evaluate(() => document.fonts.ready);
      const trigger = chip(names.permission);
      await trigger.waitFor();
      const closed = await closedOf(trigger);
      const effort = await closedOf(chip(names.effort));
      const trace = await page.evaluate(() => {
        const line = document.querySelector("[data-turbo]");
        return line ? { text: line.textContent, signal: line.getAttribute("data-signal"), color: getComputedStyle(line).color } : null;
      });
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      const open = await openList(trigger);
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-open-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      await page.keyboard.press("Escape");
      results.push({ mode: "acp-permission", state, lang, theme, viewport: view.name, closed, effort, open, trace });
      if (permission === "turbo" && (trace?.signal !== "danger" || !trace.text?.startsWith(TURBO_ON_WORDS[lang])))
        fail("acp-permission.trace", { ...where, trace }, `the "${TURBO_ON_WORDS[lang]}" line, in the danger colour`);
      listShape(open, where);
      sameList("acp-permission.agent-labels", open, AGY_PERMISSION_LABELS, where);
      const last = open.options.at(-1);
      if (last?.label !== "Turbo" || last.hint !== TURBO_HINT_WORDS[lang])
        fail("acp-permission.turbo-last", { ...where, last }, `"Turbo" last, saying "${TURBO_HINT_WORDS[lang]}"`);
      if (closed.text !== (permission === "turbo" ? "Turbo" : "Default"))
        fail("acp-permission.closed-label", { ...where, closed }, permission === "turbo" ? "Turbo" : "Default");
      if (effort.text !== AGY_EFFORT) fail("acp-permission.effort-label", { ...where, effort }, AGY_EFFORT);
      if ((closed.signal === "danger") !== (permission === "turbo"))
        fail("acp-permission.danger", { ...where, closed }, permission === "turbo" ? "the danger signal in Turbo" : "no danger signal");
    }
    for (const permission of ["plan", "bypassPermissions"]) {
      const state = `claude-${permission}`;
      const where = { state, lang };
      // Drawn afresh for each list: a select keeps its list mounted, hidden, once it has opened.
      const load = async () => {
        await page.goto(`${base}ui-audit/index.html?fixture=acp-permission&source=claude&permission=${permission}&lang=${lang}&theme=${theme}`);
        await page.evaluate(() => document.fonts.ready);
        await chip(names.permission).waitFor();
      };
      await load();
      const effortChip = chip(names.effort);
      const permissionChip = chip(names.permission);
      const effort = await closedOf(effortChip);
      const closed = await closedOf(permissionChip);
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      if (effort.text !== CLAUDE_EFFORT) fail("acp-permission.claude-effort-label", { ...where, effort }, CLAUDE_EFFORT);
      if (closed.text !== permission) fail("acp-permission.claude-permission-label", { ...where, closed }, permission);
      if ((closed.signal === "danger") !== (permission === "bypassPermissions"))
        fail("acp-permission.claude-danger", { ...where, closed }, permission === "bypassPermissions" ? "the danger signal for a bypass" : "no danger signal");
      if (permission !== "plan") {
        results.push({ mode: "acp-permission", state, lang, theme, viewport: view.name, closed, effort });
        continue;
      }
      const efforts = await openList(effortChip);
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-effort-open-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      await load();
      const permissions = await openList(permissionChip);
      await snap(page, { path: `${out}/acp-permission-${state}${tag}-permission-open-${theme}-${view.name}.png`, clip: foot, animations: "disabled" });
      await page.keyboard.press("Escape");
      results.push({ mode: "acp-permission", state, lang, theme, viewport: view.name, closed, effort, efforts, permissions });
      listShape(efforts, { ...where, picker: "effort" });
      listShape(permissions, { ...where, picker: "permission" });
      sameList("acp-permission.claude-efforts", efforts, CLAUDE_EFFORTS, where);
      sameList("acp-permission.claude-permissions", permissions, CLAUDE_PERMISSIONS, where);
      if ([...efforts.options, ...permissions.options].some((o) => o.hint !== null))
        fail("acp-permission.claude-no-hints", where, "the CLI's identifiers alone, nothing after them");
    }
  }
  await page.close();
}

/**
 * Synthetic transcript tool-use rows (`?fixture=tool-use`): collapsed and
 * expanded StepGroups, MCP/Claude/Codex/ACP tool shapes, diff stats, durations,
 * failure/rejection/running/background states, and collapsible long output.
 * Runs V1–V5 (square corners, no drop shadows, hairline borders, signal-gated
 * colour) and overflow checks on both collapsed and expanded states.
 */
async function auditToolUse(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "tool-use", id, actual, expected });

  const inspect = () =>
    page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]") ?? document.body;
      const probe = document.body.appendChild(document.createElement("span"));
      const tokens = new Set(
        ["bg", "panel", "raised", "hover", "border", "border-strong", "fg", "muted", "faint", "mark"].map((name) => {
          probe.style.color = `var(--color-${name})`;
          return /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)/.exec(getComputedStyle(probe).color)?.slice(1, 4).join(",") ?? "";
        }),
      );
      probe.remove();
      const gray = (c) => {
        const m = /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)/.exec(c);
        if (!m || (m[4] !== undefined && Number(m[4]) === 0)) return true;
        const [r, g, b] = [Number(m[1]), Number(m[2]), Number(m[3])];
        return Math.max(r, g, b) - Math.min(r, g, b) < 3 || tokens.has(`${m[1]},${m[2]},${m[3]}`);
      };
      const allowedColor = (e) =>
        Boolean(e.closest("[data-signal],[data-edge],[data-activity],[data-unread],[data-pane-state],[data-diff],[data-allow-color]"));
      const all = [root, ...root.querySelectorAll("*")].filter((e) => {
        const r = e.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      });
      const invalidRadiusShadow = all
        .filter((e) => !e.closest("[data-shape]"))
        .map((e) => {
          const s = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), radius: s.borderRadius, shadow: s.boxShadow };
        })
        .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !/inset/.test(x.shadow) && !/0px 0px 0px 0px/.test(x.shadow)));
      const invalidBorderW = all
        .map((e) => {
          const s = getComputedStyle(e);
          const widths = [s.borderTopWidth, s.borderRightWidth, s.borderBottomWidth, s.borderLeftWidth].map((w) => parseFloat(w) || 0);
          const maxW = Math.max(...widths);
          return { tag: e.tagName, maxW, leftW: widths[3], signal: Boolean(e.closest("[data-signal],[data-edge]")) };
        })
        .filter((x) => x.maxW > 2 || (x.maxW === 2 && !x.signal));
      const invalidColor = all
        .filter((e) => !allowedColor(e))
        .filter((e) => {
          const s = getComputedStyle(e);
          return !gray(s.color) || !gray(s.backgroundColor) || !gray(s.borderTopColor) || !gray(s.borderLeftColor);
        })
        .map((e) => {
          const s = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), color: s.color, bg: s.backgroundColor, borderL: s.borderLeftColor };
        });
      const wrappedRows = [...root.querySelectorAll('[data-step-row="tool"] > summary, [data-step-row="thinking"] > summary')]
        .map((summary) => {
          const r = summary.getBoundingClientRect();
          return { text: (summary.textContent ?? "").trim().slice(0, 48), height: Math.round(r.height * 10) / 10 };
        })
        .filter((x) => x.height > 26);
      const stepGroupGeom = [...root.querySelectorAll("details[data-step-group][open]")]
        .map((group) => {
          const groupCaret = group.querySelector(":scope > summary [data-group-caret]");
          const groupLabel = group.querySelector(":scope > summary [data-group-label]");
          const guide = group.querySelector(":scope > [data-step-guide]");
          const rowCaret = group.querySelector("[data-step-row] [data-row-caret]");
          if (!groupCaret || !groupLabel || !guide || !rowCaret) return null;
          const gc = groupCaret.getBoundingClientRect();
          const gl = groupLabel.getBoundingClientRect();
          const gd = guide.getBoundingClientRect();
          const rc = rowCaret.getBoundingClientRect();
          const caretCenter = gc.left + gc.width / 2;
          return {
            caretCenter: Math.round(caretCenter * 10) / 10,
            guideLeft: Math.round(gd.left * 10) / 10,
            guideDelta: Math.round(Math.abs(gd.left - caretCenter) * 10) / 10,
            labelLeft: Math.round(gl.left * 10) / 10,
            rowCaretLeft: Math.round(rc.left * 10) / 10,
            alignDelta: Math.round(Math.abs(rc.left - gl.left) * 10) / 10,
            indent: Math.round((rc.left - gc.left) * 10) / 10,
          };
        })
        .filter(Boolean);
      return {
        height: Math.ceil(root.getBoundingClientRect().height),
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        invalidRadiusShadow,
        invalidBorderW,
        invalidColor,
        wrappedRows,
        stepGroupGeom,
      };
    });

  const fitViewport = async () => {
    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 16) });
    await page.waitForTimeout(150);
  };

  for (const lang of ["en", "zh-CN"]) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=tool-use&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-fixture-root]");
    await fitViewport();
    const overview = await inspect();
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/tool-use${tag}-${theme}-${view.name}.png`, animations: "disabled" });
    results.push({ mode: "tool-use", state: "overview", lang, theme, viewport: view.name, ...overview });

    const where = { lang, state: "overview" };
    if (overview.overflow.doc > overview.overflow.win + 1) fail("tool-use.overflow", { ...where, ...overview.overflow }, "no horizontal overflow");
    if (overview.invalidRadiusShadow.length) fail("tool-use.radius-shadow", { ...where, items: overview.invalidRadiusShadow.slice(0, 5) }, "V1/V2: square corners, no drop shadows");
    if (overview.invalidBorderW.length) fail("tool-use.border-width", { ...where, items: overview.invalidBorderW.slice(0, 5) }, "V3: 1px borders (2px only for signals)");
    if (overview.invalidColor.length) fail("tool-use.color", { ...where, items: overview.invalidColor.slice(0, 5) }, "V4/V5: non-gray colour only inside signal/diff markers");
    if (overview.wrappedRows.length) fail("tool-use.single-line-row", { ...where, items: overview.wrappedRows.slice(0, 5) }, "every tool and thinking row stays single-line (height <= 26px)");
    for (const geom of overview.stepGroupGeom) {
      if (geom.guideDelta > 2) fail("tool-use.guide-under-caret", { ...where, geom }, "step-group vertical guide centered under group chevron (<= 2px)");
      if (geom.alignDelta > 2) fail("tool-use.row-caret-align", { ...where, geom }, "step row chevron left-aligned with group label (<= 2px)");
      if (geom.indent < 15 || geom.indent > 22) fail("tool-use.group-indent", { ...where, geom }, "step-group total indent within 16-20px (tolerance 15-22px)");
    }

    if (lang === "en") {
      // Open representative rows: MCP legacy fallback (data-ti=100), Edit diff (data-ti=112), Failed Bash (data-ti=120), Long output standalone.
      for (const sel of [
        '[data-ti="100"] details > summary',
        '[data-ti="112"] details > summary',
        '[data-ti="120"] details > summary',
        '[data-tool-case="long-output"] details > summary',
      ]) {
        const loc = page.locator(sel).first();
        if ((await loc.count()) > 0) await loc.click();
      }
      await page.waitForTimeout(150);
      await fitViewport();
      const expanded = await inspect();
      await snap(page, { path: `${out}/tool-use-expanded-${theme}-${view.name}.png`, animations: "disabled" });
      results.push({ mode: "tool-use", state: "expanded", lang, theme, viewport: view.name, ...expanded });
      const whereExp = { lang, state: "expanded" };
      if (expanded.overflow.doc > expanded.overflow.win + 1) fail("tool-use.expanded-overflow", { ...whereExp, ...expanded.overflow }, "no horizontal overflow");
      if (expanded.invalidRadiusShadow.length) fail("tool-use.expanded-radius-shadow", { ...whereExp, items: expanded.invalidRadiusShadow.slice(0, 5) }, "V1/V2: square corners, no drop shadows");
      if (expanded.invalidBorderW.length) fail("tool-use.expanded-border-width", { ...whereExp, items: expanded.invalidBorderW.slice(0, 5) }, "V3: 1px borders (2px only for signals)");
      if (expanded.invalidColor.length) fail("tool-use.expanded-color", { ...whereExp, items: expanded.invalidColor.slice(0, 5) }, "V4/V5: non-gray colour only inside signal/diff markers");

      // Interactive per-row hover & expand/collapse isolation on the mixed StepGroup (desktop fine pointer).
      if (view.name === "desktop") {
        const mixed = page.locator("[data-audit-mixed-steps]");
        const groupDetails = mixed.locator("details").first();
        const groupSummary = groupDetails.locator(":scope > summary");
        if (!(await groupDetails.evaluate((el) => el.open))) {
          await groupSummary.click();
          await page.waitForTimeout(100);
        }
        await fitViewport();

        const checkHoverOnly = async (targetKind, targetIndex, label) => {
          const target = mixed.locator(`[data-step-row="${targetKind}"] > summary`).nth(targetIndex);
          await target.hover();
          await page.waitForTimeout(50);
          const state = await page.evaluate(
            ({ kind, idx }) => {
              const root = document.querySelector("[data-audit-mixed-steps]");
              const rows = [...root.querySelectorAll("[data-step-row]")].map((row) => {
                const summary = row.querySelector(":scope > summary");
                const bg = summary ? getComputedStyle(summary).backgroundColor : "";
                const painted = bg !== "" && bg !== "rgba(0, 0, 0, 0)" && bg !== "transparent";
                return {
                  kind: row.getAttribute("data-step-row"),
                  open: row.tagName === "DETAILS" ? row.open : false,
                  cssHover: summary ? summary.matches(":hover") : false,
                  bg,
                  painted,
                };
              });
              const matchingKind = rows.filter((r) => r.kind === kind);
              const expected = matchingKind[idx] ?? null;
              return { rows, expected };
            },
            { kind: targetKind, idx: targetIndex },
          );
          const bad = state.rows.filter((r) =>
            r === state.expected
              ? !r.cssHover || !r.painted
              : r.cssHover || r.painted,
          );
          if (!state.expected || bad.length > 0) {
            fail("tool-use.mixed-hover-isolation", { label, expected: state.expected, bad }, "only the hovered row has :hover and bg-hover");
          }
        };

        await checkHoverOnly("thinking", 1, "thinking #2");
        await checkHoverOnly("thinking", 2, "thinking #3");
        await checkHoverOnly("tool", 1, "tool #2");

        // Click thinking #2 to expand; verify ONLY thinking #2 is open, then hover thinking #1.
        await mixed.locator('[data-step-row="thinking"] > summary').nth(1).click();
        await page.waitForTimeout(100);
        await fitViewport();
        const openRows = await page.evaluate(() => {
          const root = document.querySelector("[data-audit-mixed-steps]");
          return [...root.querySelectorAll("[data-step-row]")].map((row, i) => ({
            i,
            kind: row.getAttribute("data-step-row"),
            open: row.tagName === "DETAILS" ? row.open : false,
          }));
        });
        const openThinking = openRows.filter((r) => r.kind === "thinking").map((r) => r.open);
        const anyToolOpen = openRows.filter((r) => r.kind === "tool").some((r) => r.open);
        if (JSON.stringify(openThinking) !== JSON.stringify([false, true, false]) || anyToolOpen) {
          fail("tool-use.mixed-toggle-isolation", { openRows }, "only thinking #2 is open");
        }
        await checkHoverOnly("thinking", 0, "thinking #1 while #2 open");

        // Collapse and re-expand StepGroup, then hover thinking #2.
        await groupSummary.click();
        await page.waitForTimeout(100);
        await groupSummary.click();
        await page.waitForTimeout(100);
        await fitViewport();
        await checkHoverOnly("thinking", 1, "thinking #2 after collapse/re-expand");
      }
    }
  }
  await page.close();
}

/**
 * Messages from other sessions and Droppen's receipts (`?fixture=cross-session`),
 * flat and in bubbles: V1–V5 and no horizontal overflow over the whole
 * transcript, then a sender's card. On a desktop the name is a link, and
 * hovering it or giving it keyboard focus opens its card, which is named by
 * its title; a click follows the link. On a phone a tap on the name opens the
 * card — a dialog named by its title, with the way into the session — and
 * does not navigate. Escape closes it either way and gives focus back to the
 * name, and the card stays inside the viewport. A sender the list does not
 * have says so, and a list that is not live (`&stale=1`) says how current it
 * is. Outputs `cross-session-<theme>-<viewport>.png` and `cross-session-card-…`.
 */
async function auditCrossSession(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ theme, viewport: view.name, fixture: "cross-session", id, actual, expected });
  const desktop = view.name === "desktop";

  const inspect = () =>
    page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]") ?? document.body;
      const probe = document.body.appendChild(document.createElement("span"));
      const tokens = new Set(
        ["bg", "panel", "raised", "hover", "border", "border-strong", "fg", "muted", "faint", "mark"].map((name) => {
          probe.style.color = `var(--color-${name})`;
          return /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)/.exec(getComputedStyle(probe).color)?.slice(1, 4).join(",") ?? "";
        }),
      );
      probe.remove();
      const gray = (c) => {
        const m = /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)/.exec(c);
        if (!m || (m[4] !== undefined && Number(m[4]) === 0)) return true;
        const [r, g, b] = [Number(m[1]), Number(m[2]), Number(m[3])];
        return Math.max(r, g, b) - Math.min(r, g, b) < 3 || tokens.has(`${m[1]},${m[2]},${m[3]}`);
      };
      const scope = [root, ...document.querySelectorAll("[data-session-card-popup]")];
      const all = scope
        .flatMap((r) => [r, ...r.querySelectorAll("*")])
        .filter((e) => {
          const r = e.getBoundingClientRect();
          return r.width > 0 && r.height > 0;
        });
      const signalled = (e) => Boolean(e.closest("[data-signal],[data-edge],[data-activity],[data-unread],[data-pane-state],[data-diff],[data-allow-color]"));
      const invalidRadiusShadow = all
        .filter((e) => !e.closest("[data-shape]"))
        .map((e) => {
          const st = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), radius: st.borderRadius, shadow: st.boxShadow };
        })
        .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !/inset/.test(x.shadow) && !/0px 0px 0px 0px/.test(x.shadow)));
      const invalidBorderW = all
        .map((e) => {
          const st = getComputedStyle(e);
          const widths = [st.borderTopWidth, st.borderRightWidth, st.borderBottomWidth, st.borderLeftWidth].map((w) => parseFloat(w) || 0);
          return { tag: e.tagName, maxW: Math.max(...widths), signal: Boolean(e.closest("[data-signal],[data-edge]")) };
        })
        .filter((x) => x.maxW > 2 || (x.maxW === 2 && !x.signal));
      const invalidColor = all
        .filter((e) => !signalled(e))
        .filter((e) => {
          const st = getComputedStyle(e);
          return !gray(st.color) || !gray(st.backgroundColor) || !gray(st.borderTopColor) || !gray(st.borderLeftColor);
        })
        .map((e) => {
          const st = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), color: st.color, bg: st.backgroundColor };
        });
      return {
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        userHeads: [...root.querySelectorAll("[data-peer-message]")].filter((m) => /\bUSER\b/.test(m.textContent ?? "")).length,
        peers: root.querySelectorAll("[data-peer-message]").length,
        peerBubbles: root.querySelectorAll("[data-peer-bubble]").length,
        links: root.querySelectorAll("a[data-session-name][href]").length,
        invalidRadiusShadow,
        invalidBorderW,
        invalidColor,
      };
    });
  const v = (where, x) => {
    if (x.overflow.doc > x.overflow.win + 1) fail("cross-session.overflow", { where, ...x.overflow }, "no horizontal overflow");
    if (x.invalidRadiusShadow.length) fail("cross-session.radius-shadow", { where, items: x.invalidRadiusShadow.slice(0, 5) }, "V1/V2: square corners, no drop shadows");
    if (x.invalidBorderW.length) fail("cross-session.border-width", { where, items: x.invalidBorderW.slice(0, 5) }, "V3: 1px borders (2px only for signals)");
    if (x.invalidColor.length) fail("cross-session.color", { where, items: x.invalidColor.slice(0, 5) }, "V4/V5: non-gray colour only inside signal markers");
  };
  const card = page.locator("[data-session-card-popup]");
  const openedCard = async (what) => {
    try {
      await card.first().waitFor({ state: "visible", timeout: 3000 });
      return true;
    } catch {
      fail(`cross-session.${what}-opens`, "no card", `${what} on a sender's name opens its card`);
      return false;
    }
  };
  const closedByEscape = async (what) => {
    await page.keyboard.press("Escape");
    try {
      await card.first().waitFor({ state: "hidden", timeout: 3000 });
    } catch {
      fail("cross-session.escape-closes", what, "Escape closes the card");
    }
  };
  // The card and the name it hangs from, with some of the transcript around them.
  const cardShot = async () => {
    const [a, b] = [await name.boundingBox(), await card.first().boundingBox()];
    const size = page.viewportSize();
    if (!a || !b || !size) return snap(page, { path: `${out}/cross-session-card-${theme}-${view.name}.png`, animations: "disabled" });
    const pad = 32;
    const x = Math.max(0, Math.min(a.x, b.x) - pad);
    const y = Math.max(0, Math.min(a.y, b.y) - pad);
    const right = Math.min(size.width, Math.max(a.x + a.width, b.x + b.width) + pad * 4);
    const bottom = Math.min(size.height, Math.max(a.y + a.height, b.y + b.height) + pad);
    return snap(page, { path: `${out}/cross-session-card-${theme}-${view.name}.png`, animations: "disabled", clip: { x, y, width: right - x, height: bottom - y } });
  };
  const inView = async (what) => {
    const box = await card.first().boundingBox();
    const size = page.viewportSize();
    if (!box || !size || box.x < 0 || box.y < 0 || box.x + box.width > size.width + 0.5 || box.y + box.height > size.height + 0.5) {
      fail("cross-session.card-in-view", { what, box, size }, "the card stays inside the viewport");
    }
  };

  await page.setViewportSize({ width: view.width, height: view.height });
  await page.goto(`${base}ui-audit/index.html?fixture=cross-session&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-fixture-root] [data-peer-message]");
  const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
  await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 16) });
  await page.waitForTimeout(150);
  const overview = await inspect();
  await snap(page, { path: `${out}/cross-session-${theme}-${view.name}.png`, animations: "disabled" });
  results.push({ mode: "cross-session", state: "overview", theme, viewport: view.name, ...overview });
  v("overview", overview);
  if (overview.userHeads) fail("cross-session.no-user-head", overview.userHeads, "no message from another session is signed USER");
  if (overview.peers < 6 || overview.peerBubbles < 3) fail("cross-session.rows", { peers: overview.peers, peerBubbles: overview.peerBubbles }, "every message from another session drawn, in its own bubble in the bubble style");

  // The card is measured where a reader meets it: the first message, in a viewport of the device's own height.
  await page.setViewportSize({ width: view.width, height: view.height });
  const name = page.locator('[data-audit-row="peer-flat"] [data-peer-message] [data-session-name]').first();
  const opened = () => page.evaluate(() => window.__opened ?? []);
  const named = async (what) => {
    const role = desktop ? "group" : "dialog";
    if ((await page.getByRole(role, { name: "Fix the parser's escape handling" }).count()) !== 1) {
      fail("cross-session.card-name", { what, role }, `the card is a ${role} named by its title`);
    }
  };
  const focusBack = async (what, el) => {
    if (!(await el.evaluate((e) => e === document.activeElement || e.contains(document.activeElement)))) {
      fail("cross-session.focus-returns", what, "Escape gives focus back to the name");
    }
  };
  await name.scrollIntoViewIfNeeded();
  if (desktop) {
    if ((await name.evaluate((e) => e.tagName)) !== "A" || !(await name.getAttribute("href"))) {
      fail("cross-session.name-is-link", await name.evaluate((e) => e.outerHTML.slice(0, 120)), "a sender's name is a link on a desktop");
    }
    await name.hover();
    if (await openedCard("hover")) {
      const said = await card.first().innerText();
      if (!/claude-opus-5/.test(said) || !/Fix the parser's escape handling/.test(said)) fail("cross-session.card-rows", said, "the card has the list's title and the peek's model");
      await named("hover");
      await inView("hover");
      v("card", await inspect());
      await cardShot();
      await closedByEscape("hover");
    }
    // Keyboard focus opens it too, without a pointer anywhere near.
    await page.mouse.move(view.width - 4, view.height - 4);
    await page.waitForTimeout(400);
    await page.keyboard.press("Shift");
    await name.focus();
    if (await openedCard("focus")) {
      await named("focus");
      await closedByEscape("focus");
      await focusBack("focus", name);
    }
    // A click follows the link (the view's way of opening a session).
    await name.click();
    if (!(await opened()).includes("claude/7d1e")) fail("cross-session.click-opens", await opened(), "a click on the name opens the session");
    await page.keyboard.press("Escape");
    await page.mouse.move(view.width - 4, view.height - 4);
    await page.waitForTimeout(400);
  } else {
    await name.tap();
    if (await openedCard("tap")) {
      if ((await page.locator("[data-session-card-popup] [data-session-open]").count()) === 0) fail("cross-session.tap-open-button", "none", "the tapped card offers the way into the session");
      if ((await opened()).length) fail("cross-session.tap-stays", await opened(), "a tap opens the card, not the session");
      await named("tap");
      await inView("tap");
      v("card", await inspect());
      await cardShot();
      await closedByEscape("tap");
      await focusBack("tap", name);
    }
  }
  // A sender the list does not have: shown by its envelope, and saying so.
  const unlisted = page.locator('[data-audit-row="peer-flat"] [data-peer-message] [data-session-name]').nth(2);
  await unlisted.scrollIntoViewIfNeeded();
  if (desktop) await unlisted.hover();
  else await unlisted.tap();
  if (await openedCard("unlisted")) {
    const said = await card.first().innerText();
    if (!/not in this device's session list/.test(said) || !/uds:\/tmp\/peer-3\.sock/.test(said)) fail("cross-session.unlisted-card", said, "a sender the list does not have is shown by its envelope, and says so");
    await closedByEscape("unlisted");
  }
  // A list that is not live says how current it is.
  await page.goto(`${base}ui-audit/index.html?fixture=cross-session&style=flat&stale=1&theme=${theme}`);
  await page.waitForSelector("[data-fixture-root] [data-peer-message]");
  const staleName = page.locator("[data-peer-message] [data-session-name]").first();
  if (desktop) await staleName.hover();
  else await staleName.tap();
  if (await openedCard("stale")) {
    if (!/as of /.test(await card.first().innerText())) fail("cross-session.stale-card", await card.first().innerText(), "a card from a list that is not live says how current it is");
    await closedByEscape("stale");
  }
  await page.close();
}

async function auditQuota(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ id, theme, viewport: view.name, actual, expected });

  for (const lang of ["en", "zh-CN"]) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.goto(`${base}ui-audit/index.html?fixture=quota&lang=${lang}&theme=${theme}`);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForSelector("[data-fixture-root] [data-quota-card]");
    const tall = await page.evaluate(() => Math.ceil(document.querySelector("[data-fixture-root]")?.getBoundingClientRect().height ?? 0));
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 16) });
    await page.waitForTimeout(100);

    const measured = await page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]") ?? document.body;
      const probe = document.body.appendChild(document.createElement("span"));
      const tokens = new Set(
        ["bg", "panel", "raised", "hover", "border", "border-strong", "fg", "muted", "faint", "mark"].map((name) => {
          probe.style.color = `var(--color-${name})`;
          return /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)/.exec(getComputedStyle(probe).color)?.slice(1, 4).join(",") ?? "";
        }),
      );
      probe.remove();
      const gray = (c) => {
        const m = /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)/.exec(c);
        if (!m || (m[4] !== undefined && Number(m[4]) === 0)) return true;
        const [r, g, b] = [Number(m[1]), Number(m[2]), Number(m[3])];
        return Math.max(r, g, b) - Math.min(r, g, b) < 3 || tokens.has(`${m[1]},${m[2]},${m[3]}`);
      };
      const all = [root, ...root.querySelectorAll("*")].filter((e) => {
        const r = e.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      });
      const signalled = (e) => Boolean(e.closest("[data-signal],[data-edge],[data-activity],[data-unread],[data-pane-state],[data-diff],[data-allow-color]"));
      const invalidRadiusShadow = all
        .filter((e) => !e.closest("[data-shape]") && !(e.tagName === "INPUT" && (e.type === "radio" || e.type === "checkbox")))
        .map((e) => {
          const st = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), radius: st.borderRadius, shadow: st.boxShadow };
        })
        .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !/inset/.test(x.shadow) && !/0px 0px 0px 0px/.test(x.shadow)));
      const invalidBorderW = all
        .filter((e) => !(e.tagName === "INPUT" && (e.type === "radio" || e.type === "checkbox")))
        .map((e) => {
          const st = getComputedStyle(e);
          const widths = [st.borderTopWidth, st.borderRightWidth, st.borderBottomWidth, st.borderLeftWidth].map((w) => parseFloat(w) || 0);
          return { tag: e.tagName, maxW: Math.max(...widths), signal: Boolean(e.closest("[data-signal],[data-edge]")) };
        })
        .filter((x) => x.maxW > 2 || (x.maxW === 2 && !x.signal));
      const invalidColor = all
        .filter((e) => !signalled(e))
        .filter((e) => {
          const st = getComputedStyle(e);
          return !gray(st.color) || !gray(st.backgroundColor) || !gray(st.borderTopColor) || !gray(st.borderLeftColor);
        })
        .map((e) => {
          const st = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), color: st.color, bg: st.backgroundColor };
        });

      const cards = [...document.querySelectorAll('[data-audit-row="composer-popover"] [data-quota-card]')].map((el) => ({
        role: el.getAttribute("data-quota-card"),
        text: el.textContent ?? "",
        warnSignals: [...el.querySelectorAll('[data-signal="warn"]')].map((w) => (w.textContent ?? "").trim()),
      }));
      const settingsText = document.querySelector('[data-audit-row="settings-accounts"]')?.textContent ?? "";
      return {
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        cards,
        settingsText,
        invalidRadiusShadow,
        invalidBorderW,
        invalidColor,
      };
    });
    const tag = lang === "en" ? "" : `-${lang}`;
    await snap(page, { path: `${out}/quota${tag}-${theme}-${view.name}.png`, animations: "disabled" });
    results.push({ mode: "quota", lang, theme, viewport: view.name, ...measured });

    if (measured.overflow.doc > measured.overflow.win + 1) {
      fail("quota.overflow", { lang, ...measured.overflow }, "no horizontal overflow");
    }
    if (measured.invalidRadiusShadow.length) {
      fail("quota.radius-shadow", { lang, items: measured.invalidRadiusShadow.slice(0, 5) }, "V1/V2: square corners, no drop shadows");
    }
    if (measured.invalidBorderW.length) {
      fail("quota.border-width", { lang, items: measured.invalidBorderW.slice(0, 5) }, "V3: 1px borders (2px only for signals)");
    }
    if (measured.invalidColor.length) {
      fail("quota.color", { lang, items: measured.invalidColor.slice(0, 5) }, "V4/V5: non-gray colour only inside signal markers");
    }
    if (measured.cards.length !== 5) {
      fail("quota.card-count", { lang, count: measured.cards.length }, "4 synthetic accounts + local login card");
    }
    const firstCard = measured.cards[0];
    if (!firstCard || firstCard.role !== "current" || !firstCard.text.includes("Alpha")) {
      fail("quota.active-first", { lang, firstCard }, "bound account Alpha renders first above local login");
    }
    if (firstCard && /usage login expired|用量登录已失效/.test(firstCard.text)) {
      fail("quota.fresh-hides-expired-banner", { lang, text: firstCard.text }, "fresh session reading hides usage login expired on composer card");
    }
    const popoverAll = measured.cards.map((c) => c.text).join("\n");
    if (/now\s*·/.test(popoverAll)) {
      fail("quota.no-past-reset-windows", { lang, popoverAll }, "past-reset windows are never shown with 'now ·'");
    }
    const betaCard = measured.cards.find((c) => c.text.includes("Beta"));
    if (!betaCard || /\b5h\b/.test(betaCard.text) || !/weekly/.test(betaCard.text)) {
      fail("quota.weekly-only-no-5h", { lang, betaCard }, "weekly-only account renders weekly without inventing 5h");
    }
    const gammaCard = measured.cards.find((c) => c.text.includes("Gamma"));
    const deltaCard = measured.cards.find((c) => c.text.includes("Delta"));
    const emptyPattern = lang === "zh-CN" ? /暂无当前数据/ : /no current data/;
    if (!gammaCard || !emptyPattern.test(gammaCard.text)) {
      fail("quota.idle-empty-state", { lang, gammaCard }, "idle account shows clean 'no current data' state");
    }
    if (!deltaCard || !emptyPattern.test(deltaCard.text) || /\b5h\b/.test(deltaCard.text)) {
      fail("quota.expired-windows-hidden", { lang, deltaCard }, "account with only past-reset windows shows 'no current data' and hides expired rows");
    }
    const expiredRe = lang === "zh-CN" ? /用量登录已失效/ : /usage login expired/;
    if (!deltaCard || !expiredRe.test(deltaCard.text)) {
      fail("quota.stale-shows-expired-banner", { lang, deltaCard }, "stale account Delta surfaces the usage login expired banner on composer card");
    }
    if (!deltaCard || !deltaCard.warnSignals.some((w) => expiredRe.test(w))) {
      fail("quota.stale-banner-warn-signal", { lang, deltaCard }, "usage login expired banner carries data-signal=warn");
    }
    if (lang === "en" && !/usage login expired · only affects the idle-time fallback/.test(measured.settingsText)) {
      fail("quota.settings-keeps-idle-notice-en", measured.settingsText, "real Settings AccountRow keeps the faint idle-fallback expired note");
    }
    if (lang === "zh-CN") {
      if (/已过期/.test(popoverAll)) {
        fail("quota.zh-cn-stale-wording", popoverAll, "zh-CN stale wording uses 数据较旧 rather than 已过期");
      }
      if (!/数据较旧/.test(popoverAll)) {
        fail("quota.zh-cn-stale-present", popoverAll, "zh-CN stale cards show 数据较旧");
      }
      if (!/用量登录已失效 · 仅影响空闲时的兜底刷新/.test(measured.settingsText)) {
        fail("quota.settings-keeps-idle-notice", measured.settingsText, "real Settings AccountRow keeps the faint idle-fallback expired note");
      }
    }
  }
  await page.close();
}

/**
 * Settings › Agents & accounts, unified single page (`?fixture=accounts`):
 * the real AgentsSection (unified page header with `+ add` two-step modal,
 * 2-row default bar, single 5-column sortable account list with leading type
 * column, shared limit log, ACP card grid, instant chat) against synthetic
 * data only. Verifies V1–V5/V10, page header & lower section signals, single
 * shared limit log, type/rotation/action-rail alignment, sortable drag handles,
 * two-step `+ add` modal, collapsed/expanded auto-compact editors (plus
 * warn/saved/cleared/old-device), hover states, expanded limit log, and 18px
 * session-header RestChip height.
 */
async function auditAccounts(theme, view, context) {
  const page = await context.newPage();
  const fail = (id, actual, expected) => failures.push({ id, theme, viewport: view.name, actual, expected });
  await page.setViewportSize({ width: view.width, height: view.height });
  await page.goto(`${base}ui-audit/index.html?fixture=accounts&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-fixture-root] [data-account-list] [data-account-row]");
  await page.waitForSelector("[data-fixture-root] [data-acp-card]");
  await page.waitForTimeout(150);
  const fitHeight = async () => {
    const tall = await page.evaluate(() => {
      const sheet = document.querySelector("[data-sheet]");
      const root = document.querySelector("[data-fixture-root]");
      return Math.ceil(
        Math.max(
          sheet?.scrollHeight ?? 0,
          sheet?.getBoundingClientRect().height ?? 0,
          root?.getBoundingClientRect().height ?? 0,
        ),
      );
    });
    await page.setViewportSize({ width: view.width, height: Math.max(view.height, tall + 24) });
    await page.waitForTimeout(100);
  };
  await fitHeight();

  const measureVisuals = () =>
    page.evaluate(() => {
      const root = document.querySelector("[data-fixture-root]") ?? document.body;
      const probe = document.body.appendChild(document.createElement("span"));
      const tokens = new Set(
        ["bg", "panel", "raised", "hover", "border", "border-strong", "fg", "muted", "faint", "mark"].map((name) => {
          probe.style.color = `var(--color-${name})`;
          return /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)/.exec(getComputedStyle(probe).color)?.slice(1, 4).join(",") ?? "";
        }),
      );
      probe.remove();
      const gray = (c) => {
        const m = /rgba?\(([\d.]+), ([\d.]+), ([\d.]+)(?:, ([\d.]+))?\)/.exec(c);
        if (!m || (m[4] !== undefined && Number(m[4]) === 0)) return true;
        const [r, g, b] = [Number(m[1]), Number(m[2]), Number(m[3])];
        return Math.max(r, g, b) - Math.min(r, g, b) < 3 || tokens.has(`${m[1]},${m[2]},${m[3]}`);
      };
      const all = [root, ...root.querySelectorAll("*")].filter((e) => {
        const r = e.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      });
      const signalled = (e) => Boolean(e.closest("[data-signal],[data-edge],[data-activity],[data-unread],[data-pane-state],[data-diff],[data-allow-color]"));
      const invalidRadiusShadow = all
        .filter((e) => !e.closest("[data-shape]") && !(e.tagName === "INPUT" && (e.type === "radio" || e.type === "checkbox")))
        .map((e) => {
          const st = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), radius: st.borderRadius, shadow: st.boxShadow };
        })
        .filter((x) => parseFloat(x.radius) > 0 || (x.shadow !== "none" && !/inset/.test(x.shadow) && !/0px 0px 0px 0px/.test(x.shadow)));
      const invalidBorderW = all
        .filter((e) => !(e.tagName === "INPUT" && (e.type === "radio" || e.type === "checkbox")))
        .map((e) => {
          const st = getComputedStyle(e);
          const widths = [st.borderTopWidth, st.borderRightWidth, st.borderBottomWidth, st.borderLeftWidth].map((w) => parseFloat(w) || 0);
          return { tag: e.tagName, maxW: Math.max(...widths), signal: Boolean(e.closest("[data-signal],[data-edge]")) };
        })
        .filter((x) => x.maxW > 2 || (x.maxW === 2 && !x.signal));
      const invalidColor = all
        .filter((e) => !signalled(e))
        .filter((e) => {
          const st = getComputedStyle(e);
          return !gray(st.color) || !gray(st.backgroundColor) || !gray(st.borderTopColor) || !gray(st.borderLeftColor);
        })
        .map((e) => {
          const st = getComputedStyle(e);
          return { tag: e.tagName, text: (e.textContent ?? "").trim().slice(0, 32), color: st.color, bg: st.backgroundColor };
        });
      const rootBox = (root.querySelector("[data-sheet]") ?? root).getBoundingClientRect();
      const primaries = [...root.querySelectorAll('[data-variant="primary"]')].filter((e) => e.getBoundingClientRect().width > 0).length;
      const mapRow = (el) => {
        const rb = el.getBoundingClientRect();
        const typeEl = el.querySelector("[data-account-type]");
        const tb = typeEl?.getBoundingClientRect();
        const rotEl = el.querySelector("[data-account-rotation]");
        const rotB = rotEl?.getBoundingClientRect();
        const actions = el.querySelector("[data-account-actions]");
        const ab = actions?.getBoundingClientRect();
        const handle = el.querySelector("[data-drag-handle]");
        const hb = handle?.getBoundingClientRect();
        const nameBtn = el.querySelector('button[title*="rename account"]');
        const toggle = el.querySelector("[data-compact-toggle]");
        return {
          id: el.getAttribute("data-account-row"),
          provider: el.getAttribute("data-provider"),
          type: typeEl?.getAttribute("data-account-type") ?? null,
          typeLeft: tb ? Math.round(tb.left) : null,
          rotationLeft: rotB && rotB.width > 0 ? Math.round(rotB.left) : null,
          rowTop: Math.round(rb.top),
          actionsTop: ab ? Math.round(ab.top) : null,
          actionsRight: ab ? Math.round(ab.right) : null,
          handleRoleDesc: handle?.getAttribute("aria-roledescription") ?? null,
          handleHeight: hb ? Math.round(hb.height) : null,
          nameFontSize: nameBtn ? getComputedStyle(nameBtn).fontSize : null,
          toggleHeight: toggle ? Math.round(toggle.getBoundingClientRect().height) : null,
        };
      };
      const allAccountRows = [...root.querySelectorAll("[data-account-list] [data-account-row]")].map(mapRow);
      const rows = allAccountRows.filter((r) => r.provider === "claude");
      const codexRows = allAccountRows.filter((r) => r.provider === "codex");
      const sections = [...root.querySelectorAll("[data-provider-section]")].map((el) => el.getAttribute("data-provider-section"));
      const pageHeaderEl = root.querySelector("[data-agents-header]");
      const pageHeader = pageHeaderEl
        ? (() => {
            const hBox = pageHeaderEl.getBoundingClientRect();
            const headingEl = pageHeaderEl.querySelector("h2");
            const headingBox = headingEl?.getBoundingClientRect() ?? null;
            const addBtn = pageHeaderEl.querySelector('[data-add-entry][data-variant="primary"]');
            const addBox = addBtn?.getBoundingClientRect() ?? null;
            return {
              countText: pageHeaderEl.querySelector("[data-accounts-count]")?.textContent?.trim() ?? null,
              warn: Boolean(pageHeaderEl.querySelector('[data-signal="warn"]')),
              failed: Boolean(pageHeaderEl.querySelector('[data-signal="failed"]')),
              addPrimary: addBtn !== null,
              headingSize: headingEl ? getComputedStyle(headingEl).fontSize : null,
              addRightGap: addBox ? Math.round(hBox.right - addBox.right) : null,
              addSameTopRow: Boolean(addBox && headingBox && Math.abs(addBox.top - headingBox.top) <= 12),
              addRightOfHeading: Boolean(addBox && headingBox && addBox.left >= headingBox.right - 1),
            };
          })()
        : null;
      const defaultRows = [...root.querySelectorAll("[data-default-row]")].map((row) => ({
        provider: row.getAttribute("data-default-row"),
        hasSelect: Boolean(row.querySelector("[data-default-select] button")),
        labelFontSize: row.querySelector("[data-default-label]") ? getComputedStyle(row.querySelector("[data-default-label]")).fontSize : null,
      }));
      const legacyTabs = root.querySelectorAll('[role="tablist"], [role="tab"]').length;
      const limitLogs = root.querySelectorAll("[data-limit-log]").length;
      const limitLogScope = root.querySelector("[data-limit-log] [data-label]")?.textContent?.trim() ?? null;
      const acpCards = root.querySelectorAll('[data-provider-section="acp"] [data-acp-card]').length;
      const sectionHeaders = [...root.querySelectorAll("[data-provider-header]")].map((h) => ({
        id: h.getAttribute("data-provider-header"),
        warn: Boolean(h.querySelector('[data-signal="warn"]')),
        failed: Boolean(h.querySelector('[data-signal="failed"]')),
        headingSize: h.querySelector("h2") ? getComputedStyle(h.querySelector("h2")).fontSize : null,
      }));
      const toggles = [...root.querySelectorAll('[data-account-row][data-provider="claude"] [data-compact-toggle]')].map((el) =>
        el.getAttribute("data-compact-toggle"),
      );
      const fields = [...root.querySelectorAll('[data-account-row][data-provider="claude"] [data-compact-window]')].map((el) => {
        const input = el.querySelector("input");
        const box = el.getBoundingClientRect();
        const inputStyle = input ? getComputedStyle(input) : null;
        return {
          state: el.getAttribute("data-compact-window"),
          text: (el.textContent ?? "").trim(),
          value: input?.value ?? null,
          disabled: input?.disabled ?? null,
          inputHeight: input ? Math.round(input.getBoundingClientRect().height) : null,
          inputFontSize: inputStyle?.fontSize ?? null,
          inside: box.left >= rootBox.left - 0.5 && box.right <= rootBox.right + 0.5,
        };
      });
      const localSignedOut = Boolean(root.querySelector('[data-local-signed-out][data-signal="warn"]'));
      const quotaWarn = Boolean(
        [...root.querySelectorAll('[data-account-row] [data-signal="warn"]')].find((el) => /weekly limit/i.test(el.textContent ?? "")),
      );
      return {
        overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
        primaries,
        sections,
        pageHeader,
        defaultRows,
        legacyTabs,
        limitLogs,
        limitLogScope,
        acpCards,
        sectionHeaders,
        allAccountRows,
        rows,
        codexRows,
        toggles,
        fields,
        localSignedOut,
        quotaWarn,
        invalidRadiusShadow,
        invalidBorderW,
        invalidColor,
      };
    });

  const initial = await measureVisuals();
  await snap(page, { path: `${out}/accounts-${theme}-${view.name}.png`, animations: "disabled" });

  // Verify two-step `+ add` modal across all 4 types:
  // - Step 1 lists all 4 types (claude-oauth, claude-env, codex-env, acp)
  // - Each account Step 2 opens with a back button and exactly 1 visible primary button (V10)
  // - Picking ACP hands off cleanly to AgentDialog with focus inside AgentDialog (not stolen back to `+ add`)
  // - Escape closes both AgentDialog and AddAccountModal cleanly.
  await page.locator("[data-fixture-root] button[data-add-entry]").click();
  await page.waitForSelector('[data-add-modal-step="pick"]');
  const step1Types = await page.evaluate(() =>
    [...document.querySelectorAll("[data-add-type]")].map((b) => b.getAttribute("data-add-type")),
  );
  const step2Checks = {};
  for (const type of ["claude-oauth", "claude-env", "codex-env"]) {
    await page.locator(`[data-add-type="${type}"]`).click();
    await page.waitForSelector(`[data-add-modal-step="${type}"]`);
    step2Checks[type] = await page.evaluate(() => ({
      hasBack: Boolean(document.querySelector("[data-add-back]")),
      dialogPrimaries: [...document.querySelectorAll('[role="dialog"] [data-variant="primary"]')].filter(
        (e) => e.getBoundingClientRect().width > 0,
      ).length,
    }));
    await page.locator("[data-add-back]").click();
    await page.waitForSelector('[data-add-modal-step="pick"]');
  }
  await page.locator('[data-add-type="acp"]').click();
  await page.waitForSelector('[role="dialog"] [data-acp-choice]');
  await page.waitForTimeout(120);
  const acpHandoff = await page.evaluate(() => {
    const acpDialog = document.querySelector('[role="dialog"] [data-acp-choice]')?.closest('[role="dialog"]') ?? null;
    const firstPreset = acpDialog?.querySelector("[data-acp-choice]") ?? null;
    const active = document.activeElement;
    return {
      addModalClosed: !document.querySelector("[data-add-modal-step]"),
      acpDialogOpen: Boolean(acpDialog),
      firstPresetId: firstPreset?.getAttribute("data-acp-choice") ?? null,
      focusOnFirstPreset: Boolean(firstPreset && active === firstPreset),
      activeElement: active
        ? `${active.tagName.toLowerCase()}${active.getAttribute("data-acp-choice") ? `[data-acp-choice=${active.getAttribute("data-acp-choice")}]` : active.getAttribute("data-add-entry") !== null ? "[data-add-entry]" : active.getAttribute("aria-label") ? `[aria-label=${active.getAttribute("aria-label")}]` : ""}`
        : null,
    };
  });
  await page.keyboard.press("Escape");
  await page.waitForTimeout(100);
  const acpAfterClose = await page.evaluate(() => {
    const active = document.activeElement;
    const addBtn = document.querySelector("[data-fixture-root] button[data-add-entry]");
    return {
      acpClosed: !document.querySelector('[role="dialog"]'),
      focusReturnedToAdd: Boolean(addBtn && active === addBtn),
      activeAfterClose: active
        ? `${active.tagName.toLowerCase()}${active.getAttribute("data-add-entry") !== null ? "[data-add-entry]" : ""}`
        : null,
    };
  });

  await page.locator("[data-fixture-root] button[data-add-entry]").click();
  await page.waitForSelector('[data-add-modal-step="pick"]');
  await page.keyboard.press("Escape");
  await page.waitForTimeout(100);
  const modalClosed = await page.evaluate(() => !document.querySelector("[data-add-modal-step]"));
  const addModalCheck = { step1Types, step2Checks, acpHandoff, ...acpAfterClose, modalClosed };

  // Desktop hover check: clickable controls respond on hover (rename button
  // underlines, action button paints hover), while non-clickable row background
  // stays unwashed (docs/ui-spec.md §3).
  let hover = null;
  if (view.name === "desktop") {
    const firstRow = page.locator("[data-fixture-root] [data-account-list] [data-account-row]").first();
    const rowBgBefore = await firstRow.evaluate((el) => getComputedStyle(el).backgroundColor);
    const box = await firstRow.boundingBox();
    if (box) await page.mouse.move(box.x + box.width * 0.5, box.y + 10);
    await page.waitForTimeout(80);
    const rowBgHovered = await firstRow.evaluate((el) => getComputedStyle(el).backgroundColor);
    const nameBtn = firstRow.locator('button[title*="rename account"]').first();
    await nameBtn.hover();
    await page.waitForTimeout(80);
    const nameUnderline = await nameBtn.evaluate((el) => getComputedStyle(el).textDecorationLine);
    const actionBtn = firstRow.locator('[data-account-actions] button[data-variant="ghost"]').first();
    const actionBgBefore = await actionBtn.evaluate((el) => getComputedStyle(el).backgroundColor);
    await actionBtn.hover();
    await page.waitForTimeout(80);
    const actionBgAfter = await actionBtn.evaluate((el) => getComputedStyle(el).backgroundColor);
    hover = {
      rowUnwashed: rowBgHovered === rowBgBefore,
      nameUnderlined: nameUnderline.includes("underline"),
      actionChanged: actionBgAfter !== actionBgBefore,
    };
    await page.mouse.move(0, 0);
  }

  // Expand all auto-compact window disclosures and inspect their fields.
  const toggleLocators = page.locator('[data-fixture-root] [data-account-row][data-provider="claude"] [data-compact-toggle]');
  const toggleCount = await toggleLocators.count();
  for (let i = 0; i < toggleCount; i++) {
    await toggleLocators.nth(i).click();
  }
  await page.waitForTimeout(150);
  await fitHeight();
  const expanded = await measureVisuals();
  for (const state of ["set", "block"]) {
    const field = page.locator(`[data-fixture-root] [data-compact-window="${state}"]`).first();
    if (await field.count()) await snap(field.locator("xpath=ancestor::*[@data-account-row]"), { path: `${out}/accounts-${state}-${theme}-${view.name}.png`, animations: "disabled" });
  }

  // Expand the shared limit log and verify its events and visual compliance.
  const limitBtn = page.locator("[data-fixture-root] [data-limit-log] button[aria-expanded]").first();
  let limitLogCount = 0;
  let limitLogVisual = null;
  if (await limitBtn.count()) {
    await limitBtn.click();
    await page.waitForSelector("[data-fixture-root] [data-limit-log] pre");
    await page.waitForTimeout(120);
    await fitHeight();
    limitLogCount = await page.locator("[data-fixture-root] [data-limit-log] li").count();
    limitLogVisual = await measureVisuals();
  }
  results.push({ mode: "accounts", theme, viewport: view.name, initial, expanded, limitLogCount, hover, addModalCheck });

  // The states typing brings, on the first account's row: a box that holds no
  // window, a saved one, clearing an overridden window, and an old device.
  const typedStates = {};
  const box = page.locator("[data-fixture-root] [data-compact-window] input").first();
  if (await box.count()) {
    const row = page.locator("[data-fixture-root] [data-compact-window]").first().locator("xpath=ancestor::*[@data-account-row]");
    await box.fill("50k");
    await page.waitForSelector('[data-fixture-root] [data-compact-window] [role=status] [data-signal="warn"]');
    typedStates.warn = await box.evaluate((el) => ({
      invalid: el.getAttribute("aria-invalid"),
      hint: (el.getAttribute("aria-describedby") ?? "")
        .split(" ")
        .map((id) => document.getElementById(id)?.textContent ?? "")
        .join(" "),
    }));
    await snap(row, { path: `${out}/accounts-warn-${theme}-${view.name}.png`, animations: "disabled" });
    await box.press("Escape");
    await box.fill("600k");
    await box.press("Enter");
    await page.waitForSelector('[data-fixture-root] [data-compact-window] [role=status] [data-signal="ok"]');
    typedStates.saved = await row.locator('[role=status] [data-signal="ok"]').first().innerText();
    await snap(row, { path: `${out}/accounts-saved-${theme}-${view.name}.png`, animations: "disabled" });
    const overridden = page.locator('[data-fixture-root] [data-compact-window="block"]').last();
    if (await overridden.locator("button").count()) {
      await overridden.locator("button").click();
      await overridden.locator('[role=status] [data-signal="ok"]').waitFor();
      typedStates.cleared = await overridden.locator('[role=status] [data-signal="ok"]').innerText();
      typedStates.clearedFocus = await page.evaluate(() => document.activeElement?.id ?? "");
      await snap(overridden.locator("xpath=ancestor::*[@data-account-row]"), { path: `${out}/accounts-cleared-${theme}-${view.name}.png`, animations: "disabled" });
    }
    await page.goto(`${base}ui-audit/index.html?fixture=accounts&theme=${theme}&server=old`);
    await page.evaluate(() => document.fonts.ready);
    await page.locator('[data-fixture-root] [data-account-row][data-provider="claude"] [data-compact-toggle]').first().click();
    const oldBox = page.locator("[data-fixture-root] [data-compact-window] input").first();
    await oldBox.waitFor();
    await oldBox.fill("500k");
    await oldBox.press("Enter");
    await page.waitForSelector('[data-fixture-root] [data-compact-window] [role=status] [data-signal="failed"]');
    typedStates.error = await page.locator('[data-fixture-root] [data-compact-window] [role=status] [data-signal="failed"]').first().innerText();
    await snap(page.locator("[data-fixture-root] [data-compact-window]").first().locator("xpath=ancestor::*[@data-account-row]"), {
      path: `${out}/accounts-error-${theme}-${view.name}.png`,
      animations: "disabled",
    });
  }
  results.push({ mode: "accounts-typed", theme, viewport: view.name, ...typedStates });

  // Session header check: shared RestChip keeps its compact 18px height aligned
  // with the adjacent SessionAccountBadge trigger (bound account + local login).
  await page.goto(`${base}ui-audit/index.html?fixture=accounts&view=session-header&theme=${theme}`);
  await page.evaluate(() => document.fonts.ready);
  await page.waitForSelector("[data-session-header-row='bound'] [data-signal='warn']");
  await page.waitForSelector("[data-session-header-row='local'] [data-signal='failed']");
  await page.waitForTimeout(100);
  const sessionHeader = await page.evaluate(() => {
    const rows = [...document.querySelectorAll("[data-session-header-row]")].map((row) => {
      const trigger = row.querySelector("button");
      const chip = row.querySelector("[data-signal]");
      return {
        kind: row.getAttribute("data-session-header-row"),
        triggerH: trigger ? +trigger.getBoundingClientRect().height.toFixed(1) : null,
        chipH: chip ? +chip.getBoundingClientRect().height.toFixed(1) : null,
        signal: chip?.getAttribute("data-signal") ?? null,
      };
    });
    return {
      overflow: { doc: document.documentElement.scrollWidth, win: window.innerWidth },
      rows,
    };
  });
  await snap(page.locator("[data-session-header-audit]"), {
    path: `${out}/accounts-session-header-${theme}-${view.name}.png`,
    animations: "disabled",
  });
  results.push({ mode: "accounts-session-header", theme, viewport: view.name, ...sessionHeader });

  for (const [label, snapData] of [
    ["initial", initial],
    ["expanded", expanded],
    ...(limitLogVisual ? [["limit-log", limitLogVisual]] : []),
  ]) {
    if (snapData.overflow.doc > snapData.overflow.win + 1) fail(`accounts.${label}.overflow`, snapData.overflow, "no horizontal overflow");
    if (snapData.invalidRadiusShadow.length) fail(`accounts.${label}.radius-shadow`, snapData.invalidRadiusShadow.slice(0, 5), "V1/V2: square corners, no drop shadows");
    if (snapData.invalidBorderW.length) fail(`accounts.${label}.border-width`, snapData.invalidBorderW.slice(0, 5), "V3: 1px borders (2px only for signals)");
    if (snapData.invalidColor.length) fail(`accounts.${label}.color`, snapData.invalidColor.slice(0, 5), "V4/V5: non-gray colour only inside signal markers");
    if (snapData.primaries > 1) fail(`accounts.${label}.primary-count`, snapData.primaries, "V10: at most 1 visible primary button");
  }
  if (
    initial.sections.join(",") !== "accounts,acp,chat" ||
    initial.defaultRows.map((d) => d.provider).join(",") !== "claude,codex" ||
    initial.defaultRows.some((d) => !d.hasSelect) ||
    initial.legacyTabs !== 0
  ) {
    fail(
      "accounts.unified-page",
      { sections: initial.sections, defaultRows: initial.defaultRows, legacyTabs: initial.legacyTabs },
      "unified accounts section (with claude & codex default selects), acp, chat on one page with 0 legacy tabs",
    );
  }
  if (
    !initial.pageHeader ||
    initial.pageHeader.countText !== "8 accounts" ||
    !initial.pageHeader.warn ||
    !initial.pageHeader.failed ||
    !initial.pageHeader.addPrimary ||
    initial.pageHeader.headingSize !== "14px"
  ) {
    fail("accounts.page-header-signals", initial.pageHeader, "14px header with 8 accounts count, red + amber signals, and sole primary + add button");
  }
  if (
    !initial.pageHeader?.addSameTopRow ||
    !initial.pageHeader?.addRightOfHeading ||
    (initial.pageHeader?.addRightGap ?? 999) > 16
  ) {
    fail("accounts.page-header-alignment", initial.pageHeader, "+ add button sits flush right on row 1 beside the heading on desktop and mobile");
  }
  if (initial.limitLogs !== 1 || !initial.limitLogScope) {
    fail("accounts.single-limit-log", { limitLogs: initial.limitLogs, scope: initial.limitLogScope }, "one shared CLI limit log with a scope title");
  }
  if (initial.allAccountRows.length !== 8 || initial.rows.length !== 6 || initial.codexRows.length !== 2) {
    fail("accounts.row-count", { total: initial.allAccountRows.length, claude: initial.rows.length, codex: initial.codexRows.length }, "8 managed accounts in one unified list (6 Claude + 2 Codex)");
  }
  if (initial.allAccountRows.some((r) => !r.type || !r.handleRoleDesc)) {
    fail("accounts.type-and-handles", initial.allAccountRows, "every row renders a leading type column and sortable drag handle");
  }
  if (initial.acpCards !== 3) fail("accounts.acp-card-count", initial.acpCards, "3 synthetic ACP cards");
  const step2Ok = ["claude-oauth", "claude-env", "codex-env"].every(
    (type) => addModalCheck.step2Checks?.[type]?.hasBack && addModalCheck.step2Checks?.[type]?.dialogPrimaries === 1,
  );
  if (
    addModalCheck.step1Types.join(",") !== "claude-oauth,claude-env,codex-env,acp" ||
    !step2Ok ||
    !addModalCheck.acpHandoff?.addModalClosed ||
    !addModalCheck.acpHandoff?.acpDialogOpen ||
    !addModalCheck.acpClosed ||
    !addModalCheck.modalClosed
  ) {
    fail(
      "accounts.add-modal",
      addModalCheck,
      "two-step + add modal lists all 4 types, opens Step 2 for every account type (with back button & 1 primary) and ACP AgentDialog, and closes cleanly on Escape",
    );
  }
  if (!addModalCheck.acpHandoff?.focusOnFirstPreset || !addModalCheck.focusReturnedToAdd) {
    fail(
      "accounts.add-modal-acp-focus",
      {
        acpHandoff: addModalCheck.acpHandoff,
        focusReturnedToAdd: addModalCheck.focusReturnedToAdd,
        activeAfterClose: addModalCheck.activeAfterClose,
      },
      "picking ACP agent focuses the first preset inside AgentDialog, and closing returns focus to the + add button",
    );
  }
  const [acpSecH, chatSecH] = initial.sectionHeaders;
  if (
    !acpSecH?.failed ||
    acpSecH?.warn ||
    chatSecH?.warn ||
    chatSecH?.failed ||
    initial.sectionHeaders.some((h) => h.headingSize !== "14px")
  ) {
    fail("accounts.section-headers", initial.sectionHeaders, "14px ACP (red signal) and Instant chat (clean) headers below the unified list");
  }
  if (
    initial.allAccountRows.some((r) => r.nameFontSize !== "13px") ||
    initial.defaultRows.some((d) => d.labelFontSize !== "13px")
  ) {
    fail(
      "accounts.label-font-size",
      { rows: initial.allAccountRows.map((r) => r.nameFontSize), defaults: initial.defaultRows.map((d) => d.labelFontSize) },
      "13px settings label scale (docs/ui-spec.md §3)",
    );
  }
  if (
    view.name === "mobile" &&
    (initial.rows.some((r) => (r.toggleHeight ?? 0) < 36) || initial.allAccountRows.some((r) => (r.handleHeight ?? 0) < 36))
  ) {
    fail(
      "accounts.mobile-compact-touch",
      { toggles: initial.rows.map((r) => r.toggleHeight), handles: initial.allAccountRows.map((r) => r.handleHeight) },
      ">= 36px touch targets for compact toggle and drag handle on phones",
    );
  }
  if (view.name === "desktop") {
    const allCliRows = initial.allAccountRows;
    const misaligned = allCliRows.filter((r) => r.actionsTop === null || r.actionsTop - r.rowTop > 20);
    if (misaligned.length) fail("accounts.desktop-alignment", misaligned, "actions stay on the top rail even for long names and emails");
    const typeLefts = new Set(allCliRows.map((r) => r.typeLeft));
    if (typeLefts.size > 1) fail("accounts.desktop-type-column", [...typeLefts], "every row's leading type column aligns vertically");
    const rotLefts = new Set(allCliRows.map((r) => r.rotationLeft));
    if (rotLefts.size > 1) fail("accounts.desktop-rotation-column", [...rotLefts], "every row's auto-rotation column (including Codex dash) aligns vertically");
    const rights = new Set(allCliRows.map((r) => r.actionsRight));
    if (rights.size > 1) fail("accounts.desktop-right-edge", [...rights], "every row's actions rail shares one right edge");
    if (!hover || !hover.rowUnwashed || !hover.nameUnderlined || !hover.actionChanged) {
      fail("accounts.hover", hover, "clickable controls respond on hover while non-clickable row stays unwashed");
    }
  }
  if (sessionHeader.overflow.doc > sessionHeader.overflow.win + 1) fail("accounts.session-header.overflow", sessionHeader.overflow, "no horizontal overflow");
  for (const row of sessionHeader.rows) {
    if (row.triggerH !== 18 || row.chipH !== 18) {
      fail("accounts.session-header.rest-chip-height", row, "RestChip keeps 18px height aligned with adjacent SessionAccountBadge trigger");
    }
  }
  if (initial.fields.length !== 0) fail("accounts.collapsed-default", initial.fields.length, "auto-compact editors stay collapsed until toggled");
  if (initial.toggles.join(",") !== "default,set,block,set,block,default") {
    fail("accounts.toggles", initial.toggles, "one auto-compact toggle per Claude account: default, set, block, set, block, default");
  }
  if (!initial.localSignedOut) fail("accounts.local-signed-out", initial.localSignedOut, "signed-out local login alert is shown with data-signal=warn");
  if (!initial.quotaWarn) fail("accounts.quota-alert", initial.quotaWarn, "weekly limit alert is shown with data-signal=warn");
  if (limitLogCount < 3) fail("accounts.limit-log", limitLogCount, "expanding limit log reveals >= 3 synthetic entries");

  const states = expanded.fields.map((f) => f.state);
  if (states.join(",") !== "default,set,block,set,block,default") {
    fail("accounts.fields", states, "one expanded auto-compact window field per Claude account: default, set, block, set, block, default");
  }
  const [plain, team, relay, gateway, spare, sandbox] = expanded.fields;
  if (spare && !(spare.disabled && spare.value === "500k" && /saved but not used/.test(spare.text))) fail("accounts.overridden", spare, "a window the block overrides is shown, as not in use");
  if (typedStates.warn?.invalid !== "true" || !/from 100k to 1M tokens/.test(typedStates.warn?.hint ?? "")) fail("accounts.warn", typedStates.warn, "50k: aria-invalid and the range, in the line the box points at");
  if (!/^saved: new sessions use it at once/.test(typedStates.saved ?? "")) fail("accounts.saved", typedStates.saved, "a live note says when the window takes effect");
  if (!/too old for this setting/.test(typedStates.error ?? "")) fail("accounts.old-device", typedStates.error, "a device too old for the setting is said, not claimed saved");
  if (!/^cleared: .* still applies$/.test(typedStates.cleared ?? "")) fail("accounts.cleared", typedStates.cleared, "clearing an overridden window says the block still applies");
  if (!/-hint$/.test(typedStates.clearedFocus ?? "")) fail("accounts.cleared-focus", typedStates.clearedFocus, "focus on the line beside the box after the clear button goes");
  if (team && !/compacts at about 467,000 tokens/.test(team.text)) fail("accounts.estimate", team.text, "a 500k window says it compacts at about 467,000 tokens");
  if (relay && !(relay.disabled && /CLAUDE_CODE_AUTO_COMPACT_WINDOW/.test(relay.text))) fail("accounts.block-owned", relay, "greyed out, naming the block's variable");
  if (gateway && !/CLAUDE_CODE_MAX_CONTEXT_TOKENS/.test(gateway.text)) fail("accounts.capped", gateway.text, "says the declared context window caps it");
  for (const field of expanded.fields) {
    if (!field.inside) fail("accounts.field-width", field, "the field wraps within the content width");
    const height = view.name === "mobile" ? 40 : 32;
    if (field.inputHeight !== height) fail("accounts.input-height", field, `a ${height}px form input`);
    if (view.name === "mobile" && field.inputFontSize !== "16px") fail("accounts.input-font", field, "16px on a phone, so iOS does not zoom");
  }
  if (plain && plain.value !== "") fail("accounts.default-empty", plain, "an account with no window shows an empty box");
  if (sandbox && sandbox.value !== "") fail("accounts.sandbox-empty", sandbox, "sandbox account with no window shows an empty box");
  await page.close();
}

try {
  if (liveUrl) {
    for (const view of views) await auditLive(view);
  } else {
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
            if (runSettings) await auditSettings(theme, view, context);
            if (runDevices) await auditDevices(theme, view, context);
            if (runAgents) await auditAgents(theme, view, context);
            if (runNewChat) await auditNewChat(theme, view, context);
            if (runCloudBar) await auditCloudBar(theme, view, context);
            if (runCloudBar) await auditCatchUp(theme, view, context);
            if (runConnectionLog) await auditConnectionLog(theme, view, context);
            if (runSessionOpening) await auditSessionOpening(theme, view, context);
            if (runNoCopy) await auditNoCopy(theme, view, context);
            if (runSessionFromCopy) await auditSessionFromCopy(theme, view, context);
            if (runWelcome) await auditWelcome(theme, view, context);
            if (runDesktopApp) await auditDesktopApp(theme, view, context);
            if (runSessionList) await auditSessionList(theme, view, context);
            if (runUpdates) await auditUpdates(theme, view, context);
            if (runAcpPermission) await auditAcpPermission(theme, view, context);
            if (runToolUse) await auditToolUse(theme, view, context);
            if (runSearchLazyFold && theme === "light" && view.name === "mobile") await auditSearchLazyFold(theme, view, context);
            if (runCrossSession) await auditCrossSession(theme, view, context);
            if (runQuota) await auditQuota(theme, view, context);
            if (runAccounts) await auditAccounts(theme, view, context);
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
