// What a page letting go of its sign-in clears of what the browser's tabs
// share — the notifications, the account's host names, the offline copies
// and their key, the kept session — is left to the sign-in the browser is in
// by then (`sharedToClear`, `ownsKeptSession`: `features/cloud/sign-out.ts`):
// a later sign-in of the account keeps all of it, another account's keeps
// its notifications and its session, and a sign-in made while the page waits
// on the hub keeps the session it saved. A kept session that belongs to no
// sign-in goes, whoever renewed it; one an opening refuses for keys this
// browser no longer holds ends its sign-in with it. A late removal wipe that
// finds the account signed in again leaves for the sign-in page and shows
// nothing first. A wipe forgets what the browser sealed each device lately
// as any device of the account it was.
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
const { loadSession, saveSession } = await import("../src/lib/hub/api.js");
const { deviceSignKey, forgetDeviceIdIn, hostKeysSentKey } = await import("../src/lib/hub/account-storage.js");
const { AccountError } = await import("../src/lib/hub/account/errors.js");
const { CloudAccount, LIFE } = await import("../src/lib/hub/account.js");
const { startLife } = await import("../src/lib/hub/account/life.js");
const { isRememberedHostNamesSealed, readRememberedHostNames, rememberHostName, unsealRememberedHostNames } = await import("../src/lib/hub/host-names.js");
const { MIRROR_KEY_NAME } = await import("../src/lib/hub/mirror.js");
const { MemorySeenStore } = await import("../src/lib/hub/seen-store.js");
const { setHubShell } = await import("../src/features/machines/shells.js");
const { leaveDeletedAccount, SIGN_OUT_STILL_LISTED_KEY, signOut } = await import("../src/features/cloud/sign-out.js");
const { CloudApp, wipeRemoved } = await import("../src/features/cloud/cloud-app.js");
const { createV2Genesis, FakeKeysHub, HUB_ORIGIN } = await import("./fake-keys-hub.js");
const { keyStoreBrowsers } = await import("./fake-indexeddb.js");
const { MemoryStorage } = await import("./storage.js");

const OTHER = { account: "a-other", token: "tok-other", expiresMs: Date.now() + 3_600_000, device: "d-other" };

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
    // Its pages name devices again (`HubShell` as it starts).
    unsealRememberedHostNames(page.account);
    return page;
  };
  const a = await signIn();
  await createV2Genesis(a, false);
  const b = await CloudAccount.open(hub.api(), { ...a.session }, browser.page(), opts);
  return { browser, hub, opts, a, b, signIn };
}

/** A sign-out that counts the times it lets go of the browser's notifications. */
function quietly() {
  const pushDrops: number[] = [];
  return { pushDrops, opts: { dropPush: async () => void pushDrops.push(1), finish: () => undefined } };
}

test("a sign-out on a page of an earlier sign-in, the account signed in again since: the new sign-in's notifications, host names and offline copy key stay", async () => {
  const { browser, a, b, signIn } = await signedIn();
  await signOut(a, undefined, quietly().opts);
  const c = await signIn();
  await browser.page().put(MIRROR_KEY_NAME, "the new sign-in's copy key");
  rememberHostName(c.account, "m-1", "Studio");
  const { pushDrops, opts } = quietly();
  await signOut(b, undefined, opts);
  assert.deepEqual(pushDrops, [], "its notifications are the new sign-in's");
  assert.equal(readRememberedHostNames(c.account).get("m-1"), "Studio", "its host names stay");
  assert.equal(isRememberedHostNamesSealed(c.account), false, "and its pages may name devices");
  assert.equal(await browser.page().get(MIRROR_KEY_NAME), "the new sign-in's copy key", "its offline copy key stays");
  assert.equal(loadSession()?.token, c.session.token);
});

