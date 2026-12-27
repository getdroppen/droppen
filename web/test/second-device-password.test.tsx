// An account made with a passkey has no password, so a phone its passkey does
// not sync to has no way in. The page that sends a person to that phone
// offers to set one first (`features/cloud/phone-password.tsx`).
//
// What these pin: what the hub says of the account's ways to sign in
// (`/v1/me` `credentials`) is read as it is, and nothing is offered while it
// is not known; the offer shows on 「我的设备」 and in the sign-in window's
// "next step" only for an account with passkeys alone, on a full device whose
// browser does passkeys, and goes once there is a password; a change to the
// ways to sign in made elsewhere has them read again; and the way in opens
// the account's password form, which — once the password is set, with a
// passkey's proof as ever — goes on to adding the phone.
//
// A real DOM (jsdom) and the real `HubApi` over a hub of the test's own.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const bytes = (...n: number[]) => new Uint8Array(n);
const passkeyAnswer = () => ({
  id: "AQID",
  rawId: bytes(1, 2, 3).buffer,
  type: "public-key",
  authenticatorAttachment: null,
  response: {
    clientDataJSON: new TextEncoder().encode('{"type":"webauthn.get"}').buffer,
    authenticatorData: bytes(4).buffer,
    signature: bytes(5).buffer,
    userHandle: bytes(6).buffer,
  },
  getClientExtensionResults: () => ({}),
});
Object.assign(globalThis, { PublicKeyCredential: function PublicKeyCredential() {} });
Object.defineProperty(window.navigator, "credentials", { configurable: true, value: { create: async () => null, get: async () => passkeyAnswer() } });
Object.defineProperty(globalThis, "navigator", { configurable: true, value: window.navigator });

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { default: i18n } = await import("./i18n-all.js");
const { HubApi, credentialsView, passkeyOnly } = await import("../src/lib/hub/api.js");
const { MeStore, meStore } = await import("../src/lib/hub/me.js");
const { setHostMode } = await import("../src/lib/hub/hosts.js");
const { AccountPanel } = await import("../src/features/cloud/account-settings.js");
const { RefusedScreen } = await import("../src/features/cloud/cloud-app.js");
const { ACCOUNT_PATH, askPassword, browserAsked, SET_PASSWORD_PATH, takeAskedPassword } = await import("../src/features/cloud/devices-route.js");
const { setPasswordThere } = await import("../src/features/cloud/devices-nav.js");
const { PasswordHint, useNeedsPassword } = await import("../src/features/cloud/phone-password.js");
const { LinkDoneView } = await import("../src/features/link/link-popup.js");
type CloudAccount = import("../src/lib/hub/account.js").CloudAccount;
type HubLink = import("../src/lib/hub/link.js").HubLink;

const PHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";
const LAPTOP = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/129.0.0.0 Safari/537.36";
const on = (userAgent: string) => Object.defineProperty(window.navigator, "userAgent", { configurable: true, value: userAgent });
on(LAPTOP);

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

/** The hub for one account: its ways to sign in, which setting a password changes. */
function hub(start: { password: boolean; passkeys: number } | null) {
  const has = start && { ...start };
  /** The account's devices, as `/v1/me` lists them; and what its next answer waits for. */
  const more: { devices: Record<string, unknown>[]; hold: Promise<void> | null } = { devices: [], hold: null };
  const sent: { method: string; path: string; body: unknown }[] = [];
  const answer = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  const fetch = async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const request = input instanceof Request ? input : new Request(String(input), init);
    const raw = await request.text();
    const path = new URL(request.url).pathname;
    sent.push({ method: request.method, path, body: raw ? JSON.parse(raw) : null });
    if (path === "/v1/me") {
      // As the hub: what it says is what was so when it was asked, however long the answer takes.
      const body = structuredClone({ account: "a-1", email: { address: "me@example.com", verified: true, verification: "off" }, chain_seq: 1, machines: [], devices: more.devices, ...(has ? { credentials: has } : {}) });
      await more.hold;
      return answer(body);
    }
    if (path === "/v1/passkeys")
      return answer({
        password: has?.password ?? false,
        max: 10,
        passkeys: Array.from({ length: has?.passkeys ?? 0 }, (_, i) => ({ id: `pk-${i}`, label: "Laptop", provider: "iCloud Keychain", credential_id: "AQID", cred_hash: "ab".repeat(32), backup_eligible: true, backup_state: true, prf: "yes", transports: ["internal"], created_ms: 1_000, created_by: "d-1", last_used_ms: null, unlock: "none" })),
      });
    if (path === "/v1/passkeys/reauth/options") return answer({ challenge: "AQ", options: { challenge: "AQ", rpId: "hub.test", allowCredentials: [{ type: "public-key", id: "AQID" }], timeout: 60_000 } });
    if (path === "/v1/password" && request.method === "PUT") {
      has!.password = true;
      return answer({ password: true });
    }
    if (path === "/v1/password" && request.method === "DELETE") {
      has!.password = false;
      return answer({ password: false });
    }
    if (path === "/v1/signup/config") return answer({ signup: "open", invite_required: false, verification: "off", passkeys: { rp_id: "hub.test" } });
    return answer({ error: "not_found", message: path }, 404);
  };
  return { api: new HubApi("https://hub.test", fetch as never), sent, has, more };
}

