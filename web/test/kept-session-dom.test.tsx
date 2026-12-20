// The browser's kept session (`rh.hub.session`) is shared by all its tabs: a
// page lets go of it only when it is the sign-in's the page was in
// (`ownsKeptSession`, `features/cloud/sign-out.ts`). A late removal wipe
// (`wipeRemoved`, `features/cloud/cloud-app.tsx`), a sign-out, leaving a
// deleted account, a refusal, and "sign in again" on the screens that follow
// leave a session saved since — the account's signed in again, or another
// account's — as it is; a late removal wipe under the account's sign-in again
// goes to the sign-in page, as a page whose sign-in another page ended does.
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
const { loadDeviceKeys, MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { loadSession, saveSession } = await import("../src/lib/hub/api.js");
const { deviceKey } = await import("../src/lib/hub/account-storage.js");
const { CloudAccount, LIFE } = await import("../src/lib/hub/account.js");
const { startLife } = await import("../src/lib/hub/account/life.js");
const { MemorySeenStore } = await import("../src/lib/hub/seen-store.js");
const { setHubShell } = await import("../src/features/machines/shells.js");
const { leaveDeletedAccount, ownsKeptSession, signOut } = await import("../src/features/cloud/sign-out.js");
const { CloudApp, RemovedScreen, wipeRemoved } = await import("../src/features/cloud/cloud-app.js");
const { createV2Genesis, FakeKeysHub, HUB_ORIGIN } = await import("./fake-keys-hub.js");
const { keyStoreBrowsers } = await import("./fake-indexeddb.js");

const OTHER = { account: "a-other", token: "tok-other", expiresMs: Date.now() + 3_600_000, device: "d-other" };
const quiet = { dropPush: async () => undefined, finish: () => undefined };

/** A browser whose first page signed in with the password (`a`, with the chain and user key epoch 0), its session kept; `b`, another page of that sign-in. */
async function signedIn() {
  localStorage.clear();
  replaced.length = 0;
  setHubShell(null);
  const browser = keyStoreBrowsers[0].make();
  const hub = new FakeKeysHub();
  const opts = { origin: HUB_ORIGIN, seen: new MemorySeenStore(), keyReadRetryMs: [0], crossTab: null, lifeHints: null };
  const signIn = async () => {
    const api = hub.api();
    const page = await CloudAccount.open(api, await api.login("someone@example.test", "a password"), browser.page(), opts);
    saveSession(page.session);
    return page;
  };
  const a = await signIn();
  await createV2Genesis(a, false);
  const b = await CloudAccount.open(hub.api(), { ...a.session }, browser.page(), opts);
  return { browser, a, b, signIn };
}

test("which kept session is the page's to clear", async () => {
  localStorage.clear();
  saveSession({ account: "a-1", token: "mine", expiresMs: 1, device: "d-1" });
  const none = new MemoryKeyStore();
  const signedIn = new MemoryKeyStore();
  await signedIn.put(LIFE, { v: 1, id: "a-later-sign-in", account: "a-1" });
  const unanswering = { get: () => Promise.reject(new Error("the store does not answer")) } as never;
  assert.equal(await ownsKeptSession(signedIn, "again", "mine"), true, "the one it held: its own, whatever the browser is in");
  assert.equal(await ownsKeptSession(none, "again", "not mine"), true, "the browser in no sign-in: it belongs to none");
  assert.equal(await ownsKeptSession(signedIn, "ended", "not mine"), false, "the browser in a sign-in: maybe that one's");
  assert.equal(await ownsKeptSession(signedIn, null, ""), false, "a page that held no session of its own tells by the browser");
  assert.equal(await ownsKeptSession(unanswering, "ended", "not mine"), true, "the store not answering: its sign-in ended");
  assert.equal(await ownsKeptSession(unanswering, "none", "not mine"), false);
  assert.equal(await ownsKeptSession(unanswering, null, ""), false);
  assert.equal(await ownsKeptSession(unanswering, undefined, undefined), true, "nothing to tell by: as ever");
});

test("a late removal wipe, the account signed in again since: the new sign-in's session stays, and the page goes to the sign-in page", async () => {
  const { a, b, signIn } = await signedIn();
  await signOut(a, undefined, quiet);
  const c = await signIn();
  replaced.length = 0;
  // It hands back nothing (the page is leaving): it is done once the page goes.
  void wipeRemoved(b, null, b.store);
  for (const end = Date.now() + 5_000; !replaced.length && Date.now() < end; ) await new Promise((resolve) => setTimeout(resolve, 5));
  assert.equal(loadSession()?.token, c.session.token, "the new sign-in's session stays");
  assert.deepEqual(replaced, ["/signin"], "the page goes to the sign-in page");
  assert.deepEqual(await c.vault.epochs(), [0], "and its keys open");
});

test("a late removal wipe, another account signed in since: that account's session stays", async () => {
  const { browser, a, b } = await signedIn();
  await signOut(a, undefined, quiet);
  await startLife(browser.page(), OTHER.account, localStorage);
  saveSession(OTHER);
  replaced.length = 0;
  await wipeRemoved(b, null, b.store);
  assert.equal(loadSession()?.token, OTHER.token);
  assert.deepEqual(replaced, [], "the page says it was removed");
});

test("a removal wipe in the browser's own sign-in: its session goes", async () => {
  const { browser, b } = await signedIn();
  assert.ok(loadSession());
  await wipeRemoved(b, null, b.store);
  assert.equal(loadSession(), null);
  assert.equal(browser.disk.has(LIFE), false);
  assert.deepEqual(replaced, []);
});

test("a sign-out on a page of an earlier sign-in, the account signed in again since: the new sign-in's session stays", async () => {
  const { a, b, signIn } = await signedIn();
  await signOut(a, undefined, quiet);
  const c = await signIn();
  await signOut(b, undefined, quiet);
  assert.equal(loadSession()?.token, c.session.token);
});

test("leaving a deleted account on a page of an earlier sign-in, another account signed in since: that account's session stays", async () => {
  const { browser, a, b } = await signedIn();
  await signOut(a, undefined, quiet);
  await startLife(browser.page(), OTHER.account, localStorage);
  saveSession(OTHER);
  await leaveDeletedAccount(b, null);
  assert.equal(loadSession()?.token, OTHER.token);
});

test("'sign in again' on the removed screen leaves a session kept since", async () => {
  localStorage.clear();
  replaced.length = 0;
  saveSession(OTHER);
  const root = createRoot(container);
  await act(async () => {
    root.render(
      <I18nextProvider i18n={i18n}>
        <RemovedScreen />
      </I18nextProvider>,
    );
  });
  const button = container.querySelector<HTMLButtonElement>('button[data-variant="primary"]');
  assert.ok(button, "the screen's sign-in button");
  await act(async () => void button.click());
  assert.deepEqual(replaced, ["/signin"]);
  assert.equal(loadSession()?.token, OTHER.token);
  await act(async () => root.unmount());
});

test("a refusal, the account signed in again on another page meanwhile: the new sign-in's session stays", async () => {
  localStorage.clear();
  replaced.length = 0;
  const store = new MemoryKeyStore();
  await loadDeviceKeys(store);
  saveSession({ account: "a-refused", token: "tok-1", expiresMs: Date.now() - 10_000, device: "d-1" });
  localStorage.setItem(deviceKey("a-refused"), "d-1");
  const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/v1/session/challenge")) return json(200, { nonce: "77".repeat(32) });
    if (url.endsWith("/v1/session")) {
      // Another tab signs the browser in to the account again, its session kept; the hub will not have this device.
      await store.put(LIFE, { v: 1, id: "a-later-sign-in", account: "a-refused" });
      saveSession({ account: "a-refused", token: "tok-2", expiresMs: Date.now() + 3_600_000, device: "d-2" });
      return json(401, { error: "unauthorized", message: "sign in first" });
    }
    return json(404, { error: "not_found" });
  }) as typeof fetch;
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
  assert.equal(loadSession()?.token, "tok-2", "the new sign-in's session stays");
  assert.deepEqual(await store.get(LIFE), { v: 1, id: "a-later-sign-in", account: "a-refused" }, "and its sign-in");
  await act(async () => root.unmount());
});

