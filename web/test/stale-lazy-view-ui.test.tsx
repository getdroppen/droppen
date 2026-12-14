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
const { lazyView, LazyChunk, LazyViewScopeProvider, ScreenErrorBoundary } = await import("../src/components/lazy-boundary.js");
const { PaneFailed } = await import("../src/app/pane-tree-view.js");
const { hasUnsavedState, registerUnsavedState, resetUnsavedStateForTests, useUnsavedState } = await import("../src/lib/unsaved-state.js");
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
  (globalThis as { location?: Record<string, unknown> }).location = {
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

test("resolved lazyView does not unmount/remount or lose useState on parent re-render", async () => {
  await i18n.changeLanguage("en");
  let mounts = 0;
  let resolveImport!: (mod: { SampleView: React.ComponentType<{ label: string }> }) => void;
  const DeferredView = lazyView(
    () =>
      new Promise<{ SampleView: React.ComponentType<{ label: string }> }>((resolve) => {
        resolveImport = resolve;
      }),
    "SampleView",
  );

  function SampleView({ label }: { label: string }) {
    const [token] = React.useState(() => `state-${++mounts}`);
    return (
      <div data-testid="sample-view" data-token={token}>
        {label}:{token}
      </div>
    );
  }

  await render(<DeferredView label="first" />);
  assert.equal(mounts, 0);

  await act(async () => {
    resolveImport({ SampleView });
  });
  await settle();

  assert.equal(mounts, 1, "initial resolution mounts the view once");
  assert.equal(container.querySelector('[data-testid="sample-view"]')?.textContent, "first:state-1");

  // Parent re-renders with updated props after resolution: must NOT swap root element or remount.
  await act(async () => {
    root!.render(
      <I18nextProvider i18n={i18n}>
        <DeferredView label="second" />
      </I18nextProvider>,
    );
  });
  await settle();

  assert.equal(mounts, 1, "parent re-render after lazyView resolves must not remount the view");
  assert.equal(
    container.querySelector('[data-testid="sample-view"]')?.textContent,
    "second:state-1",
    "local useState value must survive parent re-renders after resolution",
  );
});

test("operation-scoped registerUnsavedState outlives component unmount past the 3s latch", async () => {
  let finishUpload!: () => void;
  const uploadPromise = new Promise<void>((resolve) => {
    finishUpload = resolve;
  });

  function FakeUploader() {
    useUnsavedState("upload", true);
    React.useEffect(() => {
      const release = registerUnsavedState("upload");
      void uploadPromise.finally(() => release());
    }, []);
    return <div>uploading</div>;
  }

  await render(<FakeUploader />);
  assert.equal(hasUnsavedState({ includeRecentUnmount: true }), true);

  // Unmount the component (e.g. user leaves /files) and advance past the 3s unmount latch.
  await act(async () => root?.unmount());
  root = null;
  assert.equal(
    hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
    true,
    "in-flight operation must remain registered after component unmount and past 3s latch",
  );

  // Once the background operation completes, the registration clears cleanly.
  finishUpload();
  await uploadPromise;
  await settle();
  assert.equal(
    hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
    false,
    "completed operation must release its unsaved-state registration",
  );
});

test("stale lazyView on a hash URL (/terms#contact) uses location.reload() instead of no-op assign", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");
  seedEntryScript("/assets/index-BUILD_A.js");

  (globalThis as { location?: Record<string, unknown> }).location = {
    protocol: "http:",
    origin: "http://localhost",
    href: "http://localhost/terms#contact",
    pathname: "/terms",
    search: "",
    hash: "#contact",
    reload: () => {
      reloadCalls += 1;
    },
    assign: (href: string) => {
      assignedHrefs.push(href);
    },
  };

  // Omit custom `navigate` so defaultNavigate runs against `globalThis.location`.
  const StaleTerms = lazyView(
    () => Promise.reject(new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/terms-OLD.js")),
    "TermsPage",
    { classifyError: async () => "stale" },
  );

  await render(<StaleTerms />);
  await settle();

  assert.equal(reloadCalls, 1, "same-URL hash navigation must call location.reload() so the browser fetches the new build");
  assert.deepEqual(assignedHrefs, [], "must not call location.assign(location.href) which is a no-op anchor scroll on hash URLs");

  // Second attempt on the same build + /terms#contact falls back to the update card (no loop).
  await act(async () => root?.unmount());
  root = null;
  await render(<StaleTerms />);
  await settle();

  assert.equal(reloadCalls, 1, "loop guard must stop a second reload on the same build + hash target");
  assert.ok(container.querySelector("[data-stale-chunk]"));
});

test("ScreenErrorBoundary isolates non-chunk render errors from lazyView without crashing the app", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");

  let outerCaught = false;
  class OuterBoundary extends React.Component<{ children: React.ReactNode }, { crashed: boolean }> {
    override state = { crashed: false };
    static getDerivedStateFromError() {
      outerCaught = true;
      return { crashed: true };
    }
    override render() {
      return this.state.crashed ? <div data-testid="outer-crash">outer crashed</div> : this.props.children;
    }
  }

  let shouldThrow = true;
  const BrokenCloudScreen = lazyView(
    async () => ({
      AccountScreen: () => {
        if (shouldThrow) throw new Error("render boom");
        return <div data-testid="account-ok">account ok</div>;
      },
    }),
    "AccountScreen",
  );

  await render(
    <OuterBoundary>
      <ScreenErrorBoundary resetKey="account">
        <BrokenCloudScreen />
      </ScreenErrorBoundary>
    </OuterBoundary>,
  );
  await settle();

  assert.equal(outerCaught, false, "non-chunk render error must be contained by ScreenErrorBoundary, not crash AppErrorBoundary");
  assert.ok(container.querySelector("[data-render-error]"), "local render-error card must render");
  assert.equal(
    container.textContent?.includes("Check your connection"),
    false,
    "render-error card must not tell the user to check their network connection",
  );
  assert.ok(container.textContent?.includes("This view ran into an error"));

  // Check render-error copy in all 4 locales (never network copy).
  for (const [lang, expectedTitle, forbiddenNetwork] of [
    ["en", "This view ran into an error", "Check your connection"],
    ["zh-CN", "视图渲染出错", "请检查网络连接"],
    ["zh-TW", "檢視畫面發生錯誤", "請檢查網路連線"],
    ["ja", "ビューの表示中にエラーが発生しました", "ネットワーク接続を確認"],
  ] as const) {
    await act(async () => {
      await i18n.changeLanguage(lang);
    });
    assert.ok(container.textContent?.includes(expectedTitle), `${lang} must render localized render-error title`);
    assert.equal(container.textContent?.includes(forbiddenNetwork), false, `${lang} must not show network hint on render error`);
  }

  await act(async () => {
    await i18n.changeLanguage("en");
  });
  shouldThrow = false;
  await clickButton("retry");
  await settle();
  assert.equal(container.querySelector('[data-testid="account-ok"]')?.textContent, "account ok");
});

