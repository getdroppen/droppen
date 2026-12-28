// What a phone's camera opens from the QR code (`features/cloud/join-page.tsx`):
// whose account it is before anything is used, one button, the check code,
// and then the app — and at every other end, why and what to do next. Nothing
// is typed anywhere.
//
// Over the tests' hub, with the real chain, pairing and delivery; the other
// end is the device that shows the code (`JoinOffer`).
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach, beforeEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { default: i18n } = await import("./i18n-all.js");
const { JoinHub, reaches } = await import("./fake-join-codes.js");
const { browserSeen, browserStorage, HUB_ORIGIN, pairBrowser } = await import("./fake-keys-hub.js");
const { MemoryKeyStore, parseJoinCode } = await import("../src/lib/e2e/index.js");
const { CloudAccount } = await import("../src/lib/hub/account.js");
const { HubApiError, HubApi, loadSession, saveSession } = await import("../src/lib/hub/api.js");
const { JoinPhone } = await import("../src/lib/hub/join-phone.js");
const { startLife } = await import("../src/lib/hub/account/life.js");
const { captureJoin, forgetJoin, pendingJoin } = await import("../src/lib/join-boot.js");
const { JoinPage } = await import("../src/features/cloud/join-page.js");
type HubSession = import("../src/lib/hub/api.js").HubSession;
type Hub = InstanceType<typeof JoinHub>;
type Store = InstanceType<typeof MemoryKeyStore>;

const PHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";
const INSTAGRAM = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 Instagram 341.0.3.28.87";
Object.defineProperty(globalThis, "navigator", { configurable: true, value: window.navigator });
Object.defineProperty(window.navigator, "userAgent", { configurable: true, value: PHONE });

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const step = () => at("join-page")?.dataset.step;
async function reach(name: string): Promise<void> {
  const end = Date.now() + 8_000;
  while (step() !== name) {
    if (Date.now() > end) throw new Error(`waited for ${name}; it is ${step()}: ${container.textContent}`);
    await act(async () => sleep(10));
  }
}
const click = (el: Element | null) => act(async () => void el!.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
const requests = (hub: Hub) => hub.joins.calls.map((c) => c.request.replace("/v1/join-codes", ""));
const used = (hub: Hub) => requests(hub).includes("POST /redeem");

let root: ReturnType<typeof createRoot> | null = null;
/** Where the page went on to: the app, as somebody in it already or as the device the code has just added; the sign-in form. */
const went: { app: HubSession[]; joined: HubSession[]; signIn: number } = { app: [], joined: [], signIn: 0 };
beforeEach(async () => {
  localStorage.clear();
  Object.assign(went, { app: [], joined: [], signIn: 0 });
  await act(async () => void (await i18n.changeLanguage("en")));
});
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  forgetJoin();
});

/** A camera opened `link` here, in the browser of `store`. */
async function open(hub: Hub, link: string | null, { store = new MemoryKeyStore() as Store, userAgent = PHONE } = {}): Promise<void> {
  if (link !== null) captureJoin({ pathname: "/join", search: "", hash: new URL(link).hash }, { state: null, replaceState: () => undefined });
  const api = hub.api();
  root = createRoot(container);
  await act(async () =>
    root!.render(
      <JoinPage
        api={api}
        store={store}
        open={(session, opts) => CloudAccount.open(api, session, store, { origin: HUB_ORIGIN, seen: browserSeen(store), onSession: saveSession, ...opts })}
        onApp={(session) => void went.app.push(session)}
        onJoined={(session) => void went.joined.push(session)}
        onSignIn={() => void went.signIn++}
        userAgent={userAgent}
      />,
    ),
  );
}

/** A device of the account that shows a code, and the code's link. */
async function shown(hub = new JoinHub()) {
  const computer = await hub.computer();
  const offer = hub.offer(computer, { goneMs: 30_000 });
  await offer.start();
  if (offer.state.kind !== "waiting") throw new Error(offer.state.kind);
  return { hub, computer, offer, link: offer.state.link };
}

/** The browser of `account`, as this page finds it when it opens: signed in. */
function signedInHere(account: InstanceType<typeof CloudAccount>, store: Store): void {
  for (const [key, value] of browserStorage(store).values) localStorage.setItem(key, value);
  saveSession({ ...account.session });
}

