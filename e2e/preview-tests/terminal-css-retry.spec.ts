import { execFileSync } from "node:child_process";
import { createReadStream, existsSync, mkdtempSync, readdirSync, rmSync, statSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { dirname, extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";

const here = dirname(fileURLToPath(import.meta.url));
const webDir = resolve(here, "../../web");
const viteBin = resolve(webDir, "node_modules/vite/bin/vite.js");

const MIME: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
  ".woff2": "font/woff2",
  ".webmanifest": "application/manifest+json",
};

interface CssRequest {
  path: string;
  status: number;
}

interface HarnessServer {
  url: string;
  cssRequests: CssRequest[];
  setFailNextCss(fail: boolean): void;
  close(): Promise<void>;
}

async function startDistServer(distDir: string): Promise<HarnessServer> {
  let failNextCss = false;
  const cssRequests: CssRequest[] = [];
  const terminals = [
    {
      id: "term-1",
      title: "terminal 1",
      cwd: "/home/demo",
      createdAt: "2026-12-13T00:00:00.000Z",
      running: true,
      cols: 80,
      rows: 24,
    },
  ];

  const server = http.createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    const p = url.pathname;

    if (p.startsWith("/api/")) {
      const json = (body: unknown, status = 200) => {
        res.writeHead(status, { "content-type": "application/json; charset=utf-8", "cache-control": "no-store" });
        res.end(JSON.stringify(body));
      };
      if (p === "/api/auth/status") {
        return json({
          authOff: true,
          authRequired: false,
          desktopApp: false,
          droppenEnv: [],
          droppenPath: "/usr/local/bin/droppen",
          platform: "linux",
          setupRequired: false,
          user: "demo",
        });
      }
      if (p === "/api/prefs") {
        return json({
          archivedRetention: "7d",
          composerSend: "enter",
          diagrams: "rendered",
          fontSize: "default",
          idleExitSeconds: 900,
          keepPinnedAlive: "on",
          language: "zh-CN",
          math: "rendered",
          sessionGrouping: "directory",
          subagentTree: "on",
          transcriptStyle: "flat",
        });
      }
      if (p === "/api/composer-prefs") return json({ defaults: {}, sessions: {} });
      if (p === "/api/sessions") return json([]);
      if (p === "/api/apps") return json({ apps: [] });
      if (p === "/api/screens") return json({ screens: [] });
      if (p === "/api/cloud") return json({ configured: false, connected: false, state: "disconnected" });
      if (p === "/api/accounts") return json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      if (p === "/api/models") return json({ models: [], source: "cache" });
      if (p === "/api/plugins") return json({ plugins: [] });
      if (p === "/api/terminals") return json({ terminals });
      if (p === "/api/auth/ticket") return json({ ticket: "e2e-ticket" });
      return json({});
    }

    if (/^\/assets\/vendor-xterm-.*\.css$/.test(p) && failNextCss) {
      failNextCss = false;
      cssRequests.push({ path: p, status: 503 });
      res.writeHead(503, { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" });
      res.end("Service Unavailable");
      return;
    }

    const rel = p === "/" ? "index.html" : p.replace(/^\/+/, "");
    const candidate = join(distDir, rel);
    if (existsSync(candidate) && statSync(candidate).isFile()) {
      const ct = MIME[extname(candidate)] ?? "application/octet-stream";
      if (/^\/assets\/vendor-xterm-.*\.css$/.test(p)) {
        cssRequests.push({ path: p, status: 200 });
      }
      res.writeHead(200, {
        "content-type": ct,
        "cache-control": p.startsWith("/assets/") ? "public, max-age=31536000, immutable" : "no-cache",
      });
      createReadStream(candidate).pipe(res);
      return;
    }

    if (p.startsWith("/assets/")) {
      res.writeHead(404, { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" });
      res.end("Not Found");
      return;
    }

    res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-cache" });
    createReadStream(join(distDir, "index.html")).pipe(res);
  });

  server.on("upgrade", (_req, socket) => {
    socket.destroy();
  });

  return new Promise((resolveServer) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") throw new Error("expected TCP address");
      resolveServer({
        url: `http://127.0.0.1:${addr.port}`,
        cssRequests,
        setFailNextCss(fail: boolean) {
          failNextCss = fail;
        },
        close: () => new Promise((done) => server.close(() => done())),
      });
    });
  });
}

test.use({ serviceWorkers: "block" });

