// A device the hub refuses (`refused` in `features/cloud/cloud-app.tsx`), the
// chain not showing it removed, keeps its keys and asks to sign in again —
// and the sign-in it was in ends with the session it clears (`life/v1`,
// `lib/hub/account/life.ts`): no record is left that a session written back
// later could open, and the browser's other pages in it stop.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after } from "node:test";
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

const originalFetch = globalThis.fetch;
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
globalThis.fetch = (async (input: RequestInfo | URL) => {
  const url = String(input);
  if (url.endsWith("/v1/session/challenge")) return json(200, { nonce: "77".repeat(32) });
  // The hub will not have this device: no session for it.
  if (url.endsWith("/v1/session")) return json(401, { error: "unauthorized", message: "sign in first" });
  return json(404, { error: "not_found" });
}) as typeof fetch;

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
const { loadDeviceKeys, MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { loadSession, saveSession } = await import("../src/lib/hub/api.js");
const { deviceKey } = await import("../src/lib/hub/account-storage.js");
const { LIFE } = await import("../src/lib/hub/account.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");

test("a device the hub refuses, its keys kept, ends the sign-in it was in along with the session", async () => {
  const store = new MemoryKeyStore();
  await loadDeviceKeys(store);
  saveSession({ account: "a-refused", token: "tok-1", expiresMs: Date.now() - 10_000, device: "d-1" });
  localStorage.setItem(deviceKey("a-refused"), "d-1");
  window.history.replaceState(null, "", "/sessions");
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
  const end = Date.now() + 5_000;
  while (!container.querySelector('[data-testid="device-refused"]')) {
    if (Date.now() > end) assert.fail(`expected the refused screen, got: ${container.innerHTML.slice(0, 600)}`);
    await act(async () => new Promise((resolve) => setTimeout(resolve, 10)));
  }
  assert.equal(loadSession(), null, "the session is cleared");
  assert.equal(await store.get(LIFE), undefined, "and the sign-in ends with it");
  assert.notEqual(await store.get("device-keys/v2"), undefined, "the keys stay");
  await act(async () => root.unmount());
});