test("LazyChunk isolates non-chunk render errors locally instead of crashing the outer view", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");

  let outerCaught = false;
  class OuterBoundary extends React.Component<{ children: React.ReactNode }, { crashed: boolean }> {
    override state = { crashed: false };
    static getDerivedStateFromError() {
      outerCaught = true;
      return { crashed: true };
    }
    override render() {
      return this.state.crashed ? <div data-testid="outer-crash">outer crashed</div> : this.props.children;
    }
  }

  let shouldThrow = true;
  const loadTerminal = async () => ({
    default: function FakeXterm() {
      if (shouldThrow) throw new Error("xterm canvas render boom");
      return <div data-testid="xterm-ok">terminal ready</div>;
    },
  });

  await render(
    <OuterBoundary>
      <LazyChunk load={loadTerminal} errorLabel="the terminal could not be loaded" props={{}} />
    </OuterBoundary>,
  );
  await settle();

  assert.equal(outerCaught, false, "LazyChunk must catch non-chunk render errors locally");
  assert.ok(container.querySelector("[data-render-error]"), "LazyChunk must show local render-error card");
  assert.ok(container.textContent?.includes("the terminal could not be loaded"));
  assert.equal(
    container.textContent?.includes("Check your connection"),
    false,
    "LazyChunk render error must not show network wording",
  );

  shouldThrow = false;
  await clickButton("retry");
  await settle();
  assert.equal(container.querySelector('[data-testid="xterm-ok"]')?.textContent, "terminal ready");
});

