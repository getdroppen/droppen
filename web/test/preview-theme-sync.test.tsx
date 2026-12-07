// Verifies that switching theme inside the standalone preview drawer keeps the
// app's own theme toggle label synchronized with the active theme.
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document } = installJsdom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://localhost");
// JSDOM does not provide ResizeObserver; panes/transcript views read it on mount.
if (typeof (globalThis as Record<string, unknown>).ResizeObserver === "undefined") {
  class StubResizeObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  Object.defineProperty(globalThis, "ResizeObserver", { configurable: true, writable: true, value: StubResizeObserver });
  Object.defineProperty(window, "ResizeObserver", { configurable: true, writable: true, value: StubResizeObserver });
}

const { installPreviewStorage } = await import("../preview/storage-isolation.js");
const storage = installPreviewStorage(globalThis);
Object.defineProperty(window, "localStorage", { configurable: true, writable: true, value: storage.local });
Object.defineProperty(window, "sessionStorage", { configurable: true, writable: true, value: storage.session });

const rootEl = document.createElement("div");
rootEl.id = "root";
document.body.appendChild(rootEl);

after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createMemoryHistory } = await import("@tanstack/react-router");
const { router } = await import("../src/app/router.js");
const { parsePreviewUrl, resolveInitialRoute } = await import("../preview/url-state.js");
const { bootPreview } = await import("../preview/bootstrap.js");

let teardown: (() => void) | null = null;

afterEach(async () => {
  if (teardown) {
    const fn = teardown;
    teardown = null;
    await act(async () => fn());
  }
  rootEl.innerHTML = "";
  storage.reset();
  document.documentElement.classList.remove("dark");
});

async function waitFor<T>(fn: () => T | null | undefined, ms = 10_000): Promise<T> {
  const deadline = Date.now() + ms;
  while (true) {
    const val = fn();
    if (val !== null && val !== undefined) return val;
    if (Date.now() > deadline) throw new Error("timed out waiting for preview DOM state");
    await act(async () => {
      await new Promise((r) => setTimeout(r, 15));
    });
  }
}

function findThemeButton(): HTMLButtonElement | null {
  return document.querySelector<HTMLButtonElement>('nav button[title^="theme:"]');
}

function findDrawerThemeButton(label: "Light" | "Dark"): HTMLButtonElement | null {
  const buttons = document.querySelectorAll<HTMLButtonElement>('[aria-label="Preview theme"] button');
  for (const btn of buttons) {
    if (btn.textContent?.trim() === label) return btn;
  }
  return null;
}

async function mountPreview(href: string): Promise<void> {
  const config = parsePreviewUrl(href);
  if (config.theme) {
    storage.local.setItem("rh.theme", config.theme);
    document.documentElement.classList.toggle("dark", config.theme === "dark");
  }
  if (config.lang) {
    storage.local.setItem("rh.lang", config.lang);
  }
  const initialRoute = resolveInitialRoute(new URL(href), config);
  window.history.replaceState(null, "", initialRoute);
  router.update({ history: createMemoryHistory({ initialEntries: [initialRoute] }) });
  await act(async () => {
    teardown = await bootPreview(config, storage);
    await router.load();
  });
}

test("switching theme in preview drawer updates the app theme label from light to dark and back", async () => {
  await mountPreview("http://localhost/?scenario=sessions-default&route=/sessions&theme=light&lang=en&chrome=1");

  const initialBtn = await waitFor(findThemeButton);
  assert.equal(document.documentElement.classList.contains("dark"), false);
  assert.equal(storage.local.getItem("rh.theme"), "light");
  assert.equal(initialBtn.textContent?.trim(), "light");
  assert.equal(initialBtn.getAttribute("title"), "theme: light (click for dark)");

  // Open the preview drawer.
  const pill = await waitFor(() =>
    document.querySelector<HTMLButtonElement>('[aria-label="Open preview scenario switcher"]'),
  );
  await act(async () => {
    pill.click();
  });

  const darkDrawerBtn = await waitFor(() => findDrawerThemeButton("Dark"));
  await act(async () => {
    darkDrawerBtn.click();
  });

  // App's theme toggle must now show "dark" (not stale "light") while drawer stays open.
  const darkAppBtn = await waitFor(() => {
    const btn = findThemeButton();
    return btn?.textContent?.trim() === "dark" ? btn : null;
  });
  assert.equal(document.documentElement.classList.contains("dark"), true);
  assert.equal(storage.local.getItem("rh.theme"), "dark");
  assert.equal(darkAppBtn.getAttribute("title"), "theme: dark (click for auto)");
  assert.ok(document.querySelector('[data-preview-bar="open"]'), "preview drawer should remain open");
  assert.equal(document.documentElement.dataset.previewDiagnostics, undefined);

  // Switch back to Light from the preview drawer.
  const lightDrawerBtn = await waitFor(() => findDrawerThemeButton("Light"));
  await act(async () => {
    lightDrawerBtn.click();
  });

  const lightAppBtn = await waitFor(() => {
    const btn = findThemeButton();
    return btn?.textContent?.trim() === "light" ? btn : null;
  });
  assert.equal(document.documentElement.classList.contains("dark"), false);
  assert.equal(storage.local.getItem("rh.theme"), "light");
  assert.equal(lightAppBtn.getAttribute("title"), "theme: light (click for dark)");
});

test("switching theme in preview drawer updates the app theme label when starting in auto mode", async () => {
  await mountPreview("http://localhost/?scenario=sessions-default&route=/sessions&lang=en&chrome=1");

  const initialBtn = await waitFor(findThemeButton);
  assert.equal(initialBtn.textContent?.trim(), "auto");

  const pill = await waitFor(() =>
    document.querySelector<HTMLButtonElement>('[aria-label="Open preview scenario switcher"]'),
  );
  await act(async () => {
    pill.click();
  });

  const lightDrawerBtn = await waitFor(() => findDrawerThemeButton("Light"));
  await act(async () => {
    lightDrawerBtn.click();
  });

  const lightAppBtn = await waitFor(() => {
    const btn = findThemeButton();
    return btn?.textContent?.trim() === "light" ? btn : null;
  });
  assert.equal(storage.local.getItem("rh.theme"), "light");
  assert.equal(lightAppBtn.getAttribute("title"), "theme: light (click for dark)");

  const darkDrawerBtn = await waitFor(() => findDrawerThemeButton("Dark"));
  await act(async () => {
    darkDrawerBtn.click();
  });

  const darkAppBtn = await waitFor(() => {
    const btn = findThemeButton();
    return btn?.textContent?.trim() === "dark" ? btn : null;
  });
  assert.equal(document.documentElement.classList.contains("dark"), true);
  assert.equal(storage.local.getItem("rh.theme"), "dark");
  assert.equal(darkAppBtn.getAttribute("title"), "theme: dark (click for auto)");
});
