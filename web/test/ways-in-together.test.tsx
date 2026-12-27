// The two ways in that ask for no password — a QR code a phone scans
// (`join-page.tsx`) and a link sent by e-mail (`sign-in-link.tsx`) — where
// they meet: on the sign-in page's help, on the address both take a secret
// off, and in two tabs of one browser.
//
// The whole app over the tests' hub, which takes both (`fake-join-codes.ts`).
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach, beforeEach } from "node:test";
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
// No machine to reach here: the page's connections stay unanswered.
(globalThis as { WebSocket?: unknown }).WebSocket = class {
  readyState = 0;
  addEventListener() {}
  removeEventListener() {}
  send() {}
  close() {}
};
const COMPUTER = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
const PHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";
Object.defineProperty(globalThis, "navigator", { configurable: true, value: window.navigator });
const on = (userAgent: string) => Object.defineProperty(window.navigator, "userAgent", { configurable: true, value: userAgent });

const { JoinHub, reaches, scan } = await import("./fake-join-codes.js");
const { HUB_ORIGIN } = await import("./fake-keys-hub.js");
let hub = new JoinHub();
let sent: string[] = [];
const originalFetch = globalThis.fetch;
globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  // The typed client hands over a whole `Request`; the rest of the page, a URL and its options.
  const request = input instanceof Request ? input : null;
  const url = request ? request.url : String(input);
  const body = request ? await request.text() : ((init?.body as string | undefined) ?? "");
  const method = request?.method ?? init?.method ?? "GET";
  sent.push(`${method} ${new URL(url, "https://hub.test").pathname}`);
  return hub.fetch(url, { method, headers: request?.headers ?? init?.headers, ...(body ? { body } : {}) });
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
const { MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { loadSession, saveSession } = await import("../src/lib/hub/api.js");
const { CloudAccount } = await import("../src/lib/hub/account.js");
const { forgetJoinCodesAnswer } = await import("../src/lib/hub/join-codes.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");
const links = await import("../src/lib/sign-in-link-boot.js");
const joins = await import("../src/lib/join-boot.js");

type Store = InstanceType<typeof MemoryKeyStore>;
type Offer = ReturnType<InstanceType<typeof JoinHub>["offer"]>;
let root: ReturnType<typeof createRoot> | null = null;
const offers: Offer[] = [];

beforeEach(async () => {
  hub = new JoinHub();
  sent = [];
  localStorage.clear();
  sessionStorage.clear();
  links.forgetSignInLink();
  joins.forgetJoin();
  window.history.replaceState(null, "", "/");
  on(PHONE);
  await act(async () => {
    forgetJoinCodesAnswer();
    await i18n.changeLanguage("en");
  });
});
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  for (const offer of offers.splice(0)) offer.close();
});

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check: () => unknown, what: string, ms = 5_000): Promise<void> {
  for (const end = Date.now() + ms; !check(); ) {
    if (Date.now() > end) assert.fail(`timed out: ${what}\non the page: ${container.textContent?.slice(0, 500)}`);
    await act(async () => sleep(10));
  }
}
const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const click = (el: Element | null) => act(async () => void el!.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
const heading = () => container.querySelector("h1")?.textContent;
const step = () => at("join-page")?.dataset.step;

/** The address opened in this tab, as the browser and `main.tsx` do it: the secrets off it first, then the page. */
async function open(url: string, store: Store = new MemoryKeyStore()): Promise<Store> {
  window.history.replaceState(null, "", url);
  joins.captureJoin(window.location, window.history);
  links.captureSignInLink(window.location, window.history);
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
  return store;
}
const mailed = () => `/signin#t=${hub.sendLink()}`;
/** A code shown by the account's computer. */
async function shown(): Promise<Offer & { state: { kind: "waiting"; link: string } }> {
  const offer = hub.offer(await hub.computer(), { goneMs: 30_000 });
  offers.push(offer);
  await offer.start();
  assert.equal(offer.state.kind, "waiting");
  return offer as never;
}
/** The code opened in another tab of this browser: the two share what a browser keeps. */
function otherTab(offer: Offer, store: Store) {
  const api = hub.api();
  return hub.phone(scan(offer), store, {
    storage: localStorage,
    open: (session, opts) => CloudAccount.open(api, session, store, { origin: HUB_ORIGIN, onSession: saveSession, lifeHints: null, ...opts }),
  });
}

test("“Can't sign in?” where the hub takes both: on a phone the QR code comes first, then the passkey, then the password with its link; on a computer the last two", async () => {
  await hub.computer();
  for (const [name, userAgent, titles] of [
    ["phone", PHONE, ["Signing in on a phone?", "Passkey not on this device?", "Forgot your password?"]],
    ["computer", COMPUTER, ["Passkey not on this device?", "Forgot your password?"]],
  ] as const) {
    on(userAgent);
    await open("/signin");
    await until(() => at("signin-by-link"), `${name}: the link's way`);
    assert.equal(at("signin-help-body")!.hidden, true, `${name}: folded`);
    await click(at("signin-help-toggle"));
    if (name === "phone") await until(() => at("signin-help-phone"), "the QR code's way");
    await act(async () => sleep(20));
    assert.deepEqual([...at("signin-help-body")!.querySelectorAll("h2")].map((h) => h.textContent), titles, name);
    // One button in all of it: the QR code is shown on the other device, the link asked for here.
    assert.deepEqual([...at("signin-help-body")!.querySelectorAll("button")].map((b) => b.textContent), ["send a sign-in link"], name);
    assert.doesNotMatch(at("signin-help-body")!.textContent!, /cannot reset it by e-mail/, name);
    await act(async () => root?.unmount());
  }
});

test("each secret is taken off the address by its own page's boot, whichever of the two runs first", async () => {
  const code = "J1-ABCDEFGH";
  const both = [
    () => joins.captureJoin(window.location, window.history),
    () => links.captureSignInLink(window.location, window.history),
  ];
  for (const order of [both, [...both].reverse()]) {
    for (const [url, path, join, link] of [
      [`/join#${code}`, "/join", code, null],
      ["/signin#t=v1.a.1.b", "/signin", null, "v1.a.1.b"],
      // Whatever a join link carries is its own page's, a mail's token too.
      ["/join#t=v1.a.1.b", "/join", "t=v1.a.1.b", null],
    ] as const) {
      joins.forgetJoin();
      links.forgetSignInLink();
      window.history.replaceState(null, "", url);
      for (const capture of order) capture();
      assert.equal(window.location.pathname + window.location.hash, path);
      assert.equal(joins.pendingJoin(), join, url);
      assert.equal(links.pendingSignInLink(), link, url);
    }
  }
});

test("a link's question is up in one tab as the code joins in another: the link is not used, and this browser is said to wait already", async () => {
  const offer = await shown();
  const token = hub.sendLink();
  const store = await open(`/signin#t=${token}`);
  await until(() => at("link-sign-in"), "the question");
  const joining = otherTab(offer, store);
  await joining.look();
  await joining.join();
  await reaches(offer, "confirm");
  const [registered, session] = [hub.registrations.length, loadSession()!.token];
  sent = [];
  await click(at("link-sign-in"));
  await until(() => at("link-unused"), "looked again");
  assert.equal(heading(), "this browser already waits to be let in");
  assert.ok(!sent.includes("POST /v1/login/email/redeem"), "the link still works");
  assert.equal(hub.registrations.length, registered);
  assert.equal(loadSession()!.token, session);
  // The join is none the worse for it.
  await offer.add();
  await reaches(joining, "joined");
});

test("the code's question is up in one tab as a link signs in in another: Join leaves that sign-in alone, and the code unused", async () => {
  const offer = await shown();
  const store = await open(mailed());
  await until(() => at("link-sign-in"), "the question");
  const joining = otherTab(offer, store);
  await joining.look();
  assert.equal(joining.state.kind, "ask");
  await click(at("link-sign-in"));
  await until(() => heading() === "add this browser to your account", "waiting to be let in");
  const [registered, session, life] = [hub.registrations.length, loadSession(), await store.get("life/v1")];
  await joining.join();
  const end = await reaches(joining, "stopped");
  assert.equal(end.why, "elsewhere");
  assert.equal(joining.spent, false);
  assert.equal(offer.state.kind, "waiting", "the code still works");
  assert.equal(hub.registrations.length, registered);
  assert.deepEqual(loadSession(), session);
  assert.deepEqual(await store.get("life/v1"), life);
  joining.stop();
});

test("joined by the code: the browser's other tabs that wait hear of it once it is in the account", async () => {
  const offer = await shown();
  await open(`/join${new URL(offer.state.link).hash}`);
  await until(() => step() === "ask", "whose account it is");
  await click(at("join-go"));
  await reaches(offer, "confirm");
  const device = hub.registrations.at(-1)!;
  const channel = new BroadcastChannel("rh.hub.life");
  const heard: boolean[] = [];
  channel.addEventListener("message", () => void heard.push(hub.state?.device(device) !== undefined));
  try {
    await act(async () => offer.add());
    await until(() => at("devices-title"), "on to the app");
    await until(() => heard.includes(true), "the other tabs to be told");
    assert.equal(loadSession()!.device, device);
  } finally {
    channel.close();
  }
});
