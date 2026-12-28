// The device that shows the QR code (`features/cloud/phone-join.tsx`): what a
// person sees and hears at each step, and what a click or a key does.
//
// What these pin above all is the step that decides: the check code is there
// to be compared, so "they match" is never what a stray click, an Enter or
// the focus lands on — it does nothing in its first second, says why, and
// stays where a keyboard or a reader finds it. And that every page offers the
// way that works: with a hub that takes no codes, the words and the steps are
// the 8-digit code's, as before.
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
const { default: jsQR } = await import("jsqr");
const { JoinHub, reaches } = await import("./fake-join-codes.js");
const { parseJoinCode } = await import("../src/lib/e2e/index.js");
const { HubApiError } = await import("../src/lib/hub/api.js");
const { AddBrowser } = await import("../src/features/cloud/add-browser.js");
const { AddChooser } = await import("../src/features/cloud/add-chooser.js");
const { LOOK_FIRST_MS, PhoneJoinCard, PhoneJoinRow } = await import("../src/features/cloud/phone-join.js");
const { PasswordHint } = await import("../src/features/cloud/phone-password.js");
const { LinkDoneView } = await import("../src/features/link/link-popup.js");
const { forgetJoinCodesAnswer, noteJoinCodes } = await import("../src/lib/hub/join-codes.js");
const { setHostMode } = await import("../src/lib/hub/hosts.js");
const { JoinOffer } = await import("../src/lib/hub/join-offer.js");
type JoinOfferState = import("../src/lib/hub/join-offer.js").JoinOfferState;
type CloudAccount = import("../src/lib/hub/account.js").CloudAccount;
type HubLink = import("../src/lib/hub/link.js").HubLink;

const PHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";
const LAPTOP = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/129.0.0.0 Safari/537.36";
Object.defineProperty(globalThis, "navigator", { configurable: true, value: window.navigator });
const on = (userAgent: string) => Object.defineProperty(window.navigator, "userAgent", { configurable: true, value: userAgent });

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check: () => boolean, what: string): Promise<void> {
  const end = Date.now() + 5_000;
  while (!check()) {
    if (Date.now() > end) throw new Error(`timed out: ${what}; the page: ${container.textContent}`);
    await act(async () => sleep(10));
  }
}
const at = (id: string) => container.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const click = (el: Element | null) => act(async () => void el!.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true })));
const focused = () => window.document.activeElement;
const nothing = () => undefined;

let root: ReturnType<typeof createRoot> | null = null;
async function show(node: React.ReactNode) {
  root ??= createRoot(container);
  await act(async () => root!.render(node));
}
beforeEach(async () => {
  on(LAPTOP);
  forgetJoinCodesAnswer();
  localStorage.clear();
  await act(async () => void (await i18n.changeLanguage("en")));
});
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  setHostMode(null);
});

/** The card alone, in the state a test puts it in. */
function card(state: JoinOfferState, over: { add?: () => Promise<void>; reject?: () => Promise<void>; start?: () => Promise<void> } = {}) {
  const none = async () => undefined;
  const account = { account: "a-1", deviceId: "d-1", session: { token: "t" }, api: { signInMethods: async () => ({ password: true, passkeys: 0 }) }, chain: null, onChange: () => nothing } as unknown as CloudAccount;
  return <PhoneJoinCard state={state} offer={{ start: none, add: none, reject: none, ...over }} account={account} link={{} as HubLink} onCode={nothing} onDevices={nothing} onDone={nothing} />;
}
const CONFIRM: JoinOfferState = { kind: "confirm", fingerprint: "ABCD-EFGH-IJKL-MNOP", left: false, limit: null, error: null };
const WAITING: JoinOfferState = { kind: "waiting", link: "https://my.example.test/join#J1-A-B", endsMs: Date.now() + 299_500, offline: false };