test("whose account it is comes first, and nothing is used until Join; then the same check code, and on to the app by itself", async () => {
  const { hub, computer, offer, link } = await shown();
  await open(hub, link);
  await reach("ask");
  assert.equal(container.querySelector("h1")!.textContent, "Add this phone to someone@example.test's Droppen account?");
  assert.match(container.textContent!, /Only join if you just showed this code yourself, on a device of your own\./);
  assert.deepEqual(requests(hub).filter((r) => r.startsWith("POST /")), ["POST /look"]);
  assert.equal(container.querySelectorAll("input, textarea").length, 0);
  const alone = { ...localStorage };
  assert.deepEqual(alone, {}, "nothing is kept of a code only looked at");

  await click(at("join-go"));
  await reach("check");
  const asked = await reaches(offer, "confirm");
  assert.equal(at("join-check-code")!.dataset.code, asked.fingerprint);
  assert.match(asked.fingerprint, /^[A-Z2-7]{4}(-[A-Z2-7]{4}){3}$/, "all 16 characters");
  assert.equal(window.document.activeElement, at("join-page"), "the new step has the focus, as a reader follows it");
  assert.equal(container.querySelector('[role="status"].sr-only')!.textContent, "Check your other device");
  // Its other end may be gone, and cannot say so: what to do then is there from the start.
  assert.equal(at("join-nothing-there")!.textContent, "Nothing there any more? Show a new code on that device and scan it.");
  assert.equal(went.joined.length, 0);
  await act(async () => offer.add());
  for (const end = Date.now() + 8_000; went.joined.length === 0 && Date.now() < end; ) await act(async () => sleep(10));
  assert.equal(went.joined.length, 1);
  assert.equal(went.joined[0]!.device, hub.registrations.at(-1));
  assert.equal(went.app.length, 0, "as the device just added, and nothing else");
  // What opens is for the account to say (`join-lands-dom.test.tsx`): nothing is promised of it here.
  assert.equal(step(), "confirmed");
  assert.equal(container.querySelector("h1")!.textContent, "Opening Droppen…");
  assert.equal(at("join-nothing-there"), null);
  assert.equal(pendingJoin(), null, "the code is forgotten");
  assert.equal(container.querySelectorAll("input, textarea").length, 0);
  await computer.sync();
  assert.equal(computer.chain!.devices.size, 2);
  offer.close();
});

test("Not now: nothing was used, and the page has no code any more", async () => {
  const { hub, offer, link } = await shown();
  await open(hub, link);
  await reach("ask");
  await click(at("join-not-now"));
  await reach("declined");
  assert.ok(!used(hub));
  assert.equal(pendingJoin(), null);
  assert.equal(offer.state.kind, "waiting", "the code still works");
  offer.close();
});

test("in the account already: straight on to the app, before the code is used or even looked at", async () => {
  const { hub, computer, offer, link } = await shown();
  const store = new MemoryKeyStore();
  const here = await pairBrowser(hub, computer, { store });
  signedInHere(here, store);
  const registered = hub.registrations.length;
  await open(hub, link, { store });
  for (const end = Date.now() + 8_000; went.app.length === 0 && Date.now() < end; ) await act(async () => sleep(10));
  assert.equal(went.app[0]?.device, here.deviceId);
  assert.deepEqual(requests(hub).filter((r) => r === "POST /look" || r === "POST /redeem"), []);
  assert.equal(hub.registrations.length, registered);
  offer.close();
});

test("signed in to another account: both named, nothing used and nothing signed out by itself", async () => {
  const { hub, offer, link } = await shown();
  const other = new JoinHub();
  other.joins.mode = "on";
  const theirs = await other.computer();
  signedInHere(theirs, theirs.store as Store);
  const kept = JSON.stringify({ ...localStorage });
  // One hub has both accounts: this one's codes, that one's session.
  const own = other.fetch;
  other.fetch = (input, init) => (new URL(input, "https://hub.test").pathname.startsWith("/v1/join-codes") ? hub.fetch(input, init) : own(input, init));
  await open(other, link, { store: theirs.store as Store });
  await reach("other");
  assert.match(container.querySelector("h1")!.textContent!, /This phone is signed in to someone@example\.test/);
  assert.match(at("join-other")!.textContent!, /To join that account here, sign out first, then scan the code again\./);
  assert.equal(at("join-go"), null, "no joining from here");
  assert.ok(!used(hub));
  assert.equal(JSON.stringify({ ...localStorage }), kept, "still signed in to it");
  await click(at("join-open-app"));
  assert.equal(went.app[0]?.account, theirs.session.account);
  offer.close();
});

