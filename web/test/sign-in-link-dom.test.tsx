// `/signin#t=…`, the link in the mail a person signs in with
// (`features/cloud/sign-in-link.tsx`), in the page as a browser opens it:
// `CloudApp` over the fake hub, in a real DOM, the token taken off the
// address by `lib/sign-in-link-boot.ts` as it is before anything else runs.
//
// What these pin above all: opening the page uses nothing up; one click signs
// in, once; a browser that is signed in already keeps what it has; a browser
// that was in the account before and still has its keys goes straight back to
// it, registering nothing; and the token stays in the page's memory.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach, beforeEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
const meta = document.createElement("meta");
meta.name = "droppen-hub";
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

const { FakeKeysHub, HUB_ORIGIN } = await import("./fake-keys-hub.js");
let hub = new FakeKeysHub();
/** Every request the page made: `"<METHOD> <path>"` and its body, in order. */
let sent: { what: string; body: unknown }[] = [];
/** Answers a request in the hub's place (a dropped connection, a refusal), when it returns or throws something. */
let meddle: ((what: string) => Response | Promise<Response | undefined> | undefined) | null = null;
const originalFetch = globalThis.fetch;
globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  // The typed client hands over a whole `Request`; the rest of the page, a URL and its options.
  const request = input instanceof Request ? input : null;
  const url = request ? request.url : String(input);
  const raw = request ? await request.text() : ((init?.body as string | undefined) ?? "");
  const method = request?.method ?? init?.method ?? "GET";
  const what = `${method} ${new URL(url, "https://hub.test").pathname}`;
  sent.push({ what, body: raw ? JSON.parse(raw) : null });
  const instead = await meddle?.(what);
  if (instead) return instead;
  return hub.fetch(url, { method, headers: request?.headers ?? init?.headers, ...(raw ? { body: raw } : {}) });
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
const { loadSession, saveSession, clearSession } = await import("../src/lib/hub/api.js");
const { CloudAccount } = await import("../src/lib/hub/account.js");
const { CloudApp } = await import("../src/features/cloud/cloud-app.js");
const { candidateFromOffer } = await import("../src/lib/hub/pairing.js");
const { cacheSealed, cacheUnseal } = await import("../src/lib/local-cache.js");
const boot = await import("../src/lib/sign-in-link-boot.js");

type Store = InstanceType<typeof MemoryKeyStore>;
let root: ReturnType<typeof createRoot> | null = null;