test("the check code comes: the focus goes to its heading, not to an answer, and a reader is told at once", async () => {
  await show(card(WAITING));
  const live = [...container.querySelectorAll('[role="status"].sr-only, [role="alert"].sr-only')];
  assert.equal(live.length, 2);
  await show(card(CONFIRM));
  assert.equal(focused()?.tagName, "H3");
  assert.match(focused()!.textContent!, /A phone wants to join\. Does it show this code\?/);
  // The regions were there before the words were: a region that comes with its words is not read.
  assert.deepEqual([...container.querySelectorAll('[role="status"].sr-only, [role="alert"].sr-only')], live);
  assert.equal(container.querySelector('[role="alert"].sr-only')!.textContent, "A phone wants to join. Does it show this code?");
  // The code is read letter by letter, and all 16 are there.
  assert.equal(at("join-check-code")!.querySelector(".sr-only")!.textContent, "A B C D, E F G H, I J K L, M N O P");
  assert.ok(!container.querySelector("form"), "an Enter submits nothing");
});

test("“they match” does nothing in its first second, says why, and keeps its place in the focus order; then it adds, and the focus has not moved", async () => {
  let added = 0;
  await show(card(CONFIRM, { add: async () => void added++ }));
  const match = at("phone-join-match") as HTMLButtonElement;
  const came = Date.now();
  assert.equal(match.disabled, false);
  assert.equal(match.tabIndex, 0);
  assert.equal(match.getAttribute("aria-disabled"), "true");
  const why = window.document.getElementById(match.getAttribute("aria-describedby")!)!;
  assert.match(why.textContent!, /Look at both codes first/);
  match.focus();
  await click(match);
  assert.equal(added, 0);
  assert.equal(focused(), match, "pressed early, it is still where the person is");
  const notMine = at("phone-join-not-mine") as HTMLButtonElement;
  assert.equal(notMine.disabled, false, "the other answer works from the start");
  notMine.focus();
  await until(() => !match.hasAttribute("aria-disabled"), "it to work");
  assert.ok(Date.now() - came >= LOOK_FIRST_MS - 50, `${Date.now() - came} ms`);
  assert.equal(focused(), notMine, "the focus does not jump to it");
  assert.equal(match.hasAttribute("aria-describedby"), false);
  await click(match);
  assert.equal(added, 1);
});

const ADDED = { kind: "added", device: "d-phone" } as const;

test("a phone that does not answer, or may be gone: said in those words, with what to do, and nobody turned away", async () => {
  await show(card({ kind: "scanned", slow: true, gone: true, offline: false }));
  assert.match(container.textContent!, /The phone is not answering\./);
  assert.match(container.textContent!, /It may be locked or offline\. Open the page on it again: it goes on by itself\./);
  assert.ok(at("phone-join-not-mine") && at("phone-join-again"));
  // This device's own network comes first: of the phone nothing is known then.
  await show(card({ kind: "scanned", slow: true, gone: true, offline: true }));
  assert.match(container.textContent!, /This device is offline\./);
  assert.doesNotMatch(container.textContent!, /It may be locked or offline|not answering/);
  assert.equal(at("phone-join")!.dataset.signal, undefined);

  let added = 0;
  let another = 0;
  const over = { add: async () => void added++, start: async () => void another++ };
  await show(card(CONFIRM, over));
  await until(() => !at("phone-join-match")!.hasAttribute("aria-disabled"), "“they match” to work");
  await show(card({ ...CONFIRM, left: true }, over));
  assert.match(container.textContent!, /The phone may have stopped waiting\./);
  assert.match(container.textContent!, /Look at your phone again\. If it still shows this very code, add it\./);
  assert.equal(at("join-check-code")!.dataset.code, CONFIRM.fingerprint, "the code to compare is still there");
  await click(at("phone-join-match"));
  assert.equal(added, 0, "a click meant for what was there before lands on nothing");
  await until(() => !at("phone-join-match")!.hasAttribute("aria-disabled"), "it to work again");
  await click(at("phone-join-match"));
  assert.equal(added, 1);
  await click(at("phone-join-again"));
  assert.equal(another, 1);
});

