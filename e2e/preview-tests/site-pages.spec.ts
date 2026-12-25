// The site host's pages (`DROPPEN_WEB_ROLE=site`, web/build/site-build.ts) as a
// browser opens them, Chromium and WebKit: each comes drawn in its own HTML,
// and the page's script takes it over.
// - an English reader sees the finished page before that script runs, and the
//   same page after it: nothing moves, nothing is drawn again
// - a reader of another language never sees the English: nothing until theirs
// - the theme and the system of the reader are right in the first frame
// - an address that is none is a 404 with a page of its own
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { dirname, extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { type Browser, type BrowserContextOptions, expect, type Page, test } from "@playwright/test";

const webDir = resolve(dirname(fileURLToPath(import.meta.url)), "../../web");
const PAGES = ["/", "/download", "/pricing", "/security", "/privacy", "/terms"];
const MIME: Record<string, string> = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".webp": "image/webp", ".png": "image/png", ".woff2": "font/woff2", ".webmanifest": "application/manifest+json", ".txt": "text/plain" };
/** The script that takes a page over. */
const ENTRY = /\/assets\/site-index-[\w-]+\.js$/;

let dist: string;
let server: http.Server;
let origin: string;

test.beforeAll(async () => {
  test.setTimeout(180_000);
  dist = mkdtempSync(join(tmpdir(), "droppen-site-pages-"));
  execFileSync(process.execPath, [join(webDir, "node_modules/vite/bin/vite.js"), "build", "--outDir", dist, "--emptyOutDir"], {
    cwd: webDir,
    env: { ...process.env, DROPPEN_WEB_MODE: "cloud", DROPPEN_WEB_ROLE: "site" },
    stdio: "pipe",
  });
  const policy = /^ {2}Content-Security-Policy: (.+)$/m.exec(readFileSync(join(dist, "_headers"), "utf8"))![1]!;
  // As the static host serves it (docs/web-deploy.md), as far as these pages need.
  server = http.createServer((req, res) => {
    const path = new URL(req.url!, "http://x").pathname;
    const name = path === "/" ? "/index.html" : existsSync(join(dist, `${path}.html`)) ? `${path}.html` : path;
    const found = /^\/[\w./-]+$/.test(name) && !name.includes("..") && existsSync(join(dist, name));
    res.writeHead(found ? 200 : 404, { "content-type": MIME[found ? extname(name) : ".html"] ?? "application/octet-stream", "content-security-policy": policy });
    res.end(readFileSync(join(dist, found ? name : "404.html")));
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});

test.afterAll(async () => {
  await new Promise((done) => server?.close(done));
  if (dist) rmSync(dist, { recursive: true, force: true });
});

/** A reader's own browser, which reaches the pages' server and nothing else; `scripts: false`, before the page's script has run. */
async function open(browser: Browser, path: string, reader: BrowserContextOptions & { scripts?: boolean } = {}): Promise<{ page: Page; problems: string[]; status: number }> {
  const { scripts = true, ...options } = reader;
  const context = await browser.newContext({ locale: "en-US", colorScheme: "light", serviceWorkers: "block", ...options });
  await context.route(/.*/, (route) => {
    const url = route.request().url();
    if (!url.startsWith(origin)) return route.abort();
    return !scripts && ENTRY.test(url) ? route.fulfill({ contentType: "text/javascript", body: "" }) : route.continue();
  });
  const page = await context.newPage();
  const problems: string[] = [];
  page.on("pageerror", (error) => problems.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error" && !message.location().url.startsWith("https://api.") && !message.text().includes("api.droppen.app") && !message.text().includes("interactive-widget")) problems.push(message.text());
  });
  const response = await page.goto(`${origin}${path}`);
  if (scripts && response!.status() === 200) await expect.poll(() => taken(page)).toBe(true);
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  return { page, problems, status: response!.status() };
}

/** React has the page. */
const taken = (page: Page) => page.evaluate(() => Object.keys(document.getElementById("root")?.firstElementChild ?? {}).some((key) => key.startsWith("__react")));

/** Everything on the page that shows, and where. What is inside a drawing is left out: some of them move. */
const shown = (page: Page) =>
  page.evaluate(() => {
    const out: string[] = [];
    for (const el of document.querySelectorAll("#root *")) {
      if (el instanceof SVGElement && el.ownerSVGElement) continue;
      const { x, y, width, height } = el.getBoundingClientRect();
      const style = getComputedStyle(el);
      if (!width || !height || style.visibility === "hidden") continue;
      const own = [...el.childNodes].filter((node) => node.nodeType === Node.TEXT_NODE).map((node) => node.textContent).join("");
      out.push(`${el.localName} ${[x, y, width, height].map((n) => Math.round(n)).join(",")} ${style.color} ${style.backgroundColor} ${own}`);
    }
    return out;
  });

test("an English reader's page is finished before its script runs, and the script changes nothing of it", async ({ browser }) => {
  test.setTimeout(120_000);
  for (const reader of [{}, { colorScheme: "dark" as const }]) {
    await Promise.all(
      PAGES.map(async (path) => {
        const [before, after] = await Promise.all([open(browser, path, { ...reader, scripts: false }), open(browser, path, reader)]);
        const first = await shown(before.page);
        expect(first.length, `${path} is drawn`).toBeGreaterThan(50);
        expect(await taken(before.page)).toBe(false);
        expect(await shown(after.page), `${path} ${JSON.stringify(reader)}`).toEqual(first);
        expect(await after.page.title()).toBe(await before.page.title());
        expect([...before.problems, ...after.problems]).toEqual([]);
        await Promise.all([before.page.context().close(), after.page.context().close()]);
      }),
    );
  }
});

test("a reader of another language is shown nothing until the page is in theirs", async ({ browser }) => {
  for (const [locale, heading] of [["zh-CN", "下载 Droppen"], ["ja-JP", "Droppen をダウンロード"]] as const) {
    const before = await open(browser, "/download", { locale, scripts: false });
    expect(await shown(before.page)).toEqual([]);
    expect(await before.page.title()).toBe("Droppen");
    const after = await open(browser, "/download", { locale });
    await expect(after.page.locator("h1")).toHaveText(heading);
    await expect(after.page).toHaveTitle(heading);
    expect(after.problems).toEqual([]);
    await before.page.context().close();
    await after.page.context().close();
  }
});

test("the first frame has the reader's own way to get Droppen", async ({ browser }) => {
  for (const [userAgent, command] of [
    ["Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.0 Safari/605.1.15", false],
    ["Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0", true],
  ] as const) {
    const { page } = await open(browser, "/", { userAgent, isMobile: false, hasTouch: false, viewport: { width: 1280, height: 800 }, scripts: false });
    await expect(page.getByTestId("hero-get").filter({ visible: true })).toHaveCount(1);
    await expect(page.getByText("curl -fsSL https://droppen.app/install.sh | sh").filter({ visible: true })).toHaveCount(command ? 1 : 0);
    await page.context().close();
  }
});

test("an address that is none is a 404 with a page of its own, which leads home", async ({ browser }) => {
  const { page, status } = await open(browser, "/no/such/page");
  expect(status).toBe(404);
  await expect(page.locator("h1")).toHaveText("Page not found");
  await page.getByRole("link", { name: "Go to the home page" }).click();
  await expect(page).toHaveURL(`${origin}/`);
  await page.context().close();
});
