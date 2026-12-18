// Real-browser A -> B same-port hot-swap E2E for stale lazy views (Chromium + WebKit).
// Covers:
// - Local 404 mode and Cloud 200 text/html SPA fallback mode
// - Both without and with foreground Service Worker `reg.update()` -> `controllerchange`
// - Clean top-level navigation to `/settings` and `/terminals` (auto-navigates to Build B)
// - Dirty page with split pane / composer draft (shows update card, preserves draft, reload opens Build B)
// - Offline / aborted chunk load (shows Retry + Reload, Retry recovers without page reload)
// - WebKit regression with pre-set legacy TanStack reload marker in sessionStorage
// - Cloud `CloudApp` Account Settings (`/account`) after A -> B swap
import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { createReadStream, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { dirname, extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";

const here = dirname(fileURLToPath(import.meta.url));
const webDir = resolve(here, "../../web");
const viteBin = resolve(webDir, "node_modules/vite/bin/vite.js");
const viteEntry = resolve(webDir, "node_modules/vite/dist/node/index.js");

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

type BuildSlot = "A" | "B";
type AssetMode = "local" | "cloud";

interface MockHubState {
  account: string;
  deviceSeq: number;
  devices: Map<string, { sign: string; dh: string; createdMs: number }>;
  chain: string[];
  keys: Map<string, { blob: string; updated_ms: number; writer: string }>;
}

interface HotSwapServer {
  url: string;
  port: number;
  setBuild(slot: BuildSlot): void;
  setAssetMode(mode: AssetMode): void;
  setHubMode(enabled: boolean): void;
  setFailAssetPattern(pattern: RegExp | null): void;
  setMissingAssetPattern(pattern: RegExp | null): void;
  resetHub(): void;
  close(): Promise<void>;
}

function createHubState(): MockHubState {
  return {
    account: "acct-demo-e2e",
    deviceSeq: 0,
    devices: new Map(),
    chain: [],
    keys: new Map(),
  };
}

function readJsonBody(req: http.IncomingMessage): Promise<Record<string, unknown>> {
  return new Promise((resolveBody) => {
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => chunks.push(chunk));
    req.on("end", () => {
      try {
        resolveBody(JSON.parse(Buffer.concat(chunks).toString("utf8")) as Record<string, unknown>);
      } catch {
        resolveBody({});
      }
    });
  });
}

async function startHotSwapServer(distA: string, distB: string): Promise<HotSwapServer> {
  let activeBuild: BuildSlot = "A";
  let assetMode: AssetMode = "local";
  let hubMode = false;
  let failAssetPattern: RegExp | null = null;
  let missingAssetPattern: RegExp | null = null;
  let hub = createHubState();
  let port = 0;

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

  const activeDir = () => (activeBuild === "A" ? distA : distB);

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    const p = url.pathname;
    const method = req.method ?? "GET";

    const sendJson = (body: unknown, status = 200) => {
      res.writeHead(status, { "content-type": "application/json; charset=utf-8", "cache-control": "no-store" });
      res.end(JSON.stringify(body));
    };

    // Mock local Droppen server API.
    if (p.startsWith("/api/")) {
      if (p === "/api/auth/status") {
        return sendJson({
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
        return sendJson({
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
      if (p === "/api/composer-prefs") return sendJson({ defaults: {}, sessions: {} });
      if (p === "/api/sessions") return sendJson([]);
      if (p === "/api/sessions/gone-cwds") return sendJson({ cwds: [] });
      if (p === "/api/apps") return sendJson({ apps: [] });
      if (p === "/api/screens") return sendJson({ listRevision: 1, screens: [] });
      if (p === "/api/cloud") return sendJson({ configured: false, connected: false, state: "disconnected" });
      if (p === "/api/accounts") return sendJson({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      if (p === "/api/accounts/start") return sendJson({ accountId: null, model: null, placed: true, reason: null });
      if (p === "/api/models") return sendJson({ models: [], source: "cache" });
      if (p === "/api/plugins") return sendJson({ plugins: [] });
      if (p === "/api/terminals") return sendJson({ terminals });
      if (p === "/api/auth/ticket") return sendJson({ ticket: "e2e-ticket" });
      if (p === "/api/acp/agents") return sendJson({ agents: [] });
      if (p === "/api/voice/providers") return sendJson({ providers: [], defaultProviderId: null });
      if (p === "/api/settings") {
        return sendJson({
          hostname: "demo-host",
          homeDir: "/home/demo",
          tempDirs: ["/tmp"],
          serverVersion: activeBuild === "A" ? "0.2.157-a" : "0.2.158-b",
        });
      }
      return sendJson({});
    }

    // Minimal stateful mock hub API for CloudApp AccountScreen E2E.
    if (p.startsWith("/v1/")) {
      const body = method === "POST" || method === "PUT" || method === "PATCH" ? await readJsonBody(req) : {};
      if ((p === "/v1/login" || p === "/v1/signup") && method === "POST") {
        return sendJson({ account: hub.account, token: "tok1", expires_ms: Date.now() + 15 * 60_000 });
      }
      if (p === "/v1/devices" && method === "POST") {
        const id = `dev-${++hub.deviceSeq}`;
        hub.devices.set(id, {
          sign: String(body.sign_key ?? ""),
          dh: String(body.dh_key ?? ""),
          createdMs: Date.now(),
        });
        return sendJson({ device: id });
      }
      if (p === "/v1/session/challenge" && method === "POST") {
        return sendJson({ nonce: randomBytes(32).toString("hex") });
      }
      if (p === "/v1/session" && method === "POST") {
        return sendJson({
          account: hub.account,
          device: String(body.device ?? "dev-1"),
          token: "tok2",
          expires_ms: Date.now() + 60 * 60_000,
        });
      }
      if (p === "/v1/chain" && method === "GET") {
        const from = Number(url.searchParams.get("from") ?? 0);
        return sendJson({ entries: hub.chain.slice(from), seq: hub.chain.length ? hub.chain.length - 1 : null });
      }
      if (p === "/v1/chain" && method === "POST") {
        const incoming = Array.isArray(body.entries) ? body.entries.map(String) : [];
        hub.chain.push(...incoming);
        return sendJson({ seq: hub.chain.length - 1 });
      }
      if (p === "/v1/keys" && method === "GET") {
        return sendJson({
          keys: [...hub.keys.entries()].map(([name, entry]) => ({ name, ...entry })),
        });
      }
      if (p.startsWith("/v1/keys/") && method === "PUT") {
        const name = p.slice("/v1/keys/".length);
        hub.keys.set(name, { blob: String(body.blob ?? ""), updated_ms: Date.now(), writer: "dev-1" });
        return sendJson({ name, stored: true });
      }
      if (p === "/v1/me" && method === "GET") {
        return sendJson({
          account: hub.account,
          email: { address: "demo@example.invalid", verified: true, verification: "off" },
          password: { set: true },
          plan: null,
          chain_seq: hub.chain.length ? hub.chain.length - 1 : null,
          chain_v3: { mode: "write", writable: true, waiting: [], in_use: hub.chain.length > 0 },
          devices: [...hub.devices.entries()].map(([id, d]) => ({
            id,
            sign_key: d.sign,
            dh_key: d.dh,
            created_ms: d.createdMs,
            last_seen_ms: Date.now(),
            in_chain: hub.chain.length > 0,
            replaces: null,
            online: true,
            ua_label: "Browser",
          })),
          machines: [],
        });
      }
      if (p === "/v1/relays" && method === "GET") return sendJson({ relays: [] });
      if (p === "/v1/mailbox" && method === "GET") return sendJson({ mail: [] });
      if (p === "/v1/passkeys" && method === "GET") return sendJson({ passkeys: [] });
      if (p === "/v1/pairings" && method === "GET") return sendJson({ pairings: [] });
      if (p === "/v1/rotations" && method === "GET") return sendJson({ error: "not_found" }, 404);
      if (p === "/v1/logout" && method === "POST") {
        res.writeHead(204);
        res.end();
        return;
      }
      return sendJson({});
    }

    const dir = activeDir();
    const serveShell = () => {
      let html = readFileSync(join(dir, "index.html"), "utf8");
      if (hubMode) {
        const marker = `<meta name="droppen-hub" content="ws://127.0.0.1:${port}" />`;
        html = html.replace("<head>", `<head>${marker}`);
      }
      res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-cache" });
      res.end(html);
    };

    const rel = p === "/" ? "index.html" : p.replace(/^\/+/, "");
    if (failAssetPattern?.test(p)) {
      // Drop the connection to simulate an actual offline / network failure
      // (works through Chromium's Service Worker and avoids WebKit poisoning
      // its ES module map on a cached HTTP error status).
      req.socket.destroy();
      return;
    }
    const candidate = join(dir, rel);
    if (rel !== "index.html" && !missingAssetPattern?.test(p) && existsSync(candidate) && statSync(candidate).isFile()) {
      const ct = MIME[extname(candidate)] ?? "application/octet-stream";
      const cacheControl =
        p === "/sw.js"
          ? "no-cache"
          : p.startsWith("/assets/")
            ? assetMode === "cloud"
              ? "public, max-age=0, must-revalidate"
              : "public, max-age=31536000, immutable"
            : "no-cache";
      res.writeHead(200, { "content-type": ct, "cache-control": cacheControl });
      createReadStream(candidate).pipe(res);
      return;
    }

    if (p.startsWith("/assets/")) {
      if (assetMode === "local") {
        res.writeHead(404, { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" });
        res.end("Not Found");
        return;
      }
      // Cloud SPA fallback: missing /assets/* answers 200 text/html.
      serveShell();
      return;
    }

    serveShell();
  });

  server.on("upgrade", (_req, socket) => {
    socket.destroy();
  });

  return new Promise((resolveServer) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") throw new Error("expected TCP address");
      port = addr.port;
      resolveServer({
        url: `http://127.0.0.1:${port}`,
        port,
        setBuild(slot) {
          activeBuild = slot;
        },
        setAssetMode(mode) {
          assetMode = mode;
        },
        setHubMode(enabled) {
          hubMode = enabled;
        },
        setFailAssetPattern(pattern) {
          failAssetPattern = pattern;
        },
        setMissingAssetPattern(pattern) {
          missingAssetPattern = pattern;
        },
        resetHub() {
          hub = createHubState();
        },
        close: () => new Promise((done) => server.close(() => done())),
      });
    });
  });
}

function entryFileIn(distDir: string): string {
  const html = readFileSync(join(distDir, "index.html"), "utf8");
  const m = /src="\/assets\/(index-[^"]+\.js)"/.exec(html);
  if (!m) throw new Error(`no entry script in ${distDir}/index.html`);
  return m[1]!;
}

async function currentPageEntry(page: Page): Promise<string | null> {
  return page.evaluate(() => {
    for (const s of document.querySelectorAll<HTMLScriptElement>('script[type="module"][src]')) {
      const attr = s.getAttribute("src") ?? "";
      const m = /\/assets\/(index-[^/"]+\.js)$/.exec(attr);
      if (m) return m[1]!;
    }
    return null;
  });
}

async function waitForSwReady(page: Page): Promise<void> {
  await page.evaluate(async () => {
    if (!("serviceWorker" in navigator)) return;
    await Promise.race([navigator.serviceWorker.ready, new Promise((r) => setTimeout(r, 8000))]);
  });
}

/**
 * What came of asking for an update of the worker (`triggerSwUpdate`):
 * "took-over", the worker of what the server serves now controls the page,
 * with nothing newer pending (the one this update installed, or, nothing
 * newer to install, the one in charge already); "waiting", it is installed
 * (or activating) 8 s after the call, the one before still controlling the
 * page; "redundant", the one the update brought went redundant (its install
 * failed); "timed-out", none of these within the 8 s; "no-worker", the page
 * has none to update.
 */
type SwUpdate = "took-over" | "waiting" | "redundant" | "timed-out" | "no-worker";

async function triggerSwUpdate(page: Page): Promise<SwUpdate> {
  return page.evaluate(async (): Promise<SwUpdate> => {
    const deadline = Date.now() + 8000;
    const pause = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
    if (!("serviceWorker" in navigator)) return "no-worker";
    const reg = await navigator.serviceWorker.getRegistration();
    if (!reg) return "no-worker";
    const asked = await Promise.race([reg.update().then(() => true), pause(Math.max(0, deadline - Date.now())).then(() => false)]);
    if (!asked) return "timed-out";
    // The newest worker now: the one this update installs or, nothing newer,
    // the one in charge. Its taking over is what counts, not any
    // controllerchange: the worker the page loaded with may still claim it.
    const target = reg.installing ?? reg.waiting ?? reg.active;
    if (!target) return "no-worker";
    while (Date.now() < deadline) {
      if (target.state === "redundant") return "redundant";
      if (navigator.serviceWorker.controller === target && !reg.installing && !reg.waiting) return "took-over";
      await pause(25);
    }
    const controller = navigator.serviceWorker.controller;
    const installed = target.state === "installed" || target.state === "activating";
    return installed && controller !== null && controller !== target ? "waiting" : "timed-out";
  });
}

test.describe("stale lazy views after same-port A -> B deployment", () => {
  let workDir = "";
  let distA = "";
  let distB = "";
  let entryA = "";
  let entryB = "";
  let harness: HotSwapServer;

  test.beforeAll(async () => {
    test.setTimeout(180_000);
    workDir = mkdtempSync(join(tmpdir(), "droppen-stale-lazy-e2e-"));
    distA = join(workDir, "dist-A");
    distB = join(workDir, "dist-B");

    // Build A: unmodified production build.
    execFileSync(process.execPath, [viteBin, "build", "--outDir", distA], {
      cwd: webDir,
      stdio: "pipe",
    });

    // Build B: identical production build with a 1-line marker in root-layout.tsx
    // via Vite's programmatic build API (no tracked source files are mutated).
    const buildBScript = [
      `import { build } from ${JSON.stringify(viteEntry)};`,
      `const tagPlugin = {`,
      `  name: "e2e-build-b-tag",`,
      `  enforce: "pre",`,
      `  transform(code, id) {`,
      `    if (!id.split("?")[0].endsWith("/src/app/root-layout.tsx")) return null;`,
      `    return { code: code + '\\nconsole.debug("e2e-build-B");\\n', map: null };`,
      `  },`,
      `};`,
      `await build({`,
      `  root: ${JSON.stringify(webDir)},`,
      `  configFile: ${JSON.stringify(resolve(webDir, "vite.config.ts"))},`,
      `  logLevel: "error",`,
      `  plugins: [tagPlugin],`,
      `  build: { outDir: ${JSON.stringify(distB)}, emptyOutDir: true },`,
      `});`,
    ].join("\n");

    execFileSync(process.execPath, ["--input-type=module", "-e", buildBScript], {
      cwd: webDir,
      stdio: "pipe",
    });

    entryA = entryFileIn(distA);
    entryB = entryFileIn(distB);
    expect(entryA).not.toBe(entryB);

    const assetsA = readdirSync(join(distA, "assets"));
    const assetsB = new Set(readdirSync(join(distB, "assets")));
    const settingsA = assetsA.find((f) => /^settings-view-.*\.js$/.test(f));
    const terminalsA = assetsA.find((f) => /^terminals-view-.*\.js$/.test(f));
    expect(settingsA).toBeTruthy();
    expect(terminalsA).toBeTruthy();
    expect(assetsB.has(settingsA!)).toBe(false);
    expect(assetsB.has(terminalsA!)).toBe(false);

    harness = await startHotSwapServer(distA, distB);
  });

  test.afterAll(async () => {
    await harness?.close();
    if (workDir) rmSync(workDir, { recursive: true, force: true });
  });

  for (const mode of ["local", "cloud"] as const) {
    for (const swUpdate of [false, true] as const) {
      test(`clean page (${mode} mode, swUpdate=${swUpdate}) auto-navigates to Build B on /settings and /terminals`, async ({ page }) => {
        harness.setHubMode(false);
        harness.setAssetMode(mode);

        // 1) /settings
        harness.setBuild("A");
        await page.goto(`${harness.url}/sessions`);
        await waitForSwReady(page);
        expect(await currentPageEntry(page)).toBe(entryA);

        harness.setBuild("B");
        if (swUpdate) expect(await triggerSwUpdate(page)).toBe("took-over");

        await page.locator('nav a[href="/settings"]').click();
        await expect(page.getByRole("heading", { name: /偏好设置|Preferences/i })).toBeVisible({ timeout: 15_000 });
        expect(new URL(page.url()).pathname).toBe("/settings");
        expect(await currentPageEntry(page)).toBe(entryB);
        await expect(page.locator("[data-stale-chunk], [data-chunk-error], [data-pane-failed]")).toHaveCount(0);

        // 2) /terminals (reset back to Build A in a clean reload first)
        harness.setBuild("A");
        await page.goto(`${harness.url}/sessions`);
        await waitForSwReady(page);
        expect(await currentPageEntry(page)).toBe(entryA);

        harness.setBuild("B");
        if (swUpdate) expect(await triggerSwUpdate(page)).toBe("took-over");

        await page.locator('nav a[href="/terminals"]').click();
        await expect(page.locator(".xterm").or(page.getByText("terminal 1")).first()).toBeVisible({ timeout: 15_000 });
        expect(new URL(page.url()).pathname).toBe("/terminals");
        expect(await currentPageEntry(page)).toBe(entryB);
        await expect(page.locator("[data-stale-chunk], [data-chunk-error], [data-pane-failed]")).toHaveCount(0);
      });
    }

    test(`dirty page with split pane and composer draft (${mode} mode) shows update card, keeps draft, and reloads cleanly`, async ({ page }) => {
      harness.setHubMode(false);
      harness.setAssetMode(mode);
      harness.setBuild("A");
      await page.setViewportSize({ width: 1280, height: 800 });

      await page.goto(`${harness.url}/sessions`);
      await waitForSwReady(page);
      expect(await currentPageEntry(page)).toBe(entryA);

      // Open a split pane and start a new-session draft inside it.
      await page.keyboard.press("Control+d");
      await page.getByRole("button", { name: /^会话/ }).click();
      await page.getByRole("button", { name: /新建/ }).last().click();
      const draftBox = page.locator("[data-composer] textarea").last();
      await expect(draftBox).toBeVisible();
      await draftBox.fill("keep this unsaved draft");

      // Hot-swap server A -> B on the same port and click Settings in the nav rail.
      harness.setBuild("B");
      await page.locator('nav a[href="/settings"]').click();

      // Must NOT auto-reload: stays on Build A, shows update card without Retry, and preserves the draft.
      const card = page.locator("[data-stale-chunk]");
      await expect(card).toBeVisible({ timeout: 15_000 });
      expect(await currentPageEntry(page)).toBe(entryA);
      await expect(card.getByRole("button", { name: "重试" })).toHaveCount(0);
      await expect(draftBox).toHaveValue("keep this unsaved draft");

      // Clicking "刷新后打开" reloads to Build B and lands on Settings.
      await card.getByRole("button", { name: "刷新后打开" }).click();
      await expect(page.getByRole("heading", { name: /偏好设置|Preferences/i })).toBeVisible({ timeout: 15_000 });
      expect(new URL(page.url()).pathname).toBe("/settings");
      expect(await currentPageEntry(page)).toBe(entryB);
    });
  }

  test("offline / network failure shows Retry + Reload and recovers once network is back", async ({ page }) => {
    harness.setHubMode(false);
    harness.setAssetMode("local");
    harness.setBuild("A");
    harness.setFailAssetPattern(/^\/assets\/settings-view-.*\.js$/);

    try {
      await page.goto(`${harness.url}/sessions`);
      await waitForSwReady(page);
      expect(await currentPageEntry(page)).toBe(entryA);

      await page.locator('nav a[href="/settings"]').click();
      const card = page.locator("[data-chunk-error]");
      await expect(card).toBeVisible({ timeout: 15_000 });
      await expect(card.getByRole("button", { name: "重试" })).toBeVisible();
      await expect(card.getByRole("button", { name: "刷新" })).toBeVisible();
      expect(await currentPageEntry(page)).toBe(entryA);

      // Network recovers: Retry refreshes failed `<link rel="modulepreload">`
      // entries and mounts `/settings` in-place on Build A in both Chromium and WebKit.
      harness.setFailAssetPattern(null);
      await card.getByRole("button", { name: "重试" }).click();
      await expect(page.getByRole("heading", { name: /偏好设置|Preferences/i })).toBeVisible({ timeout: 15_000 });
      expect(await currentPageEntry(page)).toBe(entryA);
    } finally {
      harness.setFailAssetPattern(null);
    }
  });

  for (const mode of ["local", "cloud"] as const) {
    test(`broken Build B target view (${mode} mode) auto-navigates at most once and shows Retry + Reload`, async ({ page }) => {
      harness.setHubMode(false);
      harness.setAssetMode(mode);
      harness.setBuild("A");
      harness.setMissingAssetPattern(null);

      await page.addInitScript(() => {
        const key = "droppen.e2e.docLoads";
        const count = Number(sessionStorage.getItem(key) ?? "0") + 1;
        sessionStorage.setItem(key, String(count));
      });

      try {
        await page.goto(`${harness.url}/sessions`);
        await waitForSwReady(page);
        expect(await currentPageEntry(page)).toBe(entryA);
        expect(await page.evaluate(() => Number(sessionStorage.getItem("droppen.e2e.docLoads") ?? "0"))).toBe(1);

        // Hot-swap A -> B while Build B's own settings-view chunk also responds
        // with 404 (local) or 200 text/html (cloud).
        harness.setBuild("B");
        harness.setMissingAssetPattern(/^\/assets\/settings-view-.*\.js$/);

        await page.locator('nav a[href="/settings"]').click();

        // Must land on Build B after at most ONE automatic navigation (total doc loads === 2),
        // then classify the broken Build B asset as a retryable error (not "App updated").
        const card = page.locator("[data-chunk-error]");
        await expect(card).toBeVisible({ timeout: 15_000 });
        await expect(page.locator("[data-stale-chunk]")).toHaveCount(0);
        await expect(card.getByRole("button", { name: "重试" })).toBeVisible();
        await expect(card.getByRole("button", { name: "刷新" })).toBeVisible();
        expect(await currentPageEntry(page)).toBe(entryB);
        expect(new URL(page.url()).pathname).toBe("/settings");
        expect(await page.evaluate(() => Number(sessionStorage.getItem("droppen.e2e.docLoads") ?? "0"))).toBe(2);

        // Once the server restores Build B's chunk, Retry recovers in-place on Build B.
        harness.setMissingAssetPattern(null);
        await card.getByRole("button", { name: "重试" }).click();
        await expect(page.getByRole("heading", { name: /偏好设置|Preferences/i })).toBeVisible({ timeout: 15_000 });
        expect(await currentPageEntry(page)).toBe(entryB);
        expect(await page.evaluate(() => Number(sessionStorage.getItem("droppen.e2e.docLoads") ?? "0"))).toBe(2);
      } finally {
        harness.setMissingAssetPattern(null);
      }
    });
  }

  for (const dirty of [false, true] as const) {
    test(`current Build B with SW soft-update drift (dirty=${dirty}) classifies transient chunk drop as network without auto-navigating`, async ({ page, browserName }) => {
      await page.addInitScript(() => {
        const key = "droppen.e2e.driftLoads";
        sessionStorage.setItem(key, String(Number(sessionStorage.getItem(key) ?? "0") + 1));
      });
      await page.setViewportSize({ width: 1280, height: 800 });
      harness.setHubMode(false);
      harness.setAssetMode("local");
      harness.setFailAssetPattern(null);
      harness.setMissingAssetPattern(null);

      // Avoid unrelated WPE WebKit + SW /settings stall by targeting /terminals on WebKit.
      const target = browserName === "webkit" ? "terminals" : "settings";

      try {
        // Install and activate SW A, then deploy Build B and load Build B while SW A
        // is still controlling so SW soft-updates A -> B during this page's lifetime.
        harness.setBuild("A");
        await page.goto(`${harness.url}/sessions`);
        await waitForSwReady(page);
        await page.goto(`${harness.url}/sessions`);
        await waitForSwReady(page);

        harness.setBuild("B");
        const logged: string[] = [];
        page.on("console", (msg) => void logged.push(msg.text()));
        await page.goto(`${harness.url}/sessions`);
        // Desktop Chromium does not hand this page to the new worker within 8 s, on main too: so Build B is checked here itself.
        expect(["took-over", "waiting"]).toContain(await triggerSwUpdate(page));
        expect(await currentPageEntry(page)).toBe(entryB);
        expect(logged, "Build B's own code ran on the page").toContain("e2e-build-B");

        if (dirty) await page.keyboard.press("Control+d");

        const loadsBefore = await page.evaluate(() => Number(sessionStorage.getItem("droppen.e2e.driftLoads") ?? "0"));
        harness.setFailAssetPattern(new RegExp(`^/assets/${target}-view-.*\\.js$`));
        await page.locator(`nav a[href="/${target}"]`).click();

        const card = page.locator("[data-chunk-error]");
        await expect(card).toBeVisible({ timeout: 15_000 });
        await expect(page.locator("[data-stale-chunk]")).toHaveCount(0);
        await expect(card.getByRole("button", { name: "重试" })).toBeVisible();
        await expect(card.getByRole("button", { name: "刷新" })).toBeVisible();
        expect(await currentPageEntry(page)).toBe(entryB);

        const loadsAfter = await page.evaluate(() => Number(sessionStorage.getItem("droppen.e2e.driftLoads") ?? "0"));
        expect(loadsAfter - loadsBefore).toBe(0);
      } finally {
        harness.setFailAssetPattern(null);
      }
    });
  }

  test("stale route with #fragment reloads to Build B instead of stalling on a same-document hash scroll", async ({ page }) => {
    harness.setHubMode(false);
    harness.setAssetMode("cloud");
    harness.setBuild("A");

    await page.goto(`${harness.url}/sessions`);
    await waitForSwReady(page);
    expect(await currentPageEntry(page)).toBe(entryA);

    harness.setBuild("B");
    await page.evaluate(() => {
      // Navigate client-side to a stale route carrying a `#fragment` (as public
      // hash links like `/terms#contact` or `/pricing#waitlist` do).
      const link = document.createElement("a");
      link.href = "/settings#notifications";
      link.style.display = "none";
      document.body.appendChild(link);
      history.pushState(null, "", "/settings#notifications");
      window.dispatchEvent(new PopStateEvent("popstate"));
    });

    await expect(page.getByRole("heading", { name: /偏好设置|Preferences/i })).toBeVisible({ timeout: 15_000 });
    expect(new URL(page.url()).pathname).toBe("/settings");
    expect(new URL(page.url()).hash).toBe("#notifications");
    expect(await currentPageEntry(page)).toBe(entryB);
    await expect(page.locator("[data-stale-chunk], [data-chunk-error], [data-pane-failed]")).toHaveCount(0);
  });

  test("WebKit regression: pre-set legacy TanStack reload marker never deadlocks on a buttonless error panel", async ({ page }) => {
    harness.setHubMode(false);
    harness.setAssetMode("local");
    harness.setBuild("A");
    await page.setViewportSize({ width: 1280, height: 800 });

    await page.goto(`${harness.url}/sessions`);
    await waitForSwReady(page);
    expect(await currentPageEntry(page)).toBe(entryA);

    // Pre-populate TanStack Router's old WebKit constant reload marker AND open a split pane
    // so the stale view renders the card instead of auto-reloading.
    await page.evaluate(() => {
      sessionStorage.setItem("tanstack_router_reload:Importing a module script failed.", "1");
    });
    await page.keyboard.press("Control+d");

    harness.setBuild("B");
    await page.locator('nav a[href="/settings"]').click();

    await expect(page.locator("[data-pane-failed]")).toHaveCount(0);
    const card = page.locator("[data-stale-chunk]");
    await expect(card).toBeVisible({ timeout: 15_000 });
    const reloadBtn = card.getByRole("button", { name: "刷新后打开" });
    await expect(reloadBtn).toBeVisible();

    await reloadBtn.click();
    await expect(page.getByRole("heading", { name: /偏好设置|Preferences/i })).toBeVisible({ timeout: 15_000 });
    expect(await currentPageEntry(page)).toBe(entryB);
  });

  test("CloudApp Account Settings (/account) recovers cleanly after A -> B swap in cloud HTML mode", async ({ page }) => {
    harness.resetHub();
    harness.setHubMode(true);
    harness.setAssetMode("cloud");
    harness.setBuild("A");

    await page.goto(`${harness.url}/signin`);
    expect(await currentPageEntry(page)).toBe(entryA);

    // Wait for AuthScreen (or compatibility-mode prompt on WebKitGTK builds without native Ed25519).
    const compatOffer = page.locator('[data-testid="compat-offer"]');
    const usePassword = page.locator('[data-testid="use-password"]');
    const authEmail = page.locator('[data-testid="auth-email"]');
    await compatOffer.or(usePassword).or(authEmail).first().waitFor({ state: "visible", timeout: 15_000 });
    if (await compatOffer.isVisible()) {
      await page.locator('[data-testid="compat-understood"]').click();
      await page.locator('[data-testid="compat-trust"]').click();
      await usePassword.or(authEmail).first().waitFor({ state: "visible", timeout: 15_000 });
    }
    if (await usePassword.isVisible()) {
      await usePassword.click();
    }
    await authEmail.fill("demo@example.invalid");
    await page.locator('[data-testid="auth-password"]').fill("aaaaaaaa");
    await page.locator('[data-testid="password-submit"]').click();

    // Complete first-device genesis setup to enter ShellView (/devices).
    const startBtn = page.getByRole("button", { name: /开始使用 Droppen|start using Droppen/i });
    await expect(startBtn).toBeVisible({ timeout: 15_000 });
    await startBtn.click();

    const accountBtn = page.locator('[data-testid="my-devices-account"]');
    await expect(accountBtn).toBeVisible({ timeout: 15_000 });
    await waitForSwReady(page);
    expect(await currentPageEntry(page)).toBe(entryA);

    // Hot-swap A -> B (cloud 200 text/html SPA fallback) and open Account Settings.
    harness.setBuild("B");
    await accountBtn.click();

    await expect(page.locator('[data-testid="account-title"]')).toBeVisible({ timeout: 15_000 });
    expect(new URL(page.url()).pathname).toBe("/account");
    expect(await currentPageEntry(page)).toBe(entryB);
    await expect(page.locator("[data-stale-chunk], [data-chunk-error]")).toHaveCount(0);
  });
});
