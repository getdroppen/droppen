#!/usr/bin/env node
/**
 * Takes every product picture again (`pnpm shots:product`): the homepage's
 * product tour (`web/public/tour`), the READMEs' two pictures (`docs/readme`)
 * and the social card (`web/public/og.png`). What they show and how to change
 * it: `web/fixtures/tour/README.md`.
 *
 * The pages are the frontend preview's `tour-*` scenarios: the real app on
 * made-up data. Nothing leaves the machine: the browser asks for the app at the
 * address it has in production and gets the files of the local build.
 */
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { choose, replaceTogether, uiDigests } from "../web/scripts/picture-set.mjs";
import { MIME_TYPES } from "./lib/static-server.mjs";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const APP_DIST = path.join(ROOT, "web/dist-preview");
const SITE_DIST = path.join(ROOT, "web/dist-preview-www");
const LANGS = ["en", "zh-CN"];
const THEMES = ["light", "dark"];
const QUALITY = 0.78;

const DESKTOP = { viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2 };
const PHONE = {
  viewport: { width: 390, height: 844 },
  deviceScaleFactor: 3,
  isMobile: true,
  hasTouch: true,
  userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 26_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.1 Mobile/15E148 Safari/604.1",
};
/** The bar at the top of my.droppen.app on a phone stays while the page scrolls under it. */
const PHONE_BAR = 56;
const MAC_APP = "http://localhost";
const CLOUD = "https://my.droppen.app";

/** Unfold a group of steps and the steps in it whose row says one of `calls`, the way clicks do. */
async function unfold(group, calls) {
  await group.locator("summary").first().click();
  for (const text of calls) await group.locator("details summary", { hasText: text }).first().click();
}

/** Scroll the box `target` is in: to its end, or until `target` is `below` px under the box's top. */
const scroll = (target, below) =>
  target.evaluate((el, below) => {
    let box = el.parentElement;
    while (box && !(box.scrollHeight > box.clientHeight + 1 && /auto|scroll/.test(getComputedStyle(box).overflowY))) box = box.parentElement;
    box ??= document.scrollingElement;
    box.scrollTop = below === null ? box.scrollHeight : box.scrollTop + el.getBoundingClientRect().top - Math.max(0, box.getBoundingClientRect().top) - below;
  }, below);

const steps = (page) => page.locator("details[data-step-group]");
const question = (page) => page.locator('[data-question="pending"]');

/** `size` is the picture's; `pose` brings the page into what the picture shows. */
const SHOTS = {
  "app-session": {
    device: DESKTOP,
    origin: MAC_APP,
    query: "scenario=tour-app",
    size: [2560, 1600],
    async pose(page) {
      await page.locator('[data-device-choice="needs"]').click();
      await unfold(steps(page).last(), ["orders.ts"]);
      await scroll(question(page), null);
    },
  },
  "app-split": {
    device: DESKTOP,
    origin: MAC_APP,
    query: "scenario=tour-app&route=/screens/tour-screen",
    size: [2560, 1600],
    async pose(page) {
      await page.locator(".xterm-rows").waitFor();
      await unfold(steps(page).first(), ["Summary.tsx", /^\S*\s*Bash/]);
      await scroll(steps(page).first(), null);
      await unfold(steps(page).last(), []);
      await scroll(steps(page).last(), null);
    },
  },
  "app-terminal": {
    device: DESKTOP,
    origin: MAC_APP,
    query: "scenario=tour-app&route=/terminals?id=tour-term-shop-api",
    size: [2560, 1600],
    pose: (page) => page.locator(".xterm-rows").waitFor(),
  },
  "cloud-devices": { device: DESKTOP, origin: CLOUD, query: "scenario=tour-devices", size: [2000, 1250], pose: (page) => page.getByTestId("needs-you-ledger").waitFor() },
  "phone-needs-you": {
    device: PHONE,
    origin: CLOUD,
    query: "scenario=tour-phone",
    size: [640, 1386],
    async pose(page) {
      // The devices that run AI under the bar, and the list of what needs you whole under the devices.
      await scroll(page.getByTestId("devices-section").getByText("Linux server", { exact: true }), PHONE_BAR + 28);
    },
  },
  "phone-session": {
    device: PHONE,
    origin: CLOUD,
    query: "scenario=tour-phone",
    size: [640, 1386],
    async pose(page) {
      await page.getByTestId("needs-you-ledger").getByText(/^(Rate-limit the orders API|给订单接口加限流)$/).tap();
      await question(page).waitFor();
      await page.locator("[data-connection]").waitFor({ state: "detached" });
      await scroll(question(page), null);
    },
  },
  "security-pair": { device: PHONE, origin: CLOUD, query: "scenario=tour-pair", size: [640, 1386], pose: (page) => page.getByTestId("pairing-qr").waitFor() },
};

/** The READMEs' pictures: the site's own window and phone frames around the shots, on nothing. */
const FRAMES = { "readme-app": [2000, 1318], "readme-phone": [1000, 1009] };
const ALL = [...Object.keys(SHOTS), ...Object.keys(FRAMES)];

