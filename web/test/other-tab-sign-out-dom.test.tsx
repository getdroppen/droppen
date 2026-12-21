// The page (`CloudApp`, `features/cloud/cloud-app.tsx`) when another tab of
// this browser ends the sign-in it is in: it hears it, its account stops, and
// it goes to the sign-in page — clearing nothing the browser shares (the kept
// session, the notes in `localStorage`): those are the other tab's, or a
// sign-in's made since. Against the fake hub, in a real DOM.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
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
// Where the page goes (it reloads into the sign-in page): kept, not followed.
const replaced: string[] = [];
(globalThis as { location?: unknown }).location = { replace: (url: string) => void replaced.push(url), pathname: "/sessions", search: "", hash: "", origin: "http://localhost", href: "http://localhost/sessions" };

const { FakeKeysHub, HUB_ORIGIN } = await import("./fake-keys-hub.js");
const hub = new FakeKeysHub();
const originalFetch = globalThis.fetch;
globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => hub.fetch(String(input), init)) as typeof fetch;

after(() => {
  globalThis.fetch = originalFetch;
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { saveSession } = await import("../src/lib/hub/api.js");
const { CloudAccount, endLife } = await import("../src/lib/hub/account.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");

test("another tab ends the sign-in: this page stops and goes to the sign-in page, and leaves the browser's storage as it is", async () => {
  const store = new MemoryKeyStore();
  // The browser signed in (on another tab): its device session kept.
  const api = hub.api();
  const first = await CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, { origin: HUB_ORIGIN, lifeHints: null, crossTab: null });
  first.stopSession();
  saveSession(first.session);
  const root = createRoot(container);
  await act(async () => {
    root.render(
      <QueryClientProvider client={new QueryClient()}>
        <I18nextProvider i18n={i18n}>
          <CloudApp store={store} keyReadRetryMs={[0]}>
            <div data-testid="the-app" />
          </CloudApp>
        </I18nextProvider>
      </QueryClientProvider>,
    );
  });
  // A new account: the page offers to set this device up (its genesis), its account open.
  const end = Date.now() + 5_000;
  while (!container.textContent?.includes("set up this device")) {
    if (Date.now() > end) assert.fail(`expected the genesis screen, got: ${container.innerHTML.slice(0, 600)}`);
    await act(async () => new Promise((resolve) => setTimeout(resolve, 10)));
  }
  const kept = { ...localStorage };
  // The other tab signs the browser out of it.
  assert.equal(await endLife(store, { account: first.account }, localStorage), "ended");
  const until = Date.now() + 2_000;
  while (!replaced.length && Date.now() < until) await act(async () => new Promise((resolve) => setTimeout(resolve, 10)));
  assert.deepEqual(replaced, ["/signin"], "the page goes to the sign-in page");
  assert.deepEqual({ ...localStorage }, kept, "having cleared nothing: the kept session and the notes stand as the other tab left them");
  await act(async () => root.unmount());
});