test("'sign out and remove this browser' on a page of an earlier sign-in, the account signed in again since: nothing is removed, and the page goes to the sign-in page", async () => {
  const { a, b, signIn } = await signedIn();
  await signOut(a, undefined, quietly().opts);
  const c = await signIn();
  sessionStorage.clear();
  replaced.length = 0;
  // A device the account may take off: its removal would go to the hub.
  const removals: number[] = [];
  b.selfRemoval = () => "removable";
  b.removeSelf = async () => void removals.push(1);
  await signOut(b, undefined, { removeBrowser: true, dropPush: async () => undefined });
  assert.deepEqual(removals, [], "the device is the new sign-in's: no removal is asked for");
  assert.deepEqual(replaced, ["/signin"], "the page goes to the sign-in page");
  assert.equal(sessionStorage.getItem(SIGN_OUT_STILL_LISTED_KEY), null, "and says nothing of a browser removed");
  assert.equal(loadSession()?.token, c.session.token, "the new sign-in's session stays");
  assert.deepEqual(await c.vault.epochs(), [0], "and its keys open");
});

test("a sign-out on a page of an earlier sign-in, another account signed in since: that account's notifications stay, this account's host names go", async () => {
  const { browser, a, b } = await signedIn();
  rememberHostName(a.account, "m-1", "Studio");
  await signOut(a, undefined, quietly().opts);
  unsealRememberedHostNames(a.account);
  rememberHostName(a.account, "m-1", "Studio");
  await startLife(browser.page(), OTHER.account, localStorage);
  saveSession(OTHER);
  const { pushDrops, opts } = quietly();
  await signOut(b, undefined, opts);
  assert.deepEqual(pushDrops, [], "the notifications are the other account's");
  assert.equal(readRememberedHostNames(a.account).size, 0, "this account's host names go");
  assert.equal(loadSession()?.token, OTHER.token);
});

test("leaving a deleted account on a page of an earlier sign-in, the account signed in again since: the new sign-in's host names stay, unsealed", async () => {
  const { a, b, signIn } = await signedIn();
  await signOut(a, undefined, quietly().opts);
  const c = await signIn();
  rememberHostName(c.account, "m-1", "Studio");
  await leaveDeletedAccount(b, null);
  assert.equal(readRememberedHostNames(c.account).get("m-1"), "Studio");
  assert.equal(isRememberedHostNamesSealed(c.account), false);
  assert.equal(loadSession()?.token, c.session.token);
});

test("'sign out and remove this browser' on a screen that could not open the account, its session renewed by another page since: the kept session goes with the sign-in", async () => {
  const { browser, a } = await signedIn();
  // Another page of the same sign-in renewed the session: the screen holds the one it was opening with.
  saveSession({ ...a.session, token: "renewed-by-another-page" });
  const held = { api: { logout: async () => undefined }, token: a.session.token, account: a.account, store: browser.page() };
  await signOut(undefined, held, { removeBrowser: true, ...quietly().opts });
  assert.equal(browser.disk.has(LIFE), false, "the sign-in ended");
  assert.equal(loadSession(), null, "and no session is left behind it");
});

test("a sign-out that waits on the hub while another page signs the browser in again: the new sign-in's session stays", async () => {
  const { a, signIn } = await signedIn();
  let c: Awaited<ReturnType<typeof signIn>> | undefined;
  // The hub answers the logout only once another page has signed in again.
  a.api.logout = async () => {
    c = await signIn();
  };
  await signOut(a, undefined, quietly().opts);
  assert.ok(c, "signed in again while the sign-out waited");
  assert.equal(loadSession()?.token, c.session.token, "the new sign-in's session stays");
});

test("a kept session the browser no longer holds the keys of: opening refuses it and ends the sign-in it was kept under, for every page of it", async () => {
  const { browser, hub, opts, a } = await signedIn();
  // The keys this browser holds are not the ones its device was registered with.
  localStorage.setItem(deviceSignKey(a.account), "00".repeat(32));
  const refused = await CloudAccount.open(hub.api(), { ...a.session }, browser.page(), opts).then(
    () => null,
    (error: unknown) => error,
  );
  assert.ok(refused instanceof AccountError && refused.kind === "refused", String(refused));
  assert.equal(browser.disk.has(LIFE), false, "the sign-in ended");
  assert.equal(await a.life.current(), false, "and another page of it stops");
});