test.describe("terminal stylesheet preload retry in real browsers", () => {
  let distDir = "";
  let harness: HarnessServer;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    distDir = mkdtempSync(join(tmpdir(), "droppen-term-css-retry-"));
    execFileSync(process.execPath, [viteBin, "build", "--outDir", distDir], {
      cwd: webDir,
      stdio: "pipe",
    });
    const assets = readdirSync(join(distDir, "assets"));
    expect(assets.some((f) => /^vendor-xterm-.*\.css$/.test(f))).toBe(true);
    harness = await startDistServer(distDir);
  });

  test.afterAll(async () => {
    await harness?.close();
    if (distDir) rmSync(distDir, { recursive: true, force: true });
  });

  test("retrying after a 503 vendor-xterm CSS failure refetches and applies xterm styles", async ({ page }) => {
    harness.cssRequests.length = 0;
    harness.setFailNextCss(true);

    await page.goto(`${harness.url}/terminals?id=term-1`);
    await expect(page.getByText("终端加载失败")).toBeVisible();
    expect(harness.cssRequests).toHaveLength(1);
    expect(harness.cssRequests[0]!.status).toBe(503);

    await page.getByRole("button", { name: "重试" }).click();

    await expect(page.locator(".xterm")).toBeVisible();
    await expect(page.getByText("终端加载失败")).toHaveCount(0);
    expect(harness.cssRequests).toHaveLength(2);
    expect(harness.cssRequests[1]!.status).toBe(200);

    const styleCheck = await page.evaluate(() => {
      const textarea = document.querySelector(".xterm-helper-textarea");
      const position = textarea ? getComputedStyle(textarea).position : null;
      const links = [...document.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')].filter((l) =>
        l.href.includes("vendor-xterm"),
      );
      const ruleCounts = links.map((l) => {
        try {
          return l.sheet?.cssRules.length ?? 0;
        } catch {
          return -1;
        }
      });
      return { position, linkCount: links.length, ruleCounts };
    });

    expect(styleCheck.linkCount).toBe(1);
    expect(styleCheck.ruleCounts[0]).toBeGreaterThan(0);
    expect(styleCheck.position).toBe("absolute");
  });

  test("retrying after an aborted vendor-xterm CSS request refetches and applies xterm styles", async ({ page }) => {
    harness.cssRequests.length = 0;
    harness.setFailNextCss(false);

    let intercepted = 0;
    await page.route("**/assets/vendor-xterm-*.css", async (route) => {
      intercepted += 1;
      if (intercepted === 1) {
        await route.abort("failed");
        return;
      }
      await route.continue();
    });

    await page.goto(`${harness.url}/terminals?id=term-1`);
    await expect(page.getByText("终端加载失败")).toBeVisible();
    expect(intercepted).toBe(1);

    await page.getByRole("button", { name: "重试" }).click();

    await expect(page.locator(".xterm")).toBeVisible();
    await expect(page.getByText("终端加载失败")).toHaveCount(0);
    expect(intercepted).toBe(2);
    expect(harness.cssRequests.some((r) => r.status === 200)).toBe(true);

    const styleCheck = await page.evaluate(() => {
      const textarea = document.querySelector(".xterm-helper-textarea");
      const position = textarea ? getComputedStyle(textarea).position : null;
      const links = [...document.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')].filter((l) =>
        l.href.includes("vendor-xterm"),
      );
      const ruleCounts = links.map((l) => {
        try {
          return l.sheet?.cssRules.length ?? 0;
        } catch {
          return -1;
        }
      });
      return { position, linkCount: links.length, ruleCounts };
    });

    expect(styleCheck.linkCount).toBe(1);
    expect(styleCheck.ruleCounts[0]).toBeGreaterThan(0);
    expect(styleCheck.position).toBe("absolute");
  });

  test("concurrent split-pane retries during a slow CSS reload both mount styled without hanging", async ({ page }) => {
    harness.cssRequests.length = 0;
    harness.setFailNextCss(false);
    // Split panes require the desktop breakpoint (>= 768px), so both Chromium
    // and WebKit projects exercise the real split-pane flow.
    await page.setViewportSize({ width: 1280, height: 800 });

    let intercepted = 0;
    await page.route("**/assets/vendor-xterm-*.css", async (route) => {
      intercepted += 1;
      if (intercepted === 1) {
        await route.abort("failed");
        return;
      }
      await new Promise((resolveDelay) => setTimeout(resolveDelay, 3000));
      await route.continue();
    });

    await page.goto(`${harness.url}/terminals?id=term-1`);
    await expect(page.getByText("终端加载失败")).toBeVisible();
    expect(intercepted).toBe(1);

    // Open a split pane beside the failed terminal. Switching from unsplit to
    // split remounts the left terminal (starting the 3s CSS reload via the
    // recorded failed-href set), and picking a terminal on the right mounts a
    // second pane while that reload is still in flight.
    await page.keyboard.press("Control+d");
    await page.getByRole("button", { name: /^终端/ }).click();
    const pickTerminal = page.getByRole("button", { name: /terminal 1/i }).last();
    await expect(pickTerminal).toBeVisible();
    await pickTerminal.click();

    await expect(page.locator(".xterm")).toHaveCount(2, { timeout: 15_000 });
    await expect(page.locator(".xterm").nth(0)).toBeVisible();
    await expect(page.locator(".xterm").nth(1)).toBeVisible();
    await expect(page.getByText("终端加载失败")).toHaveCount(0);
    // Only 1 aborted attempt + 1 shared reload request (never a 3rd duplicate).
    expect(intercepted).toBe(2);

    const styleCheck = await page.evaluate(() => {
      const textareas = [...document.querySelectorAll(".xterm-helper-textarea")];
      const positions = textareas.map((el) => getComputedStyle(el).position);
      const links = [...document.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')].filter((l) =>
        l.href.includes("vendor-xterm"),
      );
      const ruleCounts = links.map((l) => {
        try {
          return l.sheet?.cssRules.length ?? 0;
        } catch {
          return -1;
        }
      });
      return { positions, linkCount: links.length, ruleCounts };
    });

    expect(styleCheck.linkCount).toBe(1);
    expect(styleCheck.ruleCounts[0]).toBeGreaterThan(0);
    expect(styleCheck.positions).toEqual(["absolute", "absolute"]);
  });
});