test("added, and the phone not heard of: “in” is not said; after a while, what to do is", async () => {
  await show(card({ ...ADDED, phone: "coming" }));
  assert.match(container.textContent!, /Added\. Waiting for your phone\./);
  assert.equal(at("phone-join")!.dataset.signal, undefined);
  assert.ok(at("phone-join-done"));
  await show(card({ ...ADDED, phone: "late" }));
  assert.match(container.textContent!, /Added, but your phone has not come in yet\./);
  assert.match(container.textContent!, /remove the phone in my devices, then show a new code and scan it again\./);
  assert.equal(container.querySelector('[role="alert"].sr-only')!.textContent, "Added, but your phone has not come in yet.");
  assert.ok(at("phone-join-remove"));
  assert.doesNotMatch(container.textContent!, /Your phone is in/);
});

test("the device it takes the place of is offered for removal once the phone is in, not before: until then it may be all the phone has", async () => {
  const row = (id: string, more: object) => ({ id, createdMs: 1, lastSeenMs: 1, inChain: true, removed: false, kind: null, uaLabel: "iPhone · Safari", replaces: null, online: false, ...more });
  const record = { info: { id: "d-old", signKey: new Uint8Array(32), dhKey: new Uint8Array(32) }, host: undefined, status: { type: "active" } };
  const account = {
    account: "a-old",
    deviceId: "d-1",
    session: { token: "t" },
    api: { me: async () => ({ account: "a-old", devices: [row("d-old", {}), row("d-phone", { replaces: "d-old" })], machines: [], plan: null, signInChanges: [] }) },
    chain: { device: (id: string) => (id === "d-old" ? record : undefined), deviceRecord: () => undefined, machine: () => undefined, voidsRecoveryWords: () => false, machineKeyEpochs: () => 0, machines: new Map(), devices: new Map() },
    heldBack: null,
    onChange: () => nothing,
  } as unknown as CloudAccount;
  const link = { onControl: () => nothing, onPresence: () => nothing, onState: () => nothing } as unknown as HubLink;
  const none = async () => undefined;
  const at3 = (phone: "coming" | "late" | "in") => <PhoneJoinCard state={{ ...ADDED, phone }} offer={{ start: none, add: none, reject: none }} account={account} link={link} onCode={nothing} onDevices={nothing} onDone={nothing} />;
  await show(at3("in"));
  await until(() => at("retire-replaced") !== null, "the old one to be offered");
  for (const phone of ["coming", "late"] as const) {
    await show(at3(phone));
    await act(async () => sleep(50));
    assert.equal(at("retire-replaced"), null, phone);
  }
});

test("the way in on “my devices” goes once a phone came in by it, or was on its way as this was closed — not where it never came", async (t) => {
  const started = t.mock.method(JoinOffer.prototype, "start");
  for (const [phone, stays] of [["coming", false], ["late", true], ["in", false]] as const) {
    localStorage.clear();
    const hub = new JoinHub();
    const { account, link } = await computer(hub);
    await show(<AddBrowser account={account} link={link} ask={{ mode: "phone" }} onDone={nothing} onDevices={nothing} />);
    await until(() => at("phone-join-qr") !== null, "the code");
    await act(async () => (started.mock.calls.at(-1)!.this as unknown as { set(s: JoinOfferState): void }).set({ ...ADDED, phone }));
    await show(<PhoneJoinRow account={account} onOpen={nothing} />);
    await until(() => (at("phone-join-row") !== null) === stays, `the way in to ${stays ? "stay" : "go"}: ${phone}`);
  }
});