/** What a browser tells this tab when another one changes the kept session. */
const toldOfSession = () => void window.dispatchEvent(new window.StorageEvent("storage", { key: "rh.hub.session" }));

/** The codes' hub and another account's behind one address, as the page finds them; and another tab of this browser signing in to that account. */
async function bothAccounts() {
  const s = await shown();
  // (Its sessions named apart from the first one's.)
  const other = Object.assign(new JoinHub(), { account: "a-other", sessionId: 1000 });
  const own = other.fetch;
  const codes = s.hub.fetch;
  s.hub.fetch = async (input, init) => {
    const token = new Headers(init?.headers).get("authorization")?.replace(/^Bearer /, "") ?? "";
    return other.sessions.has(token) ? own(input, init) : codes(input, init);
  };
  const store = new MemoryKeyStore();
  const signIn = async () => {
    const account = await CloudAccount.open(other.api(), await other.api().login("someone@example.test", "a password"), store, { origin: HUB_ORIGIN, seen: browserSeen(store), onSession: saveSession });
    account.stopSession();
    toldOfSession();
    return account.session;
  };
  return { ...s, other, store, signIn };
}

test("another tab signs in to another account meanwhile: that one stays, the page says whose it is, and what a used code takes now", async () => {
  for (const when of ["the question still up", "as the code is used", "as the phone registers", "the check code up"]) {
    const { hub, other, offer, link, store, signIn } = await bothAccounts();
    await open(hub, link, { store });
    await reach("ask");
    let session: HubSession | null = null;
    const theySignIn = async () => void (session = await signIn());
    const held = { "as the code is used": "POST /v1/join-codes/redeem", "as the phone registers": "POST /v1/devices" }[when];
    if (held) hub.gate = async (request) => void (request === held && ((hub.gate = null), await theySignIn()));
    if (when === "the question still up") await act(theySignIn);
    await click(at("join-go"));
    if (when === "the check code up") {
      await reach("check");
      await act(theySignIn);
    }
    await reach("other");
    assert.equal(container.querySelector("h1")!.textContent, "This phone is signed in to someone@example.test", when);
    const spent = when !== "the question still up";
    assert.equal(used(hub), spent, when);
    assert.equal(
      at("join-other")!.textContent,
      spent
        ? "This code was for someone@example.test and is used up. To join that account here, sign out first. Then show a new code on your other device and scan it."
        : "This code is for someone@example.test. To join that account here, sign out first, then scan the code again.",
      when,
    );
    assert.equal(pendingJoin() === null, spent, when);
    assert.deepEqual(JSON.parse(localStorage.getItem("rh.hub.session")!), session, when);
    assert.ok(other.sessions.has(session!.token), when);
    const { login } = hub.joins.last!;
    if (login) for (const end = Date.now() + 3_000; hub.sessions.has(login) && Date.now() < end; ) await act(async () => sleep(10));
    assert.ok(!login || !hub.sessions.has(login), `${when}: the code's own sign-in is over`);
    assert.equal(went.app.length, 0, when);
    await click(at("join-open-app"));
    assert.equal(went.app.pop()?.account, "a-other", when);
    await act(async () => root?.unmount());
    offer.close();
    localStorage.clear();
  }
});

test("another tab signs in to this account meanwhile: on to the app, as that", async () => {
  const { hub, offer, link, computer } = await shown();
  const store = new MemoryKeyStore();
  await open(hub, link, { store });
  await reach("ask");
  hub.gate = async (request) => {
    if (request !== "POST /v1/join-codes/redeem") return;
    hub.gate = null;
    const here = await pairBrowser(hub, computer, { store });
    signedInHere(here, store);
  };
  await click(at("join-go"));
  for (const end = Date.now() + 8_000; went.app.length === 0 && Date.now() < end; ) await act(async () => sleep(10));
  assert.equal(went.app[0]?.token, loadSession()!.token);
  assert.equal(pendingJoin(), null);
  offer.close();
});

