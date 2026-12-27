// A phone joins by the code a computer of the account shows: both ends
// (`JoinOffer`, `JoinPhone`) over the fake hub, with the real chain, pairing
// and delivery between them.
import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { type JoinCode, joinPairingCode, joinToken, base32, hex, MemoryKeyStore } from "../src/lib/e2e/index.js";
import { AccountError, type AccountLife, CloudAccount, endLife, LIFE } from "../src/lib/hub/account.js";
import { forgetUnopened } from "../src/lib/hub/account/wipe.js";
import { deviceKey, deviceSignKey, LIFE_IN_IDB } from "../src/lib/hub/account-storage.js";
import { clearSession, HubApiError, loadSession, saveSession } from "../src/lib/hub/api.js";
import type { JoinOffer, JoinOfferDeps } from "../src/lib/hub/join-offer.js";
import type { JoinPhone, OpenForJoin } from "../src/lib/hub/join-phone.js";
import { whoIsHere } from "../src/lib/hub/join-phone.js";
import { MeStore } from "../src/lib/hub/me.js";
import { PairingResponder, runCodeInitiator } from "../src/lib/hub/pairing.js";
import { browserOf, browserSeen, browserStorage, HUB_ORIGIN, pairBrowser } from "./fake-keys-hub.js";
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

/** What this browser is and keeps: every note of `localStorage`, the sign-in it is in, and whether the hub takes its session. */
async function browserNow(hub: JoinHub, store: MemoryKeyStore) {
  const kept = loadSession(browserStorage(store));
  return {
    notes: Object.fromEntries([...browserStorage(store).values].filter(([key]) => key !== LIFE_IN_IDB).sort()),
    life: await store.get(LIFE),
    signedIn: kept !== null && hub.sessions.has(kept.token),
  };
}

/** The phones there are: one that never was in the account, one signed out of it that knows which device it was, and one that signed in with the password and waits to be added. */
const PHONES = {
  "a new phone": async () => new MemoryKeyStore(),
  "one signed out, its old device noted": async (hub: JoinHub, computer: CloudAccount) => {
    const store = new MemoryKeyStore();
    const old = await pairBrowser(hub, computer, { store });
    await old.life.end();
    return store;
  },
  "one waiting to be added": async (hub: JoinHub) => {
    const store = new MemoryKeyStore();
    const waiting = await hub.device("tok", store);
    waiting.stopSession();
    saveSession(waiting.session, browserStorage(store));
    return store;
  },
} as const;

/** Every step a join can stop at once Join is tapped: what makes it stop there, and what is said. */
const STOPS: Record<string, { why: string; stop: (hub: JoinHub, store: MemoryKeyStore, offer: JoinOffer) => void | (() => Promise<unknown>) }> = {
  "the code ran out": { why: "invalid", stop: (hub) => void hub.joins.expire() },
  "the registration is refused": { why: "refused", stop: (hub) => void (hub.refuseRegistrations = "device_rate") },
  "codes are switched off once it registered, before it has a session": {
    why: "off",
    stop: (hub) => {
      hub.gate = async (request) => void (request === "POST /v1/devices" && (hub.joins.mode = "off"));
    },
  },
  "codes are switched off once it has a session, as it reads the chain": {
    why: "off",
    stop: (hub) => {
      hub.gate = async (request) => void (request === "POST /v1/session" && (hub.joins.mode = "off"));
    },
  },
  "the chain it is served does not verify": {
    why: "mismatch",
    stop: (hub) => {
      // Its second entry in the first one's place.
      hub.chainServed = async (from) => (from === 0 ? hub.chain.slice(1) : undefined);
    },
  },
  "turned away on the other device": { why: "cancelled", stop: (_hub, _store, offer) => () => reaches(offer, "confirm").then(() => offer.reject()) },
};

/** What the browser is in the very moment `phone` says it stopped: what the person taps next, and what the page asks, goes by that. */
function asItIsSaid(phone: JoinPhone, hub: JoinHub, store: MemoryKeyStore): () => ReturnType<typeof browserNow> {
  let said: ReturnType<typeof browserNow> | null = null;
  phone.onState((s) => {
    if (s.kind === "stopped") said ??= browserNow(hub, store);
  });
  return () => said ?? assert.fail("it did not say so");
}