test("a kept session refused as it opens, another account signed in on another page meanwhile: that account's session stays", async () => {
  localStorage.clear();
  replaced.length = 0;
  const inner = new MemoryKeyStore();
  await loadDeviceKeys(inner);
  saveSession({ account: "a-left", token: "tok-left", expiresMs: Date.now() + 3_600_000, device: "d-1" });
  localStorage.setItem(deviceKey("a-left"), "d-1");
  // As the page reads which sign-in the browser is in, another tab has signed it in to another account, its session kept.
  const store = new Proxy(inner, {
    get: (target, key) => {
      if (key === "get")
        return async (name: string) => {
          if (name !== LIFE) return target.get(name);
          saveSession(OTHER);
          return { v: 1, id: "a-other-sign-in", account: OTHER.account };
        };
      const value = Reflect.get(target, key);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });
  globalThis.fetch = (async () => new Response(JSON.stringify({ error: "not_found" }), { status: 404, headers: { "content-type": "application/json" } })) as typeof fetch;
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
  while (!container.querySelector('[data-testid="auth-email"]')) {
    if (Date.now() > end) assert.fail(`expected the sign-in form, got: ${container.innerHTML.slice(0, 600)}`);
    await act(async () => new Promise((resolve) => setTimeout(resolve, 10)));
  }
  assert.equal(loadSession()?.token, OTHER.token, "the other account's session stays");
  await act(async () => root.unmount());
});
