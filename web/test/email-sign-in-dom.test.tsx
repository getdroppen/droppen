// Asking for a link to sign in with (`features/cloud/email-sign-in.tsx`),
// from "Can't sign in?" on the sign-in page, in a real DOM.
//
// What these pin above all: the way in is there only where the hub says it
// sends links, and without it the page is what it always was; and the page
// tells nobody whether an address has an account — whoever's is typed, it
// reads exactly alike, and asks the hub one thing.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach, beforeEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document, container } = installJsdom();
const meta = document.createElement("meta");
meta.name = "droppen-hub";
// The app's own host is another than the hub's, as it is where the app is served as static files.
meta.content = "wss://hub.test";
document.head.appendChild(meta);
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { default: i18n } = await import("./i18n-all.js");
const { HubApi, saveSession, clearSession } = await import("../src/lib/hub/api.js");
const { tellOtherPages } = await import("../src/lib/hub/account/life.js");
const { AuthScreen } = await import("../src/features/cloud/auth-screen.js");
type SignInLinks = import("../src/features/cloud/email-sign-in.js").SignInLinks;

const LANGS = ["en", "zh-CN", "zh-TW", "ja"] as const;
const TOKEN = "v1.AbC-123.1790000000000.tagTAG_-9";
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

/** What the hub says of itself, asked by the page's own `fetch`; and what was asked so. */
let discovery: () => Response | Promise<Response> = () => json(200, { email_sign_in: true });
let discovered: string[] = [];
const originalFetch = globalThis.fetch;
globalThis.fetch = (async (input: RequestInfo | URL) => {
  discovered.push(String(input));
  return discovery();
}) as typeof fetch;
after(() => {
  globalThis.fetch = originalFetch;
});