/** The sign-ins `phone` opens, as it opens them. */
function openedBy(phone: JoinPhone): AccountLife[] {
  const opened: AccountLife[] = [];
  const { deps } = phone as unknown as { deps: { open: OpenForJoin } };
  const { open } = deps;
  deps.open = (session, opts) => open(session, { ...opts, opening: (a, life) => (opened.push(life), opts!.opening!(a, life)) });
  return opened;
}

test("wherever a join stops, the browser is what it was before Join, and nothing of the join is left signed in or running", async () => {
  for (const [who, made] of Object.entries(PHONES)) {
    for (const [at, { why, stop }] of Object.entries(STOPS)) {
      const what = `${who}: ${at}`;
      const { hub, computer, offer, code } = await shown();
      const store = await made(hub, computer);
      const before = await browserNow(hub, store);
      assert.equal(before.signedIn, who === "one waiting to be added", what);
      const sessions = new Set(hub.sessions.keys());
      const phone = track(hub.phone(code, store));
      const opened = openedBy(phone);
      const said = asItIsSaid(phone, hub, store);
      await phone.look();
      assert.deepEqual(await browserNow(hub, store), before, `${what}: looking changes nothing`);
      const then = stop(hub, store, offer);
      const registered = hub.registrations.length;
      await phone.join();
      await then?.();
      const end = await reaches(phone, "stopped").catch((e: Error) => assert.fail(`${what}: ${e.message}`));
      assert.equal(end.why, why, `${what}: ${String(end.error)}`);
      assert.deepEqual(await said(), before, `${what}: as it is said, not some time after`);
      await settle(30);
      assert.deepEqual(await browserNow(hub, store), before, what);
      if (why !== "invalid" && why !== "refused") assert.equal(hub.registrations.length, registered + 1, `${what}: it had got that far`);
      assert.deepEqual([...hub.sessions].filter(([token, s]) => !sessions.has(token) && (s.kind === "login" || hub.registrations.indexOf(s.device) >= registered)), [], `${what}: its sign-ins ended at the hub`);
      assert.ok(opened.every((life) => life.stopped), `${what}: nothing of it runs on`);
      const asked = hub.sent.filter((s) => !s.includes("/v1/join-codes") && !s.includes("/v1/pairings")).length;
      await settle(20);
      assert.equal(hub.sent.filter((s) => !s.includes("/v1/join-codes") && !s.includes("/v1/pairings")).length, asked, `${what}: nor asks`);
      offer.close();
    }
  }
});

test("the page left while the join was half done: the browser is what it was all the same", async () => {
  for (const at of ["POST /v1/join-codes/redeem", "POST /v1/devices", "POST /v1/session", "GET /v1/chain"]) {
    const { hub, code } = await shown();
    const store = await PHONES["one waiting to be added"](hub);
    const before = await browserNow(hub, store);
    const phone = track(hub.phone(code, store));
    await phone.look();
    let go: (() => void) | null = null;
    hub.gate = async (request) => (request === at ? new Promise<void>((r) => (go = r)) : undefined);
    const joining = phone.join();
    await until(() => go !== null, at);
    phone.stop();
    go!();
    await joining;
    assert.deepEqual(await browserNow(hub, store), before, at);
    assert.ok(!hub.sessions.has(hub.joins.last!.login!), `${at}: the sign-in the code gave is over`);
  }
});