/** What drew the app in the pictures when they were taken, a short digest a file. */
const TAKEN = path.join(ROOT, "web/fixtures/tour/taken.json");
const UI_SRC = path.join(ROOT, "web/src");
/** Past this share of changed files the pictures are likely to look old. At the pace of late 2026, two weeks. */
const OLD_AT = 0.8;

/** `--check`: says, never fails, when most of the UI has changed since the pictures. */
function checkAge() {
  const taken = JSON.parse(fs.readFileSync(TAKEN, "utf8"));
  const before = new Set(taken.ui.split(" "));
  const now = uiDigests(UI_SRC);
  const changed = now.filter((digest) => !before.has(digest)).length;
  const said = `${changed} of the ${now.length} files that draw the app changed since the product pictures were taken on ${taken.on}`;
  console.log(changed < now.length * OLD_AT ? said : `::warning title=Old product pictures::${said}. Look at the homepage; "pnpm shots:product" takes them again.`);
}

const { values: options } = parseArgs({
  options: {
    shot: { type: "string", multiple: true },
    lang: { type: "string", multiple: true },
    theme: { type: "string", multiple: true },
    out: { type: "string" },
    "skip-build": { type: "boolean", default: false },
    check: { type: "boolean", default: false },
  },
});
if (options.check) {
  checkAge();
  process.exit(0);
}
const asked = choose(options, { shot: ALL, lang: LANGS, theme: THEMES });
const shots = asked.shot.filter((name) => SHOTS[name]);
const frames = asked.shot.filter((name) => FRAMES[name]);

const { chromium } = createRequire(path.join(ROOT, "e2e/package.json"))("@playwright/test");
const TOUR = path.join(ROOT, "web/public/tour");
/** Where each part of a finished set belongs in the repository. */
const PLACES = {
  tour: TOUR,
  readme: path.join(ROOT, "docs/readme"),
  "og.png": path.join(ROOT, "web/public/og.png"),
  "index.html": path.join(ROOT, "web/index.html"),
  "taken.json": TAKEN,
};

/**
 * The app's own Chinese font holds the common characters; the rest come from
 * the system, on a Mac from PingFang in the text's weight. A container needs a
 * font with weights for that, and none before it.
 */
if (process.platform === "linux" && asked.lang.includes("zh-CN")) {
  const families = spawnSync("fc-list", [":lang=zh-cn", "family"], { encoding: "utf8" }).stdout ?? "";
  if (!families.includes("Noto Sans CJK SC") || families.includes("WenQuanYi")) {
    throw new Error("The Chinese pictures need one more font: apt-get install -y fonts-noto-cjk && apt-get remove -y fonts-wqy-zenhei");
  }
}

function run(command, ...args) {
  if (spawnSync(command, args, { cwd: ROOT, stdio: "inherit" }).status !== 0) throw new Error(`${command} ${args.join(" ")} failed`);
}

/** xterm asks for the system's monospace font; a container has none like a Mac's. */
const terminalFont = fs.readFileSync(path.join(ROOT, "web/src/fonts/JetBrainsMono-Latin.woff2")).toString("base64");

/** A page in `device` whose every request is answered from `dist`, the tour's pictures from `dir`; `problems` collects what went wrong in it. */
async function openPage(browser, { device, theme, lang, dir, dist, problems }) {
  const context = await browser.newContext({ ...device, colorScheme: theme, locale: lang === "en" ? "en-US" : lang, timezoneId: "UTC", reducedMotion: "reduce", serviceWorkers: "block" });
  await context.route("**/*", async (route) => {
    const { origin, pathname } = new URL(route.request().url());
    if (![MAC_APP, CLOUD].includes(origin)) {
      problems.push(`request to ${origin}`);
      return route.abort();
    }
    // The site's build has the tour's pictures too, as they were when it was built: take the ones
    // of this run, and the repository's for those it did not take.
    const asked = pathname.startsWith("/tour/")
      ? [path.join(dir, "tour"), TOUR].map((at) => path.join(at, path.basename(pathname))).find((file) => fs.existsSync(file)) ?? pathname
      : path.join(dist, decodeURIComponent(pathname));
    const file = path.extname(asked) && fs.existsSync(asked) ? asked : path.join(dist, "index.html");
    return route.fulfill({ contentType: MIME_TYPES[path.extname(file)], body: fs.readFileSync(file) });
  });
  await context.addInitScript((font) => {
    const face = new FontFace("SF Mono", `url(data:font/woff2;base64,${font})`, { weight: "100 800" });
    document.fonts.add(face);
    void face.load();
  }, terminalFont);
  const page = await context.newPage();
  page.setDefaultTimeout(15_000);
  page.on("pageerror", (error) => problems.push(`page error: ${error.message}`));
  page.on("console", (message) => message.type() === "error" && problems.push(`console: ${message.text()}`));
  return page;
}

/** Fonts in, every picture loaded, nothing left to draw. */
async function settle(page) {
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await page.waitForFunction(() => [...document.images].every((image) => image.complete || !image.checkVisibility()));
  const broken = await page.evaluate(() => [...document.images].filter((image) => image.checkVisibility() && image.naturalWidth === 0).map((image) => image.src));
  if (broken.length > 0) throw new Error(`did not load: ${broken.join(", ")}`);
  await page.waitForTimeout(500);
}