test("a kept session refused for keys the browser no longer holds, the account signed in again on another page as it opens: the new sign-in stays", async () => {
  const { browser, hub, opts, a } = await signedIn();
  localStorage.setItem(deviceSignKey(a.account), "00".repeat(32));
  // Once it has read which sign-in the browser is in, another page signs the account in again.
  const raw = browser.page();
  let again: string | null = null;
  const store = new Proxy(raw, {
    get: (target, key) => {
      if (key === "get")
        return async (name: string) => {
          if (name !== LIFE && again === null) again = await startLife(target, a.account, localStorage);
          return target.get(name);
        };
      const value = Reflect.get(target, key);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });
  await assert.rejects(CloudAccount.open(hub.api(), { ...a.session }, store, opts), AccountError);
  assert.ok(again, "signed in again as it opened");
  assert.deepEqual(await raw.get(LIFE), { v: 1, id: again, account: a.account }, "the new sign-in stays");
});

test("a kept session refused as it opens, for keys this browser no longer holds: the page clears it with the sign-in", async () => {
  const { browser, a } = await signedIn();
  localStorage.setItem(deviceSignKey(a.account), "00".repeat(32));
  globalThis.fetch = (async () => new Response(JSON.stringify({ error: "not_found" }), { status: 404, headers: { "content-type": "application/json" } })) as typeof fetch;
  window.history.replaceState(null, "", "/sessions");
  const root = createRoot(container);
  await act(async () => {
    root.render(
      <QueryClientProvider client={new QueryClient()}>
        <I18nextProvider i18n={i18n}>
          <CloudApp store={browser.page()} keyReadRetryMs={[0]}>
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
  assert.equal(loadSession(), null, "the session goes");
  assert.equal(browser.disk.has(LIFE), false, "with its sign-in");
  await act(async () => root.unmount());
  globalThis.fetch = originalFetch;
});

test("a removal wipe whose account held no session of its own yet, the wipe failing: another sign-in's kept session stays", async () => {
  localStorage.clear();
  const store = keyStoreBrowsers[0].make().page();
  await startLife(store, OTHER.account, localStorage);
  saveSession(OTHER);
  // A password sign-in whose first renewal was refused: its own session is none yet ("").
  const account = { stopSession: () => undefined, wipe: async () => Promise.reject(new Error("store locked")), wipedIn: null, session: { token: "" } };
  const failures = await wipeRemoved(account as never, null, store);
  assert.ok(failures.includes("keys: store locked"), failures.join(" | "));
  assert.equal(loadSession()?.token, OTHER.token);
});

test("a late removal wipe, the account signed in again since: the page leaves for the sign-in page and hands back nothing to show", async () => {
  const { a, b, signIn } = await signedIn();
  await signOut(a, undefined, quietly().opts);
  await signIn();
  replaced.length = 0;
  let settled = false;
  void wipeRemoved(b, null, b.store).then(() => (settled = true));
  const end = Date.now() + 5_000;
  while (!replaced.length) {
    if (Date.now() > end) assert.fail("expected the page to leave");
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  await new Promise((resolve) => setTimeout(resolve, 50));
  assert.deepEqual(replaced, ["/signin"]);
  assert.equal(settled, false, "no removed screen shows before it goes");
});

test("a wipe forgets what this browser sealed each device lately as a device of the account it was before", async () => {
  const { a } = await signedIn();
  const before = hostKeysSentKey(a.account, "d-before", "d-2");
  const own = hostKeysSentKey(a.account, a.deviceId, "d-2");
  const other = hostKeysSentKey("a-other", "d-before", "d-2");
  for (const key of [before, own, other]) localStorage.setItem(key, "{}");
  await a.wipe();
  assert.deepEqual([before, own, other].map((key) => localStorage.getItem(key)), [null, null, "{}"]);
});

test("forgetting a device id forgets what the browser sealed each device lately as it", () => {
  const storage = new MemoryStorage();
  const gone = hostKeysSentKey("a-1", "d-1", "d-2");
  const kept = hostKeysSentKey("a-1", "d-10", "d-2");
  storage.setItem(gone, "{}");
  storage.setItem(kept, "{}");
  forgetDeviceIdIn(storage, "a-1", "d-1");
  assert.deepEqual([storage.getItem(gone), storage.getItem(kept)], [null, "{}"]);
});