test("…and left just as a step of it is done: the same, and no pairing starts", async () => {
  type Leave = (phone: JoinPhone, store: MemoryKeyStore, hub: JoinHub) => void;
  /** The account the join opens, handed to `then` before the join has it. */
  const asOpened = (then: (account: CloudAccount, phone: JoinPhone) => void): Leave => (phone) => {
    const { deps } = phone as unknown as { deps: { open: OpenForJoin } };
    const { open } = deps;
    deps.open = async (...args) => {
      const account = await open(...args);
      then(account, phone);
      return account;
    };
  };
  const steps: Record<string, Leave> = {
    "what the browser was is read": (phone, store, hub) => {
      const { get } = store;
      store.get = async (name) => {
        const value = await get.call(store, name);
        if (hub.joins.last!.login) phone.stop();
        return value as never;
      };
    },
    "the account is open": asOpened((_account, phone) => phone.stop()),
    "its key is checked": asOpened((account, phone) => {
      const fingerprint = account.fingerprint.bind(account);
      account.fingerprint = async () => {
        const made = await fingerprint();
        phone.stop();
        return made;
      };
    }),
  };
  for (const [at, leave] of Object.entries(steps)) {
    const { hub, code } = await shown();
    const store = await PHONES["one waiting to be added"](hub);
    const before = await browserNow(hub, store);
    const waited = loadSession(browserStorage(store))!.token;
    const sessions = new Set(hub.sessions.keys());
    const phone = track(hub.phone(code, store));
    await phone.look();
    leave(phone, store, hub);
    await phone.join();
    await settle(20);
    assert.deepEqual(await browserNow(hub, store), before, at);
    assert.deepEqual([...hub.sessions.keys()].filter((token) => !sessions.has(token)), [], `${at}: what the code gave is over at the hub`);
    assert.ok(hub.sessions.has(waited), at);
    assert.equal(hub.pairings.size, 0, at);
  }
});

test("a key store that does not answer as the join is undone: it is said after a moment all the same, and undone once it answers", async () => {
  const { hub, offer, code } = await shown();
  const store = await PHONES["one waiting to be added"](hub);
  const before = await browserNow(hub, store);
  const phone = track(hub.phone(code, store, { putBackMs: 40 }));
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  const { update } = store;
  let answer = () => undefined as void;
  const answers = new Promise<void>((resolve) => (answer = resolve));
  store.update = async (read, change) => {
    await answers;
    return update.call(store, read, change);
  };
  const states: string[] = [];
  phone.onState((s) => states.push(s.kind));
  await offer.reject();
  assert.equal((await reaches(phone, "stopped", 1_500)).why, "cancelled");
  assert.deepEqual(states, ["stopped"], "what was up stays up until then");
  await until(() => !hub.sessions.has(hub.joins.last!.login ?? ""), "the code's own sign-in to end");
  answer();
  await settle(20);
  assert.deepEqual(await browserNow(hub, store), before);
});

test("“sign out and remove this browser” in another tab while the join is under way: nothing of the browser is noted again", async () => {
  for (const at of ["before the phone registers", "as the codes are compared"]) {
    const { hub, offer, code } = await shown();
    const store = await PHONES["one waiting to be added"](hub);
    const storage = browserStorage(store);
    const remove = async () => {
      await forgetUnopened(store, hub.account, storage, browserSeen(store));
      clearSession(storage);
    };
    const phone = track(hub.phone(code, store));
    await phone.look();
    if (at === "before the phone registers") {
      hub.gate = async (request) => {
        if (request !== "POST /v1/devices") return;
        hub.gate = null;
        await remove();
        hub.refuseRegistrations = "device_rate";
      };
      await phone.join();
    } else {
      await phone.join();
      await reaches(offer, "confirm");
      await remove();
      await offer.reject();
    }
    await reaches(phone, "stopped");
    await settle(20);
    const { notes, life, signedIn } = await browserNow(hub, store);
    assert.deepEqual(Object.keys(notes).filter((key) => key.includes(hub.account) && !/^rh\.hub\.(genesis|seen)\./.test(key)), [], at);
    assert.deepEqual([life, signedIn], [undefined, false], at);
  }
});