interface Sent {
  path: string;
  body: unknown;
}
/** A hub that takes every request for a link as the real one does (`202`, whoever asks for whom), unless told otherwise. */
function hub(answer: (n: number) => Response | Promise<Response> = () => json(202, { expires_in_ms: 900_000 })) {
  const sent: Sent[] = [];
  const api = new HubApi("https://hub.test", (async (input: string | URL | Request, init?: RequestInit) => {
    const request = input instanceof Request ? input : new Request(String(input), init);
    const raw = await request.text();
    sent.push({ path: `${request.method} ${new URL(request.url).pathname}`, body: raw ? JSON.parse(raw) : null });
    return answer(sent.length);
  }) as never);
  return { api, sent };
}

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
const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
const type = (id: string, value: string) =>
  act(async () => {
    const input = at(id) as HTMLInputElement;
    setValue.call(input, value);
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
const disabled = (id: string) => (at(id) as HTMLButtonElement).disabled;
const heading = () => container.querySelector("h1")?.textContent;
/** The page as it is, without what the person typed themselves and the ids React numbers. */
const page = (email = "") => (email ? container.innerHTML.replaceAll(email, "<typed>") : container.innerHTML).replace(/_r_\w+_/g, "<id>");

/** What the page around the screen would do for a link. */
function surroundings(over: Partial<SignInLinks> = {}) {
  const did: string[] = [];
  const links: SignInLinks = {
    open: async () => assert.fail("nothing is kept to open"),
    onLink: (token) => void did.push(`link ${token}`),
    onHere: () => void did.push("here"),
    ...over,
  };
  return { links, did };
}

let root: ReturnType<typeof createRoot> | null = null;
const gone = async () => {
  await act(async () => root?.unmount());
  root = null;
};
beforeEach(async () => {
  discovery = () => json(200, { email_sign_in: true });
  discovered = [];
  localStorage.clear();
  await act(async () => void (await i18n.changeLanguage("en")));
});
afterEach(gone);

async function open(api: InstanceType<typeof HubApi>, links?: SignInLinks) {
  await gone();
  root = createRoot(container);
  await act(async () => root!.render(<AuthScreen api={api} links={links} onSignedIn={() => assert.fail("nobody signs in here")} />));
}
/** Through "Can't sign in?" to asking for a link. */
async function toAsking(api: InstanceType<typeof HubApi>, links: SignInLinks) {
  await open(api, links);
  await until(() => at("signin-by-link"), "the way in");
  await click(at("signin-help-toggle"));
  await click(at("signin-by-link"));
  await until(() => at("link-email"), "where the link goes");
}
async function toSent(api: InstanceType<typeof HubApi>, links: SignInLinks, email = "someone@example.test") {
  await toAsking(api, links);
  await type("link-email", email);
  await click(at("link-send"));
  await until(() => at("link-sent"), "check your e-mail");
}

test("no way in unless the hub says `true`: an older hub, one that sends none, any other value and no answer leave the page as it always was, in every language", async () => {
  const { links } = surroundings();
  const answers: [string, () => Response | Promise<Response>][] = [
    ["an older hub", () => json(200, { app: null })],
    ["off", () => json(200, { email_sign_in: false })],
    ["a word", () => json(200, { email_sign_in: "true" })],
    ["no document", () => json(404, {})],
    ["no answer", () => Promise.reject(new TypeError("Failed to fetch"))],
    ["never an answer", () => new Promise(() => undefined)],
  ];
  for (const lng of LANGS) {
    await act(async () => void (await i18n.changeLanguage(lng)));
    // The page with nothing around it that does links at all.
    await open(hub().api);
    const always = page();
    assert.equal(discovered.length, 0, "and it asks nothing");
    assert.ok(at("signin-help-body")!.textContent!.includes(i18n.t("Droppen cannot reset it by e-mail yet. A device where you are already signed in keeps working. If you also have a passkey, sign in with that.")));
    for (const [name, answer] of answers) {
      discovery = answer;
      await open(hub().api, links);
      await act(async () => sleep(20));
      assert.equal(page(), always, `${name} (${lng})`);
    }
    discovered = [];
  }
  discovery = () => json(200, { email_sign_in: true });
  await open(hub().api, links);
  await until(() => at("signin-by-link"), "with it, there is one");
});

test("it is the hub that is asked, not the page's own host; and the form is there before it answers", async () => {
  // (What the hub said last stands until it says otherwise: here, that it sends none.)
  discovery = () => json(200, {});
  await open(hub().api, surroundings().links);
  await act(async () => sleep(20));
  discovered = [];
  let answers: (r: Response) => void = () => undefined;
  discovery = () => new Promise((resolve) => (answers = resolve));
  await open(hub().api, surroundings().links);
  assert.deepEqual(discovered, ["https://hub.test/.well-known/droppen-hub"]);
  assert.ok(at("auth-email"), "drawn already");
  assert.equal(document.activeElement, at("auth-email"));
  await type("auth-email", "someone@example.test");
  assert.equal(at("signin-by-link"), null);
  await act(async () => answers(json(200, { email_sign_in: true })));
  await until(() => at("signin-by-link"), "the way in");
  assert.equal((at("auth-email") as HTMLInputElement).value, "someone@example.test", "what was typed stays");
});

test("what the way in says: a link signs in, the password stays, and a new browser sees no sessions by that alone", async () => {
  await open(hub().api, surroundings().links);
  await until(() => at("signin-by-link"), "the way in");
  const said = at("signin-help-body")!.textContent!;
  for (const part of [/a link that signs you in/, /does not change your password/, /does not open your sessions in a new browser/, /a browser or phone already in your account has to let it in/, /recovery words can, after 24 hours/]) assert.match(said, part);
  assert.doesNotMatch(said, /cannot reset it by e-mail/);
  assert.doesNotMatch(said, /new password|reset your password|choose a password/i);
});

test("whoever's address is typed — one with an account, one without, one never confirmed — the page reads exactly alike and the hub is asked one thing", async () => {
  const people = ["someone@example.test", "nobody@example.test", "unconfirmed@example.test"];
  for (const lng of LANGS) {
    await act(async () => void (await i18n.changeLanguage(lng)));
    const pages = new Set<string>();
    for (const email of people) {
      const { api, sent } = hub();
      await toSent(api, surroundings().links, email);
      pages.add(page(email).replace(/\d+ ?(s|秒)/, "<left>"));
      assert.deepEqual(sent, [{ path: "POST /v1/login/email", body: { email } }]);
    }
    assert.equal(pages.size, 1, lng);
  }
  // Were the hub to give it away, the page still would not say so.
  const { api } = hub(() => json(202, { expires_in_ms: 1, sent: false, message: "no account has this address" }));
  await act(async () => void (await i18n.changeLanguage("en")));
  await toSent(api, surroundings().links, people[1]);
  assert.match(container.textContent!, /If this address has a Droppen account, a link is on its way\./);
  assert.doesNotMatch(container.textContent!, /no account has/);
});

test("the address typed to sign in with comes along, and goes back as it was changed", async () => {
  await open(hub().api, surroundings().links);
  await until(() => at("signin-by-link"), "the way in");
  await type("auth-email", "typed@example.test");
  await click(at("signin-by-link"));
  await until(() => at("link-email"), "where the link goes");
  assert.equal((at("link-email") as HTMLInputElement).value, "typed@example.test");
  await type("link-email", "changed@example.test");
  await click(at("link-back"));
  assert.equal((at("auth-email") as HTMLInputElement).value, "changed@example.test");
});

test("another link after a minute, by the hub's clock when it says one; the words before stay", async (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: 1_790_000_000_000 });
  const tick = async (ms: number) => {
    t.mock.timers.tick(ms);
    await act(async () => sleep(1_050));
  };
  const { api, sent } = hub((n) => (n === 3 ? json(429, { error: "rate", message: "slow down", retry_after_ms: 1_200_000 }) : json(202, { expires_in_ms: 900_000 })));
  await toSent(api, surroundings().links);
  assert.equal(disabled("link-again"), true);
  assert.equal(at("link-again")!.textContent, "send another link in 60 s");
  assert.match(container.textContent!, /The one before keeps working\./);
  assert.match(container.textContent!, /Look in the spam folder/);
  await tick(59_000);
  assert.equal(disabled("link-again"), true);
  assert.equal(at("link-again")!.textContent, "send another link in 1 s");
  await tick(1_000);
  assert.equal(at("link-again")!.textContent, "send another link");
  await click(at("link-again"));
  await until(() => sent.length === 2, "sent again");
  await until(() => /sent again/.test(at("link-sent")!.textContent!), "and said");
  assert.equal(disabled("link-again"), true, "the minute starts over");
  await tick(60_000);
  await click(at("link-again"));
  await until(() => /Too many tries from this network\. Try again in 20 min\./.test(container.textContent!), "held back");
  assert.ok(at("link-sent"), "what was said stays");
  assert.equal(at("link-again")!.textContent, "send another link in 20 min");
  assert.doesNotMatch(container.textContent!, /slow down/);
  // Nor for another address: it is the network that is held back.
  await click(at("link-other-address"));
  await type("link-email", "another@example.test");
  assert.equal(disabled("link-send"), true);
  await tick(1_200_000);
  assert.equal(disabled("link-send"), false);
});

