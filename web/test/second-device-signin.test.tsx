// The sign-in page once a sign-in did not go through
// (`features/cloud/auth-screen.tsx`): it says what to try next, and "Can't
// sign in?" holds the two ways a person is stuck and what helps.
//
// What these pin above all: the page tells nobody whether an address has an
// account, or how that account signs in. An address with no account, an
// account with passkeys alone and an account with another password read
// exactly alike — the whole page, word for word and element for element, in
// every language — even were the hub's own message to differ; and the page
// asks the hub nothing more about the address than the sign-in itself.
//
// A real DOM (jsdom), the real `HubApi` over a hub of the test's own, and a
// passkey prompt the test closes.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

/** What the browser's passkey prompt does next. */
let prompt: () => Promise<unknown> = async () => null;
Object.assign(globalThis, { PublicKeyCredential: function PublicKeyCredential() {} });
Object.defineProperty(window.navigator, "credentials", { configurable: true, value: { create: async () => null, get: () => prompt() } });
Object.defineProperty(globalThis, "navigator", { configurable: true, value: window.navigator });

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { default: i18n } = await import("./i18n-all.js");
const { HubApi } = await import("../src/lib/hub/api.js");
const { forgetJoinCodesAnswer, noteJoinCodes } = await import("../src/lib/hub/join-codes.js");
const { webAuthnAvailable } = await import("../src/lib/hub/passkey.js");
const { AuthScreen } = await import("../src/features/cloud/auth-screen.js");
const { AccountButton, DevicesButton } = await import("../src/features/cloud/devices-nav.js");
const { renderToStaticMarkup } = await import("react-dom/server");

const LANGS = ["en", "zh-CN", "zh-TW", "ja"] as const;

/** Three people who cannot sign in, and what the hub knows of each — which the page must never tell. */
const PEOPLE = [
  { who: "no such account", email: "nobody@example.com", hubSays: "no account has this address" },
  { who: "passkeys alone", email: "passkey-only@example.com", hubSays: "this account has no password" },
  { who: "another password", email: "typo@example.com", hubSays: "wrong password" },
] as const;

interface Sent {
  path: string;
  body: unknown;
}

/**
 * A hub that refuses every sign-in as the real one does (docs/hub-api/http.md:
 * `401 bad_login`, whatever the reason) — but with a message that gives the
 * reason away, which the real one never does: a page that repeated the hub's
 * words would show it.
 */
function hub() {
  const sent: Sent[] = [];
  const answer = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  const fetch = async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const request = input instanceof Request ? input : new Request(String(input), init);
    const raw = await request.text();
    const path = new URL(request.url).pathname;
    const body = raw ? (JSON.parse(raw) as { email?: string }) : null;
    sent.push({ path, body });
    if (path === "/v1/login") return answer(401, { error: "bad_login", message: PEOPLE.find((p) => p.email === body?.email)?.hubSays ?? "?" });
    if (path === "/v1/passkeys/login/options") return answer(200, { challenge: "AQ", options: { challenge: "AQ", rpId: "hub.test", allowCredentials: [], timeout: 60_000 } });
    return answer(404, { error: "not_found", message: path });
  };
  return { api: new HubApi("https://hub.test", fetch as never), sent, fetch };
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check: () => boolean, what: string): Promise<void> {
  const end = Date.now() + 5_000;
  while (!check()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await act(async () => sleep(10));
  }
}
const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const click = (el: Element | null) => act(async () => void el!.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
const type = (id: string, value: string) =>
  act(async () => {
    const input = at(id) as HTMLInputElement;
    setValue.call(input, value);
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  });

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  prompt = async () => null;
});

async function open(api: InstanceType<typeof HubApi>, lng: string) {
  await act(async () => root?.unmount());
  await act(async () => void (await i18n.changeLanguage(lng)));
  root = createRoot(container);
  await act(async () => root!.render(<AuthScreen api={api} onSignedIn={() => assert.fail("nobody signs in here")} />));
}

/** The page as it is, without what the person typed themselves and the ids React numbers. */
function page(email: string): string {
  return container.innerHTML.replaceAll(email, "<typed>").replace(/_r_\w+_/g, "<id>");
}