test("a chain that forks from the one this browser verified is no refusal: do not continue — and the browser is as it was, whether it knows its old device or not", async () => {
  for (const knows of [true, false]) {
    const { hub, computer, code } = await shown();
    const store = new MemoryKeyStore();
    const old = await pairBrowser(hub, computer, { store });
    await old.life.end();
    // Taken out of the browser, the device leaves the account's pinned key: what a chain is held against.
    if (!knows) for (const key of [deviceKey(hub.account), deviceSignKey(hub.account)]) browserStorage(store).removeItem(key);
    const before = await browserNow(hub, store);
    assert.equal(deviceKey(hub.account) in before.notes, knows);
    // The session is there; the chain read with it is another's.
    const other = new JoinHub();
    await other.computer();
    hub.chainServed = async (from) => (from === 0 ? other.chain : []);
    const phone = track(hub.phone(code, store));
    await phone.look();
    await phone.join();
    const end = await reaches(phone, "stopped");
    assert.ok(end.error instanceof AccountError && end.error.kind === "fork", String(end.error));
    assert.equal(end.why, "mismatch");
    assert.deepEqual(await browserNow(hub, store), before);
    const device = hub.registrations.at(-1)!;
    assert.notEqual(device, old.deviceId);
    assert.ok(![...hub.sessions.values()].some((s) => s.kind === "device" && s.device === device), "signed out");
  }
});

test("another page signed out, or in again, while the join was under way: that stands", async () => {
  for (const since of ["out", "in"] as const) {
    const { hub, computer, offer, code } = await shown();
    const store = await PHONES["one waiting to be added"](hub);
    const phone = track(hub.phone(code, store));
    await phone.look();
    await phone.join();
    await reaches(offer, "confirm");
    const storage = browserStorage(store);
    if (since === "out") await endLife(store, "any", storage);
    else {
      const again = await hub.device("tok", store);
      again.stopSession();
      saveSession(again.session, storage);
    }
    const kept = loadSession(storage);
    await offer.reject();
    await reaches(phone, "stopped");
    await settle(30);
    assert.deepEqual(loadSession(storage), since === "in" ? kept : null, since);
    assert.equal(await store.get(LIFE).then((v) => v === undefined), since === "out");
    computer.stopSession();
  }
});