test("offline while it waits: said in place of “it goes on by itself”, the check code as it was; back, it goes on at once", async () => {
  const { hub, offer, link } = await shown();
  await open(hub, link);
  await reach("ask");
  await click(at("join-go"));
  await reach("check");
  const { fingerprint } = await reaches(offer, "confirm");
  assert.equal(at("join-away"), null);
  const soon = async (holds: () => boolean, what: string, ms = 8_000) => {
    for (const end = Date.now() + ms; !holds(); ) {
      if (Date.now() > end) throw new Error(`waited for ${what}: ${container.textContent}`);
      await act(async () => sleep(10));
    }
  };
  for (const [fails, says] of [
    [() => Promise.reject(new TypeError("Load failed")), "This phone is offline. Keep this page open: it goes on as soon as it is back."],
    [() => Promise.reject(new HubApiError(502, "error", "bad gateway")), "Droppen is not answering right now. Keep this page open: it goes on by itself."],
  ] as const) {
    hub.gate = (request) => (request === "GET /v1/mailbox" ? fails() : Promise.resolve());
    await soon(() => at("join-away") !== null, "it to be said");
    assert.equal(at("join-away")!.textContent, says);
    assert.equal(at("join-away")!.getAttribute("role"), "status");
    assert.doesNotMatch(container.textContent!, /It goes on by itself\.$/);
    assert.equal(step(), "check");
    assert.equal(at("join-check-code")!.dataset.code, fingerprint);
    assert.ok(at("join-nothing-there"));
    hub.gate = null;
    await act(async () => void window.dispatchEvent(new window.Event("online")));
    await soon(() => at("join-away") === null, "it to go by", 1_000);
    assert.match(container.textContent!, /Keep this page open\. It goes on by itself\./);
  }
  await act(async () => offer.add());
  await soon(() => went.joined.length > 0, "it to be in");
  offer.close();
});

test("another tab's sign-in that gets its session only once the join has ended: whose it is, then", async () => {
  const { hub, other, offer, link, store, signIn } = await bothAccounts();
  await open(hub, link, { store });
  await reach("ask");
  await click(at("join-go"));
  await reach("check");
  // Held where it asks the hub for its session, its record made.
  let go = () => undefined as void;
  other.gate = (request) => (request === "POST /v1/session" ? new Promise<void>((resolve) => (go = resolve)) : Promise.resolve());
  const theirs = signIn();
  await reach("unfinished");
  assert.equal(container.querySelector("h1")!.textContent, "The join did not finish.");
  await act(async () => toldOfSession());
  assert.equal(step(), "unfinished", "nothing to say yet");
  await act(async () => {
    go();
    await theirs;
  });
  await reach("other");
  assert.match(at("join-other")!.textContent!, /is used up/);
  offer.close();
});

test("another tab's sign-in that has no session yet, or ended again: the join did not finish, and a code not used asks once more", async () => {
  for (const spent of [true, false]) {
    const { hub, offer, link } = await shown();
    const store = new MemoryKeyStore();
    await open(hub, link, { store });
    await reach("ask");
    const theirs = () => startLife(store, "a-other", localStorage);
    if (spent) hub.gate = async (request) => void (request === "POST /v1/devices" && ((hub.gate = null), await theirs()));
    else await theirs();
    await click(at("join-go"));
    await reach(spent ? "unfinished" : "ask");
    assert.equal(used(hub), spent);
    if (!spent) {
      // Put again, it is asked of the browser as it is now.
      await click(at("join-go"));
      await reach("check");
    }
    await act(async () => root?.unmount());
    offer.close();
    localStorage.clear();
  }
});

test("opened inside another app: said before anything is asked, and going on there is the person's choice", async () => {
  const { hub, offer, link } = await shown();
  await open(hub, link, { userAgent: INSTAGRAM });
  assert.equal(step(), "inApp");
  await act(async () => sleep(20));
  assert.deepEqual(requests(hub).filter((r) => r !== "POST " && !r.startsWith("GET")), [], "the hub was not asked about the code");
  assert.match(container.textContent!, /The code has not been used\./);
  await click(at("join-here-anyway"));
  await reach("ask");
  offer.close();
});

