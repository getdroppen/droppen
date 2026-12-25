#!/usr/bin/env node
// Regenerates web/public/og.png (2400x1260 @2x Retina, <= 350 KB) and updates
// the ?v=<sha256-12> content hash in web/index.html.
//
// Uses only fonts and English tour screenshots bundled in this repository
// (web/src/fonts/Inter-*.woff2, JetBrainsMono-*.woff2, web/public/tour/*-en-*),
// with zero network requests and zero system-font fallback.
//
// Usage (run from repo root or web/, e.g. in a Playwright environment):
//   pnpm --filter @droppen/web gen:og
//   node web/scripts/gen-og.mjs
//
// Options:
//   --headline "<text>"   Override headline (use \n for line breaks)
//   --subtitle "<text>"   Override subtitle
//   --out <path>          Write PNG to a custom path (skips updating index.html
//                         unless --update-html is also passed)
//   --update-html         Force updating ?v= in web/index.html
//   --no-update-html      Do not update web/index.html
//   --channel <name>      Optional Playwright browser channel (e.g. chrome)

import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { crc32, deflateSync, inflateSync } from "node:zlib";

const scriptDir = dirname(fileURLToPath(import.meta.url));
const webDir = resolve(scriptDir, "..");
const repoDir = resolve(webDir, "..");

const WIDTH = 1200;
const HEIGHT = 630;
const DPR = 2;
const OUT_WIDTH = WIDTH * DPR;
const OUT_HEIGHT = HEIGHT * DPR;
const MAX_BYTES = 350_000;

const DEFAULT_HEADLINE = "Your coding agents,\nacross every Mac\nand Linux host.";
const DEFAULT_SUBTITLE = "Claude Code, Codex & ACP from your phone or browser.";
const BADGE_TEXT = "OPEN-SOURCE CLIENT · E2E ENCRYPTED";
const CHIPS = ["API Keys & Gateways", "Headless Linux", "Local Agent Bus"];
const DOMAIN = "droppen.app";