test("a phone that was waiting to be added stays signed in while it joins, and is signed out as that once it is in", async () => {
  const { hub, offer, code } = await shown();
  const store = await PHONES["one waiting to be added"](hub);
  const waited = loadSession(browserStorage(store))!;
  const phone = track(hub.phone(code, store));
  await phone.look();
  await phone.join();
  await reaches(offer, "confirm");
  assert.ok(hub.sessions.has(waited.token), "not before");
  await offer.add();
  const { session } = await reaches(phone, "joined");
  await until(() => !hub.sessions.has(waited.token), "the old sign-in to end");
  assert.notEqual(session.device, waited.device);
  assert.deepEqual(loadSession(browserStorage(store)), session, "the browser is signed in as the new one");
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
    CloudAccount.open(hub.api(), { account: hub.account, token: hub.joins.last!.login!, expiresMs: Date.now() + 60_000 }, new MemoryKeyStore(), { origin: HUB_ORIGIN, ...browserOf(new MemoryKeyStore()), newDevice: { insteadOf: null } }),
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
  const kept = { ...never.session };
  const before = await browserNow(hub, waiting);
  const asked = await ask(waiting, kept);
  assert.deepEqual(asked, { kind: "nobody", waiting: kept });
  assert.ok(hub.sessions.has(kept.token), "nobody said Join yet: it is signed in still");
  assert.deepEqual(await browserNow(hub, waiting), before);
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

test("a phone that does not answer before it is done: said after a while, with a way on; and one that ends it is said to be gone at once", async () => {
  const { hub, offer, code } = await shown({ goneMs: 400 });
  const phone = track(hub.phone(code));
  await phone.look();
  hub.gate = async (request) => {
    if (request === "POST /v1/pairings") throw new TypeError("Failed to fetch");
  };
  await phone.join();
  await until(() => offer.state.kind === "scanned" && offer.state.slow, "another code to be offered");
  assert.ok(offer.state.kind === "scanned" && !offer.state.gone);
  await until(() => offer.state.kind === "scanned" && offer.state.gone, "it to be said");
  assert.equal(counted(hub, REJECT), 0, "it is not turned away: it may be locked");
  // Another code instead: this one is not left behind.
  await offer.start();
  await until(() => counted(hub, REJECT) === 1, "the first to be taken back");
  hub.gate = null;
  assert.equal((await reaches(phone, "stopped")).why, "cancelled");
});

test("a phone that closes its pairing before it answered: gone, said at once, and nothing of it is left", async () => {
  const { hub, offer, code } = await shown({ goneMs: 60_000 });
  const phone = track(hub.phone(code));
  await phone.look();
  // It has its pairing, and hears nothing in it.
  hub.gate = async (request) => {
    if (/^GET .*\/messages$/.test(request) && hub.pairings.size > 0 && [...hub.pairings.values()].at(-1)!.messages.length > 0) await settle(20);
    if (request.startsWith("POST ") && request.endsWith("/messages") && [...hub.pairings.values()].at(-1)!.messages.length === 1) throw new TypeError("Failed to fetch");
  };
  await phone.join();
  await until(() => [...hub.pairings.values()].at(-1)?.messages.length === 1, "the run to begin");
  phone.stop();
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
  assert.deepEqual(here, { kind: "nobody", waiting: null }, "not stuck on a sign-in that is over, nor sent back to it");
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
  const opened = openedBy(phone);
  await phone.join();
  assert.deepEqual(opened.map((life) => life.stopped), [true], "half open, it does nothing while the person is asked to try again");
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

/** Tabs of one browser that hear of the same registrations (`known`), each with its guard. */
async function tabs(count: number, known: () => string[]) {
  const { JoinGuard, WORD_MS } = await import("../src/lib/hub/join-guard.js");
  const heard: ((e: { data: unknown }) => void)[][] = Array.from({ length: count }, () => []);
  let changes = 0;
  const guards = heard.map((mine, i) => {
    const guard = new JoinGuard("a-1", known, () => void changes++);
    guard.listen({
      postMessage: (data: unknown) => heard.forEach((fns, j) => j !== i && fns.forEach((fn) => fn({ data: structuredClone(data) }))),
      addEventListener: (_type: string, fn: unknown) => void mine.push(fn as (e: { data: unknown }) => void),
      close: () => {},
    } as never);
    return guard;
  });
  return { guards, WORD_MS, changes: () => changes };
}

test("the same browser's other tab is told; a tab that dies leaves nothing held back, its own phone neither", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let known = ["d-old"];
  const { guards, WORD_MS, changes } = await tabs(2, () => known);
  const [showing, other] = guards as [(typeof guards)[0], (typeof guards)[0]];
  const hold = showing.begin();
  known = ["d-old", "d-phone"];
  assert.ok(other.hides("d-phone"), "not judged yet");
  assert.ok(!other.hides("d-old"), "from before the code");
  showing.answered(hold, showing.asking(), "d-phone");
  known = [...known, "d-stranger"];
  assert.ok(other.hides("d-stranger"));
  showing.answered(hold, showing.asking(), "d-phone");
  assert.ok(!other.hides("d-stranger"));
  // As long as it goes on saying so, for however long.
  for (let i = 0; i < 5; i++) {
    t.mock.timers.tick(WORD_MS - 1_000);
    assert.ok(other.hides("d-phone"));
    showing.answered(hold, showing.asking(), "d-phone");
  }
  // It dies here: no more word of it.
  known = [...known, "d-late"];
  assert.ok(other.hides("d-late"));
  const told = changes();
  t.mock.timers.tick(WORD_MS + 1);
  assert.ok(!other.hides("d-late"));
  assert.ok(!other.hides("d-phone"), "nobody added it or turned it away: it waits, and is said");
  assert.equal(changes(), told + 1, "and the page draws it");
});

test("two tabs with a code each: one that is done, or dies, says nothing for the other", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let known: string[] = [];
  const { guards, WORD_MS } = await tabs(3, () => known);
  const [a, b, c] = guards as [(typeof guards)[0], (typeof guards)[0], (typeof guards)[0]];
  const first = a.begin();
  known = ["d-a"];
  a.answered(first, a.asking(), "d-a");
  const second = b.begin();
  known = ["d-a", "d-b"];
  b.answered(second, b.asking(), "d-b");
  a.answered(first, a.asking(), "d-a");
  for (const tab of [a, b, c]) assert.ok(tab.hides("d-a") && tab.hides("d-b"));
  a.end(first, false);
  for (const tab of [a, b, c]) assert.ok(!tab.hides("d-a") && tab.hides("d-b"), "the other's stays");
  t.mock.timers.tick(WORD_MS / 2);
  a.answered(first, a.asking(), "d-a");
  a.begin();
  t.mock.timers.tick(WORD_MS / 2 + 1);
  assert.ok(!c.hides("d-b"), "b said nothing for its time: a's word does not stand for it");
});

test("only what is settled — in the account, or turned away — is not said for good; what is being taken back waits to hear", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  for (const settled of [true, false]) {
    let known: string[] = [];
    const { guards, WORD_MS } = await tabs(2, () => known);
    const [showing, other] = guards as [(typeof guards)[0], (typeof guards)[0]];
    const hold = showing.begin();
    known = ["d-phone"];
    showing.answered(hold, showing.asking(), "d-phone");
    showing.leave(hold);
    known = ["d-phone", "d-stranger"];
    for (const tab of [showing, other]) assert.ok(tab.hides("d-phone") && !tab.hides("d-stranger"), "its own alone");
    showing.end(hold, settled);
    t.mock.timers.tick(WORD_MS + 1);
    for (const tab of [showing, other]) assert.equal(tab.hides("d-phone"), settled);
  }
});

test("answers missed hold nothing back for long", async () => {
  let known: string[] = [];
  const [guard] = (await tabs(1, () => known)).guards as [Awaited<ReturnType<typeof tabs>>["guards"][0]];
  const hold = guard.begin();
  known = ["d-stranger"];
  assert.ok(guard.hides("d-stranger"));
  guard.missed(hold);
  guard.missed(hold);
  assert.ok(guard.hides("d-stranger"));
  guard.missed(hold);
  assert.ok(!guard.hides("d-stranger"));
});

test("how a code ended says what becomes of its phone's notice: settled only once it is in, or turned away at the hub", async () => {
  const ends: Record<string, { act: (n: { hub: JoinHub; offer: JoinOffer }) => Promise<void> | void; hidden: boolean }> = {
    added: { act: ({ offer }) => offer.add(), hidden: true },
    "turned away": { act: ({ offer }) => offer.reject(), hidden: true },
    "left, and taken back": { act: ({ offer }) => offer.close(), hidden: true },
    "left, the hub not reached": { act: ({ hub, offer }) => (hub.joins.next.set(REJECT, "offline"), offer.close()), hidden: false },
    "codes switched off": { act: ({ hub }) => void (hub.joins.mode = "off"), hidden: false },
  };
  for (const [how, { act, hidden }] of Object.entries(ends)) {
    const hub = new JoinHub();
    const computer = await hub.computer();
    const me = new MeStore(() => computer.api.me(computer.session.token), { account: computer.account });
    hub.link.onControl((m) => void me.control(m));
    const { offer } = await compared({ me, guard: me.joins }, Object.assign(hub, { computer: async () => computer }));
    const mine = hub.registrations.at(-1)!;
    assert.ok(me.joins.hides(mine), how);
    await act({ hub, offer });
    if (!hidden) await until(() => !me.joins.hides(mine), `${how}: it to be said`);
    await settle(20);
    assert.equal(me.joins.hides(mine), hidden, how);
  }
});

test("the page left while its code was being made, and the hub refusing it: the secret is not kept", async () => {
  const hub = new JoinHub();
  hub.askProof = true;
  const offer = track(hub.offer(await hub.computer()));
  let go: (() => void) | null = null;
  hub.gate = async (request) => (request === MAKE ? new Promise<void>((r) => (go = r)) : undefined);
  const making = offer.start();
  await until(() => go !== null, "the request");
  const { secret } = (offer as unknown as { fresh: JoinCode }).fresh;
  assert.ok(secret.some((b) => b !== 0));
  offer.close();
  go!();
  await making;
  assert.equal(hex(secret), "00".repeat(16));
});
