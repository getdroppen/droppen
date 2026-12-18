// What an account does once it stops (a sign-out, a wipe, the page moving
// on: `CloudAccount.stopSession`): it mails nothing more and acknowledges
// nothing, whichever way it is asked; it tells this browser's other pages
// nothing; and a key it was still storing is not kept — whatever was under
// way when it stopped: a key being sealed, a mail on its way, a key waiting
// for the browser's lock, a key going into the keyring.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { CloudAccount, type CrossTab, KEY_REQUEST_EVERY_MS } from "../src/lib/hub/account.js";
import { MAIL_HOST_KEY, MAIL_KEY_REQUEST, MAIL_USER_KEY } from "../src/lib/hub/api.js";
import { linkCourier } from "../src/lib/hub/deliver.js";
import type { HubLink } from "../src/lib/hub/link.js";
import { candidateFromOffer, PairingResponder } from "../src/lib/hub/pairing.js";
import { browserOf, createV2Genesis, FakeCourier, FakeKeysHub, HUB_ORIGIN, pairBrowser, RecordingKeyStore } from "./fake-keys-hub.js";

/** Until `done` holds, by the clock: `what` if it never does. */
async function eventually(done: () => boolean, what: string, ms = 10_000): Promise<void> {
  const end = performance.now() + ms;
  while (!done()) {
    if (performance.now() > end) assert.fail(`timed out: ${what}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

/** Let `ids` control host `host` (they are handed its keys from then on). */
async function admit(a: CloudAccount, host: string, ...ids: string[]): Promise<void> {
  const now = a.chain!.acceptPolicy(host);
  const before = now.type === "devices" ? now.ids : [];
  await a.setAccept(host, { type: "devices", ids: [...before, ...ids] });
}

/** Let `a`'s throttle on answering `to`'s key requests run out: a request of its is answered with every key it may hold. */
function windowOver(a: CloudAccount, to: string): void {
  const storage = (a as unknown as { storage: { getItem(k: string): string | null; setItem(k: string, v: string): void } }).storage;
  const key = `rh.hub.hostkeysent.${a.account}.${a.deviceId}.${to}`;
  const sent = JSON.parse(storage.getItem(key) ?? '{"atMs":0,"through":{}}') as { atMs: number; through: Record<string, number> };
  storage.setItem(key, JSON.stringify({ ...sent, atMs: Date.now() - KEY_REQUEST_EVERY_MS - 1 }));
}

/** An admin `a` on a v3 chain with host m-1, whose keys device `b` (not an admin) is handed; `c` another admin. */
async function threeDevices() {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  await hub.enroll(a, "m-1");
  await a.upgradeToV3({ writable: true });
  const b = await pairBrowser(hub, a, { admin: false });
  const c = await pairBrowser(hub, a, { admin: true });
  await c.receiveMail();
  await admit(a, "m-1", b.deviceId);
  await b.sync();
  return { hub, a, b, c };
}

/** Every request that reaches `hub` from now on (`"<METHOD> <path>"`). */
function heard(hub: FakeKeysHub): string[] {
  const requests: string[] = [];
  const gate = hub.gate;
  hub.gate = async (request, body) => {
    requests.push(request);
    await gate?.(request, body);
  };
  return requests;
}

/** A tab of this browser that keeps what its page tells the others. */
function tellingTab(): { tab: CrossTab; told: unknown[] } {
  const told: unknown[] = [];
  return { tab: { post: (message) => void told.push(message), subscribe: () => () => undefined }, told };
}

/** Web Locks where lock `name` is held until `release` (every other lock taken in turn): how many asked for it meanwhile is `waiting`. */
function heldLock(t: TestContext, name: string): { waiting: number; release: () => void } {
  const nav = globalThis.navigator as { locks?: unknown };
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  const state = { waiting: 0, release: () => release() };
  const queues = new Map<string, Promise<unknown>>();
  const locks = {
    request(lock: string, optsOrWork: unknown, work?: unknown) {
      const run = (typeof optsOrWork === "function" ? optsOrWork : work) as () => Promise<unknown>;
      const done = (queues.get(lock) ?? Promise.resolve()).then(async () => {
        if (lock === name) {
          state.waiting++;
          await held;
        }
        return run();
      });
      queues.set(
        lock,
        done.catch(() => undefined),
      );
      return done;
    },
  };
  Object.defineProperty(nav, "locks", { value: locks, configurable: true });
  t.after(() => void delete nav.locks);
  return state;
}

test("an account that stopped mails nothing and acknowledges nothing, whichever way it is asked: key requests, the hosts' keys, a pairing, a machine key", async () => {
  const { hub, a, b, c } = await threeDevices();
  // A browser `a` was about to pair: its offer read before the stop.
  const d = await hub.device("tok", new RecordingKeyStore());
  const responder = new PairingResponder({
    api: d.api,
    token: d.session.token,
    account: d.account,
    device: d.deviceId,
    signPublic: d.keys.signPublic,
    noise: d.noiseKeys,
    chain: async () => (await d.sync(), d.chain),
    storeUserKeys: (keys) => d.storeUserKeys(keys),
    pollMs: 1,
  });
  const candidate = await candidateFromOffer(await responder.startOffer(), a.chain!);
  responder.stop();
  const mk = new Uint8Array(32).fill(7);
  const requests = heard(hub);
  for (const who of [a, b, c]) who.stopSession();
  const ways: [string, () => Promise<unknown>][] = [
    ["a request for the hosts' keys", () => b.requestHostKeys(true)],
    ["a request for user keys", () => c.requestUserKeys(0, true)],
    ["a host's key to the devices it accepts", () => a.mailHostKey("m-1", 0, mk)],
    ["the hosts' keys to a device", () => a.sendHostKeys(b.deviceId)],
    ["a pairing's delivery", () => a.pairDevice(candidate, { admin: false })],
    ["a machine key to its agent", () => linkCourier({} as HubLink, a).mail("m-1", 0, mk)],
    ["a mail asked of the hub directly", () => a.api.mail(a.session.token, { recipient: c.deviceId, sender: a.deviceId, purpose: MAIL_KEY_REQUEST, epoch: 0, sealed: new Uint8Array(80) })],
    ["an acknowledgement asked of the hub directly", () => a.api.ackMail(a.session.token, "mail-1")],
  ];
  const went: string[] = [];
  for (const [what, ask] of ways) {
    const from = requests.length;
    await ask().catch(() => undefined);
    if (requests.slice(from).some((r) => r === "POST /v1/mailbox" || r.startsWith("DELETE /v1/mailbox/"))) went.push(what);
  }
  assert.deepEqual(went, [], "nothing reached the mailbox");
});

test("a page that stops while it puts a key into the keyring tells this browser's other pages nothing once that put lands: a machine key issued, keys renewed", async () => {
  for (const how of ["a machine key issued", "keys renewed"]) {
    const hub = new FakeKeysHub();
    const a = await hub.device("tok");
    await createV2Genesis(a, true);
    await hub.enroll(a, "m-1");
    const { tab, told } = tellingTab();
    const page = await CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: tab });
    await page.sync();
    // The keyring's put of the new key held up while the page stops.
    let release!: () => void;
    const held = new Promise<void>((resolve) => (release = resolve));
    let putting = false;
    hub.gate = async (request) => {
      if (request.startsWith("PUT /v1/keys/") && !putting) {
        putting = true;
        await held;
      }
    };
    const work = (how === "a machine key issued" ? page.issueMachineKey("m-1", new FakeCourier()) : page.rotate(new FakeCourier())).catch(() => undefined);
    await eventually(() => putting, `${how}: the keyring put is under way`);
    page.stopSession();
    const before = told.length;
    release();
    await work;
    assert.deepEqual(told.slice(before), [], `${how}: nothing told once the page stopped`);
  }
});

test("an admin that stops while it seals the user keys another admin asked for mails none of them", async () => {
  const { hub, a, c } = await threeDevices();
  await c.requestUserKeys(0, true);
  // The stop lands as `a` seals the first key for `c`: after it last looked whether it stopped, before the key is mailed.
  const noise = a.noiseKeys;
  let armed = false;
  const withAllRaw = a.vault.withAllRaw.bind(a.vault);
  a.vault.withAllRaw = (use) =>
    withAllRaw(async (keys) => {
      armed = true;
      return use(keys);
    });
  Object.defineProperty(a, "noiseKeys", {
    configurable: true,
    get: () => {
      if (armed) {
        armed = false;
        a.stopSession();
      }
      return noise;
    },
  });
  const userKeys = () => hub.mailAttempts.filter((m) => m === `${a.deviceId} ${c.deviceId} ${MAIL_USER_KEY}`).length;
  const before = userKeys();
  await a.receiveMail().catch(() => 0);
  assert.ok(!armed, "the stop came as a key was sealed");
  assert.equal(userKeys(), before, "no user key mailed once the account stopped");
});

test("an admin that stops while the first of the hosts' keys it answers a device with is on its way sends no more of them", async () => {
  const { hub, a, b } = await threeDevices();
  // m-1 at its second epoch: two keys for b.
  await a.issueMachineKey("m-1", new FakeCourier());
  await b.sync();
  await b.requestHostKeys(true);
  windowOver(a, b.deviceId);
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  let holding = false;
  hub.gate = async (request, body) => {
    const mail = body as { sender?: string; purpose?: number } | null;
    if (request === "POST /v1/mailbox" && mail?.sender === a.deviceId && mail.purpose === MAIL_HOST_KEY && !holding) {
      holding = true;
      await held;
    }
  };
  const hostKeys = () => hub.mailAttempts.filter((m) => m === `${a.deviceId} ${b.deviceId} ${MAIL_HOST_KEY}`).length;
  const before = hostKeys();
  const looking = a.receiveMail().catch(() => 0);
  await eventually(() => holding, "the first host key is on its way");
  a.stopSession();
  release();
  await looking;
  assert.equal(hostKeys() - before, 1, "the one on its way, and no more");
});

test("a user key from the mail waiting for the browser's lock when the account stops is not kept, and no other page is told of it", async (t) => {
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  const b = await pairBrowser(hub, a, { rawComplete: true });
  const c = await pairBrowser(hub, a, { rawComplete: true });
  const { tab, told } = tellingTab();
  const page = await CloudAccount.open(hub.api(), { ...a.session }, a.store, { origin: HUB_ORIGIN, ...browserOf(a.store), crossTab: tab });
  await page.sync();
  // b removes c: a new user key epoch in a's mail.
  await b.sync();
  await b.removeDevice(c.deviceId, new FakeCourier());
  const held = await page.vault.epochs();
  // Another page of the browser holds the user keys' lock as this one takes it from the mail.
  const lock = heldLock(t, `rh-user-keys/${a.account}`);
  const looking = page.receiveMail().catch(() => 0);
  await eventually(() => lock.waiting > 0, "the key waits for the lock");
  page.stopSession();
  lock.release();
  await looking;
  assert.deepEqual(await page.vault.epochs(), held, "not kept");
  assert.deepEqual(told, [], "no other page told");
  assert.ok(hub.mail.some((m) => m.recipient === a.deviceId && m.purpose === MAIL_USER_KEY), "the mail is not acknowledged");
});
