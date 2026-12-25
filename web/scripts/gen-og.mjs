#!/usr/bin/env node
// Regenerates web/public/og.png (2400x1260 @2x Retina, <= 1 MiB) and updates
// the ?v=<sha256-12> content hash in web/index.html.
//
// Uses only fonts and English tour screenshots bundled in this repository
// (web/src/fonts/Inter-*.woff2, JetBrainsMono-*.woff2, web/public/tour/*-en-*).
//
// Usage:
//   pnpm --filter @droppen/web gen:og
//   node web/scripts/gen-og.mjs [--headline "<text>"] [--subtitle "<text>"] [--out <path>]

import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const webDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoDir = resolve(webDir, "..");

const WIDTH = 1200;
const HEIGHT = 630;
const DPR = 2;
const MAX_BYTES = 1024 * 1024;

const DEFAULT_HEADLINE = "Your coding agents,\nacross every Mac\nand Linux host.";
const DEFAULT_SUBTITLE = "Claude Code, Codex and more, from your phone or browser.";
const BADGE_TEXT = "OPEN-SOURCE CLIENT · E2E ENCRYPTED";
const CHIPS = ["API Keys & Gateways", "Headless Linux", "Sessions work together"];
const DOMAIN = "droppen.app";

const argv = process.argv.slice(2);
const flag = (name, fallback) => {
  const i = argv.indexOf(`--${name}`);
  return i >= 0 && argv[i + 1] !== undefined && !argv[i + 1].startsWith("--") ? argv[i + 1] : fallback;
};

const headline = flag("headline", DEFAULT_HEADLINE).replace(/\\n/g, "\n");
const subtitle = flag("subtitle", DEFAULT_SUBTITLE);
const customOut = flag("out", null);
const outPath = customOut ? resolve(process.cwd(), customOut) : join(webDir, "public", "og.png");

const esc = (s) => s.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;");
const dataUri = (p, mime) => `data:${mime};base64,${readFileSync(p).toString("base64")}`;

function loadChromium() {
  for (const load of [
    () => createRequire(join(repoDir, "e2e", "package.json"))("@playwright/test"),
    () => createRequire(join(webDir, "package.json"))("playwright"),
    () => createRequire(import.meta.url)("playwright"),
  ]) {
    try {
      const mod = load();
      if (mod?.chromium) return mod.chromium;
    } catch {}
  }
  throw new Error("Playwright not found. Run `pnpm install` or run inside the Playwright container.");
}