/** PNG to WebP at `size`, by the browser that is open anyway. */
async function writeWebp(browser, png, [width, height], file) {
  const page = await browser.newPage();
  const base64 = await page.evaluate(
    async ({ data, width, height, quality }) => {
      const image = new Image();
      image.src = `data:image/png;base64,${data}`;
      await image.decode();
      const canvas = Object.assign(document.createElement("canvas"), { width, height });
      const context = canvas.getContext("2d");
      context.imageSmoothingQuality = "high";
      context.drawImage(image, 0, 0, width, height);
      return canvas.toDataURL("image/webp", quality).split(",")[1];
    },
    { data: png.toString("base64"), width, height, quality: QUALITY },
  );
  await page.close();
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, Buffer.from(base64, "base64"));
  console.log(`${path.relative(process.cwd(), file)}  ${width}x${height}  ${Math.round(fs.statSync(file).size / 1024)} KB`);
}

async function takeShot(browser, dir, name, lang, theme) {
  const { device, origin, query, size, pose } = SHOTS[name];
  const problems = [];
  const page = await openPage(browser, { device, theme, lang, dir, dist: APP_DIST, problems });
  // Mid-afternoon of the day the pictures are taken, whatever the time zone here.
  const day = new Date().toISOString().slice(0, 10);
  await page.clock.install({ time: new Date(`${day}T15:06:00Z`) });
  await page.goto(`${origin}/?${query}&theme=${theme}&lang=${lang}&chrome=0`);
  await page.waitForFunction(() => document.getElementById("root")?.textContent?.trim());
  await settle(page);
  await pose(page);
  await page.mouse.move(0, 0);
  await settle(page);
  const diagnostics = await page.evaluate(() => document.documentElement.dataset.previewDiagnostics);
  if (diagnostics && diagnostics !== "[]") problems.push(`preview diagnostics: ${diagnostics}`);
  if (problems.length > 0) throw new Error(problems.join("; "));
  const png = await page.screenshot({ animations: "disabled" });
  await page.context().close();
  await writeWebp(browser, png, size, path.join(dir, "tour", `${name}-${lang}-${theme}.webp`));
}

async function takeFrame(browser, dir, name, lang, theme) {
  const [width, height] = FRAMES[name];
  const problems = [];
  const page = await openPage(browser, { device: { viewport: { width, height } }, theme, lang, dir, dist: SITE_DIST, problems });
  await page.goto(`${CLOUD}/?picture=${name}&theme=${theme}&lang=${lang}`);
  await page.locator("[data-readme-frame]").waitFor();
  await settle(page);
  if (problems.length > 0) throw new Error(problems.join("; "));
  const png = await page.screenshot({ omitBackground: true });
  await page.context().close();
  await writeWebp(browser, png, [width, height], path.join(dir, "readme", `${name.replace("readme-", "")}-${lang}-${theme}.webp`));
}

/** Every language and theme of `names`, a few at a time; every failure is told, then thrown. */
async function takeAll(names, take) {
  const jobs = names.flatMap((name) => asked.lang.flatMap((lang) => asked.theme.map((theme) => [name, lang, theme])));
  const failed = [];
  await Promise.all(
    Array.from({ length: 6 }, async () => {
      for (let job = jobs.shift(); job; job = jobs.shift()) {
        const label = job.join("-");
        await take(...job).catch((error) => failed.push(`${label}: ${error.message}`));
      }
    }),
  );
  if (failed.length > 0) throw new Error(`${failed.length} failed\n${failed.join("\n")}`);
}

if (!options["skip-build"]) {
  if (shots.length > 0) run("pnpm", "build:preview");
  if (frames.length > 0) run("pnpm", "build:preview:www");
}
/** Every picture asked for, into `dir`: `tour/` and `readme/`. */
async function takePictures(dir) {
  // Without a GPU context the terminal draws text the way the rest of the page does.
  const browser = await chromium.launch({ args: ["--disable-3d-apis"] });
  try {
    await takeAll(shots, (...job) => takeShot(browser, dir, ...job));
    await takeAll(frames, (...job) => takeFrame(browser, dir, ...job));
  } finally {
    await browser.close();
  }
}

if (options.out) {
  await takePictures(path.resolve(options.out));
} else {
  await replaceTogether(PLACES, async (dir) => {
    await takePictures(dir);
    fs.copyFileSync(PLACES["index.html"], path.join(dir, "index.html"));
    run(process.execPath, "web/scripts/gen-og.mjs", "--shots", path.join(dir, "tour"), "--out", path.join(dir, "og.png"), "--index", path.join(dir, "index.html"));
    // A part of the set leaves the others as old as they were.
    if (asked.whole) fs.writeFileSync(path.join(dir, "taken.json"), `${JSON.stringify({ on: new Date().toISOString().slice(0, 10), ui: uiDigests(UI_SRC).sort().join(" ") }, null, 2)}\n`);
  });
}
