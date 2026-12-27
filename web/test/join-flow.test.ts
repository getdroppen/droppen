// A phone joins by the code a computer of the account shows: both ends
// (`JoinOffer`, `JoinPhone`) over the fake hub, with the real chain, pairing
// and delivery between them.
import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { type JoinCode, joinPairingCode, joinToken, base32, hex, MemoryKeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { HubApiError } from "../src/lib/hub/api.js";
import type { JoinOffer, JoinOfferDeps } from "../src/lib/hub/join-offer.js";
import type { JoinPhone } from "../src/lib/hub/join-phone.js";
import { whoIsHere } from "../src/lib/hub/join-phone.js";
import { MeStore } from "../src/lib/hub/me.js";
import { PairingResponder, runCodeInitiator } from "../src/lib/hub/pairing.js";
import { browserOf, browserStorage, HUB_ORIGIN, pairBrowser } from "./fake-keys-hub.js";
import { JoinHub, reaches, scan } from "./fake-join-codes.js";

const running: { close?(): void; stop?(): void }[] = [];
afterEach(() => {
  for (const r of running.splice(0)) (r.close ?? r.stop)?.call(r);
});
function track<T extends JoinOffer | JoinPhone>(r: T): T {
  running.push(r);
  return r;
}
const until = async (holds: () => boolean, what: string, ms = 3_000) => {
  for (const end = Date.now() + ms; !holds(); ) {
    if (Date.now() > end) throw new Error(`waited ${ms} ms for ${what}`);
    await new Promise((r) => setTimeout(r, 2));
  }
};
const settle = (ms = 40) => new Promise((r) => setTimeout(r, ms));

async function shown(deps: Partial<JoinOfferDeps> = {}, hub = new JoinHub()): Promise<{ hub: JoinHub; computer: CloudAccount; offer: JoinOffer; code: JoinCode }> {
  const computer = await hub.computer();
  const offer = track(hub.offer(computer, deps));
  await offer.start();
  return { hub, computer, offer, code: scan(offer) };
}

test("scan, Join, compare, confirm: the phone is a full device with its keys, and nothing was typed", async () => {
  const { hub, computer, offer, code } = await shown();
  const store = new MemoryKeyStore();
  const phone = track(hub.phone(code, store));
  await phone.look();
  assert.deepEqual(phone.state, { kind: "ask", email: "someone@example.test", trouble: null });
  assert.equal(offer.state.kind, "waiting", "looking at it uses nothing");
  await phone.join();
  const there = await reaches(phone, "check");
  const here = await reaches(offer, "confirm");
  assert.equal(here.fingerprint, there.fingerprint, "the same check code on both");
  assert.equal(here.fingerprint.replace(/[^0-9A-Z]/gi, "").length, 16, "all of it: 80 bits");
  assert.equal(computer.chain!.admins().length, 1, "nothing is signed before the person says so");
  await offer.add();
  assert.equal(offer.state.kind, "added");
  const { session } = await reaches(phone, "joined");
  await computer.sync();
  assert.equal(computer.chain!.admin(session.device!)?.info.id, session.device, "a full device");
  // The phone goes on with its own session, and opens what the account holds.
  const again = await CloudAccount.open(hub.api(), session, store, { origin: HUB_ORIGIN, ...browserOf(store) });
  assert.equal(again.standing, "active");
  assert.deepEqual(await again.vault.epochs(), [0], "it holds the account's key");
  again.stopSession();
});

const refusal = (status: number, error: string, more: object = {}) => ({ status, body: { error, message: "test", ...more } });
const counted = (hub: JoinHub, request: string) => hub.joins.calls.filter((c) => c.request === request).length;
const REDEEM = "POST /v1/join-codes/redeem";
const LOOK = "POST /v1/join-codes/look";
const STATUS = "GET /v1/join-codes/{id}";
const REJECT = "DELETE /v1/join-codes/{id}";
const MAKE = "POST /v1/join-codes";

/** Both ends up to the person's look at the two check codes. */
async function compared(deps: Partial<JoinOfferDeps> = {}, hub = new JoinHub()) {
  const s = await shown(deps, hub);
  const store = new MemoryKeyStore();
  const phone = track(s.hub.phone(s.code, store));
  await phone.look();
  await phone.join();
  await reaches(s.offer, "confirm");
  return { ...s, phone, store };
}

// ---- the secret, and what the code is used for

test("nothing that leaves either end, or is kept by it, has the secret or the pairing code: the hub knows the token alone", async () => {
  const { hub, computer, code, offer } = await shown();
  const secrets = [hex(code.secret), base32(code.secret), await joinPairingCode(code), Buffer.from(code.secret).toString("base64").replace(/=+$/, "")];
  const token = await joinToken(code);
  const store = new MemoryKeyStore();
  const phone = track(hub.phone(code, store));
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  await offer.add();
  await reaches(phone, "joined");
  const sent = hub.sent.join("\n");
  assert.ok(sent.includes(token), "the search finds what is there: the token went");
  const kept = JSON.stringify([...browserStorage(store).values, ...browserStorage(computer.store).values, await dump(store), await dump(computer.store as MemoryKeyStore)]);
  assert.ok(kept.includes(phone.state.kind === "joined" ? phone.state.session.device! : "?"), "and in what is kept: the device's id is there");
  for (const secret of secrets) {
    assert.ok(!sent.toLowerCase().includes(secret.toLowerCase()), `not sent: ${secret}`);
    assert.ok(!kept.toLowerCase().includes(secret.toLowerCase()), `not kept: ${secret}`);
  }
  assert.equal(hex(code.secret), "00".repeat(16), "and the phone forgot it once it was in");
});

async function dump(store: MemoryKeyStore): Promise<unknown> {
  const out: Record<string, unknown> = {};
  for (const name of await store.list("")) {
    const value: unknown = await store.get(name);
    out[name] = value instanceof Uint8Array ? hex(value) : value;
  }
  return out;
}

test("opening the link only looks; Join uses the code, once however often it is tapped", async () => {
  const { hub, offer, code } = await shown();
  const phone = track(hub.phone(code));
  await phone.look();
  await settle();
  assert.equal(counted(hub, REDEEM), 0);
  assert.equal(hub.registrations.length, 1, "the computer alone");
  await Promise.all([phone.join(), phone.join(), phone.join()]);
  await reaches(offer, "confirm");
  assert.equal(counted(hub, REDEEM), 1);
  assert.equal(hub.registrations.length, 2);
});

test("a code left lying on the phone runs out there too", async () => {
  const { hub, code } = await shown();
  hub.joins.last!.expiresMs = hub.now() + 30;
  const phone = track(hub.phone(code));
  await phone.look();
  assert.equal(phone.state.kind, "ask");
  assert.equal((await reaches(phone, "stopped")).why, "invalid");
  assert.equal(counted(hub, REDEEM), 0);
});

// ---- whose account it is

test("the chain is not of the account the code names: it stops, no key is taken, the sign-in is let go", async () => {
  const { hub, offer, code } = await shown();
  const phone = track(hub.phone({ ...code, accountFingerprint: new Uint8Array(16).fill(7) }));
  await phone.look();
  await phone.join();
  assert.equal((await reaches(phone, "stopped")).why, "mismatch");
  assert.equal(hub.pairings.size, 0, "it opened no pairing: nothing asks the computer to add it");
  await settle();
  assert.notEqual(offer.state.kind, "confirm");
  assert.ok(![...hub.sessions.values()].some((s) => s.kind === "device" && s.device === hub.registrations[1]), "signed out");
});

test("another account's chain served only once the keys come: the same", async () => {
  const { hub, offer, code } = await shown();
  const phone = track(hub.phone(code));
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  // From here on the phone is served another account's chain (its own look at the first one is behind it).
  const other = new JoinHub();
  await other.computer();
  const served = other.chain;
  const isPhone = () => hub.sent.at(-1)!.includes(`ds-${hub.registrations[1]}`);
  hub.chainServed = async (from) => (isPhone() ? (from === 0 ? served : []) : undefined);
  await offer.add();
  const { why } = await reaches(phone, "stopped");
  assert.equal(why, "mismatch");
  assert.notEqual(phone.state.kind, "joined");
});

// ---- a new device, always

test("a browser that was a device of the account before registers a new one, in the old one's place", async () => {
  const { hub, computer, offer, code } = await shown();
  const store = new MemoryKeyStore();
  const before = await pairBrowser(hub, computer, { store });
  before.stopSession();
  const old = before.deviceId;
  const phone = track(hub.phone(code, store));
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  const device = hub.registrations.at(-1)!;
  assert.notEqual(device, old);
  assert.equal(hub.joins.last!.device, device, "the code's device: the computer finds it");
  assert.equal(hub.replaces.get(device), old, "and is told which one it takes the place of");
  await offer.add();
  await reaches(phone, "joined");
});

test("a registration refused leaves the browser the device it was", async () => {
  const { hub, computer, code } = await shown();
  const store = new MemoryKeyStore();
  const before = await pairBrowser(hub, computer, { store });
  before.stopSession();
  const kept = [...browserStorage(store).values].filter(([k]) => k.includes("device"));
  hub.refuseRegistrations = "device_rate";
  const phone = track(hub.phone(code, store));
  await phone.look();
  await phone.join();
  assert.equal((await reaches(phone, "stopped")).why, "refused");
  assert.deepEqual([...browserStorage(store).values].filter(([k]) => k.includes("device")), kept);
});

test("a sign-in from the code never registers a second device by itself", async () => {
  const { hub, offer, code } = await shown();
  const phone = track(hub.phone(code));
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  assert.equal(hub.registrations.length, 2);
  await assert.rejects(
    CloudAccount.open(hub.api(), { account: hub.account, token: hub.joins.last!.login!, expiresMs: Date.now() + 60_000 }, new MemoryKeyStore(), { origin: HUB_ORIGIN, ...browserOf(new MemoryKeyStore()), newDevice: true }),
    (e) => e instanceof HubApiError && e.code === "join_code_used",
  );
});

test("who is here: this account goes on to the app, another is said, nobody joins — before anything is used", async () => {
  const { hub, computer, code } = await shown();
  const ask = (store: MemoryKeyStore, kept: { account: string; token: string; expiresMs: number; device?: string } | null, on = hub) =>
    whoIsHere({
      api: on.api(),
      store,
      code,
      open: (session) => CloudAccount.open(on.api(), session, store, { origin: HUB_ORIGIN, ...browserOf(store) }),
      wipe: async (account) => account.stopSession(),
      storage: browserStorage(store),
      kept,
    });
  assert.equal((await ask(new MemoryKeyStore(), null)).kind, "nobody");
  const here = new MemoryKeyStore();
  const mine = await pairBrowser(hub, computer, { store: here });
  assert.equal((await ask(here, { ...mine.session })).kind, "app");
  // Another account, by its key: the hub may say any address.
  const other = new JoinHub();
  const theirs = await other.computer();
  const there = await ask(theirs.store as MemoryKeyStore, { ...theirs.session }, other);
  assert.equal(there.kind, "other");
  assert.equal(there.kind === "other" ? there.email : null, "someone@example.test");
  if (there.kind === "other") there.account.stopSession();
  assert.equal(counted(hub, REDEEM), 0);
  // Signed in to it with a password once, never added: this join goes on, as a new device.
  const waiting = new MemoryKeyStore();
  const never = await hub.device("tok", waiting);
  assert.equal((await ask(waiting, { ...never.session })).kind, "nobody");
});

// ---- the person's answer

test("Not mine: the code, the sign-in and the device go at once, and the phone hears of it", async () => {
  const { hub, computer, offer, phone } = await compared();
  await offer.reject();
  assert.deepEqual(offer.state, { kind: "rejected", why: "notMine" });
  assert.equal(counted(hub, REJECT), 1);
  assert.equal((await reaches(phone, "stopped")).why, "cancelled");
  await computer.sync();
  assert.equal(computer.chain!.devices.size, 1);
  // Over is over: nothing more is asked.
  const asked = hub.joins.calls.length;
  await settle();
  assert.equal(hub.joins.calls.length, asked);
});

test("Not mine before the check code came, and before the phone registered", async () => {
  const { hub, offer, code } = await shown();
  const phone = track(hub.phone(code));
  await phone.look();
  // Held where it has redeemed and not registered.
  let go = () => {};
  const held = new Promise<void>((r) => (go = r));
  hub.gate = async (request) => (request === "POST /v1/devices" ? held : undefined);
  const joining = phone.join();
  await reaches(offer, "scanned");
  await offer.reject();
  assert.equal(offer.state.kind, "rejected");
  go();
  await joining;
  assert.equal((await reaches(phone, "stopped")).why, "cancelled");
  assert.equal(hub.registrations.length, 1);
});

test("Not mine of a device that is in the account already: said, to be removed there", async () => {
  const { hub, computer, offer } = await compared();
  const device = hub.registrations.at(-1)!;
  // Another full device added it meanwhile.
  const { signKey, dhKey } = { signKey: hub.devices.get(device)!.sign, dhKey: hub.devices.get(device)!.dh };
  await computer.append({ type: "addDevice3", device: { id: device, signKey: Uint8Array.from(Buffer.from(signKey, "hex")), dhKey: Uint8Array.from(Buffer.from(dhKey, "hex")), flags: { host: false, admin: true } } });
  await offer.reject();
  assert.deepEqual(offer.state, { kind: "inChain", device });
});

test("Not mine offline: said to be unfinished, tried once more as the hub is back, and only then the person's to ask for", async () => {
  const { hub, offer } = await compared();
  let offline = true;
  hub.gate = async (request) => {
    if (offline && request.includes("join-codes")) throw new TypeError("Failed to fetch");
  };
  await offer.reject();
  assert.deepEqual(offer.state, { kind: "rejecting", offline: true });
  await settle();
  assert.deepEqual(offer.state, { kind: "rejecting", offline: true }, "it waits");
  const tries = () => hub.sent.filter((s) => s.startsWith("DELETE") && s.includes("join-codes")).length;
  assert.equal(tries(), 1, "and does not try over and over");
  offline = false;
  await reaches(offer, "rejected");
  assert.equal(tries(), 2);
});

test("…and the second try failing too, it is the person's", async () => {
  const { hub, offer } = await compared();
  hub.joins.next.set(REJECT, "offline");
  const failing = offer.onState((s) => {
    if (s.kind === "rejecting" && s.offline) hub.joins.next.set(REJECT, "offline");
  });
  await offer.reject();
  failing();
  await reaches(offer, "rejectFailed");
  await settle();
  assert.equal(offer.state.kind, "rejectFailed", "no third try by itself");
  assert.equal(counted(hub, REJECT), 2);
  await offer.reject();
  assert.equal(offer.state.kind, "rejected");
});

test("Not mine whose answer was lost is found done", async () => {
  const { hub, offer } = await compared();
  hub.joins.next.set(REJECT, "lost");
  await offer.reject();
  await reaches(offer, "rejected");
  assert.equal(counted(hub, REJECT), 1);
});

test("adding it fails for now: the check code stays, and the same phone is added by the next try", async () => {
  const { hub, offer, phone } = await compared();
  hub.failMail = 1;
  await offer.add();
  const again = offer.state;
  assert.equal(again.kind, "confirm");
  assert.ok(again.kind === "confirm" && again.error instanceof HubApiError);
  await offer.add();
  assert.equal(offer.state.kind, "added");
  await reaches(phone, "joined");
});

test("a phone whose keys do not prove the secret is turned away unasked", async () => {
  const { hub, offer, code } = await shown();
  // It got in with the token (a hub's own device, say), and has another secret for the pairing.
  const token = await joinToken(code);
  const impostor = { accountFingerprint: code.accountFingerprint, secret: new Uint8Array(16).fill(9) };
  const phone = track(hub.phone(impostor));
  const known = await joinToken(impostor);
  const base = hub.fetch;
  hub.fetch = (input, init) => base(input, typeof init?.body === "string" ? { ...init, body: init.body.replace(known, token) } : init);
  const swapped = track(hub.phone(impostor));
  phone.stop();
  impostor.secret.fill(9);
  await swapped.look();
  await swapped.join();
  await reaches(offer, "rejected");
  assert.deepEqual(offer.state, { kind: "rejected", why: "unproved" });
  assert.equal((await reaches(swapped, "stopped")).why, "cancelled");
});

// ---- where the code stands

test("the code ran out: said, and another is made in its place", async () => {
  const { hub, offer, code } = await shown();
  hub.joins.expire();
  assert.equal((await reaches(offer, "over")).why, "expired");
  const asked = counted(hub, STATUS);
  await settle();
  assert.equal(counted(hub, STATUS), asked, "nothing more is asked");
  const phone = track(hub.phone(code));
  await phone.look();
  assert.equal((await reaches(phone, "stopped")).why, "invalid");
  await offer.start();
  assert.notEqual(hex(scan(offer).secret), hex(code.secret));
});

test("a newer code, made in another tab, replaces the first, which says so; its phone is turned away", async () => {
  const { hub, computer, offer, phone } = await compared();
  const other = track(hub.offer(computer));
  await other.start();
  assert.equal((await reaches(offer, "over")).why, "replaced");
  assert.equal((await reaches(phone, "stopped")).why, "cancelled");
  assert.equal(other.state.kind, "waiting");
});

test("polled at its pace, and at once as a device registers", async () => {
  const { hub, offer, code } = await shown({ pollMs: 60_000 });
  const phone = track(hub.phone(code));
  await phone.look();
  await phone.join();
  await until(() => counted(hub, STATUS) > 0, "the question the push brings");
  await until(() => offer.state.kind === "scanned" || offer.state.kind === "confirm", "the answer");
});

test("no push comes: polling finds the phone", async () => {
  const hub = new JoinHub();
  hub.pushes = false;
  const { offer } = await compared({}, hub);
  assert.equal(offer.state.kind, "confirm");
});

test("offline a while is said, and goes by; the time left is as the hub last said", async () => {
  const { hub, offer } = await shown();
  let offline = true;
  hub.gate = async (request) => {
    if (offline && request.includes("join-codes")) throw new TypeError("Failed to fetch");
  };
  await until(() => offer.state.kind === "waiting" && offer.state.offline, "it to be said");
  offline = false;
  hub.joins.last!.expiresMs = Date.now() + 100_000;
  await until(() => offer.state.kind === "waiting" && !offer.state.offline, "it to go by");
  const { state } = offer;
  assert.ok(state.kind === "waiting" && Math.abs(state.endsMs - (Date.now() + 100_000)) < 2_000);
});

test("a phone that goes away before it is done: waited for a while, then said", async () => {
  const { hub, offer, code } = await shown({ goneMs: 400 });
  const phone = track(hub.phone(code));
  await phone.look();
  hub.gate = async (request) => {
    if (request === "POST /v1/pairings") throw new TypeError("Failed to fetch");
  };
  await phone.join();
  await until(() => offer.state.kind === "scanned" && offer.state.slow, "another code to be offered");
  assert.equal((await reaches(offer, "over")).why, "lost");
  await until(() => counted(hub, REJECT) === 1, "it not to be left behind");
});

test("the screen goes away: the code is taken back, and nothing more is asked", async () => {
  const { hub, offer, phone } = await compared();
  offer.close();
  assert.equal((await reaches(phone, "stopped")).why, "cancelled");
  const asked = hub.joins.calls.length;
  await settle();
  assert.equal(hub.joins.calls.length, asked);
  assert.equal(hub.joins.last!.state, "rejected");
});

test("the screen goes away while the phone is being added: it is", async () => {
  const { hub, computer, offer, phone } = await compared();
  const adding = offer.add();
  offer.close();
  await adding;
  const { session } = await reaches(phone, "joined");
  assert.ok(computer.chain!.admin(session.device!));
  assert.equal(counted(hub, REJECT), 0);
});

// ---- proving it is you

test("a sign-in too old proves who it is first: the same code is made with it, a wrong proof asks again", async () => {
  const hub = new JoinHub();
  hub.askProof = true;
  const offer = track(hub.offer(await hub.computer()));
  await offer.start();
  assert.deepEqual(offer.state, { kind: "prove", error: null });
  await offer.start({ currentPassword: "wrong" });
  assert.ok(offer.state.kind === "prove" && offer.state.error instanceof HubApiError && offer.state.error.code === "reauth_failed");
  await offer.start({ currentPassword: hub.password });
  assert.equal(offer.state.kind, "waiting");
  const tokens = hub.joins.calls.filter((c) => c.request === MAKE).map((c) => c.token);
  assert.equal(new Set(tokens).size, 1, "one secret all along");
});

test("the answer to making one was lost: made anew, with another secret", async () => {
  const hub = new JoinHub();
  const offer = track(hub.offer(await hub.computer()));
  hub.joins.next.set(MAKE, "lost");
  await offer.start();
  assert.equal(offer.state.kind, "failed");
  await offer.start();
  assert.equal(offer.state.kind, "waiting");
  const phone = track(hub.phone(scan(offer)));
  await phone.look();
  assert.equal(phone.state.kind, "ask");
});

// ---- a hub that takes no codes

test("codes switched off, or a hub from before them: said so at both ends", async () => {
  for (const mode of ["off", "absent"] as const) {
    const hub = new JoinHub();
    const computer = await hub.computer();
    const first = track(hub.offer(computer));
    await first.start();
    const code = scan(first);
    hub.joins.mode = mode;
    const offer = track(hub.offer(computer));
    await offer.start();
    assert.deepEqual(offer.state, { kind: "off" }, mode);
    const phone = track(hub.phone(code));
    await phone.look();
    assert.equal((await reaches(phone, "stopped")).why, "off", mode);
  }
});

test("codes switched off midway: both ends say so", async () => {
  const { hub, offer, phone } = await compared();
  hub.joins.mode = "off";
  assert.equal((await reaches(phone, "stopped")).why, "off");
  await offer.reject();
  assert.deepEqual(offer.state, { kind: "off" });
  const waiting = await shown();
  waiting.hub.joins.mode = "off";
  await reaches(waiting.offer, "off");
});

test("codes switched off as the phone registers: it says so, not that somebody stopped it", async () => {
  const { hub, code } = await shown();
  const base = hub.fetch;
  hub.fetch = async (input, init) => {
    if (new URL(input, "https://hub.test").pathname === "/v1/session") hub.joins.mode = "off";
    return base(input, init);
  };
  const phone = track(hub.phone(code));
  await phone.look();
  await phone.join();
  assert.equal(hub.registrations.length, 2);
  assert.equal((await reaches(phone, "stopped")).why, "off");
});

test("a phone left waiting by a code, and codes switched off since: signing in with the password makes it a new device, which can be added", async () => {
  const { hub, computer, offer, code } = await shown();
  const store = new MemoryKeyStore();
  const phone = track(hub.phone(code, store));
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  const left = hub.registrations.at(-1)!;
  // The page is gone before anybody confirmed: the browser is that device still.
  phone.stop();
  hub.joins.mode = "off";
  const again = await hub.device("tok", store);
  assert.notEqual(again.deviceId, left);
  assert.equal(again.deviceId, hub.registrations.at(-1));
  assert.equal(again.refusal, null);
  assert.equal(again.standing, "absent");
  again.stopSession();
  // And it is let in the old way.
  const added = await pairBrowser(hub, computer, { store });
  assert.equal(added.standing, "active");
});

/** A phone a code registered, its page gone before anybody confirmed it, and the session its browser kept. */
async function leftWaiting() {
  const s = await compared();
  s.phone.stop();
  const device = s.hub.registrations.at(-1)!;
  const token = [...s.hub.sessions].find(([, who]) => who.kind === "device" && who.device === device)![0];
  const kept = { account: s.hub.account, token, expiresMs: Date.now() + 3_600_000, device };
  const open = (session: typeof kept) => CloudAccount.open(s.hub.api(), session, s.store, { origin: HUB_ORIGIN, ...browserOf(s.store) });
  return { ...s, kept, open };
}

test("…and with the session it kept: signed out, said as such, and another code's link starts over", async () => {
  const { hub, code, store, kept, open } = await leftWaiting();
  hub.joins.mode = "off";
  const account = await open(kept);
  assert.equal(account.refusal, "denied");
  const here = await whoIsHere({ api: hub.api(), store, code, open, wipe: async (a) => a.stopSession(), storage: browserStorage(store), kept });
  assert.equal(here.kind, "nobody", "not stuck on a sign-in that is over");
});

test("…and with the app open, waiting to be added: turned away once, whichever request hears it, not a pairing to start again", async () => {
  for (const at of ["GET /v1/mailbox", "POST /v1/pairings", "POST /v1/pairings/messages"]) {
    const { hub, computer, kept, open } = await leftWaiting();
    const base = hub.fetch;
    let asked = 0;
    hub.fetch = async (input, init) => {
      const path = new URL(input, "https://hub.test").pathname.replace(/pairings\/[^/]+/, "pairings");
      // The phone's own: the other device posts its half of the code first.
      const who = hub.sessions.get(new Headers(init?.headers).get("authorization")?.replace(/^Bearer /, "") ?? "");
      const its = who?.kind === "device" && who.device === kept.device;
      if (its) asked++;
      if (its && `${init?.method ?? "GET"} ${path}` === at) hub.joins.mode = "off";
      return base(input, init);
    };
    const account = await open(kept);
    assert.equal(account.refusal, null);
    let told = 0;
    account.onChange(() => void (account.refusal && told++));
    const waits = new PairingResponder({
      api: account.api,
      token: account.session.token,
      account: account.account,
      device: account.deviceId,
      signPublic: account.keys.signPublic,
      noise: account.noiseKeys,
      chain: async () => (await account.sync(), account.chain),
      storeUserKeys: (keys) => account.storeUserKeys(keys),
      turnedAway: (error) => account.turnedAway(error),
      pollMs: 1,
    });
    running.push(waits);
    const kinds: string[] = [];
    waits.onState((s) => void kinds.push(s.kind));
    const typed = await waits.startCode().catch(() => null);
    const over = new AbortController();
    running.push({ stop: () => over.abort() });
    if (typed !== null && at.endsWith("messages")) {
      const pairing = (await computer.api.pairings(computer.session.token)).find((p) => p.device === kept.device)!;
      void runCodeInitiator({ api: computer.api, token: computer.session.token, account: computer.account, pollMs: 1, signal: over.signal }, pairing, typed).catch(() => undefined);
    }
    await until(() => account.refusal !== null || kinds.includes("failed"), `the hub's refusal at ${at}`);
    await settle(20);
    assert.equal(account.refusal, "denied", at);
    assert.ok(!kinds.includes("failed"), `${at}: ${kinds}`);
    assert.equal(told, 1, at);
    const before = asked;
    await settle(20);
    assert.equal(asked, before, `${at}: it asks no more`);
    account.stopSession();
  }
});

test("an answer that is no word on the device turns nobody away: a 401 (its renewal decides), a shut window, a hub busy or out of reach", async () => {
  const { kept, open } = await leftWaiting();
  const account = await open(kept);
  for (const error of [new HubApiError(401, "unauthorized", ""), new HubApiError(403, "pairing_window_closed", ""), new HubApiError(429, "rate", ""), new HubApiError(503, "unavailable", ""), new TypeError("Failed to fetch")]) assert.equal(account.turnedAway(error), false, String(error));
  assert.equal(account.refusal, null);
  account.stopSession();
});

// ---- the phone and the network

test("every refusal the phone can get has its own end", async () => {
  const at = async (route: string, answer: { status: number; body?: unknown }, act: (phone: JoinPhone) => Promise<void>) => {
    const { hub, code } = await shown();
    const phone = track(hub.phone(code));
    if (route === LOOK) hub.joins.next.set(route, answer);
    await phone.look();
    if (route !== LOOK) hub.joins.next.set(route, answer);
    await act(phone);
    return phone.state;
  };
  const nothing = async () => {};
  const join = (phone: JoinPhone) => phone.join();
  const why = async (...a: Parameters<typeof at>) => {
    const s = await at(...a);
    return s.kind === "stopped" ? s.why : s.kind;
  };
  assert.equal(await why(LOOK, refusal(404, "join_code_invalid"), nothing), "invalid");
  assert.equal(await why(LOOK, refusal(400, "bad_request"), nothing), "invalid");
  assert.equal(await why(LOOK, refusal(403, "join_codes_off"), nothing), "off");
  assert.equal(await why(LOOK, refusal(404, "not_found"), nothing), "off");
  assert.equal(await why(REDEEM, refusal(404, "join_code_invalid"), join), "invalid");
  assert.equal(await why(REDEEM, refusal(403, "join_codes_off"), join), "off");
  assert.equal(await why(REDEEM, refusal(403, "account_suspended"), join), "refused");
  // Held back, or the hub unwell: it stays, to be tried again.
  const held = await at(REDEEM, refusal(429, "rate", { retry_after_ms: 9_000 }), join);
  assert.deepEqual(held, { kind: "joining", trouble: { cause: "rate", retryAfterMs: 9_000 } });
  assert.deepEqual(await at(LOOK, refusal(503, "unavailable"), nothing), { kind: "looking", trouble: { cause: "unavailable" } });
});

test("offline between using the code and registering: taken up again with the sign-in it gave", async () => {
  const { hub, offer, code } = await shown();
  const phone = track(hub.phone(code));
  await phone.look();
  hub.gate = async (request) => {
    if (request === "POST /v1/devices") throw new TypeError("Failed to fetch");
  };
  await phone.join();
  assert.deepEqual(phone.state, { kind: "joining", trouble: { cause: "offline" } });
  hub.gate = null;
  await phone.again();
  await reaches(offer, "confirm");
  assert.equal(counted(hub, REDEEM), 1);
});

test("offline right after registering: the device it registered is the one that goes on", async () => {
  const { hub, offer, code } = await shown();
  const phone = track(hub.phone(code));
  await phone.look();
  hub.gate = async (request) => {
    if (request.startsWith("POST /v1/session")) throw new TypeError("Failed to fetch");
  };
  await phone.join();
  assert.deepEqual(phone.state, { kind: "joining", trouble: { cause: "offline" } });
  assert.equal(hub.registrations.length, 2);
  hub.gate = null;
  await phone.again();
  await reaches(offer, "confirm");
  assert.equal(hub.registrations.length, 2, "no second one");
});

// ---- the notice of a new device

test("the computer that shows the code does not say its phone is a stranger; any other device is said, and other computers say the phone", async () => {
  const hub = new JoinHub();
  const computer = await hub.computer();
  const store = () => {
    const me = new MeStore(() => computer.api.me(computer.session.token), { account: computer.account, settleMs: 1 });
    hub.link.onControl((m) => void me.control(m));
    return me;
  };
  const here = store();
  const elsewhere = store();
  const said = (me: MeStore) => me.registrations().map((r) => r.device).filter((d) => d !== computer.deviceId && !me.joins.hides(d));
  const { offer, code } = await (async () => {
    const o = track(hub.offer(computer, { me: here, guard: here.joins }));
    await o.start();
    return { offer: o, code: scan(o) };
  })();
  const everSaid = new Set<string>();
  here.onChange(() => said(here).forEach((d) => everSaid.add(d)));
  const phone = track(hub.phone(code));
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  const mine = hub.registrations.at(-1)!;
  assert.deepEqual(said(here), []);
  assert.deepEqual(said(elsewhere), [mine]);
  // Somebody else signs in meanwhile.
  hub.push({ t: "device_registered", device: "d-stranger", created_ms: Date.now() });
  await until(() => said(here).includes("d-stranger"), "the stranger to be said");
  assert.ok(!everSaid.has(mine), "never, not for a moment");
  await offer.reject();
  await settle();
  assert.deepEqual(said(here), ["d-stranger"], "turned away, it is not said afterwards either");
});

test("left before it settled with the hub out of reach, the phone is said after all", async () => {
  const hub = new JoinHub();
  const computer = await hub.computer();
  const me = new MeStore(() => computer.api.me(computer.session.token), { account: computer.account });
  hub.link.onControl((m) => void me.control(m));
  const { offer } = await compared({ me, guard: me.joins }, Object.assign(hub, { computer: async () => computer }));
  const mine = hub.registrations.at(-1)!;
  assert.ok(me.joins.hides(mine));
  hub.joins.next.set(REJECT, "offline");
  offer.close();
  await until(() => !me.joins.hides(mine), "it to be said");
});

test("the same browser's other tab is told; a tab that dies leaves nothing held back for good", async (t) => {
  const tabs: MessagePort[] = [];
  t.after(() => tabs.forEach((p) => p.close()));
  const { JoinGuard, WORD_MS } = await import("../src/lib/hub/join-guard.js");
  const heard: ((e: { data: unknown }) => void)[][] = [[], []];
  const channel = (i: number) => ({
    postMessage: (data: unknown) => heard.forEach((fns, j) => j !== i && fns.forEach((fn) => fn({ data: structuredClone(data) }))),
    addEventListener: (_type: string, fn: unknown) => void heard[i]!.push(fn as (e: { data: unknown }) => void),
    close: () => {},
  });
  let known: string[] = ["d-old"];
  const make = (i: number, account = "a-1") => {
    const guard = new JoinGuard(account, () => known, () => {});
    guard.listen(channel(i) as never);
    return guard;
  };
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const showing = make(0);
  const other = make(1);
  showing.begin();
  known = ["d-old", "d-phone"];
  assert.ok(other.hides("d-phone"), "not judged yet");
  assert.ok(!other.hides("d-old"), "from before the code");
  showing.answered(showing.asking(), "d-phone");
  assert.ok(other.hides("d-phone"));
  known = [...known, "d-stranger"];
  assert.ok(other.hides("d-stranger"));
  showing.answered(showing.asking(), "d-phone");
  assert.ok(!other.hides("d-stranger"));
  // It dies here: no more word of it.
  known = [...known, "d-late"];
  assert.ok(other.hides("d-late"));
  t.mock.timers.tick(WORD_MS + 1);
  assert.ok(!other.hides("d-late"));
  showing.end("d-phone");
  assert.ok(!other.hides("d-phone"), "left behind, it is said on both");
  assert.ok(!showing.hides("d-phone"));
});

test("answers missed hold nothing back for long", async () => {
  const { JoinGuard } = await import("../src/lib/hub/join-guard.js");
  let known: string[] = [];
  const guard = new JoinGuard("a-1", () => known, () => {});
  guard.begin();
  known = ["d-stranger"];
  assert.ok(guard.hides("d-stranger"));
  guard.missed();
  guard.missed();
  assert.ok(guard.hides("d-stranger"));
  guard.missed();
  assert.ok(!guard.hides("d-stranger"));
});