test("a password that does not sign in: an unknown address, an account with passkeys alone and a wrong password read exactly alike, in every language", async () => {
  assert.equal(webAuthnAvailable(), true, "a browser with passkeys, as most are");
  for (const lng of LANGS) {
    const pages = new Map<string, { shut: string; opened: string }>();
    for (const { who, email } of PEOPLE) {
      const { api, sent } = hub();
      await open(api, lng);
      await click(at("use-password"));
      await type("auth-email", email);
      await type("auth-password", "not the right one");
      await click(at("password-submit"));
      await until(() => at("signin-next") !== null, `${who} (${lng}): what to do next`);
      const shut = page(email);
      await click(at("signin-next-help"));
      assert.equal(at("signin-help-body")!.hidden, false, "the way there opens the help");
      pages.set(who, { shut, opened: page(email) });
      assert.deepEqual(sent, [{ path: "/v1/login", body: { email, password: "not the right one" } }], "one sign-in, and nothing else asked about the address");
      for (const p of PEOPLE) assert.ok(!container.textContent!.includes(p.hubSays), `${who} (${lng}): never the hub's own words`);
    }
    const [first, ...others] = PEOPLE.map((p) => pages.get(p.who)!);
    for (const other of others) assert.deepEqual(other, first, lng);
  }
});

test("a passkey prompt closed: what to do next, the same whatever address is in the field, which the hub is not told", async () => {
  prompt = async () => {
    throw new DOMException("closed", "NotAllowedError");
  };
  for (const lng of LANGS) {
    const pages = new Set<string>();
    for (const email of [...PEOPLE.map((p) => p.email), ""]) {
      const { api, sent } = hub();
      await open(api, lng);
      if (email) await type("auth-email", email);
      await click(at("passkey-signin"));
      await until(() => at("signin-next") !== null, `${email || "no address"} (${lng}): what to do next`);
      assert.ok(at("passkey-cancelled"), "the prompt closed, said as before");
      assert.ok(!JSON.stringify(sent).includes("@"), "a passkey sign-in names no address");
      pages.add(email ? page(email).replaceAll('value="<typed>"', 'value=""') : page("(none)"));
    }
    assert.equal(pages.size, 1, lng);
  }
});

test("what to do next speaks of accounts in general, never of this one", async () => {
  const { api } = hub();
  await open(api, "en");
  await click(at("use-password"));
  await type("auth-email", PEOPLE[1].email);
  await type("auth-password", "not the right one");
  await click(at("password-submit"));
  await until(() => at("signin-next") !== null, "what to do next");
  assert.ok(container.textContent!.includes("wrong e-mail or password"));
  assert.equal(at("signin-next")!.textContent, "An account made with a passkey has no password until one is set. See what to do");
  assert.doesNotMatch(at("signin-next")!.textContent + at("signin-help")!.textContent!, /this (account|address|e-mail)|your account (has|uses)/i);
});

test("“Can't sign in?”: folded until asked for, then a passkey elsewhere and a forgotten password, each with what helps", async () => {
  const { api } = hub();
  await open(api, "en");
  const toggle = at("signin-help-toggle")!;
  assert.equal(toggle.textContent, "Can't sign in?");
  assert.equal(toggle.getAttribute("aria-expanded"), "false");
  assert.equal(at("signin-help-body")!.hidden, true);
  assert.equal(at("signin-next"), null, "nothing failed yet");
  await click(toggle);
  assert.equal(toggle.getAttribute("aria-expanded"), "true");
  assert.equal(at("signin-help-body")!.hidden, false);
  assert.equal(toggle.getAttribute("aria-controls"), at("signin-help-body")!.id);
  const said = at("signin-help-body")!.textContent!;
  assert.ok(said.includes("On a device where you are already signed in, open my devices → my account and set a password (or add a passkey), then sign in here with it."), said);
  assert.ok(said.includes("Droppen cannot reset it by e-mail yet. A device where you are already signed in keeps working."), said);
  await click(toggle);
  assert.equal(at("signin-help-body")!.hidden, true);
});

test("the way it gives shows the icons a phone's top bar has in place of the names, each before its name, in every language", async () => {
  const { api } = hub();
  const drawing = (html: string) => /<svg[^>]*>(.*?)<\/svg>/.exec(html)?.[1];
  const bar = [<DevicesButton key="devices" />, <AccountButton key="account" />].map((button) => drawing(renderToStaticMarkup(button)));
  assert.ok(bar[0] && bar[1] && bar[0] !== bar[1]);
  for (const lng of LANGS) {
    await open(api, lng);
    const places = [...at("signin-help-body")!.querySelectorAll("svg")].map((svg) => ({ icon: svg.innerHTML, name: svg.parentElement!.textContent }));
    assert.deepEqual(places.map((p) => p.name), [i18n.t("my devices"), i18n.t("my account")], lng);
    assert.deepEqual(places.map((p) => drawing(`<svg>${p.icon}</svg>`)), bar, lng);
  }
});