test("a wrong address is corrected at once: the minute is the other address's", async () => {
  const { api, sent } = hub();
  await toSent(api, surroundings().links, "mistyped@example.test");
  await click(at("link-other-address"));
  assert.equal(disabled("link-send"), true, "the same one waits");
  await type("link-email", "someone@example.test");
  assert.equal(disabled("link-send"), false);
  await click(at("link-send"));
  await until(() => at("link-sent")?.textContent?.includes("someone@example.test"), "sent there");
  assert.doesNotMatch(at("link-sent")!.textContent!, /sent again/);
  assert.equal(sent.length, 2);
});

test("switched off as the link is asked for: back to the sign-in page, which says so and offers it no more", async () => {
  const { api } = hub(() => json(403, { error: "email_sign_in_off", message: "this hub does not send sign-in links" }));
  await toAsking(api, surroundings().links);
  await type("link-email", "someone@example.test");
  discovery = () => json(200, {});
  await click(at("link-send"));
  await until(() => at("links-off"), "said");
  assert.equal(at("links-off")!.textContent, "Signing in by e-mail is switched off for now. Sign in another way.");
  assert.equal(at("signin-by-link"), null);
  assert.match(at("signin-help-body")!.textContent!, /Droppen cannot reset it by e-mail yet\./);
  assert.doesNotMatch(container.textContent!, /this hub does not send/);
});

test("a human check, an address it does not take and no connection: each in words, on the form", async () => {
  const refusals: [Response | Error, RegExp][] = [
    [json(403, { error: "turnstile_required", message: "prove it" }), /Droppen asks for a human check that this page cannot show\. Sign in another way\./],
    [json(400, { error: "bad_request", message: "email: not one" }), /Droppen did not accept that e-mail address/],
    [new TypeError("Failed to fetch"), /Droppen could not be reached/],
  ];
  for (const [answer, says] of refusals) {
    const { api } = hub(() => (answer instanceof Error ? Promise.reject(answer) : answer));
    await toAsking(api, surroundings().links);
    await type("link-email", "someone@example.test");
    await click(at("link-send"));
    await until(() => container.querySelector('[role="alert"]'), String(says));
    assert.match(container.querySelector('[role="alert"]')!.textContent!, says);
    assert.ok(at("link-email"), "to try again");
  }
});

test("the link pasted into this window goes to its page, whatever host it is on, and leaves the field", async () => {
  const { links, did } = surroundings();
  await toSent(hub().api, links);
  const field = at("link-paste") as HTMLInputElement;
  assert.equal(field.autocomplete, "off");
  assert.equal(field.form!.getAttribute("autocomplete"), "off");
  await type("link-paste", "https://my.example.test/verify");
  await click(at("link-paste-go"));
  assert.match(container.querySelector('[role="alert"]')!.textContent!, /That is not the link from the e-mail/);
  assert.equal(field.value, "");
  assert.deepEqual(did, []);
  await type("link-paste", `https://another.example.test/signin#t=${TOKEN}`);
  await click(at("link-paste-go"));
  assert.deepEqual(did, [`link ${TOKEN}`]);
  assert.equal(field.value, "");
  assert.doesNotMatch(container.innerHTML, /AbC-123/);
});