const argv = process.argv.slice(2);
if (argv.includes("--help") || argv.includes("-h")) {
  console.log(
    readFileSync(fileURLToPath(import.meta.url), "utf8")
      .split("\n\n")[0]
      .replace(/^#!.*\n/, "")
      .replace(/^\/\/ ?/gm, ""),
  );
  process.exit(0);
}

function flag(name, fallback) {
  const i = argv.indexOf(`--${name}`);
  return i >= 0 && argv[i + 1] !== undefined && !argv[i + 1].startsWith("--") ? argv[i + 1] : fallback;
}

const headline = flag("headline", DEFAULT_HEADLINE).replace(/\\n/g, "\n");
const subtitle = flag("subtitle", DEFAULT_SUBTITLE);
const customOut = flag("out", null);
const outPath = customOut ? resolve(process.cwd(), customOut) : join(webDir, "public", "og.png");
const updateHtml = argv.includes("--update-html") ? true : argv.includes("--no-update-html") ? false : !customOut;
const channel = flag("channel", process.env.OG_BROWSER_CHANNEL ?? "");

function escapeHtml(text) {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function dataUri(filePath, mime) {
  return `data:${mime};base64,${readFileSync(filePath).toString("base64")}`;
}

function loadChromium() {
  const candidates = [
    () => createRequire(join(repoDir, "e2e", "package.json"))("@playwright/test"),
    () => createRequire(join(webDir, "package.json"))("playwright"),
    () => createRequire(import.meta.url)("playwright"),
  ];
  for (const load of candidates) {
    try {
      const mod = load();
      if (mod?.chromium) return mod.chromium;
    } catch {
      // Try next resolver.
    }
  }
  throw new Error(
    "Playwright is not installed. Run `pnpm install` (uses e2e's @playwright/test) or run inside the Playwright container.",
  );
}

function paeth(a, b, c) {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  return pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
}

function pngChunk(type, data) {
  const body = Buffer.concat([Buffer.from(type, "latin1"), data]);
  const out = Buffer.allocUnsafe(body.length + 8);
  out.writeUInt32BE(data.length, 0);
  body.copy(out, 4);
  out.writeUInt32BE(crc32(body), body.length + 4);
  return out;
}

/** Decode an opaque 8-bit PNG (RGB or RGBA) into packed 24-bit RGB pixels. */
function decodeOpaquePngToRgb(png) {
  const sig = "89504e470d0a1a0a";
  if (png.subarray(0, 8).toString("hex") !== sig) throw new Error("unexpected PNG signature");

  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  const idats = [];

  for (let off = 8; off < png.length; ) {
    const len = png.readUInt32BE(off);
    const type = png.subarray(off + 4, off + 8).toString("latin1");
    const data = png.subarray(off + 8, off + 8 + len);
    if (type === "IHDR") {
      width = data.readUInt32BE(0);
      height = data.readUInt32BE(4);
      bitDepth = data[8];
      colorType = data[9];
    } else if (type === "IDAT") {
      idats.push(data);
    } else if (type === "IEND") {
      break;
    }
    off += 12 + len;
  }

  if (bitDepth !== 8 || (colorType !== 2 && colorType !== 6)) return null;
  const srcBpp = colorType === 6 ? 4 : 3;
  const srcStride = width * srcBpp;
  const inflated = inflateSync(Buffer.concat(idats));

  const dstStride = width * 3;
  const rgb = Buffer.allocUnsafe(dstStride * height);
  const prevRow = Buffer.alloc(srcStride);
  const curRow = Buffer.allocUnsafe(srcStride);

  for (let y = 0; y < height; y++) {
    const rowOff = y * (srcStride + 1);
    const filter = inflated[rowOff];
    for (let i = 0; i < srcStride; i++) {
      const raw = inflated[rowOff + 1 + i];
      const a = i >= srcBpp ? curRow[i - srcBpp] : 0;
      const b = prevRow[i];
      const c = i >= srcBpp ? prevRow[i - srcBpp] : 0;
      if (filter === 0) curRow[i] = raw;
      else if (filter === 1) curRow[i] = (raw + a) & 0xff;
      else if (filter === 2) curRow[i] = (raw + b) & 0xff;
      else if (filter === 3) curRow[i] = (raw + ((a + b) >> 1)) & 0xff;
      else if (filter === 4) curRow[i] = (raw + paeth(a, b, c)) & 0xff;
      else throw new Error(`unsupported PNG filter ${filter}`);
    }
    const dstOff = y * dstStride;
    if (srcBpp === 3) {
      curRow.copy(rgb, dstOff);
    } else {
      for (let x = 0, s = 0, d = dstOff; x < width; x++, s += 4, d += 3) {
        rgb[d] = curRow[s];
        rgb[d + 1] = curRow[s + 1];
        rgb[d + 2] = curRow[s + 2];
      }
    }
    curRow.copy(prevRow);
  }
  return { width, height, rgb };
}

/** Adaptive per-scanline filtering + max zlib deflate for an opaque pixel buffer. */
function filterAndCompress(data, width, height, bpp) {
  const stride = width * bpp;
  const filtered = Buffer.allocUnsafe((stride + 1) * height);
  const cand = Array.from({ length: 5 }, () => Buffer.allocUnsafe(stride));

  for (let y = 0; y < height; y++) {
    const row = data.subarray(y * stride, (y + 1) * stride);
    const up = y > 0 ? data.subarray((y - 1) * stride, y * stride) : null;
    const scores = [0, 0, 0, 0, 0];

    for (let i = 0; i < stride; i++) {
      const x = row[i];
      const a = i >= bpp ? row[i - bpp] : 0;
      const b = up ? up[i] : 0;
      const c = up && i >= bpp ? up[i - bpp] : 0;

      const v0 = x;
      const v1 = (x - a) & 0xff;
      const v2 = (x - b) & 0xff;
      const v3 = (x - ((a + b) >> 1)) & 0xff;
      const v4 = (x - paeth(a, b, c)) & 0xff;

      cand[0][i] = v0;
      cand[1][i] = v1;
      cand[2][i] = v2;
      cand[3][i] = v3;
      cand[4][i] = v4;

      scores[0] += v0 < 128 ? v0 : 256 - v0;
      scores[1] += v1 < 128 ? v1 : 256 - v1;
      scores[2] += v2 < 128 ? v2 : 256 - v2;
      scores[3] += v3 < 128 ? v3 : 256 - v3;
      scores[4] += v4 < 128 ? v4 : 256 - v4;
    }

    let best = 0;
    for (let f = 1; f < 5; f++) if (scores[f] < scores[best]) best = f;
    const outOff = y * (stride + 1);
    filtered[outOff] = best;
    cand[best].copy(filtered, outOff + 1);
  }
  return deflateSync(filtered, { level: 9 });
}

function encodeRgbPng(width, height, rgb) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 2; // RGB
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", filterAndCompress(rgb, width, height, 3)),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

/**
 * Quantizes an RGB image to a 256-color palette via saturation-aware median cut
 * so dark UI surfaces, crisp antialiased text, and small status accents (amber,
 * green, red) all keep accurate colors while cutting PNG size below 350 KB.
 */
function encodeIndexedPng(width, height, rgb, maxColors = 256) {
  // Bucket colors at 6 bits/channel (max 262,144 buckets), accumulating exact sums.
  const buckets = new Map();
  const totalPixels = width * height;
  for (let i = 0, p = 0; p < totalPixels; p++, i += 3) {
    const r = rgb[i];
    const g = rgb[i + 1];
    const b = rgb[i + 2];
    const key = ((r >> 2) << 12) | ((g >> 2) << 6) | (b >> 2);
    let entry = buckets.get(key);
    if (!entry) {
      entry = { rSum: 0, gSum: 0, bSum: 0, count: 0 };
      buckets.set(key, entry);
    }
    entry.rSum += r;
    entry.gSum += g;
    entry.bSum += b;
    entry.count += 1;
  }

  const samples = [];
  for (const e of buckets.values()) {
    const r = e.rSum / e.count;
    const g = e.gSum / e.count;
    const b = e.bSum / e.count;
    const chroma = Math.max(r, g, b) - Math.min(r, g, b);
    // Boost saturated UI signal pixels (amber badges, green dots, diff lines)
    // so small accents retain dedicated palette entries alongside neutral grays.
    const weight = Math.sqrt(e.count) * (1 + chroma / 32);
    samples.push({ r, g, b, count: e.count, weight });
  }

  const makeBox = (items) => {
    let rMin = 255;
    let rMax = 0;
    let gMin = 255;
    let gMax = 0;
    let bMin = 255;
    let bMax = 0;
    let weightSum = 0;
    for (const s of items) {
      if (s.r < rMin) rMin = s.r;
      if (s.r > rMax) rMax = s.r;
      if (s.g < gMin) gMin = s.g;
      if (s.g > gMax) gMax = s.g;
      if (s.b < bMin) bMin = s.b;
      if (s.b > bMax) bMax = s.b;
      weightSum += s.weight;
    }
    const rSpan = rMax - rMin;
    const gSpan = gMax - gMin;
    const bSpan = bMax - bMin;
    // Perceptual channel weighting (Rec. 709 luma sensitivity).
    const rScore = rSpan * 1.0;
    const gScore = gSpan * 1.4;
    const bScore = bSpan * 0.7;
    const axis = gScore >= rScore && gScore >= bScore ? "g" : rScore >= bScore ? "r" : "b";
    const span = Math.max(rScore, gScore, bScore);
    const priority = items.length > 1 ? span * Math.pow(weightSum, 0.35) : 0;
    return { items, axis, priority };
  };

  const boxes = [makeBox(samples)];
  while (boxes.length < maxColors) {
    let bestIdx = -1;
    let bestPriority = 0;
    for (let i = 0; i < boxes.length; i++) {
      if (boxes[i].priority > bestPriority) {
        bestPriority = boxes[i].priority;
        bestIdx = i;
      }
    }
    if (bestIdx < 0) break;
    const box = boxes[bestIdx];
    const axis = box.axis;
    box.items.sort((a, b) => a[axis] - b[axis]);
    let totalW = 0;
    for (const s of box.items) totalW += s.weight;
    let acc = 0;
    let split = 1;
    for (let i = 0; i < box.items.length - 1; i++) {
      acc += box.items[i].weight;
      if (acc >= totalW / 2) {
        split = i + 1;
        break;
      }
    }
    boxes.splice(bestIdx, 1, makeBox(box.items.slice(0, split)), makeBox(box.items.slice(split)));
  }

  // Sort palette by luma so adjacent shades get nearby indices (improves PNG filtering).
  const palette = boxes
    .map((box) => {
      let r = 0;
      let g = 0;
      let b = 0;
      let c = 0;
      for (const s of box.items) {
        r += s.r * s.count;
        g += s.g * s.count;
        b += s.b * s.count;
        c += s.count;
      }
      return [Math.round(r / c), Math.round(g / c), Math.round(b / c)];
    })
    .sort((a, b) => a[0] * 299 + a[1] * 587 + a[2] * 114 - (b[0] * 299 + b[1] * 587 + b[2] * 114));

  const palLen = palette.length;
  const palR = new Int32Array(palLen);
  const palG = new Int32Array(palLen);
  const palB = new Int32Array(palLen);
  for (let i = 0; i < palLen; i++) {
    palR[i] = palette[i][0];
    palG[i] = palette[i][1];
    palB[i] = palette[i][2];
  }

  // Map every RGB pixel to its closest palette entry (cached per exact 24-bit color).
  const cache = new Map();
  const indices = Buffer.allocUnsafe(totalPixels);
  for (let i = 0, p = 0; p < totalPixels; p++, i += 3) {
    const r = rgb[i];
    const g = rgb[i + 1];
    const b = rgb[i + 2];
    const rgb24 = (r << 16) | (g << 8) | b;
    let idx = cache.get(rgb24);
    if (idx === undefined) {
      let best = 0;
      let bestDist = 1e12;
      for (let k = 0; k < palLen; k++) {
        const dr = r - palR[k];
        const dg = g - palG[k];
        const db = b - palB[k];
        const dist = dr * dr * 3 + dg * dg * 4 + db * db * 2;
        if (dist < bestDist) {
          bestDist = dist;
          best = k;
          if (dist === 0) break;
        }
      }
      idx = best;
      cache.set(rgb24, idx);
    }
    indices[p] = idx;
  }

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 3; // indexed color

  const plte = Buffer.allocUnsafe(palLen * 3);
  for (let i = 0; i < palLen; i++) {
    plte[i * 3] = palR[i];
    plte[i * 3 + 1] = palG[i];
    plte[i * 3 + 2] = palB[i];
  }

  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk("IHDR", ihdr),
    pngChunk("PLTE", plte),
    pngChunk("IDAT", filterAndCompress(indices, width, height, 1)),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

/**
 * Re-encodes an opaque 8-bit PNG buffer as the smallest high-quality PNG under
 * MAX_BYTES: lossless 24-bit RGB when it fits, otherwise a 256-color palette PNG.
 */
function optimizeOpaquePng(png) {
  const decoded = decodeOpaquePngToRgb(png);
  if (!decoded) return png;
  const lossless = encodeRgbPng(decoded.width, decoded.height, decoded.rgb);
  if (lossless.length <= MAX_BYTES) return lossless.length < png.length ? lossless : png;
  const indexed = encodeIndexedPng(decoded.width, decoded.height, decoded.rgb, 256);
  return indexed.length < lossless.length ? indexed : lossless;
}

function buildHtml() {
  const fontsDir = join(webDir, "src", "fonts");
  const tourDir = join(webDir, "public", "tour");

  const interLatin = dataUri(join(fontsDir, "Inter-Latin.woff2"), "font/woff2");
  const interLatinExt = dataUri(join(fontsDir, "Inter-LatinExt.woff2"), "font/woff2");
  const monoLatin = dataUri(join(fontsDir, "JetBrainsMono-Latin.woff2"), "font/woff2");
  const monoLatinExt = dataUri(join(fontsDir, "JetBrainsMono-LatinExt.woff2"), "font/woff2");

  const desktopShot = dataUri(join(tourDir, "app-session-en-dark.webp"), "image/webp");
  const phoneShot = dataUri(join(tourDir, "phone-needs-you-en-dark.webp"), "image/webp");

  const headlineHtml = headline
    .split("\n")
    .map((line) => `<span>${escapeHtml(line)}</span>`)
    .join("<br />");

  const chipsHtml = CHIPS.map((label) => `<span class="chip">${escapeHtml(label)}</span>`).join("");

  const regMark = (x, y) =>
    `<svg class="reg" style="left:${x - 4.5}px;top:${y - 4.5}px" width="9" height="9" viewBox="0 0 9 9" aria-hidden="true">` +
    `<path d="M4.5 0v9M0 4.5h9" stroke="#525b6d" stroke-width="1"/>` +
    `</svg>`;

  return `<!doctype html>
<html lang="en">
<head>
<meta charset="UTF-8" />
<style>
@font-face {
  font-family: "Inter";
  font-style: normal;
  font-weight: 100 900;
  src: url("${interLatinExt}") format("woff2");
  unicode-range: U+0100-02BA, U+02BD-02C5, U+02C7-02CC, U+02CE-02D7, U+02DD-02FF, U+0304, U+0308, U+0329, U+1D00-1DBF, U+1E00-1E9F, U+1EF2-1EFF, U+2020, U+20A0-20AB, U+20AD-20C4, U+2113, U+2C60-2C7F, U+A720-A7FF;
}
@font-face {
  font-family: "Inter";
  font-style: normal;
  font-weight: 100 900;
  src: url("${interLatin}") format("woff2");
  unicode-range: U+0000-00FF, U+0131, U+0152-0153, U+02BB-02BC, U+02C6, U+02DA, U+02DC, U+0304, U+0308, U+0329, U+2000-206F, U+20AC, U+2122, U+2191, U+2193, U+2212, U+2215, U+FEFF, U+FFFD;
}
@font-face {
  font-family: "JetBrains Mono";
  font-style: normal;
  font-weight: 100 800;
  src: url("${monoLatinExt}") format("woff2");
  unicode-range: U+0100-02BA, U+02BD-02C5, U+02C7-02CC, U+02CE-02D7, U+02DD-02FF, U+0304, U+0308, U+0329, U+1D00-1DBF, U+1E00-1E9F, U+1EF2-1EFF, U+2020, U+20A0-20AB, U+20AD-20C0, U+2113, U+2C60-2C7F, U+A720-A7FF;
}
@font-face {
  font-family: "JetBrains Mono";
  font-style: normal;
  font-weight: 100 800;
  src: url("${monoLatin}") format("woff2");
  unicode-range: U+0000-00FF, U+0131, U+0152-0153, U+02BB-02BC, U+02C6, U+02DA, U+02DC, U+0304, U+0308, U+0329, U+2000-206F, U+20AC, U+2122, U+2191, U+2193, U+2212, U+2215, U+FEFF, U+FFFD;
}

* {
  box-sizing: border-box;
  margin: 0;
  padding: 0;
}

html, body {
  width: ${WIDTH}px;
  height: ${HEIGHT}px;
  overflow: hidden;
  background: #0f1115;
  color: #f5f5f5;
  font-family: "Inter", sans-serif;
  -webkit-font-smoothing: antialiased;
  text-rendering: geometricPrecision;
}

.canvas {
  position: relative;
  width: ${WIDTH}px;
  height: ${HEIGHT}px;
  background-color: #0f1115;
  background-image:
    linear-gradient(to right, #1b2029 1px, transparent 1px),
    linear-gradient(to bottom, #1b2029 1px, transparent 1px);
  background-size: 40px 40px;
  background-position: 24px 24px;
}

/* Drafting-sheet hairlines marking the safe frame and column seam */
.guide-h {
  position: absolute;
  left: 0;
  right: 0;
  height: 1px;
  background: #1f242d;
}
.guide-v {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 1px;
  background: #1f242d;
}
.reg {
  position: absolute;
  display: block;
  z-index: 20;
}

/* Subtle solid backing behind the left copy so the grid stays quiet */
.left-backdrop {
  position: absolute;
  left: 0;
  top: 0;
  width: 636px;
  height: ${HEIGHT}px;
  background: #0f1115;
  opacity: 0.72;
}

.left {
  position: absolute;
  left: 64px;
  top: 64px;
  width: 556px;
  height: 502px;
  display: flex;
  flex-direction: column;
  z-index: 10;
}

.brand-row {
  display: flex;
  align-items: center;
  gap: 12px;
  height: 36px;
}

.logo-tile {
  width: 36px;
  height: 36px;
  flex-shrink: 0;
  display: block;
}

.wordmark {
  font-family: "JetBrains Mono", monospace;
  font-size: 23px;
  font-weight: 600;
  letter-spacing: -0.02em;
  color: #f5f5f5;
  line-height: 1;
}

.badge {
  margin-left: 6px;
  font-family: "JetBrains Mono", monospace;
  font-size: 11px;
  font-weight: 500;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: #a1a7b3;
  background: #161920;
  border: 1px solid #2a303c;
  border-radius: 4px;
  padding: 5px 9px;
  line-height: 1;
  white-space: nowrap;
}

.copy-block {
  flex: 1;
  display: flex;
  flex-direction: column;
  justify-content: center;
  gap: 22px;
  padding-bottom: 10px;
}

h1 {
  font-family: "Inter", sans-serif;
  font-size: 54px;
  font-weight: 600;
  line-height: 1.08;
  letter-spacing: -0.03em;
  color: #f5f5f5;
}

.subtitle {
  font-family: "Inter", sans-serif;
  font-size: 20px;
  font-weight: 400;
  line-height: 1.45;
  color: #a1a7b3;
  max-width: 510px;
}

.bottom {
  display: flex;
  flex-direction: column;
  gap: 24px;
}

.chips {
  display: flex;
  flex-wrap: nowrap;
  gap: 10px;
}

.chip {
  font-family: "JetBrains Mono", monospace;
  font-size: 13px;
  font-weight: 400;
  line-height: 1;
  color: #d5dae3;
  background: #161920;
  border: 1px solid #2a303c;
  border-radius: 4px;
  padding: 8px 11px;
  white-space: nowrap;
}

.domain {
  font-family: "JetBrains Mono", monospace;
  font-size: 14px;
  font-weight: 400;
  line-height: 1;
  letter-spacing: 0.02em;
  color: #7b8394;
}

/* Right column: real English dark desktop + mobile screenshots */
.stage {
  position: absolute;
  left: 650px;
  top: 0;
  width: 550px;
  height: ${HEIGHT}px;
  overflow: hidden;
  z-index: 10;
}

.desktop-frame {
  position: absolute;
  left: 0;
  top: 64px;
  width: 594px;
  background: #111318;
  border: 1px solid #2a303c;
  border-radius: 6px;
  overflow: hidden;
}

.desktop-chrome {
  height: 24px;
  background: #161920;
  border-bottom: 1px solid #252b36;
  display: flex;
  align-items: center;
  padding: 0 10px;
  gap: 6px;
}

.dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  border: 1px solid #3c4454;
}

.chrome-title {
  margin-left: 6px;
  font-family: "JetBrains Mono", monospace;
  font-size: 10px;
  color: #7b8394;
}

.desktop-img {
  display: block;
  width: 100%;
  height: auto;
}

.phone-frame {
  position: absolute;
  right: 40px;
  top: 170px;
  width: 192px;
  background: #0f1115;
  border: 1px solid #3a4252;
  border-radius: 10px;
  padding: 4px;
  z-index: 15;
}

.phone-screen {
  border-radius: 6px;
  overflow: hidden;
  border: 1px solid #252b36;
  background: #0f1115;
}

.phone-img {
  display: block;
  width: 100%;
  height: auto;
}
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

    ${regMark(36, 36)}
    ${regMark(636, 36)}
    ${regMark(1164, 36)}
    ${regMark(36, 594)}
    ${regMark(636, 594)}
    ${regMark(1164, 594)}

    <div class="left">
      <div class="brand-row">
        <svg class="logo-tile" width="36" height="36" viewBox="0 0 100 100" aria-hidden="true">
          <rect width="100" height="100" rx="8" fill="#f5f5f5"/>
          <path d="M28.5 28.5H50A21.5 21.5 0 1 1 28.5 50Z" fill="#0a0a0a"/>
        </svg>
        <span class="wordmark">Droppen</span>
        <span class="badge">${escapeHtml(BADGE_TEXT)}</span>
      </div>

      <div class="copy-block">
        <h1>${headlineHtml}</h1>
        <p class="subtitle">${escapeHtml(subtitle)}</p>
      </div>

      <div class="bottom">
        <div class="chips">${chipsHtml}</div>
        <div class="domain">${escapeHtml(DOMAIN)}</div>
      </div>
    </div>

    <div class="stage">
      <div class="desktop-frame">
        <div class="desktop-chrome">
          <span class="dot"></span>
          <span class="dot"></span>
          <span class="dot"></span>
          <span class="chrome-title">Droppen</span>
        </div>
        <img class="desktop-img" src="${desktopShot}" alt="" />
      </div>

      <div class="phone-frame">
        <div class="phone-screen">
          <img class="phone-img" src="${phoneShot}" alt="" />
        </div>
      </div>
    </div>
  </div>
</body>
</html>`;
}

async function main() {
  const chromium = loadChromium();
  const browser = await chromium.launch({ headless: true, ...(channel ? { channel } : {}) });
  let rawPng;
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
    rawPng = await page.screenshot({ type: "png", animations: "disabled" });
    await context.close();
  } finally {
    await browser.close();
  }

  const png = optimizeOpaquePng(rawPng);
  const w = png.readUInt32BE(16);
  const h = png.readUInt32BE(20);
  if (w !== OUT_WIDTH || h !== OUT_HEIGHT) {
    throw new Error(`expected ${OUT_WIDTH}x${OUT_HEIGHT}, got ${w}x${h}`);
  }

  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, png);

  const hash = createHash("sha256").update(png).digest("hex").slice(0, 12);
  if (updateHtml) {
    const htmlPath = join(webDir, "index.html");
    const before = readFileSync(htmlPath, "utf8");
    const after = before.replace(
      /https:\/\/www\.droppen\.app\/og\.png(?:\?v=[a-f0-9]{12})?/g,
      `https://www.droppen.app/og.png?v=${hash}`,
    );
    if (after !== before) writeFileSync(htmlPath, after);
  }

  const kb = (png.length / 1024).toFixed(1);
  console.log(`${outPath}: ${w}x${h}, ${kb} KiB (${png.length} bytes), sha256=${hash}`);
  if (png.length > MAX_BYTES) {
    console.warn(`WARNING: ${png.length} bytes exceeds ${MAX_BYTES} byte budget (350 KiB)`);
    process.exitCode = 1;
  }
}

await main();