let accounts = 0;
/** An account on this device; its id is its own, as `/v1/me` is kept by account. */
function accountOn(api: InstanceType<typeof HubApi>, over: Record<string, unknown> = {}): CloudAccount {
  return {
    account: `a-${++accounts}`,
    deviceId: "d-1",
    standing: "active",
    isAdmin: true,
    session: { token: "t" },
    api,
    chain: { isV3: false, hosts: () => [], allDevices: () => [], devices: () => [] },
    onChange: () => () => undefined,
    passkeySlotFor: () => null,
    passkeyJoinPlan: () => null,
    ...over,
  } as unknown as CloudAccount;
}
const link = new Proxy({ presence: new Map() } as Record<string, unknown>, { get: (t, k) => (k in t ? t[k as string] : () => () => undefined) }) as unknown as HubLink;

/** Whether the page knows that the account lacks a password, whatever it shows of it. */
function NeedsOne({ account }: { account: CloudAccount }) {
  return <output data-testid="needs-one">{useNeedsPassword(account, link) ? "yes" : "no"}</output>;
}

let root: ReturnType<typeof createRoot> | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  on(LAPTOP);
  browserAsked.set(null);
  takeAskedPassword();
  setHostMode(null);
  await act(async () => void (await i18n.changeLanguage("en")));
});
async function show(node: React.ReactNode) {
  await act(async () => root?.unmount());
  root = createRoot(container);
  await act(async () => root!.render(node));
}

test("the account's ways to sign in, as the hub says them: passkeys alone, or not known", () => {
  assert.deepEqual(credentialsView({ password: false, passkeys: 2 }), { password: false, passkeys: 2 });
  for (const odd of [undefined, null, "yes", {}, { password: false }, { passkeys: 1 }, { password: "no", passkeys: 1 }, { password: false, passkeys: Number.NaN }]) assert.equal(credentialsView(odd), null);
  assert.equal(passkeyOnly({ password: false, passkeys: 1 }), true);
  assert.equal(passkeyOnly({ password: true, passkeys: 1 }), false);
  assert.equal(passkeyOnly({ password: false, passkeys: 0 }), false);
  for (const unknown of [null, undefined]) assert.equal(passkeyOnly(unknown), false, "not known: nothing is said");
});

test("「我的设备」 offers a password for the phone to an account with passkeys alone, and to no other", async () => {
  const offered = async (credentials: { password: boolean; passkeys: number } | null, over: Record<string, unknown> = {}) => {
    const { api } = hub(credentials);
    const account = accountOn(api, over);
    await show(<PasswordHint account={account} link={link} />);
    await until(() => meStore(account).view !== null, "/v1/me");
    return at("password-hint") !== null;
  };
  assert.equal(await offered({ password: false, passkeys: 1 }), true);
  assert.ok(container.textContent!.includes("Your phone may have it already if it uses the same iCloud or Google account as this device."));
  assert.equal(at("password-offer-set")!.textContent, "set a password for your phone");
  assert.equal(await offered({ password: true, passkeys: 1 }), false, "a password is there");
  assert.equal(await offered({ password: true, passkeys: 0 }), false);
  assert.equal(await offered(null), false, "a hub that does not say");
  assert.equal(await offered({ password: false, passkeys: 1 }, { isAdmin: false }), false, "a device that cannot set one");
  assert.equal(await offered({ password: false, passkeys: 1 }, { standing: "absent" }), false);
  // On the phone itself, it is the other devices that lack the passkey.
  on(PHONE);
  assert.equal(await offered({ password: false, passkeys: 1 }), true);
  assert.equal(at("password-offer-set")!.textContent, "set a password for your other devices");
  assert.doesNotMatch(container.textContent!, /your phone/i);
});

