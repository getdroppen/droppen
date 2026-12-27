// Where the phone is once a code let it in: both ends say that Droppen opens
// by itself, so it does. The account's one device that runs AI is in view;
// with none, or more to pick from, it is 「我的设备」. Only the code does that:
// a browser that comes in any other way, with nothing remembered, starts on
// 「我的设备」 as it always did. And Back does not come to `/join` again.
//
// The whole app over the tests' hub (`fake-join-codes.ts`), at the address a
// camera opens, with the browser's own history (jsdom's).
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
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
// The hub's live connection stays on its way: where the app opens waits for nothing of it.
globalThis.WebSocket = class {
  send() {}
  close() {}
} as unknown as typeof WebSocket;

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
const { JoinHub, reaches } = await import("./fake-join-codes.js");
const { browserStorage, pairBrowser } = await import("./fake-keys-hub.js");
const { MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { saveSession } = await import("../src/lib/hub/api.js");
const { captureJoin, forgetJoin } = await import("../src/lib/join-boot.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");
type Offer = ReturnType<InstanceType<typeof JoinHub>["offer"]>;

const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const pause = (ms: number) => act(async () => new Promise((resolve) => setTimeout(resolve, ms)));
async function until(holds: () => boolean, what: string): Promise<void> {
  for (const end = Date.now() + 8_000; !holds(); ) {
    if (Date.now() > end) assert.fail(`waited for ${what}, at ${location.pathname}: ${container.textContent}`);
    await pause(10);
  }
}
const step = (name: string) => until(() => at("join-page")?.dataset.step === name, `the step ${name}`);
const click = (id: string) => act(async () => at(id)!.click());

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  forgetJoin();
  localStorage.clear();
});

/** The account, with `hosts` devices that run AI, and a device of it that shows a code. */
async function account(hosts: number) {
  const hub = new JoinHub();
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => hub.fetch(String(input), init)) as typeof fetch;
  const computer = await hub.computer();
  for (let i = 1; i <= hosts; i++) await hub.enroll(computer, `m-${i}`, { writable: true });
  const show = async () => {
    const offer = hub.offer(computer, { goneMs: 30_000 });
    await offer.start();
    if (offer.state.kind !== "waiting") throw new Error(offer.state.kind);
    return { offer, hash: new URL(offer.state.link).hash };
  };
  return { hub, computer, show };
}

/** The app, opened in this tab at `path`: from a page the tab had before, `/privacy`. */
async function open(path: string, store = new MemoryKeyStore()): Promise<void> {
  history.replaceState(null, "", "/privacy");
  history.pushState(null, "", path);
  captureJoin();
  root = createRoot(container);
  await act(async () =>
    root!.render(
      <QueryClientProvider client={new QueryClient()}>
        <I18nextProvider i18n={i18n}>
          <CloudApp store={store} keyReadRetryMs={[0]}>
            <div data-testid="the-app" />
          </CloudApp>
        </I18nextProvider>
      </QueryClientProvider>,
    ),
  );
}

/** Join, and the other device's yes. */
async function join(offer: Offer): Promise<void> {
  await step("ask");
  await click("join-go");
  await step("check");
  await reaches(offer, "confirm");
  await act(async () => offer.add());
  offer.close();
}

/** Where the page is, once it is somewhere: the app on a device, or 「我的设备」. */
async function landed(): Promise<{ on: "sessions" | "devices"; path: string }> {
  await until(() => at("the-app") !== null || at("devices-title") !== null, "the app or 「我的设备」");
  await pause(30);
  return { on: at("the-app") ? "sessions" : "devices", path: location.pathname };
}

const back = async () => {
  const heard = new Promise((resolve) => window.addEventListener("popstate", resolve, { once: true }));
  history.back();
  await act(async () => void (await heard));
  await pause(20);
};

test("let in by a code: on the one device's sessions; with none or several, on 「我的设备」 — and Back leaves, past no join page", async () => {
  for (const [hosts, lands] of [
    [0, { on: "devices", path: "/devices" }],
    [1, { on: "sessions", path: "/sessions" }],
    [2, { on: "devices", path: "/devices" }],
  ] as const) {
    const { show } = await account(hosts);
    const { offer, hash } = await show();
    await open(`/join${hash}`);
    const entries = history.length;
    assert.equal(location.href, "http://localhost/join");
    await join(offer);
    assert.deepEqual(await landed(), lands, `${hosts} devices that run AI`);
    assert.equal(history.length, entries, "in the join page's place, not after it");
    // The page before: what the tab had, not `/join`.
    const left: string[] = [];
    const own = Object.getOwnPropertyDescriptor(globalThis, "location")!;
    Object.defineProperty(globalThis, "location", { configurable: true, writable: true, value: { pathname: "/privacy", search: "", hash: "", origin: "http://localhost", href: "http://localhost/privacy", replace: (url: string) => void left.push(url) } });
    await back();
    Object.defineProperty(globalThis, "location", own);
    assert.deepEqual(left, ["/privacy"], `${hosts}: Back is out of the app, to that page, from a clean load`);
    await act(async () => root!.unmount());
    root = null;
    localStorage.clear();
  }
});

test("in by any other way, nothing remembered: 「我的设备」, with one device that runs AI too", async () => {
  const ways: Record<string, (made: Awaited<ReturnType<typeof account>>, store: InstanceType<typeof MemoryKeyStore>) => Promise<string>> = {
    "a kept sign-in, at the app's start": async () => "/sessions",
    "in the account already, and scans a code": async ({ show }) => `/join${(await show()).hash}`,
  };
  for (const [way, go] of Object.entries(ways)) {
    const made = await account(1);
    const store = new MemoryKeyStore();
    const here = await pairBrowser(made.hub, made.computer, { store });
    here.stopSession();
    for (const [key, value] of browserStorage(store).values) localStorage.setItem(key, value);
    saveSession({ ...here.session });
    await open(await go(made, store), store);
    assert.deepEqual(await landed(), { on: "devices", path: "/devices" }, way);
    await act(async () => root!.unmount());
    root = null;
    localStorage.clear();
  }
});

test("a second code scanned in the same tab leaves the first one's page in its history: Back gives the app's start, not that", async () => {
  const { show } = await account(1);
  const first = await show();
  await open(`/join${first.hash}`);
  await step("ask");
  const { offer, hash } = await show();
  const entries = history.length;
  location.hash = hash;
  await until(() => location.hash === "", "the second code to be taken");
  assert.equal(history.length, entries + 1);
  await join(offer);
  first.offer.close();
  assert.deepEqual(await landed(), { on: "sessions", path: "/sessions" });
  await back();
  assert.equal(location.pathname, "/sessions");
  assert.ok(at("the-app"), container.textContent!);
});