function buildHtml() {
  const fontsDir = join(webDir, "src", "fonts");
  const tourDir = join(webDir, "public", "tour");
  const fontFace = (family, weight, file, range) =>
    `@font-face{font-family:"${family}";font-style:normal;font-weight:${weight};src:url("${dataUri(join(fontsDir, file), "font/woff2")}") format("woff2");unicode-range:${range};}`;
  const LATIN = "U+0000-00FF,U+0131,U+0152-0153,U+02BB-02BC,U+02C6,U+02DA,U+02DC,U+0304,U+0308,U+0329,U+2000-206F,U+20AC,U+2122,U+2191,U+2193,U+2212,U+2215,U+FEFF,U+FFFD";
  const LATIN_EXT = "U+0100-02BA,U+02BD-02C5,U+02C7-02CC,U+02CE-02D7,U+02DD-02FF,U+0304,U+0308,U+0329,U+1D00-1DBF,U+1E00-1E9F,U+1EF2-1EFF,U+2020,U+20A0-20AB,U+20AD-20C4,U+2113,U+2C60-2C7F,U+A720-A7FF";

  const desktopShot = dataUri(join(tourDir, "app-session-en-dark.webp"), "image/webp");
  const phoneShot = dataUri(join(tourDir, "phone-needs-you-en-dark.webp"), "image/webp");
  const headlineHtml = headline.split("\n").map((l) => `<span>${esc(l)}</span>`).join("<br />");
  const chipsHtml = CHIPS.map((c) => `<span class="chip">${esc(c)}</span>`).join("");
  const reg = (x, y) =>
    `<svg class="reg" style="left:${x - 4.5}px;top:${y - 4.5}px" width="9" height="9" viewBox="0 0 9 9" aria-hidden="true">` +
    `<path d="M4.5 0v9M0 4.5h9" stroke="#525b6d" stroke-width="1"/></svg>`;

  return `<!doctype html>
<html lang="en">
<head>
<meta charset="UTF-8" />
<style>
${fontFace("Inter", "100 900", "Inter-LatinExt.woff2", LATIN_EXT)}
${fontFace("Inter", "100 900", "Inter-Latin.woff2", LATIN)}
${fontFace("JetBrains Mono", "100 800", "JetBrainsMono-LatinExt.woff2", LATIN_EXT)}
${fontFace("JetBrains Mono", "100 800", "JetBrainsMono-Latin.woff2", LATIN)}
* { box-sizing: border-box; margin: 0; padding: 0; }
html, body {
  width: ${WIDTH}px; height: ${HEIGHT}px; overflow: hidden;
  background: #0f1115; color: #f5f5f5; font-family: "Inter", sans-serif;
  -webkit-font-smoothing: antialiased; text-rendering: geometricPrecision;
}
.canvas {
  position: relative; width: ${WIDTH}px; height: ${HEIGHT}px; background-color: #0f1115;
  background-image:
    linear-gradient(to right, #1b2029 1px, transparent 1px),
    linear-gradient(to bottom, #1b2029 1px, transparent 1px);
  background-size: 40px 40px; background-position: 24px 24px;
}
.guide-h { position: absolute; left: 0; right: 0; height: 1px; background: #1f242d; }
.guide-v { position: absolute; top: 0; bottom: 0; width: 1px; background: #1f242d; }
.reg { position: absolute; display: block; z-index: 20; }
.left-backdrop { position: absolute; left: 0; top: 0; width: 636px; height: ${HEIGHT}px; background: #0f1115; opacity: 0.72; }
.left { position: absolute; left: 64px; top: 64px; width: 556px; height: 502px; display: flex; flex-direction: column; z-index: 10; }
.brand-row { display: flex; align-items: center; gap: 12px; height: 36px; }
.logo-tile { width: 36px; height: 36px; flex-shrink: 0; display: block; }
.wordmark { font-family: "JetBrains Mono", monospace; font-size: 23px; font-weight: 600; letter-spacing: -0.02em; color: #f5f5f5; line-height: 1; }
.badge { margin-left: 6px; font-family: "JetBrains Mono", monospace; font-size: 11px; font-weight: 500; letter-spacing: 0.06em; text-transform: uppercase; color: #a1a7b3; background: #161920; border: 1px solid #2a303c; border-radius: 4px; padding: 5px 9px; line-height: 1; white-space: nowrap; }
.copy-block { flex: 1; display: flex; flex-direction: column; justify-content: center; gap: 22px; padding-bottom: 10px; }
h1 { font-family: "Inter", sans-serif; font-size: 54px; font-weight: 600; line-height: 1.08; letter-spacing: -0.03em; color: #f5f5f5; }
.subtitle { font-family: "Inter", sans-serif; font-size: 18px; font-weight: 400; line-height: 1.45; color: #a1a7b3; max-width: 556px; text-wrap: balance; }
.bottom { display: flex; flex-direction: column; gap: 24px; }
.chips { display: flex; flex-wrap: nowrap; gap: 8px; }
.chip { font-family: "JetBrains Mono", monospace; font-size: 12.5px; font-weight: 400; line-height: 1; color: #d5dae3; background: #161920; border: 1px solid #2a303c; border-radius: 4px; padding: 8px 10px; white-space: nowrap; }
.domain { font-family: "JetBrains Mono", monospace; font-size: 14px; font-weight: 400; line-height: 1; letter-spacing: 0.02em; color: #7b8394; }
.stage { position: absolute; left: 650px; top: 0; width: 550px; height: ${HEIGHT}px; overflow: hidden; z-index: 10; }
.desktop-frame { position: absolute; left: 0; top: 64px; width: 594px; background: #111318; border: 1px solid #2a303c; border-radius: 6px; overflow: hidden; }
.desktop-chrome { height: 24px; background: #161920; border-bottom: 1px solid #252b36; display: flex; align-items: center; padding: 0 10px; gap: 6px; }
.dot { width: 7px; height: 7px; border-radius: 50%; border: 1px solid #3c4454; }
.chrome-title { margin-left: 6px; font-family: "JetBrains Mono", monospace; font-size: 10px; color: #7b8394; }
.desktop-img, .phone-img { display: block; width: 100%; height: auto; }
.phone-frame { position: absolute; right: 40px; top: 170px; width: 192px; background: #0f1115; border: 1px solid #3a4252; border-radius: 10px; padding: 4px; z-index: 15; }
.phone-screen { border-radius: 6px; overflow: hidden; border: 1px solid #252b36; background: #0f1115; }
</style>
</head>
<body>
  <div class="canvas">
    <div class="left-backdrop"></div>
    <div class="guide-h" style="top: 36px"></div>
    <div class="guide-h" style="top: 594px"></div>
    <div class="guide-v" style="left: 36px"></div>
    <div class="guide-v" style="left: 636px"></div>
    <div class="guide-v" style="left: 1164px"></div>
    ${reg(36, 36)}${reg(636, 36)}${reg(1164, 36)}${reg(36, 594)}${reg(636, 594)}${reg(1164, 594)}
    <div class="left">
      <div class="brand-row">
        <svg class="logo-tile" width="36" height="36" viewBox="0 0 100 100" aria-hidden="true">
          <rect width="100" height="100" rx="8" fill="#f5f5f5"/>
          <path d="M28.5 28.5H50A21.5 21.5 0 1 1 28.5 50Z" fill="#0a0a0a"/>
        </svg>
        <span class="wordmark">Droppen</span>
        <span class="badge">${esc(BADGE_TEXT)}</span>
      </div>
      <div class="copy-block">
        <h1>${headlineHtml}</h1>
        <p class="subtitle">${esc(subtitle)}</p>
      </div>
      <div class="bottom">
        <div class="chips">${chipsHtml}</div>
        <div class="domain">${esc(DOMAIN)}</div>
      </div>
    </div>
    <div class="stage">
      <div class="desktop-frame">
        <div class="desktop-chrome">
          <span class="dot"></span><span class="dot"></span><span class="dot"></span>
          <span class="chrome-title">Droppen</span>
        </div>
        <img class="desktop-img" src="${desktopShot}" alt="" />
      </div>
      <div class="phone-frame">
        <div class="phone-screen"><img class="phone-img" src="${phoneShot}" alt="" /></div>
      </div>
    </div>
  </div>
</body>
</html>`;
}