test("modulepreload cache:reload refresh runs only on explicit Retry, never automatically after failed preload", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");

  const reloadCallsMade: string[] = [];
  const origFetch = globalThis.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (init?.cache === "reload") reloadCallsMade.push(String(input));
    return new Response("export const x = 1;", { status: 200 });
  }) as typeof fetch;

  const addedLinks: HTMLLinkElement[] = [];
  let fail = true;
  const View = lazyView(
    async () => {
      if (addedLinks.length === 0) {
        const link = document.createElement("link");
        link.rel = "modulepreload";
        link.href = "http://localhost/assets/dep-ABC.js";
        document.head.appendChild(link);
        addedLinks.push(link);
      }
      if (fail) throw new TypeError("Importing a module script failed.");
      return {
        SampleView: () => <div data-testid="recovered-view">ok</div>,
      };
    },
    "SampleView",
    { classifyError: async () => "network" },
  );

  try {
    // 1. Hover preload fails and inserts a `<link rel="modulepreload">`
    await View.preload();
    assert.deepEqual(reloadCallsMade, [], "hover preload failure must not issue cache:reload fetches");

    // 2. Subsequent automatic render fails — still must NOT auto-refresh modulepreloads
    await render(<View />);
    await settle();
    assert.ok(container.querySelector("[data-chunk-error]"));
    assert.deepEqual(reloadCallsMade, [], "automatic render after failed preload must not issue cache:reload fetches");

    // 3. Explicit user Retry refreshes the failed modulepreload and recovers
    fail = false;
    await clickButton("retry");
    await settle();
    assert.deepEqual(reloadCallsMade, ["http://localhost/assets/dep-ABC.js"], "explicit Retry must refresh failed modulepreloads");
    assert.equal(container.querySelector('[data-testid="recovered-view"]')?.textContent, "ok");
  } finally {
    globalThis.fetch = origFetch;
    for (const l of addedLinks) l.remove();
  }
});

test("modulepreload Retry refresh caps a hung fetch at ~1.5s and still recovers", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");

  let reloadFetchCount = 0;
  const origFetch = globalThis.fetch;
  globalThis.fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    if (init?.cache === "reload") {
      reloadFetchCount += 1;
      // Never resolves: simulates a hung connection on modulepreload refresh.
      return new Promise<Response>(() => undefined);
    }
    return new Response("ok", { status: 200 });
  }) as typeof fetch;

  const addedLinks: HTMLLinkElement[] = [];
  let fail = true;
  const View = lazyView(
    async () => {
      if (addedLinks.length === 0) {
        const link = document.createElement("link");
        link.rel = "modulepreload";
        link.href = "http://localhost/assets/stuck-dep-XYZ.js";
        document.head.appendChild(link);
        addedLinks.push(link);
      }
      if (fail) throw new TypeError("Importing a module script failed.");
      return {
        SampleView: () => <div data-testid="capped-recovered">ok</div>,
      };
    },
    "SampleView",
    { classifyError: async () => "network" },
  );

  try {
    await render(<View />);
    await settle();
    assert.ok(container.querySelector("[data-chunk-error]"));

    fail = false;
    const t0 = Date.now();
    await clickButton("retry");

    // Wait up to 4s for the 1.5s cap to let Retry proceed and mount the view.
    const deadline = Date.now() + 4000;
    while (!container.querySelector('[data-testid="capped-recovered"]')) {
      if (Date.now() > deadline) assert.fail("Retry did not recover within 4s (1.5s modulepreload cap broken)");
      await act(async () => {
        await new Promise((r) => setTimeout(r, 40));
      });
    }
    const elapsed = Date.now() - t0;
    assert.equal(reloadFetchCount, 1, "Retry must attempt cache:reload refresh");
    assert.ok(elapsed >= 1350 && elapsed < 3500, `expected ~1.5s modulepreload refresh cap, observed ${elapsed}ms`);
  } finally {
    globalThis.fetch = origFetch;
    for (const l of addedLinks) l.remove();
  }
});

