// UI behavior of unified `lazyView()`, `LazyViewScopeProvider`, and `PaneFailed`:
// clean top-level stale routes auto-navigate via `location.assign`, dirty or
// split-pane views show the update card without a doomed Retry button, reload
// loops are prevented, network errors remain retryable with a fresh loader,
// and PaneFailed always offers a Reload control.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

let reloadCalls = 0;
let assignedHrefs: string[] = [];
(globalThis as { location?: unknown }).location = {
  protocol: "http:",
  origin: "http://localhost",
  href: "http://localhost/settings",
  pathname: "/settings",
  search: "",
  hash: "",
  reload: () => {
    reloadCalls += 1;
  },
  assign: (href: string) => {
    assignedHrefs.push(href);
  },
};

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { applyLanguage, default: i18n } = await import("../src/i18n/index.js");
const { lazyView, LazyViewScopeProvider } = await import("../src/components/lazy-boundary.js");
const { PaneFailed } = await import("../src/app/pane-tree-view.js");
const { registerUnsavedState, resetUnsavedStateForTests } = await import("../src/lib/unsaved-state.js");
const { resetStaleChunkStateForTests, STALE_NAV_STORAGE_KEY } = await import("../src/lib/stale-chunk.js");

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
const container = document.body.appendChild(document.createElement("div"));

const origConsoleError = console.error;
afterEach(async () => {
  console.error = origConsoleError;
  await act(async () => root?.unmount());
  root = null;
  document.head.innerHTML = "";
  window.sessionStorage.clear();
  resetUnsavedStateForTests();
  resetStaleChunkStateForTests();
  reloadCalls = 0;
  assignedHrefs = [];
});

async function render(node: React.ReactNode): Promise<void> {
  root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>));
}

const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 25)));

function buttons(): HTMLButtonElement[] {
  return [...container.querySelectorAll("button")];
}

async function clickButton(label: string): Promise<void> {
  const btn = buttons().find((b) => b.textContent?.trim() === label);
  assert.ok(btn, `expected button "${label}", found: ${buttons().map((b) => b.textContent?.trim()).join(", ")}`);
  await act(async () => {
    btn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });
}

function seedEntryScript(src: string): void {
  const script = document.createElement("script");
  script.type = "module";
  script.src = src;
  document.head.appendChild(script);
}

test("clean top-level stale lazyView auto-navigates to target URL once, then falls back to update card on repeat", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");
  seedEntryScript("/assets/index-BUILD_A.js");

  const StaleSettings = lazyView(
    () => Promise.reject(new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/settings-view-OLD.js")),
    "SettingsView",
    {
      classifyError: async () => "stale",
      navigate: (href) => {
        assignedHrefs.push(href);
      },
    },
  );

  await render(<StaleSettings />);
  await settle();

  assert.deepEqual(assignedHrefs, ["http://localhost/settings"], "clean top-level stale view must auto-navigate once");
  assert.equal(buttons().length, 0, "no error card buttons should flash while auto-navigating");

  // Re-mounting on the same build + target must NOT loop; it must show the update card without Retry.
  await act(async () => root?.unmount());
  root = null;
  await render(<StaleSettings />);
  await settle();

  assert.deepEqual(assignedHrefs, ["http://localhost/settings"], "reload-loop guard must block a second auto-navigation");
  assert.ok(container.querySelector("[data-stale-chunk]"), "update card must render when loop guard triggers");
  assert.deepEqual(
    buttons().map((b) => b.textContent?.trim()),
    ["Reload to open"],
    "stale update card must offer Reload to open and never a doomed Retry button",
  );
  await clickButton("Reload to open");
  assert.equal(reloadCalls, 1);
});