test("in the window a computer's settings opened: it is said that it closes, and what then; elsewhere nothing of it", async () => {
  await toSent(hub().api, surroundings({ popup: true }).links);
  assert.match(at("link-popup-note")!.textContent!, /This window closes after 15 minutes\. Then start again on the device that opened it: once you have signed in here, you stay signed in\./);
  await toSent(hub().api, surroundings().links);
  assert.equal(at("link-popup-note"), null);
});

test("signed in in another tab of this browser: this page says so and does not go on by itself until the browser is in the account", async () => {
  let opened = 0;
  let standing = "absent";
  const account = { refusal: null, forked: null, get standing() { return standing; }, lacksKeys: async () => false, stopSession: () => void stopped++ };
  let stopped = 0;
  const { links, did } = surroundings({ open: async () => (opened++, account as never) });
  await toSent(hub().api, links);
  // The other tab signs in: the session appears, and the tabs hear of it.
  saveSession({ account: "a-1", token: "ds-1", expiresMs: Date.now() + 60_000, device: "d-1" });
  window.dispatchEvent(new window.StorageEvent("storage", { key: "rh.hub.session" }));
  await until(() => at("link-elsewhere"), "said");
  assert.equal(heading(), "you signed in in another tab");
  assert.equal(document.activeElement, container.querySelector("h1"));
  await until(() => opened === 1 && stopped === 1, "looked, once");
  assert.deepEqual(did, [], "it waits to be let in there: two pages asking for one device's keys would take each other's");
  // A page that nobody hurries asks nothing on its own.
  await act(async () => sleep(150));
  assert.equal(opened, 1);
  clearSession();
  window.dispatchEvent(new window.StorageEvent("storage", { key: "rh.hub.session" }));
  await until(() => at("link-sent"), "signed out there again: back to waiting for the link");
  assert.deepEqual(did, []);
});

test("a sign-in that is over is asked about once, not again and again; one that cannot be told is asked about again", async () => {
  const { AccountError } = await import("../src/lib/hub/account.js");
  const { HubApiError } = await import("../src/lib/hub/api.js");
  const tries = async (error: unknown) => {
    let opened = 0;
    const warned: unknown[] = [];
    const warn = console.warn;
    console.warn = (...args: unknown[]) => void warned.push(args);
    try {
      await toSent(hub().api, surroundings({ open: () => (opened++, Promise.reject(error)) }).links);
      saveSession({ account: "a-1", token: "ds-1", expiresMs: Date.now() + 60_000, device: "d-1" });
      window.dispatchEvent(new window.StorageEvent("storage", { key: "rh.hub.session" }));
      await until(() => opened === 1, "looked");
      await act(async () => sleep(30));
    } finally {
      console.warn = warn;
      clearSession();
      await gone();
    }
    // A look that failed is said in the console, and put off to be tried again (`sign-in-elsewhere.test.ts`).
    return warned.length > 0;
  };
  assert.equal(await tries(new AccountError("refused", "sign in again")), false);
  assert.equal(await tries(new HubApiError(401, "unauthorized", "")), false);
  assert.equal(await tries(new TypeError("Failed to fetch")), true);
});

test("and goes on as soon as the browser is in: told by the other tab, or by the person who closed it", async () => {
  const account = { refusal: null, forked: null, standing: "active", lacksKeys: async () => false, stopSession: () => undefined };
  const inIt = surroundings({ open: async () => account as never });
  await toSent(hub().api, inIt.links);
  saveSession({ account: "a-1", token: "ds-1", expiresMs: Date.now() + 60_000, device: "d-1" });
  tellOtherPages();
  await until(() => inIt.did.length > 0, "on it goes");
  assert.deepEqual(inIt.did, ["here"]);
  clearSession();
  const not = surroundings({ open: async () => ({ ...account, standing: "absent" }) as never });
  await toSent(hub().api, not.links);
  saveSession({ account: "a-1", token: "ds-1", expiresMs: Date.now() + 60_000, device: "d-1" });
  tellOtherPages();
  await until(() => at("link-elsewhere-here"), "the way on for who closed that tab");
  await click(at("link-elsewhere-here"));
  assert.deepEqual(not.did, ["here"]);
});

test("every control can be reached and named: fields with labels, one title, and what changes said to a screen reader", async () => {
  await toSent(hub().api, surroundings({ popup: true }).links);
  assert.equal(container.querySelectorAll("h1").length, 1);
  assert.equal(document.activeElement, container.querySelector("h1"), "the step that came starts at its title");
  assert.equal(at("link-sent")!.getAttribute("role"), "status");
  for (const input of container.querySelectorAll("input")) assert.ok(input.closest("label")?.textContent, "a field with its label");
  for (const button of container.querySelectorAll("button")) assert.ok(button.textContent || button.getAttribute("aria-label"), "a button with its name");
});