beforeEach(() => {
  hub = new FakeKeysHub();
  sent = [];
  meddle = null;
  localStorage.clear();
  sessionStorage.clear();
  boot.forgetSignInLink();
  cacheUnseal();
  window.history.replaceState(null, "", "/");
});
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
});

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check: () => unknown, what: string, ms = 5_000): Promise<void> {
  const end = Date.now() + ms;
  while (!check()) {
    if (Date.now() > end) assert.fail(`timed out: ${what}\non the page: ${container.textContent?.slice(0, 500)}`);
    await act(async () => sleep(10));
  }
}
const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const click = (el: Element | null) => act(async () => void el!.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
const heading = () => container.querySelector("h1")?.textContent;
const asked = (what: string) => sent.filter((r) => r.what === what).length;
const LOOK = "POST /v1/login/email/look";
const REDEEM = "POST /v1/login/email/redeem";
const REGISTER = "POST /v1/devices";

/** The address opened in this tab, as the browser and `main.tsx` do it: the token off it first, then the page. */
async function open(url: string, store: Store = new MemoryKeyStore()): Promise<Store> {
  window.history.replaceState(null, "", url);
  boot.captureSignInLink(window.location, window.history);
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
/** The tab closed: its page gone. */
async function close() {
  await act(async () => root?.unmount());
  root = null;
}
const link = (token: string) => `/signin#t=${token}`;

/** The password form, filled in and sent. */
async function withPassword() {
  await until(() => container.querySelector('input[type="password"]'), "the sign-in page");
  const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  for (const [kind, value] of [["email", "someone@example.test"], ["password", "a password"]] as const) {
    await act(async () => {
      const input = container.querySelector<HTMLInputElement>(`input[type="${kind}"]`)!;
      setValue.call(input, value);
      input.dispatchEvent(new window.Event("input", { bubbles: true }));
    });
  }
  await act(async () => void container.querySelector("form")!.dispatchEvent(new window.Event("submit", { bubbles: true, cancelable: true })));
}

/** The account's first browser, set up and in it; its sign-in is not this browser's. */
const someoneElse = async () => {
  const first = await hub.device();
  await first.createGenesis(false);
  return first;
};
/** This browser signed in with the password, as an earlier page left it: `setUp`, the account's first device. */
async function signedInBefore(store: Store, setUp: boolean) {
  const api = hub.api();
  const account = await CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, { origin: HUB_ORIGIN, onSession: saveSession, lifeHints: null });
  if (setUp) await account.createGenesis(false);
  saveSession(account.session);
  account.stopSession();
  return account;
}

test("opening the link only looks: whose account it is, said before anything is signed in, with the title in focus and not the button", async () => {
  await someoneElse();
  const token = hub.sendLink();
  sent = [];
  await open(link(token));
  await until(() => at("link-sign-in"), "the question");
  assert.equal(heading(), "sign in to this account?");
  assert.equal(at("link-address")!.textContent, "someone@example.test");
  assert.equal(document.activeElement, container.querySelector("h1"));
  await act(async () => sleep(50));
  assert.equal(asked(LOOK), 1);
  assert.equal(asked(REDEEM), 0);
  assert.equal(hub.links.get(token)!.state, "sent");
  assert.equal(loadSession(), null);
});

test("one click signs a new browser in, however often it is pressed: one device registered, and it waits to be let in", async () => {
  await someoneElse();
  const token = hub.sendLink();
  sent = [];
  await open(link(token));
  await until(() => at("link-sign-in"), "the question");
  const button = at("link-sign-in")!;
  await act(async () => {
    for (let i = 0; i < 3; i++) button.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });
  await until(() => heading() === "add this browser to your account", "waiting to be let in");
  assert.equal(asked(REDEEM), 1);
  assert.equal(asked(REGISTER), 1);
  assert.equal(window.location.pathname, "/sessions");
  // What happens with neither another device nor the words, folded; and nothing yet of what only a device of the account may do.
  assert.equal(at("pairing-neither")!.querySelector("summary")!.textContent, "No other browser or phone, and no recovery words?");
  assert.equal((at("pairing-neither") as HTMLDetailsElement).open, false);
  for (const id of ["password-form", "password-change", "passkey-add", "delete-account", "add-device", "account-settings"]) assert.equal(at(id), null, id);
  assert.doesNotMatch(container.textContent!, /new password|change password|set a password|add a passkey|delete (this|your) account/i);
});

/** Another tab of this browser: how often the tabs told each other that something changed. */
function otherTab() {
  const channel = new BroadcastChannel("rh.hub.life");
  const tab = { heard: 0, close: () => channel.close() };
  channel.onmessage = () => void tab.heard++;
  return tab;
}

test("let in by a device of the account, the browser's other tabs hear of it at once, and it goes on into the app", async () => {
  const first = await someoneElse();
  await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  await until(() => /RHP1-[A-Z2-7]+/.test(container.textContent!), "its QR code, as text");
  const tab = otherTab();
  try {
    await act(async () => sleep(30));
    assert.equal(tab.heard, 0, "nothing to say while it waits");
    await act(async () => void (await first.pairDevice(await candidateFromOffer(/RHP1-[A-Z2-7]+/.exec(container.textContent!)![0], first.chain!), { admin: true })));
    const button = () => [...container.querySelectorAll("button")].find((b) => b.textContent === "continue");
    await until(button, "let in");
    await until(() => tab.heard > 0, "told, before anybody clicks on");
    await click(button()!);
    await until(() => heading() === "my devices", "in the account");
  } finally {
    tab.close();
  }
});

test("a link's sign-in to an account that was never set up sets it up here, and the other tabs hear of that too", async () => {
  await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  const start = () => container.querySelector<HTMLButtonElement>('button[data-variant="primary"]');
  await until(() => at("link-sign-in") === null && start(), "setting the account up");
  const tab = otherTab();
  try {
    await click(start());
    await until(() => heading() === "my devices", "in the account");
    await until(() => tab.heard > 0, "told");
  } finally {
    tab.close();
  }
});

test("the account's own settings do not open for a browser that waits, at their address either", async () => {
  await someoneElse();
  await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  await until(() => heading() === "add this browser to your account", "waiting to be let in");
  const store = new MemoryKeyStore();
  await close();
  await signedInBefore(store, false);
  await open("/account?set=password", store);
  await until(() => heading() === "add this browser to your account", "still waiting");
  assert.equal(at("password-form"), null);
});

test("a browser that signed out and still has its keys goes straight back into the account: nothing is registered, and the link is not said to be used up", async () => {
  const store = new MemoryKeyStore();
  await signedInBefore(store, true);
  assert.deepEqual(hub.registrations, ["d-1"]);
  clearSession();
  const token = hub.sendLink();
  sent = [];
  await open(link(token), store);
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  await until(() => at("devices-title"), "the account, open");
  assert.equal(asked(REGISTER), 0);
  assert.deepEqual(hub.registrations, ["d-1"]);
  assert.equal(hub.links.get(token)!.state, "redeemed", "its one registration not taken");
  assert.equal(at("link-used"), null);
  assert.equal(loadSession()?.device, "d-1");
});

test("a browser that signed out while it still waited, past its half hour: one new device, by the link's one registration", async () => {
  await someoneElse();
  const store = new MemoryKeyStore();
  const before = await signedInBefore(store, false);
  clearSession();
  hub.registeredMs.set(before.deviceId, Date.now() - 45 * 60_000);
  sent = [];
  await open(link(hub.sendLink()), store);
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  await until(() => heading() === "add this browser to your account", "waiting to be let in");
  assert.equal(asked(REGISTER), 1);
  assert.equal(at("link-used"), null);
});

test("signed in to the link's account already: the link is not used, and the way on is the account", async () => {
  const store = new MemoryKeyStore();
  await signedInBefore(store, true);
  const token = hub.sendLink();
  sent = [];
  await open(link(token), store);
  await until(() => at("link-unused"), "already signed in");
  assert.equal(heading(), "you are already signed in");
  assert.equal(asked(REDEEM), 0);
  await click(at("link-open-app"));
  await until(() => at("devices-title"), "the account, open");
  assert.equal(hub.links.get(token)!.state, "sent");
  assert.equal(boot.pendingSignInLink(), null);
});

test("a browser that waits already to be let in to it keeps waiting: no second device", async () => {
  await someoneElse();
  const store = new MemoryKeyStore();
  await signedInBefore(store, false);
  const token = hub.sendLink();
  sent = [];
  await open(link(token), store);
  await until(() => at("link-unused"), "waiting already");
  assert.equal(heading(), "this browser already waits to be let in");
  await click(at("link-open-app"));
  await until(() => heading() === "add this browser to your account", "back to waiting");
  assert.equal(asked(REDEEM), 0);
  assert.equal(asked(REGISTER), 0);
});

test("signed in to another account: it stops and says both; signing out goes on to the question, which still takes a click", async () => {
  const store = new MemoryKeyStore();
  await signedInBefore(store, true);
  const token = hub.sendLink("another@example.test");
  sent = [];
  await open(link(token), store);
  await until(() => at("link-leave"), "which of the two");
  assert.equal(at("link-here")!.textContent, "someone@example.test");
  // Left to right whatever script an address is in, and apart from the text round it.
  for (const id of ["link-here", "link-address"]) assert.equal(at(id)!.querySelector("bdi")?.getAttribute("dir"), "ltr", id);
  assert.equal(at("link-address")!.textContent, "another@example.test");
  assert.equal(asked(REDEEM), 0);
  await click(at("link-leave"));
  await until(() => at("link-sign-in"), "the question", 15_000);
  assert.equal(at("link-address")!.textContent, "another@example.test");
  assert.equal(asked("POST /v1/logout"), 1);
  assert.equal(loadSession(), null);
  assert.equal(asked(REDEEM), 0, "signing out does not sign in");
  await click(at("link-sign-in"));
  await until(() => asked(REDEEM) === 1, "then it does");
});

test("signed in anew from another tab since it said both: signing out here leaves that sign-in alone, and says who is in now", async () => {
  const store = new MemoryKeyStore();
  const before = await signedInBefore(store, true);
  await open(link(hub.sendLink("another@example.test")), store);
  await until(() => at("link-leave"), "which of the two");
  // The other tab: out, and in again.
  await before.life.end();
  clearSession();
  await signedInBefore(store, false);
  const theirs = loadSession()!.token;
  assert.notEqual(theirs, before.session.token);
  sent = [];
  await click(at("link-leave"));
  await until(() => asked(LOOK) === 1 && at("link-leave"), "looked again, and still which of the two");
  assert.equal(at("link-sign-in"), null, "no signing in over it");
  assert.equal(loadSession()?.token, theirs);
  assert.equal(asked(REDEEM), 0);
  // Said now of the sign-in that is there: that one may be left.
  assert.equal((at("link-leave") as HTMLButtonElement).disabled, false);
  await click(at("link-leave"));
  await until(() => at("link-sign-in"), "the question", 15_000);
  assert.equal(loadSession(), null);
});

test("signed in from another tab while the page finds out who is in: it finds out anew, and does not take that sign-in for the one it saw", async () => {
  await someoneElse();
  const store = new MemoryKeyStore();
  await signedInBefore(store, false);
  // The sign-in kept here is over: found alone, it is nobody.
  hub.passwordChanged();
  // The other tab's word of it comes late, or never (a browser without the channel).
  const channel = Object.getOwnPropertyDescriptor(globalThis, "BroadcastChannel")!;
  Object.defineProperty(globalThis, "BroadcastChannel", { ...channel, value: undefined });
  try {
    const chain = held("GET /v1/chain");
    await open(link(hub.sendLink()), store);
    await until(() => chain.asked, "finding out");
    await signedInBefore(store, false);
    const theirs = loadSession()!.token;
    chain.go();
    await until(() => at("link-unused") ?? at("link-sign-in") ?? at("link-unsure"), "who is in");
    assert.equal(heading(), "this browser already waits to be let in");
    assert.equal(at("link-sign-in"), null);
    assert.equal(loadSession()?.token, theirs);
    assert.equal(asked(LOOK), 2);
    assert.equal(asked(REDEEM), 0);
  } finally {
    Object.defineProperty(globalThis, "BroadcastChannel", channel);
  }
});

/** `what` held back until the returned function is called; `asked`: whether it came. */
function held(what: string) {
  let go!: () => void;
  const gate = new Promise<undefined>((resolve) => (go = () => resolve(undefined)));
  const it = { asked: false, go };
  meddle = (path) => {
    if (path !== what || it.asked) return undefined;
    it.asked = true;
    return gate;
  };
  return it;
}
/** Another link pressed in the mail, which this tab takes. */
const another = async (email: string) => {
  window.history.replaceState(window.history.state, "", link(hub.sendLink(email)));
  await act(async () => boot.captureSignInLink(window.location, window.history));
};

test("another tab signs in while the link is being used: that sign-in is not taken the place of", async () => {
  await someoneElse();
  const store = await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  const use = held(REDEEM);
  await click(at("link-sign-in"));
  await until(() => use.asked, "on its way");
  await signedInBefore(store, false);
  const theirs = loadSession()!.token;
  use.go();
  await until(() => at("link-invalid"), "looked again: the link is used");
  assert.match(container.textContent!, /This browser is signed in already\./);
  assert.equal(at("link-ask-again"), null);
  assert.equal(loadSession()?.token, theirs);
  assert.equal(asked(REGISTER), 0);
  await until(() => asked("POST /v1/logout") === 1, "the link's sign-in given back");
});

test("…nor one that has no session yet, begun as the link is used: nothing is registered, and once it has one the page says so", async () => {
  await someoneElse();
  const store = await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  const registered = hub.registrations.length;
  const use = held(REDEEM);
  await click(at("link-sign-in"));
  await until(() => use.asked, "on its way");
  // What a sign-in writes first; the hub is still to answer it.
  const life = { v: 1, id: "theirs", account: hub.account };
  await store.put("life/v1", life);
  use.go();
  await until(() => at("link-invalid"), "the link is used, and that is all");
  assert.equal(hub.registrations.length, registered);
  assert.deepEqual(await store.get("life/v1"), life);
  await until(() => asked("POST /v1/logout") === 1, "the link's sign-in given back");
  saveSession({ account: hub.account, token: "ds-theirs", expiresMs: Date.now() + 3_600_000, device: "d-theirs" });
  await act(async () => void window.dispatchEvent(new window.StorageEvent("storage", { key: "rh.hub.session" })));
  assert.match(container.textContent!, /This browser is signed in already\./);
  assert.ok(at("link-open-app"));
});

test("another link opened while the first is being used: the first's answer signs nobody in, and the second waits for a click", async () => {
  await someoneElse();
  await open(link(hub.sendLink("first@example.test")));
  await until(() => at("link-sign-in"), "the question");
  const use = held(REDEEM);
  await click(at("link-sign-in"));
  await until(() => use.asked, "on its way");
  await another("second@example.test");
  await until(() => at("link-address")?.textContent === "second@example.test", "the second");
  use.go();
  await act(async () => sleep(50));
  assert.equal(at("link-address")?.textContent, "second@example.test");
  assert.equal((at("link-sign-in") as HTMLButtonElement).disabled, false, "and can be used");
  assert.equal(asked(REGISTER), 0);
  assert.equal(asked("POST /v1/logout"), 1, "given back");
  assert.equal(loadSession(), null);
});

test("another link opened while the page signs out of an account: the question is about that link's account", async () => {
  const store = new MemoryKeyStore();
  await signedInBefore(store, true);
  await open(link(hub.sendLink("first@example.test")), store);
  await until(() => at("link-leave"), "which of the two");
  const out = held("POST /v1/logout");
  await click(at("link-leave"));
  await until(() => out.asked, "on its way");
  await another("second@example.test");
  await until(() => at("link-address")?.textContent === "second@example.test", "the second");
  out.go();
  await act(async () => sleep(50));
  assert.equal(at("link-address")?.textContent, "second@example.test");
  assert.equal((at("link-sign-in") as HTMLButtonElement).disabled, false, "and can be used");
});

test("signed out of the other account here, then in with the password: this browser keeps offline copies again", async () => {
  const store = new MemoryKeyStore();
  await signedInBefore(store, true);
  await open(link(hub.sendLink("another@example.test")), store);
  await until(() => at("link-leave"), "which of the two");
  await click(at("link-leave"));
  await until(() => at("link-sign-in"), "the question", 15_000);
  assert.equal(cacheSealed(), true, "nothing of the account it left is written back");
  await click(at("link-other-way"));
  await until(() => container.querySelector('input[type="password"]'), "the sign-in page");
  assert.equal(cacheSealed(), true, "nobody is in yet");
  await withPassword();
  await until(() => at("devices-title"), "the account, open");
  assert.equal(cacheSealed(), false);
});

test("signed in to another account and staying: the link is left as it is", async () => {
  const store = new MemoryKeyStore();
  await signedInBefore(store, true);
  const token = hub.sendLink("another@example.test");
  sent = [];
  await open(link(token), store);
  await until(() => at("link-leave"), "which of the two");
  await click(at("link-open-app"));
  await until(() => at("devices-title"), "the account it was in");
  assert.equal(hub.links.get(token)!.state, "sent");
  assert.equal(asked("POST /v1/logout"), 0);
});

test("who is signed in cannot be told: said so, tried again, and never guessed", async () => {
  const store = new MemoryKeyStore();
  await signedInBefore(store, true);
  sent = [];
  meddle = (what) => (what === "GET /v1/me" ? Promise.reject(new TypeError("Failed to fetch")) : undefined);
  await open(link(hub.sendLink()), store);
  await until(() => at("link-unsure"), "not known");
  assert.equal(at("link-sign-in"), null, "and no signing in over it");
  meddle = null;
  await click(at("link-retry"));
  await until(() => at("link-unused"), "known now");
  assert.equal(asked(REDEEM), 0);
});

test("a kept sign-in that is over is nobody: the question", async () => {
  await someoneElse();
  saveSession({ account: "a-test", token: "ds-gone", expiresMs: Date.now() + 60_000, device: "d-gone" });
  localStorage.setItem("rh.life-idb", "1");
  await open(link(hub.sendLink()));
  await until(() => at("link-sign-in") ?? at("link-unsure"), "an answer");
  assert.ok(at("link-sign-in"));
});

test("signed in from another tab since the page asked: the click looks again instead of signing in", async () => {
  await someoneElse();
  const store = await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  await signedInBefore(store, false);
  await click(at("link-sign-in"));
  await until(() => at("link-unused"), "already signed in");
  assert.equal(asked(REDEEM), 0);
});

test("a link that does not work any more, and one used while the page was open: said, with a way to a new one", async () => {
  const token = hub.sendLink();
  hub.links.get(token)!.state = "registered";
  await open(link(token));
  await until(() => at("link-invalid"), "not any more");
  assert.equal(heading(), "this link does not work any more");
  await click(at("link-ask-again"));
  await until(() => at("link-ask"), "asking for another");
  await close();
  const second = hub.sendLink();
  await open(link(second));
  await until(() => at("link-sign-in"), "the question");
  hub.links.get(second)!.state = "redeemed";
  await click(at("link-sign-in"));
  await until(() => at("link-invalid"), "used meanwhile");
  assert.equal(asked(REGISTER), 0);
});

test("the same link pressed in the mail again, once this browser is in: it says so, and opens Droppen", async () => {
  const store = new MemoryKeyStore();
  await signedInBefore(store, true);
  const token = hub.sendLink();
  hub.links.get(token)!.state = "registered";
  await open(link(token), store);
  await until(() => at("link-invalid"), "used before");
  assert.match(container.textContent!, /This browser is signed in already\./);
  assert.equal(at("link-ask-again"), null);
  await click(at("link-open-app"));
  await until(() => at("devices-title"), "the account, open");
});

test("the connection drops as the browser is registered: tried again on this page, with the sign-in the link gave", async () => {
  await someoneElse();
  sent = [];
  let drops = 1;
  meddle = (what) => (what === REGISTER && drops-- > 0 ? Promise.reject(new TypeError("Failed to fetch")) : undefined);
  await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  await until(() => heading() === "something went wrong", "the drop, said");
  await click([...container.querySelectorAll("button")].find((b) => b.textContent === "retry")!);
  await until(() => heading() === "add this browser to your account", "waiting to be let in");
  assert.equal(asked(REDEEM), 1);
});

/** A browser whose key store does not give its device keys while `broken`. */
class BrokenKeyStore extends MemoryKeyStore {
  broken = false;
  private answers(names: readonly string[] = []) {
    if (this.broken && names.some((name) => name.startsWith("device-keys/"))) throw new DOMException("the store does not answer", "UnknownError");
  }
  override async get(name: string) {
    this.answers([name]);
    return super.get(name);
  }
  override update(...[read, change]: Parameters<Store["update"]>) {
    this.answers([...(read.names ?? []), ...(read.prefixes ?? [])]);
    return super.update(read, change);
  }
}
const button = (label: string) => [...container.querySelectorAll("button")].find((b) => b.textContent === label) ?? null;

/**
 * Every screen a link's sign-in can stop at on its way, before this browser
 * is signed in with it: what brings it there (undone by the function it
 * returns), how it shows, and the way on from it.
 */
const STOPS: { name: string; stop: (store: BrokenKeyStore) => () => void; shows: () => unknown; goOn: () => Promise<void> }[] = [
  {
    name: "offline as the browser is registered",
    stop: () => {
      meddle = (what) => (what === REGISTER ? Promise.reject(new TypeError("Failed to fetch")) : undefined);
      return () => void (meddle = null);
    },
    shows: () => heading() === "something went wrong",
    goOn: () => click(button("retry")),
  },
  {
    name: "offline once it is registered",
    stop: () => {
      meddle = (what) => (what === "POST /v1/session" ? Promise.reject(new TypeError("Failed to fetch")) : undefined);
      return () => void (meddle = null);
    },
    shows: () => heading() === "something went wrong",
    goOn: () => click(button("retry")),
  },
  {
    name: "its clock is off",
    stop: () => {
      meddle = (what) => (what === "POST /v1/session" ? hub.json(401, { error: "clock_skew", message: "your clock", server_time_ms: Date.now() + 3_600_000 }) : undefined);
      return () => void (meddle = null);
    },
    shows: () => at("clock-skew-retry"),
    goOn: () => click(at("clock-skew-retry")),
  },
  {
    name: "its keys do not come",
    stop: (store) => {
      store.broken = true;
      return () => void (store.broken = false);
    },
    shows: () => at("keys-unreadable-why"),
    goOn: () => click(at("keys-retry")),
  },
  {
    name: "its keys do not come, and it is to be a new device",
    stop: (store) => {
      store.broken = true;
      return () => void (store.broken = false);
    },
    shows: () => at("keys-unreadable-why"),
    goOn: async () => {
      await click(at("keys-new-device"));
      await click(at("keys-new-device-confirm-button"));
    },
  },
  {
    name: "it cannot make the keys",
    stop: () => {
      const make = crypto.subtle.generateKey;
      crypto.subtle.generateKey = (async (...args: unknown[]) => {
        if ((args[0] as { name?: string }).name === "Ed25519") throw new DOMException("Unrecognized name.", "NotSupportedError");
        return (make as (...a: unknown[]) => Promise<unknown>).apply(crypto.subtle, args);
      }) as typeof make;
      return () => void delete (crypto.subtle as { generateKey?: unknown }).generateKey;
    },
    shows: () => at("compat-trust"),
    goOn: async () => {
      await click(at("compat-understood"));
      await click(at("compat-trust"));
    },
  },
];
/** A link used, up to where `stop` holds it. */
async function stopped({ name, stop, shows }: (typeof STOPS)[number]) {
  const store = new BrokenKeyStore();
  const token = hub.sendLink();
  await open(link(token), store);
  await until(() => at("link-sign-in"), `${name}: the question`);
  const undo = stop(store);
  try {
    await click(at("link-sign-in"));
    await until(shows, name);
  } finally {
    undo();
  }
  return store;
}

test("wherever a link's sign-in stops on its way, it can go on from there: it does not take itself for somebody else's", async () => {
  await someoneElse();
  for (const it of STOPS) {
    await stopped(it);
    sent = [];
    await it.goOn();
    await until(() => heading() === "add this browser to your account", `${it.name}: waiting to be let in`);
    assert.ok(loadSession()?.device, it.name);
    assert.equal(asked("POST /v1/logout"), 0, it.name);
    await close();
    clearSession();
    localStorage.clear();
  }
});

test("wherever it stops, somebody who signs in from another tab meanwhile stays signed in: the link's sign-in is given back, not gone on with", async () => {
  await someoneElse();
  for (const it of STOPS) {
    const store = await stopped(it);
    const theirs = await signedInBefore(store, false);
    const [life, registered] = [await store.get("life/v1"), hub.registrations.length];
    sent = [];
    await it.goOn();
    await until(() => at("link-invalid"), `${it.name}: said`);
    assert.match(container.textContent!, /This browser is signed in already\./, it.name);
    assert.deepEqual(loadSession(), theirs.session, `${it.name}: the session kept`);
    assert.deepEqual(await store.get("life/v1"), life, `${it.name}: the sign-in the browser is in`);
    assert.equal(hub.registrations.length, registered, `${it.name}: nothing registered`);
    await until(() => asked("POST /v1/logout") === 1, `${it.name}: given back`);
    assert.equal([...hub.sessions.values()].filter((who) => who.kind === "login" && who.link).length, 0, it.name);
    // And the way on is theirs.
    await click(at("link-open-app"));
    await until(() => heading() === "add this browser to your account", `${it.name}: their account`);
    assert.equal(loadSession()?.device, theirs.deviceId, it.name);
    await close();
    clearSession();
    localStorage.clear();
  }
});

test("wherever it stops, and somebody signs in to another account meanwhile: nothing more is registered for the link's", async () => {
  await someoneElse();
  for (const it of STOPS) {
    const store = await stopped(it);
    const theirs = { account: "a-another", token: "ds-theirs", expiresMs: Date.now() + 3_600_000, device: "d-theirs" };
    const life = { v: 1, id: "theirs", account: theirs.account };
    await store.put("life/v1", life);
    saveSession(theirs);
    const registered = hub.registrations.length;
    await it.goOn();
    await until(() => at("link-invalid"), `${it.name}: said`);
    assert.match(container.textContent!, /This browser is signed in already\./, it.name);
    assert.equal(hub.registrations.length, registered, it.name);
    assert.deepEqual(loadSession(), theirs, it.name);
    assert.deepEqual(await store.get("life/v1"), life, it.name);
    await close();
    clearSession();
    localStorage.clear();
  }
});

test("somebody signs in from another tab as the hub registers this browser for a link, or signs it in: that is what this browser stays", async () => {
  await someoneElse();
  for (const [what, before] of [
    [REGISTER, false],
    // It waited here once, too long ago to go on as that device: it registers in place of that one.
    [REGISTER, true],
    ["POST /v1/session", false],
  ] as const) {
    const name = `${what}${before ? ", as another device than before" : ""}`;
    const store = new MemoryKeyStore();
    if (before) {
      hub.registeredMs.set((await signedInBefore(store, false)).deviceId, Date.now() - 45 * 60_000);
      clearSession();
    }
    await open(link(hub.sendLink()), store);
    await until(() => at("link-sign-in"), `${name}: the question`);
    const asking = held(what);
    await click(at("link-sign-in"));
    await until(() => asking.asked, `${name}: on its way`);
    const theirs = await signedInBefore(store, false);
    const life = await store.get("life/v1");
    // What a browser tells its tabs as one of them keeps a session. (This page may have given way before that, as theirs began.)
    await act(async () => void window.dispatchEvent(new window.StorageEvent("storage", { key: "rh.hub.session" })));
    asking.go();
    await until(() => at("link-invalid"), `${name}: said`);
    assert.match(container.textContent!, /This browser is signed in already\./, name);
    assert.deepEqual(loadSession(), theirs.session, name);
    assert.deepEqual(await store.get("life/v1"), life, name);
    // The same account's, whose note of which device this browser is they share: it is still theirs.
    await click(at("link-open-app"));
    await until(() => heading() === "add this browser to your account", `${name}: their account`);
    assert.equal(loadSession()?.device, theirs.deviceId, name);
    assert.equal([...hub.sessions.values()].filter((who) => who.kind === "login" && who.link).length, 0, `${name}: given back`);
    await close();
    clearSession();
    localStorage.clear();
  }
});

test("registered, and the answer lost on the way: trying again says the link is used up, and how that comes", async () => {
  await someoneElse();
  sent = [];
  let lost = false;
  await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  const real = hub.fetch;
  hub.fetch = async (input, init) => {
    const answer = await real(input, init);
    if (input.endsWith("/v1/devices") && !lost) {
      lost = true;
      throw new TypeError("Failed to fetch");
    }
    return answer;
  };
  await click(at("link-sign-in"));
  await until(() => heading() === "something went wrong", "the drop, said");
  await click([...container.querySelectorAll("button")].find((b) => b.textContent === "retry")!);
  await until(() => at("link-used"), "used up");
  assert.equal(heading(), "this link was used to add a browser already");
  assert.match(at("link-used")!.textContent!, /the connection dropped before it finished/);
  assert.doesNotMatch(container.textContent!, /added its one device already/, "never the hub's own words");
  await click(at("link-ask-again"));
  await until(() => at("link-ask"), "asking for another");
});

test("links switched off at each step on the way: the sign-in page says so, and offers none", async () => {
  await someoneElse();
  for (const step of [LOOK, REDEEM, REGISTER]) {
    hub.linksOn = true;
    meddle = (what) => {
      if (what === step) hub.linksOn = false;
      return undefined;
    };
    await open(link(hub.sendLink()));
    if (step !== LOOK) {
      await until(() => at("link-sign-in"), `${step}: the question`);
      await click(at("link-sign-in"));
    }
    await until(() => at("links-off"), step);
    assert.equal(at("links-off")!.textContent, "Signing in by e-mail is switched off for now. Sign in another way.");
    await act(async () => sleep(30));
    assert.equal(at("signin-by-link"), null, step);
    assert.match(at("signin-help-body")!.textContent!, /Droppen cannot reset it by e-mail yet\./, step);
    await close();
    clearSession();
    meddle = null;
  }
});

test("a browser a link registered, turned away once links are off, is not shut out: the password registers it anew", async () => {
  await someoneElse();
  const store = await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  await until(() => heading() === "add this browser to your account", "waiting to be let in");
  const before = loadSession()!.device!;
  await close();
  hub.linksOn = false;
  clearSession();
  const api = hub.api();
  const again = await CloudAccount.open(api, await api.login("someone@example.test", "a password"), store, { origin: HUB_ORIGIN, lifeHints: null });
  assert.equal(again.refusal, null);
  assert.notEqual(again.deviceId, before);
  assert.equal(again.standing, "absent", "a new device, which waits as any does");
  again.stopSession();
});

test("links switched off, or the device turned away, while the page waits to be let in: said on the app's own page, not as a pairing to start again", async () => {
  await someoneElse();
  for (const [name, turn] of [
    ["off", () => void (hub.linksOn = false)],
    ["removed", () => void (meddle = (what) => (what === "GET /v1/mailbox" ? hub.json(403, { error: "device_removed", message: "not on the chain" }) : undefined))],
  ] as const) {
    hub.linksOn = true;
    const store = await open(link(hub.sendLink()));
    await until(() => at("link-sign-in"), `${name}: the question`);
    await click(at("link-sign-in"));
    await until(() => /RHP1-[A-Z2-7]+/.test(container.textContent!), `${name}: waiting to be let in`);
    turn();
    await until(() => at("device-refused"), name);
    assert.equal(at("device-refused")!.textContent, "signed out before it was added to the account", name);
    assert.doesNotMatch(container.textContent!, /start again|pairing stopped/, name);
    assert.equal(loadSession(), null);
    assert.ok(await store.get("life/v1").then((v) => v === undefined), `${name}: its sign-in is over`);
    await close();
    clearSession();
    meddle = null;
  }
});

test("links switched off while a device waits out the recovery words' day: said too, not waited through in silence; and on again, a sign-in goes on with that day", async (t) => {
  const first = await hub.device();
  const words = (await first.createGenesis(true))!;
  const store = await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  await until(() => heading() === "add this browser to your account", "waiting to be let in");
  await close();
  const kept = await CloudAccount.open(hub.api(), loadSession()!, store, { origin: HUB_ORIGIN, onSession: saveSession, lifeHints: null });
  await kept.recover(words.join(" "));
  assert.equal(kept.standing, "pending");
  kept.stopSession();
  await open("/sessions", store);
  await until(() => heading() === "waiting for approval", "the day's wait");
  hub.linksOn = false;
  await until(() => at("device-refused"), "said", 10_000);
  assert.equal(loadSession(), null);

  // What it had stays: it is the same device, with its keys, and its day runs on from when it began.
  const [device, readyAt, registered] = [kept.deviceId, kept.recoveryReadyAt()!, hub.registrations.length];
  const goesOn = async (how: string) => {
    await until(() => heading() === "waiting for approval", `${how}: the day's wait, gone on with`);
    assert.equal(loadSession()?.device, device, how);
    assert.equal(hub.registrations.length, registered, `${how}: nothing registered`);
    await close();
    const now = await CloudAccount.open(hub.api(), loadSession()!, store, { origin: HUB_ORIGIN, onSession: saveSession, lifeHints: null });
    assert.equal(now.standing, "pending", how);
    assert.deepEqual(now.keys.signPublic, kept.keys.signPublic, how);
    assert.equal(now.recoveryReadyAt(), readyAt, `${how}: not from the start again`);
    clearSession();
    return now;
  };
  // While links are off the password does not get it on either, and costs it nothing.
  await close();
  await open("/signin", store);
  await withPassword();
  await until(() => at("device-refused"), "still turned away");
  await close();
  assert.equal(hub.registrations.length, registered);
  hub.linksOn = true;
  await open(link(hub.sendLink()), store);
  await until(() => at("link-sign-in"), "the question");
  await click(at("link-sign-in"));
  (await goesOn("a link")).stopSession();
  await open("/signin", store);
  await withPassword();
  const last = await goesOn("the password");
  // The day over, the words let it in, and it can read the account.
  t.mock.timers.enable({ apis: ["Date"], now: readyAt + 60_000 });
  await last.activateRecovered(words.join(" "));
  assert.equal(last.standing, "active");
  assert.equal(await last.lacksKeys(), false);
  last.stopSession();
});

test("too many tries, no connection and a human check: each in words, the first two tried again on this page", async () => {
  await someoneElse();
  const refusals: [string, () => Response | Promise<Response>, RegExp, boolean][] = [
    ["rate", () => hub.json(429, { error: "rate", message: "slow down", retry_after_ms: 3_400_000 }), /Too many tries from this network\. Try again in 57 min\./, true],
    ["offline", () => Promise.reject(new TypeError("Failed to fetch")), /Droppen could not be reached/, true],
    ["human", () => hub.json(403, { error: "turnstile_required", message: "prove it" }), /a human check that this page cannot show\. Sign in another way\./, false],
  ];
  for (const [name, refuse, says, again] of refusals) {
    meddle = (what) => (what === LOOK ? refuse() : undefined);
    await open(link(hub.sendLink()));
    await until(() => says.test(container.textContent!), name);
    assert.doesNotMatch(container.textContent!, /slow down|prove it/);
    assert.equal(at("link-retry") !== null, again, name);
    if (name === "rate") assert.equal((at("link-retry") as HTMLButtonElement).disabled, true);
    if (name === "offline") {
      meddle = null;
      await click(at("link-retry"));
      await until(() => at("link-sign-in"), "the question after all");
    }
    await close();
  }
});

test("loaded again, the page holds the link no more and says to open it again", async () => {
  await open(link(hub.sendLink()));
  await until(() => at("link-sign-in"), "the question");
  // The page loaded again: its address and its history entry as they are, its memory gone.
  const state: unknown = window.history.state;
  assert.equal(window.location.href, "http://localhost/signin");
  await close();
  boot.forgetSignInLink();
  window.history.replaceState(state, "", "/signin");
  root = createRoot(container);
  await act(async () =>
    root!.render(
      <I18nextProvider i18n={i18n}>
        <QueryClientProvider client={new QueryClient()}>
          <CloudApp store={new MemoryKeyStore()} keyReadRetryMs={[0]}>
            <div />
          </CloudApp>
        </QueryClientProvider>
      </I18nextProvider>,
    ),
  );
  await until(() => at("link-lost"), "open it again");
  assert.equal(heading(), "open the link in the e-mail again");
  await click(at("link-back"));
  await until(() => at("signin-help"), "the sign-in page");
  assert.equal(boot.lostSignInLink(), false, "and it is said once");
});

test("another link opened in the same tab: the page is about that one", async () => {
  await open(link(hub.sendLink("first@example.test")));
  await until(() => at("link-address")?.textContent === "first@example.test", "the first");
  window.history.replaceState(window.history.state, "", link(hub.sendLink("second@example.test")));
  await act(async () => boot.captureSignInLink(window.location, window.history));
  await until(() => at("link-address")?.textContent === "second@example.test", "the second");
});

test("the token is nowhere but in this page's memory: not on the address, in the history, in either storage, in the key store, or in any request but the two about it", async () => {
  await someoneElse();
  const token = hub.sendLink();
  sent = [];
  const written: string[] = [];
  const stores = [localStorage, sessionStorage];
  const setItem = Object.getPrototypeOf(localStorage).setItem as Storage["setItem"];
  Object.getPrototypeOf(localStorage).setItem = function (this: Storage, k: string, v: string) {
    written.push(`${k}=${v}`);
    return setItem.call(this, k, v);
  };
  const logged: string[] = [];
  const say = { log: console.log, info: console.info, warn: console.warn, error: console.error, debug: console.debug };
  for (const k of Object.keys(say) as (keyof typeof say)[]) console[k] = (...args: unknown[]) => void logged.push(args.map(String).join(" "));
  const addresses: string[] = [];
  const kept = new MemoryKeyStore();
  const put: unknown[] = [];
  const update = kept.update.bind(kept);
  kept.update = ((read, change) => update(read, (seen) => {
    const next = change(seen);
    put.push(next);
    return next;
  })) as typeof kept.update;
  const look = () => {
    addresses.push(window.location.href, JSON.stringify(window.history.state));
    return true;
  };
  try {
    await open(link(token), kept);
    look();
    await until(() => look() && at("link-sign-in"), "the question");
    await click(at("link-sign-in"));
    await until(() => look() && heading() === "add this browser to your account", "waiting to be let in");
  } finally {
    Object.assign(console, say);
    Object.getPrototypeOf(localStorage).setItem = setItem;
  }
  assert.ok(put.length > 0 && written.length > 0 && addresses.length > 4, "there is something to look through");
  const said = (value: unknown): string => JSON.stringify(value, (_k, v: unknown) => (v instanceof Uint8Array ? [...v] : v)) ?? "";
  const places: Record<string, string> = {
    addresses: addresses.join("\n"),
    "written to storage": written.join("\n"),
    "in storage": stores.map((s) => Object.entries({ ...s }).join("\n")).join("\n"),
    "key store": said(put),
    console: logged.join("\n"),
    page: container.innerHTML,
    "other requests": said(sent.filter((r) => r.what !== LOOK && r.what !== REDEEM)),
  };
  const secret = token.split(".")[1]!;
  for (const [where, text] of Object.entries(places)) assert.ok(!text.includes(secret), where);
  assert.equal(said(sent.filter((r) => r.what === LOOK || r.what === REDEEM)).split(secret).length - 1, 2, "the two that carry it, which shows it would be found");
  assert.equal(boot.pendingSignInLink(), null, "and forgotten once used");
});

test("which window signs in is said to everyone, and an app's own window is pointed out before the button", async () => {
  const { inAppWindow } = await import("../src/features/cloud/sign-in-link.js");
  const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko)";
  const ANDROID = "Mozilla/5.0 (Linux; Android 15; Pixel 9";
  const inApp: [string, string][] = [
    ["an Android web view", `${ANDROID}; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/141.0.0.0 Mobile Safari/537.36`],
    ["an iPhone web view", `${IPHONE} Mobile/15E148`],
    ["an app that names itself", `${IPHONE} Version/18.6 Mobile/15E148 Safari/604.1 MicroMessenger/8.0`],
  ];
  const browsers: [string, string][] = [
    ["Safari", `${IPHONE} Version/18.6 Mobile/15E148 Safari/604.1`],
    ["Chrome on an iPhone", `${IPHONE} CriOS/141.0.0.0 Mobile/15E148 Safari/604.1`],
    ["Chrome", `${ANDROID}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Mobile Safari/537.36`],
    ["a Mac's Safari", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.6 Safari/605.1.15"],
  ];
  for (const [who, ua] of inApp) assert.equal(inAppWindow(ua, false), true, who);
  for (const [who, ua] of browsers) assert.equal(inAppWindow(ua, false), false, who);
  assert.equal(inAppWindow(`${IPHONE} Mobile/15E148`, true), false, "Droppen on the home screen is no other app");
  const was = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  const as = (userAgent: string) => Object.defineProperty(globalThis, "navigator", { configurable: true, value: { userAgent, maxTouchPoints: 5, platform: "iPhone", language: "en" } });
  try {
    as(browsers[0]![1]);
    await open(link(hub.sendLink()));
    await until(() => at("link-sign-in"), "the question");
    assert.match(at("link-window")!.textContent!, /^This signs in the browser you are looking at: iPhone · Safari\./);
    assert.equal(at("link-in-app"), null);
    assert.match(container.textContent!, /press and hold the link/, "a phone is told how to open it elsewhere all the same");
    assert.equal(at("link-sign-in")!.textContent, "sign in");
    await close();
    as(inApp[1]![1]);
    await open(link(hub.sendLink()));
    await until(() => at("link-sign-in"), "the question");
    const text = container.textContent!;
    assert.ok(text.indexOf(at("link-in-app")!.textContent!) < text.indexOf("sign in here anyway"));
    assert.equal(at("link-sign-in")!.textContent, "sign in here anyway");
  } finally {
    if (was) Object.defineProperty(globalThis, "navigator", was);
  }
});
