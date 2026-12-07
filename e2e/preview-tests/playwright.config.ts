import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig, devices } from "@playwright/test";

const here = dirname(fileURLToPath(import.meta.url));
const webDir = resolve(here, "../../web");
const port = Number(process.env.DROPPEN_PREVIEW_PORT ?? 5181);
const baseURL = `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: ".",
  testMatch: "*.spec.ts",
  timeout: 45_000,
  expect: { timeout: 10_000 },
  fullyParallel: false,
  workers: 1,
  retries: 0,
  reporter: [["list"]],
  use: {
    baseURL,
    trace: "retain-on-failure",
    video: "off",
    screenshot: "only-on-failure",
  },
  projects: [
    {
      name: "mobile-webkit",
      use: {
        ...devices["iPhone 13"],
        browserName: "webkit",
        viewport: { width: 390, height: 844 },
        deviceScaleFactor: 3,
        isMobile: true,
        hasTouch: true,
        locale: "zh-CN",
      },
    },
    {
      name: "desktop-chromium",
      use: {
        ...devices["Desktop Chrome"],
        browserName: "chromium",
        viewport: { width: 1440, height: 1000 },
        deviceScaleFactor: 1,
        hasTouch: false,
        locale: "zh-CN",
      },
    },
  ],
  webServer: {
    cwd: webDir,
    command: `exec node node_modules/vite/bin/vite.js --config preview/vite.preview.config.ts --host 127.0.0.1 --port ${port} --strictPort`,
    env: { ...process.env, DROPPEN_PREVIEW_PORT: String(port) },
    url: `${baseURL}/test/playwright/cached-acp-preview.html`,
    reuseExistingServer: !process.env.CI,
    timeout: 60_000,
    stdout: "ignore",
    stderr: "ignore",
  },
});