test("no code — a reload, a tab brought back, a link cut short: scan it again, or in by an 8-digit code", async () => {
  const hub = new JoinHub();
  for (const link of [null, "https://my.example.test/join#J1-ABC"]) {
    await open(hub, link);
    assert.equal(step(), "noCode");
    await click(at("join-use-code"));
    await act(async () => root?.unmount());
  }
  assert.equal(went.signIn, 2);
  assert.deepEqual(hub.joins.calls, []);
});

test("an account other than the code's: do not continue, said plainly, with where to write to — and no way on", async () => {
  const { hub, offer, link } = await shown();
  const [, account, secret] = new URL(link).hash.split("-");
  await open(hub, `https://my.example.test/join#J1-${account![0] === "A" ? "B" : "A"}${account!.slice(1)}-${secret}`);
  await reach("ask");
  await click(at("join-go"));
  await reach("mismatch");
  assert.equal(container.querySelector("h1")!.textContent, "Do not continue.");
  assert.equal(at("join-tell-us")!.getAttribute("href"), "mailto:security@droppen.app");
  assert.equal(container.querySelectorAll("button").length, 0);
  assert.equal(went.app.length + went.joined.length, 0);
  assert.equal(pendingJoin(), null);
  offer.close();
});

test("every other end: why, and the way on", async () => {
  for (const [name, end] of [
    ["invalid", (hub: Hub) => hub.joins.expire()],
    ["off", (hub: Hub) => void (hub.joins.mode = "off")],
  ] as const) {
    const { hub, offer, link } = await shown();
    await open(hub, link);
    await reach("ask");
    end(hub);
    await click(at("join-go"));
    await reach(name);
    assert.equal(container.querySelector('[role="alert"].sr-only')!.textContent, container.querySelector("h1")!.textContent, "said at once to a reader");
    const before = went.signIn;
    await click(at("join-use-code"));
    assert.equal(went.signIn, before + 1);
    await act(async () => root?.unmount());
    offer.close();
  }
  const { hub, offer, link } = await shown();
  await open(hub, link);
  await reach("ask");
  await click(at("join-go"));
  await reaches(offer, "confirm");
  await act(async () => offer.reject());
  await reach("cancelled");
  assert.match(container.textContent!, /This phone was not added\. To try again, show a new code there and scan it\./);
});

test("codes switched off while the check code is up: said there too, and in by an 8-digit code instead", async () => {
  const { hub, offer, link } = await shown();
  await open(hub, link);
  await reach("ask");
  await click(at("join-go"));
  await reach("check");
  await reaches(offer, "confirm");
  hub.joins.mode = "off";
  await reach("off");
  assert.equal(at("join-check-code"), null);
  await click(at("join-use-code"));
  assert.equal(went.signIn, 1);
  assert.equal(went.app.length + went.joined.length, 0);
  offer.close();
});

test("the last word of a join is read out and takes the focus, whatever step it comes after", async () => {
  const regions = () => [...container.querySelectorAll<HTMLElement>('[role="status"].sr-only, [role="alert"].sr-only')];
  for (const [from, end] of [
    ["ask", async (hub: Hub) => (hub.joins.expire(), click(at("join-go")))],
    ["check", async (_hub: Hub, offer: { reject(): Promise<void> }) => act(async () => offer.reject())],
  ] as const) {
    const { hub, offer, link } = await shown();
    await open(hub, link);
    await reach("ask");
    if (from === "check") {
      await click(at("join-go"));
      await reach("check");
      await reaches(offer, "confirm");
    }
    const before = regions();
    const page = at("join-page");
    assert.deepEqual(before.map((r) => r.getAttribute("role")), ["status", "alert"]);
    assert.equal(before[1]!.textContent, "");
    await end(hub, offer);
    await reach(from === "ask" ? "invalid" : "cancelled");
    assert.deepEqual(regions(), before, `${from}: the regions were there before they had something to say`);
    assert.deepEqual(before.map((r) => r.textContent), ["", container.querySelector("h1")!.textContent]);
    assert.equal(at("join-page"), page);
    assert.equal(window.document.activeElement, page, `${from}: the focus went to it`);
    await act(async () => root?.unmount());
    offer.close();
  }
});

