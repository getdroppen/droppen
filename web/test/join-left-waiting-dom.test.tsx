// A phone a join code registered, its page left (or reloaded) before anybody
// confirmed it: the app opens it as any browser waiting to be added. The hub
// then stops taking join codes and turns it away: the app says so, with a
// way to sign in, instead of a pairing that stops however often it starts.
//
// The whole app over the tests' hub (`fake-join-codes.ts`).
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
// Where the page goes (it reloads into the sign-in page): kept, not followed.
const replaced: string[] = [];
(globalThis as { location?: unknown }).location = { replace: (url: string) => void replaced.push(url), pathname: "/sessions", search: "", hash: "", origin: "http://localhost", href: "http://localhost/sessions" };

const originalFetch = globalThis.fetch;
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
const { JoinHub, reaches, scan } = await import("./fake-join-codes.js");
const { browserStorage } = await import("./fake-keys-hub.js");
const { MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { loadSession, saveSession } = await import("../src/lib/hub/api.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");

const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
async function until(holds: () => boolean, what: string): Promise<void> {
  for (const end = Date.now() + 8_000; !holds(); ) {
    if (Date.now() > end) assert.fail(`waited for ${what}: ${container.textContent}`);
    await act(async () => new Promise((resolve) => setTimeout(resolve, 10)));
  }
}

test("a phone left waiting by a code, and codes switched off as it waits in the app: told so, and out by signing in", async () => {
  const hub = new JoinHub();
  const offer = hub.offer(await hub.computer(), { goneMs: 30_000 });
  await offer.start();
  const store = new MemoryKeyStore();
  const phone = hub.phone(scan(offer), store);
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  const device = hub.registrations.at(-1)!;
  phone.stop();

  // The same browser, on the app: the device the code registered, its session kept.
  for (const [key, value] of browserStorage(store).values) localStorage.setItem(key, value);
  const token = [...hub.sessions].find(([, who]) => who.kind === "device" && who.device === device)![0];
  saveSession({ account: hub.account, token, expiresMs: Date.now() + 3_600_000, device });
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => hub.fetch(String(input), init)) as typeof fetch;
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <QueryClientProvider client={new QueryClient()}>
        <I18nextProvider i18n={i18n}>
          <CloudApp store={store} keyReadRetryMs={[0]}>
            <div data-testid="the-app" />
          </CloudApp>
        </I18nextProvider>
      </QueryClientProvider>,
    ),
  );
  await until(() => (at("pairing-code") ?? at("pairing-text")) !== null, "the page of a device waiting to be added");

  hub.joins.mode = "off";
  await until(() => at("device-refused") !== null || at("pairing-failed") !== null, "the page to say it");
  assert.ok(at("device-refused"), container.textContent!);
  assert.match(container.textContent!, /this device was signed out/);
  assert.match(at("refused-why")!.textContent!, /Nothing is lost\. Sign in again here/);
  assert.equal(loadSession(), null, "the sign-in the hub ended is not taken up by the next page");
  await act(async () => container.querySelector<HTMLElement>('[data-variant="primary"]')!.click());
  assert.deepEqual(replaced, ["/signin"]);
  await act(async () => root.unmount());
  offer.close();
});
