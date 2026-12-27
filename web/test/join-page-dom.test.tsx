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
const { MemoryKeyStore } = await import("../src/lib/e2e/index.js");
const { CloudAccount } = await import("../src/lib/hub/account.js");
const { saveSession } = await import("../src/lib/hub/api.js");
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
const went: { app: HubSession[]; signIn: number } = { app: [], signIn: 0 };
beforeEach(async () => {
  localStorage.clear();
  Object.assign(went, { app: [], signIn: 0 });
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
        open={(session, opts) => CloudAccount.open(api, session, store, { origin: HUB_ORIGIN, seen: browserSeen(store), ...opts })}
        onApp={(session) => void went.app.push(session)}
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
  assert.equal(went.app.length, 0);
  await act(async () => offer.add());
  for (const end = Date.now() + 8_000; went.app.length === 0 && Date.now() < end; ) await act(async () => sleep(10));
  assert.equal(went.app.length, 1);
  assert.equal(went.app[0]!.device, hub.registrations.at(-1));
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
  assert.equal(went.app.length, 0);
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
  assert.equal(went.app.length, 0);
  offer.close();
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