test("signing up shows no sign-in help, and changing how to sign in puts away what the last try said", async () => {
  prompt = async () => {
    throw new DOMException("closed", "NotAllowedError");
  };
  const { api } = hub();
  await open(api, "en");
  await click(at("passkey-signin"));
  await until(() => at("signin-next") !== null, "what to do next");
  await click(at("use-password"));
  assert.equal(at("signin-next"), null, "it was about the passkey");
  const tab = (name: string) => [...container.querySelectorAll('[role="tab"]')].find((t) => t.textContent === name)!;
  await click(tab("sign up"));
  assert.equal(at("signin-help"), null);
  await click(tab("sign in"));
  assert.ok(at("signin-help"));
});

const PHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";
/** `work`, on a phone. */
async function onPhone(work: () => Promise<void>): Promise<void> {
  const was = window.navigator.userAgent;
  Object.defineProperty(window.navigator, "userAgent", { configurable: true, value: PHONE });
  try {
    await work();
  } finally {
    Object.defineProperty(window.navigator, "userAgent", { configurable: true, value: was });
    await act(async () => forgetJoinCodesAnswer());
  }
}
/** {@link hub}, which answers what a phone asks about join codes with `status` (`null`: it cannot be reached). */
function hubTaking(status: number | null, error = "?") {
  const sent: Sent[] = [];
  const base = hub();
  const fetch = async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const request = input instanceof Request ? input : new Request(String(input), init);
    const raw = await request.clone().text();
    const path = new URL(request.url).pathname;
    sent.push({ path, body: raw ? JSON.parse(raw) : null });
    if (path !== "/v1/join-codes/look") return base.fetch(request);
    if (status === null) throw new TypeError("Failed to fetch");
    return new Response(JSON.stringify({ error, message: error }), { status, headers: { "content-type": "application/json" } });
  };
  return { api: new HubApi("https://hub.test", fetch as never), sent };
}

test("on a phone, a hub that takes join codes: the help says first to scan one, asked for once it is opened and with nothing of what was typed", () =>
  onPhone(async () => {
    const { api, sent } = hubTaking(400, "bad_request");
    for (const lng of LANGS) {
      await open(api, lng);
      await type("auth-email", PEOPLE[0].email);
      assert.equal(at("signin-help-body")!.hidden, true);
      const before = sent.length;
      await act(async () => sleep(5));
      assert.equal(sent.length, before, "nothing is asked before the help is opened");
      await click(at("signin-help-toggle"));
      await until(() => at("signin-help-phone") !== null, `${lng}: the QR code's way`);
      assert.equal(at("signin-help-body")!.firstElementChild, at("signin-help-phone"));
      assert.ok(at("signin-help-phone")!.textContent!.includes(i18n.t("show the QR code")), lng);
    }
    assert.deepEqual(sent, [{ path: "/v1/join-codes/look", body: { token: "" } }], "asked once for all of the page's life");
  }));

test("on a phone, a hub that takes none, or does not say: the help reads as it does anywhere", () =>
  onPhone(async () => {
    const { api } = hub();
    await open(api, "en");
    const help = () => page("(none)").slice(page("(none)").indexOf('data-testid="signin-help-body"'));
    await act(async () => noteJoinCodes("", false));
    await click(at("signin-help-toggle"));
    const asBefore = help();
    for (const [status, error] of [[403, "join_codes_off"], [404, "not_found"], [500, "internal"], [null, ""]] as const) {
      await act(async () => forgetJoinCodesAnswer());
      const taking = hubTaking(status, error);
      await open(taking.api, "en");
      await click(at("signin-help-toggle"));
      await until(() => taking.sent.length === 1, "the hub to be asked");
      await act(async () => sleep(5));
      assert.equal(help(), asBefore, `${status} ${error}`);
    }
  }));

test("on a phone too, the three who cannot sign in read exactly alike, before and after the help is opened", () =>
  onPhone(async () => {
    for (const lng of LANGS) {
      const pages = new Set<string>();
      for (const { email } of PEOPLE) {
        await act(async () => forgetJoinCodesAnswer());
        const { api, sent } = hubTaking(400, "bad_request");
        await open(api, lng);
        await click(at("use-password"));
        await type("auth-email", email);
        await type("auth-password", "not the right one");
        await click(at("password-submit"));
        await until(() => at("signin-next") !== null, "what to do next");
        const shut = page(email);
        await click(at("signin-next-help"));
        await until(() => at("signin-help-phone") !== null, "the QR code's way");
        pages.add(`${shut}\n${page(email)}`);
        assert.deepEqual(sent, [{ path: "/v1/login", body: { email, password: "not the right one" } }, { path: "/v1/join-codes/look", body: { token: "" } }]);
      }
      assert.equal(pages.size, 1, lng);
    }
  }));