test("the offer is put away with its ×, for this account", async () => {
  const { api } = hub({ password: false, passkeys: 1 });
  const account = accountOn(api);
  await show(<PasswordHint account={account} link={link} />);
  await until(() => at("password-hint") !== null, "the offer");
  await click(at("password-hint-dismiss"));
  assert.equal(at("password-hint"), null);
  await show(
    <>
      <PasswordHint account={account} link={link} />
      <NeedsOne account={account} />
    </>,
  );
  await until(() => at("needs-one")!.textContent === "yes", "the account still has none");
  assert.equal(at("password-hint"), null, "and stays away");
});

test("a password set from another device: the ways to sign in are read again, and the offer goes", async () => {
  let password = false;
  let reads = 0;
  const store = new MeStore(async () => (reads++, { devices: [{ id: "d-other" }], signInChanges: [], credentials: { password, passkeys: 1 } }) as never, { settleMs: 1, account: "a-changes" });
  await store.refresh();
  assert.equal(passkeyOnly(store.view?.credentials), true);
  password = true;
  assert.ok(store.control({ t: "sign_in_changed", id: 7, kind: "password_set", device: "d-other", label: null, at_ms: 5 }));
  await until(() => !passkeyOnly(store.view?.credentials), "the offer gone");
  assert.equal(reads, 2, "read again, though the device was known");
});

test("the sign-in window's next step: the password first for passkeys alone, a link to the account's form; nothing of it otherwise", async () => {
  setHostMode({ origin: "wss://api.example.test", app: "https://my.example.test", site: "https://www.example.test", apexMode: "move" }, "app");
  await show(<LinkDoneView machine="m-studio" already={false} />);
  assert.equal(at("password-offer"), null);
  await show(<LinkDoneView machine="m-studio" already={false} needsPassword />);
  const way = at("password-offer-set")!;
  assert.equal(way.tagName, "A");
  assert.match(way.getAttribute("href")!, /\/account\?set=password$/);
  assert.ok(at("link-next-step")!.contains(way), "in the step that sends the person to the phone");
  // As "open my devices": a tab of its own, and this window closes.
  const before = { open: window.open, close: window.close };
  let opened: string | null = null;
  let closed = 0;
  Object.assign(window, { open: (url: string) => ((opened = url), { opener: "self" }), close: () => void closed++ });
  try {
    await click(way);
  } finally {
    Object.assign(window, before);
  }
  assert.match(opened ?? "", /\/account\?set=password$/);
  assert.equal(closed, 1);
});

test("whether a password is needed is read once the account is: the window asks the account, not the caller", async () => {
  const { api } = hub({ password: false, passkeys: 1 });
  const account = accountOn(api);
  const seen: boolean[] = [];
  function Probe() {
    seen.push(useNeedsPassword(account, link));
    return null;
  }
  await show(<Probe />);
  await until(() => seen.at(-1) === true, "the account is read");
  assert.equal(seen[0], false, "nothing said before it is");
});

test("the way to the form: asked for on this page, or in the address, once", () => {
  assert.equal(SET_PASSWORD_PATH, "/account?set=password");
  assert.equal(takeAskedPassword(), false);
  askPassword();
  assert.equal(takeAskedPassword(), true);
  assert.equal(takeAskedPassword(), false, "once");
  const start = window.location.pathname + window.location.search;
  try {
    window.history.replaceState(null, "", SET_PASSWORD_PATH);
    assert.equal(takeAskedPassword(), true);
    assert.equal(window.location.pathname + window.location.search, ACCOUNT_PATH, "the address is put back");
    assert.equal(takeAskedPassword(), false);
    window.history.replaceState(null, "", `${ACCOUNT_PATH}?set=other`);
    assert.equal(takeAskedPassword(), false);
    window.history.replaceState(null, "", "/devices?set=password");
    assert.equal(takeAskedPassword(), false, "another page's address");
  } finally {
    window.history.replaceState(null, "", start);
  }
});

test("a password for the phone: the form opens, a passkey proves it is the person, and the page goes on to adding the phone", async () => {
  const { api, sent, has } = hub({ password: false, passkeys: 1 });
  const account = accountOn(api);
  setPasswordThere();
  await show(<AccountPanel account={account} link={link} onWords={() => undefined} />);
  await until(() => at("password-form") !== null, "the form, open");
  assert.equal(at("password-for-device")!.textContent, "Choose a password to sign in with on your phone. Next, this page helps you add the phone.");
  const input = at("password-form")!.querySelector<HTMLInputElement>('input[type="password"]')!;
  assert.equal(window.document.activeElement, input, "ready to type");
  assert.equal(browserAsked.get(), null, "not before it is set");
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!.call(input, "correct horse battery");
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await click(at("password-form")!.querySelector('button[type="submit"]'));
  await until(() => browserAsked.get() !== null, "on to adding the phone");
  assert.equal(has!.password, true);
  const put = sent.find((s) => s.path === "/v1/password")!;
  assert.equal((put.body as { password: string }).password, "correct horse battery");
  assert.ok((put.body as { passkey?: unknown }).passkey, "with a passkey's proof, as ever");
  assert.equal(browserAsked.get()!.mode, undefined, "on what suits this device");
  await until(() => meStore(account).view?.credentials?.password === true, "what the other pages say of it, read again");
});

