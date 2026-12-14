// Real-component guard verifying CloudApp wraps its lazy phase screens in a
// local ScreenErrorBoundary so a non-chunk render error inside a screen does
// not escape to an outer AppErrorBoundary.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
for (const name of ["addEventListener", "removeEventListener", "dispatchEvent"] as const) {
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value: window[name].bind(window) });
}
const meta = document.createElement("meta");
meta.name = "rh-hub";
meta.content = "wss://hub.test";
document.head.appendChild(meta);

Object.defineProperty(globalThis, "indexedDB", {
  configurable: true,
  writable: true,
  value: {
    open() {
      throw new Error("test uses MemoryKeyStore");
    },
  },
});

globalThis.fetch = (async () => {
  throw new TypeError("offline");
}) as typeof fetch;

after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");
const { clearSession, saveSession } = await import("../src/lib/hub/api.js");
const { MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { forgetCompatConsent } = await import("../src/lib/e2e/compat.js");
const { removeNative } = await import("./no-native-curves.js");

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
const restores: (() => void)[] = [];
const origConsoleError = console.error;

afterEach(async () => {
  console.error = origConsoleError;
  await act(async () => root?.unmount());
  root = null;
  for (const restore of restores.splice(0).reverse()) restore();
  forgetCompatConsent();
  clearSession();
  localStorage.clear();
  await i18n.changeLanguage("en");
});

async function waitFor(what: string, ok: () => boolean, ms = 5_000): Promise<void> {
  const end = Date.now() + ms;
  while (!ok()) {
    if (Date.now() > end) assert.fail(`timed out waiting for ${what}: ${container.innerHTML.slice(0, 800)}`);
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
  }
}

test("CloudApp contains a non-chunk render error inside a phase screen with ScreenErrorBoundary", async () => {
  console.error = () => undefined;
  restores.push(removeNative(["Ed25519", "HKDF"]));
  saveSession({ account: "a-test", token: "t-1", expiresMs: Date.now() + 3_600_000, device: "d-1" });
  window.history.replaceState(null, "", "/sessions");

  // Throw during UnsupportedBrowserScreen render when it reads `navigator.userAgent`.
  let failUserAgent = true;
  const origUaDesc = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(navigator), "userAgent")
    ?? Object.getOwnPropertyDescriptor(navigator, "userAgent");
  Object.defineProperty(navigator, "userAgent", {
    configurable: true,
    get() {
      if (failUserAgent) throw new Error("simulated render crash in UnsupportedBrowserScreen");
      return "Mozilla/5.0 Test";
    },
  });
  restores.push(() => {
    if (origUaDesc) Object.defineProperty(navigator, "userAgent", origUaDesc);
  });

  let outerCaught = false;
  class OuterBoundary extends React.Component<{ children: React.ReactNode }, { crashed: boolean }> {
    override state = { crashed: false };
    static getDerivedStateFromError() {
      outerCaught = true;
      return { crashed: true };
    }
    override render() {
      return this.state.crashed ? <div data-testid="outer-app-crash">outer crashed</div> : this.props.children;
    }
  }

  const store = new MemoryKeyStore();
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <OuterBoundary>
        <QueryClientProvider client={new QueryClient()}>
          <I18nextProvider i18n={i18n}>
            <CloudApp store={store} keyReadRetryMs={[0, 0, 0]}>
              <div data-testid="the-app" />
            </CloudApp>
          </I18nextProvider>
        </QueryClientProvider>
      </OuterBoundary>,
    );
  });

  await waitFor("local render-error card inside CloudApp", () => container.querySelector("[data-render-error]") !== null);

  assert.equal(outerCaught, false, "CloudApp's ScreenErrorBoundary must prevent the render error from crashing AppErrorBoundary");
  assert.equal(container.querySelector('[data-testid="outer-app-crash"]'), null);
  assert.equal(
    container.textContent?.includes("Check your connection"),
    false,
    "ScreenErrorBoundary must display render-error copy, not network copy",
  );

  // Recover via the local Retry button once the throwing condition is cleared.
  failUserAgent = false;
  const retryBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "retry");
  assert.ok(retryBtn, "local render-error card must offer retry");
  await act(async () => {
    retryBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });

  await waitFor("UnsupportedBrowserScreen after retry", () => container.querySelector('[data-testid="unsupported-why"]') !== null);
});