/** A phone that signed in with the password and waits to be added, in this page's browser. */
async function waitingHere(hub: Hub): Promise<{ store: Store; token: string }> {
  const store = new MemoryKeyStore();
  const waiting = await hub.device("tok", store);
  waiting.stopSession();
  signedInHere(waiting, store);
  return { store, token: waiting.session.token };
}

test("a phone that waits to be added opens a link: until Join is tapped it goes on waiting — looked at, put off, or the code run out", async () => {
  const ways: Record<string, (hub: Hub) => Promise<void>> = {
    "looked at": async () => reach("ask"),
    "put off": async () => {
      await reach("ask");
      await click(at("join-not-now"));
      await reach("declined");
    },
    "run out": async () => reach("invalid"),
    "switched off": async () => reach("off"),
  };
  for (const [way, go] of Object.entries(ways)) {
    const { hub, offer, link } = await shown();
    const { store, token } = await waitingHere(hub);
    if (way === "run out") hub.joins.expire();
    if (way === "switched off") hub.joins.mode = "off";
    const kept = JSON.stringify({ ...localStorage });
    await open(hub, link, { store });
    await go(hub);
    assert.ok(hub.sessions.has(token), way);
    assert.equal(JSON.stringify({ ...localStorage }), kept, way);
    assert.ok(!hub.sent.some((s) => s.includes("/v1/logout")), way);
    // The other way in, for it, is the page it was waiting on.
    if (way === "run out" || way === "switched off") {
      await click(at("join-use-code"));
      assert.equal(went.app.at(-1)?.token, token, way);
      assert.equal(went.signIn, 0, way);
    }
    await act(async () => root?.unmount());
    offer.close();
    localStorage.clear();
  }
});

test("…and a join that got nowhere puts it back to waiting", async () => {
  const { hub, offer, link } = await shown();
  const { store, token } = await waitingHere(hub);
  const kept = { ...localStorage };
  await open(hub, link, { store });
  await reach("ask");
  await click(at("join-go"));
  await reach("check");
  await reaches(offer, "confirm");
  assert.notDeepEqual({ ...localStorage }, kept);
  // A key store that takes its time: the check code stays up until the browser is what it was, with nothing in between.
  const { update } = store;
  store.update = async (...args) => (await sleep(80), update.apply(store, args));
  const steps: (string | undefined)[] = [];
  const watch = new window.MutationObserver(() => void (steps.at(-1) !== step() && steps.push(step())));
  watch.observe(container, { subtree: true, childList: true, attributes: true });
  await act(async () => offer.reject());
  await reach("cancelled");
  watch.disconnect();
  assert.deepEqual(steps.filter((s) => s !== "check"), ["cancelled"]);
  const now = { ...localStorage };
  delete now["rh.hub.life-in-idb"];
  delete kept["rh.hub.life-in-idb"];
  assert.deepEqual(now, kept);
  assert.ok(hub.sessions.has(token));
  await click(at("join-use-code"));
  assert.equal(went.app.at(-1)?.token, token);
});

/** When the page that waits, its tab still open, hears that its code is over: as the new code's page is at … */
const HEARS = ["before the new code is scanned", "as the new question is up", "as the phone registers again", "as the new check code is up", "once the phone is in", "never"] as const;