test("“not mine”, with no network: not finished, stay; then done, or the person's to try again", async () => {
  await show(card({ kind: "rejecting", offline: true }));
  assert.match(container.textContent!, /Not finished yet\. Don't close this page\./);
  assert.match(container.textContent!, /It tries again by itself as soon as it is back\./);
  assert.equal(at("phone-join-reject-again"), null, "nothing to click while it does");
  let again = 0;
  await show(card({ kind: "rejectFailed", error: new HubApiError(503, "unavailable", "x") }, { reject: async () => void again++ }));
  assert.match(container.textContent!, /It can read nothing until you add it\./);
  await click(at("phone-join-reject-again"));
  assert.equal(again, 1);
  await show(card({ kind: "rejected", why: "notMine" }));
  assert.match(container.textContent!, /Turned away\.[\s\S]*Nothing was added\./);
  await show(card({ kind: "inChain", device: "d-2" }));
  assert.ok(at("phone-join-remove"), "in the account already: to where it can be removed");
});

test("a code that ran out, was replaced, or whose phone went: each in its own words, and another in place", async () => {
  let made = 0;
  const said = new Set<string>();
  for (const why of ["expired", "replaced", "lost", "waited"] as const) {
    await show(card({ kind: "over", why }, { start: async () => void made++ }));
    said.add(container.querySelector("h3")!.textContent!);
    await click(at("phone-join-again"));
  }
  assert.equal(said.size, 4);
  assert.equal(made, 4);
  assert.match(container.textContent!, /The phone stopped waiting\.[\s\S]*Nothing was added\. Show a new code/);
});

test("offline with the code up: said in a colour that has a mark of its own, as every coloured line has", async () => {
  await show(card({ kind: "waiting", link: "https://my.example.test/join#J1-A", endsMs: Date.now() + 60_000, offline: true }));
  const said = [...container.querySelectorAll<HTMLElement>('[role="status"]')].find((e) => /This device is offline\./.test(e.textContent!))!;
  assert.equal(said.dataset.signal, "warn");
});

let accounts = 0;
/** A signed-in computer of the tests' hub, as the pages take it: of an account of its own, as what was put away is kept by account. */
async function computer(hub: InstanceType<typeof JoinHub>): Promise<{ account: CloudAccount; link: HubLink }> {
  (hub as { account: string }).account = `a-${++accounts}`;
  return { account: await hub.computer(), link: { ...hub.link, onPresence: () => nothing, onState: () => nothing, state: "open" } as unknown as HubLink };
}

/** The link in the QR code the page shows, read from its squares as a camera reads them. */
function camera(): URL {
  const qr = at("phone-join-qr")!;
  const svg = qr.matches("svg") ? qr : qr.querySelector("svg")!;
  const size = Number(svg.getAttribute("viewBox")!.split(" ")[2]);
  const scale = 4;
  const pixels = new Uint8ClampedArray((size * scale) ** 2 * 4).fill(255);
  for (const [, x, y] of svg.querySelector("path")!.getAttribute("d")!.matchAll(/M(\d+) (\d+)h1v1h-1z/g))
    for (let dy = 0; dy < scale; dy++) for (let dx = 0; dx < scale; dx++) pixels.fill(0, ((Number(y) * scale + dy) * size * scale + Number(x) * scale + dx) * 4, ((Number(y) * scale + dy) * size * scale + Number(x) * scale + dx) * 4 + 3);
  const read = jsQR(pixels, size * scale, size * scale);
  assert.ok(read, "a camera reads it");
  return new URL(read.data);
}

test("the whole way on the page: one click shows the code, one more adds the phone that scanned it", async () => {
  const hub = new JoinHub();
  const { account, link } = await computer(hub);
  await show(<AddBrowser account={account} link={link} ask={{}} onDone={nothing} onDevices={nothing} />);
  await until(() => at("phone-join-start") !== null, "the way in");
  assert.match(container.textContent!, /Use Droppen on your phone/);
  assert.deepEqual(hub.joins.codes, [], "none is made before it is asked for");
  await click(at("phone-join-start"));
  await until(() => at("phone-join-qr") !== null, "the code");
  assert.match(at("phone-join-left")!.textContent!, /^Works once\. (5:00|4:5\d) left\.$/);
  assert.ok(!container.innerHTML.includes("J1-"), "the link is in the picture alone");
  const scanned = camera();
  assert.equal(scanned.pathname + scanned.search, "/join");

  const phone = hub.phone(parseJoinCode(scanned.hash)!);
  await act(async () => phone.look());
  await act(async () => phone.join());
  await until(() => at("phone-join-match") !== null, "the check code");
  const check = await reaches(phone, "check");
  assert.equal(at("join-check-code")!.dataset.code, check.fingerprint);
  await until(() => !at("phone-join-match")!.hasAttribute("aria-disabled"), "“they match” to work");
  await click(at("phone-join-match"));
  await until(() => at("phone-join")!.dataset.state === "added", "it to be signed in");
  assert.equal(at("phone-join")!.dataset.phone, "coming");
  assert.match(container.textContent!, /Added\. Waiting for your phone\./);
  assert.doesNotMatch(container.textContent!, /Your phone is in/, "not said before it is");
  await act(async () => void (await reaches(phone, "joined")));
  hub.online.add(hub.registrations.at(-1)!);
  await until(() => at("phone-join")!.dataset.phone === "in", "the phone to be in");
  assert.match(container.textContent!, /Your phone is in\./, "and of what it finds there, nothing");
  // It offered this for the first phone; from here on it is under "add a device".
  await show(<PhoneJoinRow account={account} onOpen={nothing} />);
  assert.equal(container.innerHTML, "");
});

test("asked for from elsewhere, the code is made at once — once, even as React draws the page twice", async () => {
  const hub = new JoinHub();
  const { account, link } = await computer(hub);
  await show(
    <React.StrictMode>
      <AddBrowser account={account} link={link} ask={{ mode: "phone" }} onDone={nothing} onDevices={nothing} />
    </React.StrictMode>,
  );
  await until(() => at("phone-join-qr") !== null, "the code");
  assert.equal(hub.joins.codes.length, 1);
});

test("a phone may show the code too: it speaks of another phone", async () => {
  on(PHONE);
  const hub = new JoinHub();
  const { account, link } = await computer(hub);
  await show(<AddBrowser account={account} link={link} ask={{ mode: "phone" }} onDone={nothing} onDevices={nothing} />);
  await until(() => at("phone-join-qr") !== null, "the code");
  assert.match(container.textContent!, /Scan this with the other phone's camera/);
  await click(at("phone-join-code"));
  assert.ok(at("add-device-pairing"), "without a camera, the 8-digit code");
  await click(at("add-browser-phone"));
  await until(() => at("phone-join-qr") !== null, "and back to the QR code");
});

test("a hub that takes no codes: every page says and offers what it did before", async () => {
  for (const mode of ["off", "absent"] as const) {
    const hub = new JoinHub();
    hub.joins.mode = mode;
    const { account, link } = await computer(hub);
    forgetJoinCodesAnswer();
    await show(<PhoneJoinRow account={account} onOpen={nothing} />);
    await until(() => hub.joins.calls.length === 1, "the hub to be asked");
    await act(async () => sleep(5));
    assert.equal(container.innerHTML, "", `${mode}: no way in that leads nowhere`);
    await show(<AddBrowser account={account} link={link} ask={{ mode: "phone" }} onDone={nothing} onDevices={nothing} />);
    await until(() => at("add-device-pairing") !== null, "the 8-digit code's page");
    assert.equal(at("phone-join"), null);
    assert.equal(at("add-browser-phone"), null);
    assert.ok(!/QR code instead|show the QR code/.test(container.textContent!));
    assert.equal(hub.joins.calls.length, 1, "asked once for all of the page");
    await act(async () => root?.unmount());
    root = null;
  }
});

test("switched off once the code was asked for, or with one out: said, and on to the 8-digit code", async () => {
  for (const out of [false, true]) {
    const hub = new JoinHub();
    const { account, link } = await computer(hub);
    forgetJoinCodesAnswer();
    await show(<AddBrowser account={account} link={link} ask={{}} onDone={nothing} onDevices={nothing} />);
    await until(() => at("phone-join-start") !== null, "the way in");
    if (!out) hub.joins.mode = "off";
    await click(at("phone-join-start"));
    if (out) {
      await until(() => at("phone-join-qr") !== null, "the code");
      hub.joins.mode = "off";
      await act(async () => hub.push({ t: "device_registered", device: "d-x", created_ms: Date.now() }));
    }
    await until(() => at("phone-join-off") !== null, `why (${out})`);
    assert.match(at("phone-join-off")!.textContent!, /not available right now\. Nothing was added\. Use an 8-digit code instead:/);
    assert.equal(at("phone-join-off")!.getAttribute("role"), "status");
    assert.ok(at("add-device-pairing"));
    assert.equal(at("add-browser-phone"), null, "no way back to what does not work");
    await act(async () => root?.unmount());
    root = null;
  }
});

test("adding a device: the choice says what a phone does, by what the hub takes", async () => {
  const words = async (phoneJoin: boolean) => {
    await show(<AddChooser credentials={null} phoneJoin={phoneJoin} onPick={nothing} onCancel={nothing} />);
    return at("add-browser")!.textContent!;
  };
  assert.match(await words(true), /A phone scans a QR code you show here: nothing to type on it\./);
  const before = await words(false);
  assert.ok(!/A phone scans/.test(before));
  assert.match(before, /8-digit code/);
});

test("the sign-in window's next step: the QR code where the hub takes them, else the steps by hand, each with its own main button", async () => {
  setHostMode({ origin: "https://hub.test", app: "https://my.example.test" } as never);
  const hub = new JoinHub();
  const { account, link } = await computer(hub);
  await show(<LinkDoneView machine="m-1" already={false} phone={{ account, link }} />);
  assert.ok(at("phone-join-start"));
  assert.equal(at("link-next-url"), null);
  assert.equal(at("link-open-devices")!.dataset.variant, undefined);
  await click(at("phone-join-code"));
  assert.ok(at("link-next-url"));
  assert.equal(at("link-open-devices")!.dataset.variant, "primary");
  await click(at("add-browser-phone"));

  // Switched off with the code asked for: said, though the window's own offer goes with it.
  hub.joins.mode = "off";
  await click(at("phone-join-start"));
  await until(() => at("phone-join-off") !== null, "why");
  noteJoinCodes(account.account, false);
  await show(<LinkDoneView machine="m-1" already={false} />);
  assert.ok(at("phone-join-off"));
  assert.ok(at("link-next-url"));
  assert.equal(at("add-browser-phone"), null);
});

test("no password offered for a phone that needs none — and still where it does", async () => {
  const hub = new JoinHub();
  const { account, link } = await computer(hub);
  const me = account.api.me.bind(account.api);
  account.api.me = async (token: string) => ({ ...(await me(token)), credentials: { password: false, passkeys: 1 } }) as never;
  Object.assign(globalThis, { PublicKeyCredential: function PublicKeyCredential() {} });
  Object.defineProperty(window.navigator, "credentials", { configurable: true, value: { create: async () => null, get: async () => null } });
  hub.joins.mode = "off";
  await show(<PasswordHint account={account} link={link} />);
  await until(() => at("password-hint") !== null, "the offer, where a phone signs in");
  await act(async () => noteJoinCodes(account.account, true));
  assert.equal(at("password-hint"), null);
});

test("the way in on 「我的设备」 opens the code, and is put away with its ×", async () => {
  const hub = new JoinHub();
  const { account } = await computer(hub);
  let opened = 0;
  await show(<PhoneJoinRow account={account} onOpen={() => opened++} />);
  await until(() => at("phone-join-row") !== null, "the row");
  await click(at("phone-join-open"));
  assert.equal(opened, 1);
  await click(at("phone-join-dismiss"));
  assert.equal(at("phone-join-row"), null);
});