test("the current password asked for and not known: what can be done is said, folded, to a person with no passkey where links are sent, and to nobody else", async () => {
  const before = globalThis.fetch;
  let sends = false;
  globalThis.fetch = (async () => new Response(JSON.stringify({ email_sign_in: sends }), { status: 200 })) as typeof fetch;
  const form = async (has: { password: boolean; passkeys: number }) => {
    const { api } = hub(has);
    await show(<AccountPanel key={`${has.passkeys}-${sends}`} account={accountOn(api)} link={link} onWords={() => undefined} />);
    await until(() => [...container.querySelectorAll("button")].some((b) => /^(change password|set a password)$/.test(b.textContent!)), "the settings");
    await click([...container.querySelectorAll("button")].find((b) => /^(change password|set a password)$/.test(b.textContent!))!);
    await until(() => at("password-form") !== null, "the form, open");
    await act(async () => new Promise((resolve) => setTimeout(resolve, 20)));
    return at("password-unknown") as HTMLDetailsElement | null;
  };
  try {
    assert.equal(await form({ password: true, passkeys: 0 }), null, "no links: nobody came in by one");
    sends = true;
    assert.equal(await form({ password: true, passkeys: 1 }), null, "a passkey changes it");
    assert.equal(await form({ password: false, passkeys: 1 }), null, "there is none to know");
    const said = await form({ password: true, passkeys: 0 });
    assert.equal(said!.open, false);
    assert.equal(said!.querySelector("summary")!.textContent, "Don't know it?");
    assert.match(said!.textContent!, /cannot change it yet without the current password or one of your passkeys, and adding a passkey asks for the same\. You can keep signing in with a link/);
  } finally {
    globalThis.fetch = before;
  }
});

test("a password there already when the form is asked for: straight on to adding the phone, nothing to set", async () => {
  const { api, sent } = hub({ password: true, passkeys: 1 });
  setPasswordThere();
  await show(<AccountPanel account={accountOn(api)} link={link} onWords={() => undefined} />);
  await until(() => browserAsked.get() !== null, "on to adding the phone");
  assert.equal(at("password-form"), null);
  assert.ok(!sent.some((s) => s.path === "/v1/password"));
});