test("LazyChunk routes chunk load errors to ChunkLoadFailureView rather than swallowing them into the render-error card", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");
  seedEntryScript("/assets/index-BUILD_A.js");

  const origFetch = globalThis.fetch;
  try {
    // 1. Stale chunk failure (404 asset + Build B shell) => StaleViewCard, NOT data-render-error.
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      if (String(input) === "/") {
        return new Response('<script type="module" src="/assets/index-BUILD_B.js"></script>', {
          status: 200,
          headers: { "content-type": "text/html; charset=utf-8" },
        });
      }
      return new Response("Not Found", { status: 404 });
    }) as typeof fetch;

    const loadStale = () =>
      Promise.reject(new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/vendor-xterm-OLD.js"));
    await render(<LazyChunk load={loadStale} errorLabel="the terminal could not be loaded" props={{}} />);
    await settle();

    assert.equal(container.querySelector("[data-render-error]"), null, "chunk load failure must not be swallowed into render-error card");
    assert.ok(container.querySelector("[data-stale-chunk]"), "stale chunk failure in LazyChunk must show StaleViewCard");
    assert.deepEqual(buttons().map((b) => b.textContent?.trim()), ["Reload to open"]);

    // 2. Network chunk failure (503) => network ChunkErrorCard (NOT data-render-error).
    await act(async () => root?.unmount());
    root = null;
    globalThis.fetch = (async () => new Response("Service Unavailable", { status: 503 })) as typeof fetch;

    const loadNetFail = () =>
      Promise.reject(new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/vendor-xterm-A.js"));
    await render(<LazyChunk load={loadNetFail} errorLabel="the terminal could not be loaded" props={{}} />);
    await settle();

    assert.equal(container.querySelector("[data-render-error]"), null, "network chunk failure must not render data-render-error");
    assert.ok(container.querySelector("[data-chunk-error]"), "network chunk failure must render ChunkErrorCard");
    assert.ok(container.textContent?.includes("Check your connection"), "network chunk failure must show network wording");
  } finally {
    globalThis.fetch = origFetch;
  }
});

test("voice recording and transcribing block auto-navigation and show the update card on stale lazyView", async () => {
  console.error = () => undefined;
  await i18n.changeLanguage("en");
  seedEntryScript("/assets/index-BUILD_A.js");

  for (const mode of ["voice-recording", "voice-transcribing"] as const) {
    resetUnsavedStateForTests();
    assignedHrefs = [];
    const release = registerUnsavedState(mode);
    try {
      const StaleView = lazyView(
        () => Promise.reject(new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/settings-OLD.js")),
        "SettingsView",
        {
          navigate: (href) => assignedHrefs.push(href),
          classifyError: async () => "stale",
        },
      );

      await render(<StaleView />);
      await settle();

      assert.deepEqual(assignedHrefs, [], `${mode} must block automatic navigation`);
      assert.ok(container.querySelector("[data-stale-chunk]"), `${mode} must show the update card`);
      assert.deepEqual(
        buttons().map((b) => b.textContent?.trim()),
        ["Reload to open"],
        `${mode} update card must not offer Retry`,
      );
    } finally {
      release();
    }
    await act(async () => root?.unmount());
    root = null;
  }

  // Also verify DOM marker fallback (`data-voice-recording` / `data-voice-transcribing`) from VoiceModal.
  for (const attr of ["data-voice-recording", "data-voice-transcribing"] as const) {
    resetUnsavedStateForTests();
    assignedHrefs = [];
    const marker = document.createElement("div");
    marker.setAttribute(attr, "true");
    document.body.appendChild(marker);
    try {
      const StaleView = lazyView(
        () => Promise.reject(new TypeError("Failed to fetch dynamically imported module: http://localhost/assets/settings-OLD.js")),
        "SettingsView",
        {
          navigate: (href) => assignedHrefs.push(href),
          classifyError: async () => "stale",
        },
      );

      await render(<StaleView />);
      await settle();

      assert.deepEqual(assignedHrefs, [], `[${attr}="true"] must block automatic navigation`);
      assert.ok(container.querySelector("[data-stale-chunk]"), `[${attr}="true"] must show the update card`);
    } finally {
      marker.remove();
    }
    await act(async () => root?.unmount());
    root = null;
  }
});