test("a phone that waits for a device no longer there: a new code from it, scanned, lets the phone in — with one Join, whatever became of the page that waits", async () => {
  for (const [hears, gone] of [...HEARS.map((h) => [h, "its page shut"] as const), ["as the new question is up", "signed out, and in again"] as const]) {
    const what = `${gone}; the first page hears of it ${hears}`;
    const { hub, computer, offer, link } = await shown();
    const store = new MemoryKeyStore();
    // The first page, in a tab of its own, which the phone may put to sleep.
    let wake: () => void = () => undefined;
    let asleep: Promise<void> | null = null;
    const api = new HubApi("https://hub.test", async (input, init) => {
      await asleep;
      return hub.fetch(String(input), init);
    });
    const first = new JoinPhone({
      api,
      store,
      code: parseJoinCode(new URL(link).hash)!,
      open: (session, opts) => CloudAccount.open(api, session, store, { origin: HUB_ORIGIN, seen: browserSeen(store), onSession: saveSession, ...opts }),
      pollMs: 5,
    });
    await first.look();
    await first.join();
    await reaches(first, "check");
    await reaches(offer, "confirm");
    const waited = loadSession()!;
    if (hears !== "before the new code is scanned") asleep = new Promise((resolve) => (wake = resolve));
    // (No `act` in here: one that begins or ends inside another's is counted wrong by React, and then nothing is drawn any more, in the tests after this one either.)
    const heard = async () => {
      wake();
      for (const end = Date.now() + 5_000; first.state.kind !== "stopped" && Date.now() < end; ) await sleep(5);
      assert.equal(first.state.kind, "stopped", what);
    };

    // The other device goes, and what its page says as it goes does not get through.
    hub.gate = async (request) => {
      if (request.startsWith("DELETE /v1/join-codes")) throw new TypeError("Failed to fetch");
    };
    offer.close();
    await sleep(20);
    hub.gate = null;
    assert.equal(first.state.kind, "check", `${what}: it waits on, and is not told`);
    let back = computer;
    if (gone === "signed out, and in again") {
      await computer.life.end();
      back = await hub.device("tok", computer.store as Store);
      assert.equal(back.standing, "active");
    }
    const next = hub.offer(back, { goneMs: 30_000 });
    await next.start();
    if (next.state.kind !== "waiting") throw new Error(`${what}: ${next.state.kind}`);
    if (hears === "before the new code is scanned") await heard();

    await open(hub, next.state.link, { store });
    await reach("ask");
    if (hears === "as the new question is up") await act(heard);
    if (hears === "as the phone registers again") hub.gate = async (request) => void (request === "POST /v1/devices" && ((hub.gate = null), await heard()));
    await click(at("join-go"));
    await reach("check");
    const asks = await reaches(next, "confirm");
    assert.equal(at("join-check-code")!.dataset.code, asks.fingerprint, what);
    if (hears === "as the new check code is up") await act(heard);
    await act(async () => next.add());
    for (const end = Date.now() + 8_000; went.joined.length === 0 && Date.now() < end; ) await act(async () => sleep(10));
    if (hears === "once the phone is in") await act(heard);
    await act(async () => sleep(20));
    assert.equal(went.joined.length, 1, what);
    const session = went.joined.pop()!;
    assert.equal(session.device, hub.registrations.at(-1), what);
    assert.notEqual(session.device, waited.device, what);
    assert.deepEqual(loadSession(), session, `${what}: signed in as the device that is in`);
    assert.ok(hub.sessions.has(session.token), what);
    assert.ok(!hub.sessions.has(waited.token), `${what}: what the first page kept is over`);
    first.stop();
    wake();
    next.close();
    await act(async () => root?.unmount());
    localStorage.clear();
  }
});

test("…and scanned into the very tab that waits", async () => {
  const { hub, computer, offer, link } = await shown();
  await open(hub, link);
  await reach("ask");
  await click(at("join-go"));
  await reach("check");
  await reaches(offer, "confirm");
  hub.gate = async (request) => {
    if (request.startsWith("DELETE /v1/join-codes")) throw new TypeError("Failed to fetch");
  };
  offer.close();
  await sleep(20);
  hub.gate = null;
  const next = hub.offer(computer, { goneMs: 30_000 });
  await next.start();
  if (next.state.kind !== "waiting") throw new Error(next.state.kind);
  const { hash } = new URL(next.state.link);
  await act(async () => captureJoin({ pathname: "/join", search: "", hash }, { state: null, replaceState: () => undefined }));
  await reach("ask");
  await click(at("join-go"));
  await reach("check");
  assert.equal(at("join-check-code")!.dataset.code, (await reaches(next, "confirm")).fingerprint);
  await act(async () => next.add());
  for (const end = Date.now() + 8_000; went.joined.length === 0 && Date.now() < end; ) await act(async () => sleep(10));
  assert.equal(went.joined[0]?.device, hub.registrations.at(-1));
  assert.deepEqual(loadSession(), went.joined[0]);
  next.close();
});

test("offline as it opens: said, and asked again on a click — the code is still there", async () => {
  const { hub, offer, link } = await shown();
  hub.joins.next.set("POST /v1/join-codes/look", "offline");
  await open(hub, link);
  await reach("stuck");
  assert.match(container.textContent!, /This phone is offline\./);
  await click(at("join-again"));
  await reach("ask");
  offer.close();
});