test("dirty top-level stale lazyView never auto-navigates and shows the update card in all 4 locales", async () => {
  console.error = () => undefined;
  seedEntryScript("/assets/index-BUILD_A.js");
  const offDraft = registerUnsavedState("session-draft");

  try {
    const StaleView = lazyView(
      () => Promise.reject(new TypeError("Importing a module script failed.")),
      "SettingsView",
      {
        classifyError: async () => "stale",
        navigate: (href) => {
          assignedHrefs.push(href);
        },
      },
    );

    // Pre-setting TanStack's legacy reload marker must never deadlock or change behavior.
    window.sessionStorage.setItem("tanstack_router_reload:Importing a module script failed.", "1");

    for (const [lang, expectedTitle, expectedBtn] of [
      ["en", "App updated", "Reload to open"],
      ["zh-CN", "应用已更新", "刷新后打开"],
      ["zh-TW", "應用程式已更新", "重新整理後開啟"],
      ["ja", "アプリが更新されました", "再読み込みして開く"],
    ] as const) {
      await applyLanguage(lang);
      await act(async () => root?.unmount());
      root = null;
      await render(<StaleView />);
      await settle();

      assert.deepEqual(assignedHrefs, [], `dirty page must not auto-navigate (${lang})`);
      assert.match(container.textContent ?? "", new RegExp(expectedTitle));
      assert.deepEqual(
        buttons().map((b) => b.textContent?.trim()),
        [expectedBtn],
        `stale card in ${lang} must have only the reload action`,
      );
    }
    assert.equal(window.sessionStorage.getItem(STALE_NAV_STORAGE_KEY), null, "must not record auto-nav when dirty");
  } finally {
    offDraft();
  }
});

test("stale lazyView inside a split pane shows the update card without auto-navigating even when registry is empty", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");
  seedEntryScript("/assets/index-BUILD_A.js");

  const StalePaneView = lazyView(
    () => Promise.reject(new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/files-view-OLD.js")),
    "FilesBrowser",
    {
      classifyError: async () => "stale",
      navigate: (href) => {
        assignedHrefs.push(href);
      },
    },
  );

  await render(
    <LazyViewScopeProvider scope="pane">
      <StalePaneView />
    </LazyViewScopeProvider>,
  );
  await settle();

  assert.deepEqual(assignedHrefs, [], "split-pane stale view must never auto-navigate the whole tab");
  assert.ok(container.querySelector("[data-stale-chunk]"));
  assert.deepEqual(
    buttons().map((b) => b.textContent?.trim()),
    ["Reload to open"],
  );
});

test("network failure shows Retry + Reload, hover preload does not stick rejection, and Retry mounts on recovery", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");

  let shouldFail = true;
  let calls = 0;
  const FlakyView = lazyView(
    async () => {
      calls += 1;
      if (shouldFail) throw new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/settings-view-A.js");
      return {
        SettingsView: () => <div data-testid="recovered-view">settings ok</div>,
      };
    },
    "SettingsView",
    {
      classifyError: async () => "network",
      navigate: (href) => {
        assignedHrefs.push(href);
      },
    },
  );

  // Hover preload failure must never navigate or permanently poison the loader.
  await FlakyView.preload();
  assert.equal(calls, 1);
  assert.deepEqual(assignedHrefs, []);

  await render(<FlakyView />);
  await settle();

  assert.equal(calls, 2, "mounting after a failed preload retries fresh");
  assert.ok(container.querySelector("[data-chunk-error]"));
  assert.deepEqual(
    buttons().map((b) => b.textContent?.trim()),
    ["retry", "reload"],
  );

  shouldFail = false;
  await clickButton("retry");
  await settle();

  assert.equal(calls, 3);
  assert.equal(container.querySelector('[data-testid="recovered-view"]')?.textContent, "settings ok");
});

test("PaneFailed always renders a Reload button even when onReset and onClose are null (RoutedViewBoundary)", async () => {
  await i18n.changeLanguage("en");
  await render(<PaneFailed error={new Error("Importing a module script failed.")} onReset={null} onClose={null} />);
  assert.ok(container.querySelector("[data-pane-failed]"));
  assert.deepEqual(
    buttons().map((b) => b.textContent?.trim()),
    ["reload"],
    "RoutedViewBoundary error panel must always offer Reload",
  );
  await clickButton("reload");
  assert.equal(reloadCalls, 1);
});