async function main() {
  const browser = await loadChromium().launch({ headless: true });
  let png;
  try {
    const context = await browser.newContext({
      viewport: { width: WIDTH, height: HEIGHT },
      deviceScaleFactor: DPR,
      colorScheme: "dark",
      reducedMotion: "reduce",
      locale: "en-US",
    });
    const page = await context.newPage();
    await page.setContent(buildHtml(), { waitUntil: "load" });
    await page.evaluate(() => document.fonts.ready);
    png = await page.screenshot({ type: "png", animations: "disabled" });
    await context.close();
  } finally {
    await browser.close();
  }

  const w = png.readUInt32BE(16);
  const h = png.readUInt32BE(20);
  if (w !== WIDTH * DPR || h !== HEIGHT * DPR) throw new Error(`expected ${WIDTH * DPR}x${HEIGHT * DPR}, got ${w}x${h}`);

  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, png);

  const hash = createHash("sha256").update(png).digest("hex").slice(0, 12);
  if (!customOut) {
    const htmlPath = join(webDir, "index.html");
    const before = readFileSync(htmlPath, "utf8");
    const after = before.replace(
      /https:\/\/www\.droppen\.app\/og\.png(?:\?v=[a-f0-9]{12})?/g,
      `https://www.droppen.app/og.png?v=${hash}`,
    );
    if (after !== before) writeFileSync(htmlPath, after);
  }

  console.log(`${outPath}: ${w}x${h}, ${(png.length / 1024).toFixed(1)} KiB (${png.length} bytes), sha256=${hash}`);
  if (png.length > MAX_BYTES) {
    console.warn(`WARNING: ${png.length} bytes exceeds ${MAX_BYTES} byte budget (1 MiB)`);
    process.exitCode = 1;
  }
}

await main();