/** Type `text` into the open form and send it. */
async function setPassword(text: string) {
  const input = at("password-form")!.querySelector<HTMLInputElement>('input[autocomplete="new-password"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!.call(input, text);
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await click(at("password-form")!.querySelector('button[type="submit"]'));
}

test("once the password is set, no page offers one again: not while the hub is asked, nor from an answer that left before", async () => {
  const { api, sent, more } = hub({ password: false, passkeys: 1 });
  const account = accountOn(api);
  const store = meStore(account);
  await store.refresh();
  setPasswordThere();
  await show(<AccountPanel account={account} link={link} onWords={() => undefined} />);
  await until(() => at("password-form") !== null, "the form, open");
  // A read under way as the password is set: its answer knows of none.
  let answer = () => undefined as void;
  more.hold = new Promise((resolve) => (answer = resolve));
  const old = store.refresh();
  await until(() => sent.filter((s) => s.path === "/v1/me").length >= 2, "asked");
  await setPassword("correct horse battery");
  await until(() => browserAsked.get() !== null, "on to adding the phone");
  await show(<PasswordHint account={account} link={link} />);
  assert.equal(at("password-hint"), null, "the hub has not answered yet, and nothing is offered");
  more.hold = null;
  answer();
  await act(async () => old);
  assert.equal(store.view?.credentials?.password, true, "the old answer does not bring it back");
  assert.equal(at("password-hint"), null);
});

test("a browser that cannot set the first password opens no form, and the row says why", async () => {
  const passkeys = window.navigator.credentials;
  const opened = async (start: { password: boolean; passkeys: number }) => {
    const { api } = hub(start);
    setPasswordThere();
    await show(<AccountPanel account={accountOn(api)} link={link} onWords={() => undefined} />);
    await until(() => at("password-row") !== null, "the page");
    assert.equal(takeAskedPassword(), false, "asked for, and taken");
    return at("password-form") !== null;
  };
  try {
    Object.defineProperty(window.navigator, "credentials", { configurable: true, value: undefined });
    assert.equal(await opened({ password: false, passkeys: 1 }), false);
    assert.equal(at("password-blocked")!.textContent, "Setting a password asks for one of your passkeys, which this browser cannot use. Set it in a browser that can.");
    assert.equal((at("password-edit") as HTMLButtonElement).disabled, true);
  } finally {
    Object.defineProperty(window.navigator, "credentials", { configurable: true, value: passkeys });
  }
  assert.equal(await opened({ password: false, passkeys: 1 }), true, "one that can opens it");
  assert.equal(at("password-blocked"), null);
});

const waitingDevice = (id: string, over: Record<string, unknown> = {}) => ({ id, sign_key: "00".repeat(32), dh_key: "00".repeat(32), created_ms: Date.now() - 60_000, last_seen_ms: null, in_chain: false, removed_ms: null, online: true, replaces: null, ua_label: null, kind: null, host: null, ...over });

test("a device waiting to be added is signed out with any change of the password: each form says so first, with the way to add it", async () => {
  const { api, more } = hub({ password: true, passkeys: 1 });
  more.devices = [waitingDevice("d-waits"), waitingDevice("d-1", { in_chain: true }), waitingDevice("d-gone", { removed_ms: Date.now() })];
  const account = accountOn(api);
  // Its notice put away: it waits all the same.
  await meStore(account).refresh();
  meStore(account).dismiss("d-waits");
  await show(<AccountPanel account={account} link={link} onWords={() => undefined} />);
  await until(() => at("password-edit") !== null, "the page");
  for (const [open, form] of [["password-edit", "password-form"], ["password-remove", "password-waiting"]] as const) {
    await click(at(open));
    assert.ok(at(form), open);
    assert.match(at("password-waiting")!.textContent!, /^Devices still waiting to be added \(d-waits\) are signed out when the password is set, changed or removed\. Add them first, or sign in on them again afterwards\./, open);
    if (open === "password-edit") await click([...at("password-form")!.querySelectorAll("button")].find((b) => b.textContent === "cancel")!);
  }
  await click(at("password-waiting-add"));
  assert.deepEqual([browserAsked.get()!.mode, browserAsked.get()!.device], ["code", "d-waits"]);
  // Nobody waits: nothing to say.
  const quiet = hub({ password: true, passkeys: 1 });
  await show(<AccountPanel account={accountOn(quiet.api)} link={link} onWords={() => undefined} />);
  await until(() => at("password-edit") !== null, "the page");
  await click(at("password-edit"));
  assert.ok(at("password-form"));
  assert.equal(at("password-waiting"), null);
});

test("a device the hub signed out before it was added waits no more: its notice goes with the next read", async () => {
  const { api, more } = hub({ password: true, passkeys: 1 });
  const store = meStore(accountOn(api));
  store.control({ t: "device_registered", device: "d-waits", created_ms: Date.now() - 60_000 });
  more.devices = [waitingDevice("d-waits")];
  await store.refresh();
  assert.deepEqual(store.registrations().map((r) => r.device), ["d-waits"]);
  more.devices = [waitingDevice("d-waits", { removed_ms: Date.now() }), waitingDevice("d-again")];
  await store.refresh();
  assert.deepEqual(store.registrations().map((r) => r.device), ["d-again"]);
});

test("the waiting device itself says what happened and what to do; one that was in the account is told as before", async () => {
  const told = async (over: Record<string, unknown>, reason: "removed" | "denied" = "removed") => {
    await show(<RefusedScreen reason={reason} account={accountOn(hub(null).api, over)} />);
    return at("refused-why")!.textContent!;
  };
  const waited = await told({ standing: "absent" });
  assert.match(waited, /^This happens when the account's password is set, changed or removed on another device/);
  assert.match(waited, /Sign in again here, with the new password if there is one, then add this device from the other one\.$/);
  assert.match(container.textContent!, /this device was signed out/);
  assert.doesNotMatch(container.textContent!, /chain|hub/, "none of the insides");
  assert.equal(await told({ standing: "absent" }, "denied"), waited, "the hub forgot it: the same");
  assert.equal(await told({ standing: "absent", chain: null, pinned: false }), waited, "the page loaded again: it never confirmed this account");
  for (const over of [{ standing: "active" }, { standing: "absent", chain: null, pinned: true }]) assert.match(await told(over), /^The account's device chain, as this browser could check it/);
});
