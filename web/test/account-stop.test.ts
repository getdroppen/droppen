// An account that stopped on this page (`CloudAccount.stopSession`: a
// sign-out, a wipe, a refusal) sends nothing more and writes nothing more,
// however late what it had under way comes back (`lib/hub/account/gate.ts`).
// Against the fake hub, with requests held back at it:
// - a session renewal under way is neither kept nor saved, and the request it
//   was renewing for is not sent again;
// - a key request in flight across a wipe writes no throttle record back, and
//   a key handed over by mailbox across a stop notes no re-encryption;
// - a sign-out waiting on the hub takes no mail and acknowledges none;
// - a key handed over in a channel is not tried again once the account stopped;
// - mail read before a sign-out stops the mailbox is neither kept nor answered.
import assert from "node:assert/strict";
import test from "node:test";
import { MemoryKeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { hostKeyRequestKey } from "../src/lib/hub/account-storage.js";
import { KEY_REQUEST_EVERY_MS } from "../src/lib/hub/account/limits.js";
import { AccountStopped } from "../src/lib/hub/account/gate.js";
import { ChannelUnavailable, forgetPendingReencrypts, linkCourier, pendingReencrypts } from "../src/lib/hub/deliver.js";
import type { HubLink } from "../src/lib/hub/link.js";
import type { MachineChannel } from "../src/lib/hub/machine.js";
import { ChainFollower, type FollowLink } from "../src/lib/hub/follow.js";
import { setHubShell } from "../src/features/machines/shells.js";
import { signOut } from "../src/features/cloud/sign-out.js";
import { MAIL_USER_KEY } from "../src/lib/hub/api.js";
import { browserOf, browserStorage, createV2Genesis, FakeCourier, FakeKeysHub, HUB_ORIGIN, pairBrowser, RecordingKeyStore } from "./fake-keys-hub.js";
import { MemoryStorage } from "./storage.js";
import { until } from "./stream-fixtures.js";

const g = globalThis as { sessionStorage?: unknown; location?: unknown };
g.sessionStorage = new MemoryStorage();
g.location = { replace: () => undefined };

/** A v3 account founded by `a`, with a host, and `b` a browser paired from it that is not a full device. */
async function account() {
  const hub = new FakeKeysHub();
  hub.chainV3Mode = "write";
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  await hub.enroll(a, "m-1");
  await a.upgradeToV3({ writable: true });
  const b = await pairBrowser(hub, a, { admin: false });
  await a.sync();
  return { hub, a, b };
}

/** A hub request held back until `release()`: `held` once it reached the hub. */
function holdAt(hub: FakeKeysHub, request: string): { readonly held: boolean; release(): void; after: string[] } {
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  const hold = { held: false, release, after: [] as string[] };
  hub.gate = async (seen) => {
    if (hold.held) hold.after.push(seen);
    if (seen === request && !hold.held) {
      hold.held = true;
      await released;
    }
  };
  return hold;
}

test("a session renewal under way when the account stops lands nowhere: not kept, not saved, and the request is not sent again", async () => {
  const hub = new FakeKeysHub();
  const store = new MemoryKeyStore();
  const api = hub.api();
  const login = await api.login("someone@example.test", "a password");
  const saved: string[] = [];
  const a = await CloudAccount.open(api, login, store, { origin: HUB_ORIGIN, ...browserOf(store), onSession: (s) => void saved.push(s.token) });
  const token = a.session.token;
  const savedBefore = saved.length;
  const sent: string[] = [];
  const hold = holdAt(hub, "POST /v1/session");
  const holding = hub.gate!;
  hub.gate = async (request, body) => {
    sent.push(request);
    await holding(request, body);
  };
  // The hub refuses the session the request goes with: the account renews it, and the hub holds the renewal back.
  hub.refuseSessionsOf.add(token);
  const asked = a.api.me(token).then(
    () => "answered",
    (error: unknown) => error,
  );
  await until(() => hold.held, "the renewal reached the hub");
  a.stopSession();
  hold.release();
  const outcome = await asked;
  assert.notEqual(outcome, "answered", "the request is not answered on a session renewed for a stopped account");
  assert.equal(a.session.token, token, "the renewed session is not taken");
  assert.equal(saved.length, savedBefore, "nor saved for the next page");
  assert.deepEqual(
    sent.filter((r) => r === "GET /v1/me"),
    ["GET /v1/me"],
    "the request is not sent again",
  );
});

test("a key request in flight across a wipe writes no throttle record back", async () => {
  const { hub, b } = await account();
  const note = hostKeyRequestKey(b.account, b.deviceId);
  const storage = browserStorage(b.store);
  const hold = holdAt(hub, "POST /v1/mailbox");
  const asking = b.requestHostKeys(true);
  await until(() => hold.held, "the request reached the hub");
  await b.wipe();
  assert.equal(storage.values.has(note), false, "the wipe left no throttle record");
  hold.release();
  await asking.catch(() => undefined);
  assert.equal(storage.values.has(note), false, "the request that came back wrote none for the wiped account");
  // Asked again once wiped: nothing goes, and nothing is noted.
  const attempts = hub.mailAttempts.length;
  await b.requestHostKeys(true).catch(() => undefined);
  assert.equal(hub.mailAttempts.length, attempts, "nothing sent for the wiped account");
  assert.equal(storage.values.has(note), false, "nothing noted for it");
});

test("a key handed over by mailbox across a stop notes no re-encryption to ask again", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device();
  await createV2Genesis(a, false);
  await hub.enroll(a);
  forgetPendingReencrypts(a.account);
  // The key goes out by mailbox, and the account stops (a sign-out) before the hand-over notes anything.
  const courier = new (class extends FakeCourier {
    override async mail(machine: string, epoch: number, mk: Uint8Array): Promise<void> {
      await super.mail(machine, epoch, mk);
      a.stopSession();
    }
  })();
  courier.channelError = new ChannelUnavailable("unconfirmed", "stale");
  await a.issueMachineKey("m-1", courier, true).catch(() => undefined);
  assert.equal(courier.mailed.length, 1, "the key went out before the stop");
  assert.deepEqual(pendingReencrypts(a.account), [], "nothing is noted for the stopped account");
});

/** A hub link the test drives (only what the follower listens to). */
class FakeLink {
  state: "open" | "closed" | "connecting" = "closed";
  lastClose: number | null = null;
  private readonly controlFns = new Set<(m: Record<string, unknown>) => void>();
  onState() {
    return () => undefined;
  }
  onChain() {
    return () => undefined;
  }
  onControl(fn: (m: Record<string, unknown>) => void) {
    this.controlFns.add(fn);
    return () => this.controlFns.delete(fn);
  }
  sendControl() {
    return true;
  }
  attest() {
    return true;
  }
  control(m: Record<string, unknown>) {
    for (const fn of [...this.controlFns]) fn(m);
  }
  /** How many listen to its control messages. */
  get listening(): number {
    return this.controlFns.size;
  }
}

test("a sign-out waiting on the hub takes no mail: the follower stops with the account, nothing is fetched or acknowledged", async (t) => {
  const { hub, a, b } = await account();
  const link = new FakeLink();
  const follower = new ChainFollower({ link: link as unknown as FollowLink, account: a, onRemoved: () => undefined });
  t.after(() => follower.stop());
  follower.start();
  // Mail for `a` in the mailbox: `b` asks it for the hosts' keys.
  await b.requestHostKeys(true);
  const mailFor = () => hub.mail.filter((m) => m.recipient === a.deviceId).length;
  assert.equal(mailFor(), 1);
  // The sign-out's logout is held at the hub, as a slow hub holds it; the hub tells of mail meanwhile.
  const hold = holdAt(hub, "POST /v1/logout");
  setHubShell(null);
  const out = signOut(a, undefined, { dropPush: async () => undefined, hubWithinMs: 10_000, finish: () => undefined });
  await until(() => hold.held, "the sign-out waits on the hub");
  link.control({ t: "mail" });
  await new Promise((resolve) => setTimeout(resolve, 50));
  hold.release();
  await out;
  assert.deepEqual(hold.after, [], "nothing more reached the hub for the signed-out account");
  assert.equal(mailFor(), 1, "its mail is not acknowledged");
  assert.equal(link.listening, 0, "the follower let go of the link");
});

test("a sign-out takes no mail while it lets go of the push subscription: nothing read or acknowledged, the account still reachable for it", async (t) => {
  const { hub, a, b } = await account();
  const link = new FakeLink();
  const follower = new ChainFollower({ link: link as unknown as FollowLink, account: a, onRemoved: () => undefined });
  t.after(() => follower.stop());
  follower.start();
  await b.requestHostKeys(true);
  const mailFor = () => hub.mail.filter((m) => m.recipient === a.deviceId).length;
  assert.equal(mailFor(), 1);
  const sent: string[] = [];
  hub.gate = async (request) => void sent.push(request);
  // The push subscription is let go of slowly (a device slow to drop its row); the hub tells of mail meanwhile.
  let release!: () => void;
  const dropping = new Promise<void>((resolve) => (release = resolve));
  let reached: unknown = null;
  setHubShell(null);
  const out = signOut(a, undefined, {
    dropPush: async () => {
      reached = await a.api.me(a.session.token).then(
        () => "reached",
        (error: unknown) => error,
      );
      await dropping;
    },
    hubWithinMs: 10_000,
    finish: () => undefined,
  });
  await until(() => reached !== null, "the sign-out lets go of the push subscription");
  link.control({ t: "mail" });
  await new Promise((resolve) => setTimeout(resolve, 50));
  const during = sent.filter((r) => r.includes("/v1/mailbox"));
  release();
  await out;
  assert.equal(reached, "reached", "the account still reaches the hub while it lets go of the subscription");
  assert.deepEqual(during, [], "its mailbox is neither read nor acknowledged");
  assert.equal(mailFor(), 1, "its mail is left in the mailbox");
  assert.equal(link.listening, 0, "the follower let go of the link");
});

test("a key handed over in a channel is not tried again once the account stopped: stopped before, in the channel the page had open, or in a new one", async () => {
  const link = { presence: new Map(), presenceFresh: false } as unknown as HubLink;
  const body = { epoch: 1, key: "00", reencrypt: false };
  const handOver = async (courier: ReturnType<typeof linkCourier>) => {
    const started = Date.now();
    const error = await courier.postInChannel("m-1", body).then(
      () => assert.fail("handed over"),
      (e: unknown) => e,
    );
    return { error, ms: Date.now() - started };
  };
  // Stopped before: not even the channel the page has open is used.
  const before = (await account()).a;
  before.stopSession();
  const used: string[] = [];
  const kept = { machine: "m-1", status: "open", responderKey: undefined, open: () => (used.push("open"), assert.fail("used")) } as unknown as MachineChannel;
  const asked = await handOver(linkCourier(link, before, () => kept));
  assert.ok(asked.error instanceof AccountStopped, String(asked.error));
  assert.deepEqual(used, []);
  // The channel the page had open goes away as the account stops: no new one is tried (each try asks about a fork first).
  const open = (await account()).a;
  let tries = 0;
  const forkCheck = open.assertNotForked.bind(open);
  open.assertNotForked = () => (tries++, forkCheck());
  const current = {
    machine: "m-1",
    status: "open",
    responderKey: undefined,
    open: () => {
      open.stopSession();
      throw new Error("the channel went away");
    },
  } as unknown as MachineChannel;
  const inOpen = await handOver(linkCourier(link, open, () => current));
  assert.ok(inOpen.error instanceof AccountStopped, String(inOpen.error));
  assert.equal(tries, 1, "only the channel it had open was tried");
  // A new channel, the account stopping as it is asked.
  const fresh = (await account()).a;
  const inNew = handOver(linkCourier(link, fresh));
  fresh.stopSession();
  const outcome = await inNew;
  assert.ok(outcome.error instanceof AccountStopped, String(outcome.error));
  for (const { ms } of [asked, inOpen, outcome]) assert.ok(ms < 1_500, `given up at once, not after ${ms} ms of tries`);
});

/** `a` lets `ids` control host `m-1`: it mails them its keys (review D2). */
async function admit(a: CloudAccount, ...ids: string[]): Promise<void> {
  const now = a.chain!.acceptPolicy("m-1");
  await a.setAccept("m-1", { type: "devices", ids: [...(now.type === "devices" ? now.ids : []), ...ids] });
}

/** The first request to reach the hub after `after` is held until `release()`. */
function holdNext(hub: FakeKeysHub, after: (request: string) => boolean) {
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  const hold = { armed: false, held: "", release, seen: [] as string[] };
  hub.gate = async (request) => {
    hold.seen.push(request);
    if (hold.armed && !hold.held) {
      hold.held = request;
      await released;
    } else if (after(request)) hold.armed = true;
  };
  return hold;
}

test("a host key read from the mailbox before a sign-out stopped it is not kept", async () => {
  const { hub, a, b } = await account();
  // An admin `b` has not seen yet lets it control the host: it mails `b` its keys.
  const c = await pairBrowser(hub, a, { admin: true });
  await c.receiveMail();
  await admit(c, b.deviceId);
  assert.ok(hub.mail.some((m) => m.recipient === b.deviceId && m.sender === c.deviceId), "its key is in b's mailbox");
  const store = b.store as RecordingKeyStore;
  const putsBefore = store.puts.length;
  // `b` reads its mail, then catches up on the chain (a sender it does not know yet): held, and its mailbox stopped meanwhile.
  const hold = holdNext(hub, (request) => request.startsWith("GET /v1/mailbox"));
  const receiving = b.receiveMail().then(
    (n) => n,
    (error: unknown) => error,
  );
  await until(() => hold.held !== "", "b catches up after reading its mail");
  b.life.mail.stop();
  hold.release();
  const outcome = await receiving;
  assert.ok(outcome instanceof AccountStopped, String(outcome));
  assert.deepEqual(
    store.puts.slice(putsBefore).filter((p) => p.name.startsWith("hk/")),
    [],
    "no host key kept",
  );
  assert.deepEqual(hold.seen.filter((r) => r.startsWith("DELETE /v1/mailbox")), [], "nor acknowledged");
});

test("a user key read from the mailbox before a sign-out stopped it is not kept", async () => {
  const { hub, a } = await account();
  const d = await pairBrowser(hub, a, { admin: true });
  await d.receiveMail();
  // An admin removed: `a` makes a new user key and mails it to `d`, whose view has not seen it yet.
  const x = await pairBrowser(hub, a, { admin: true });
  await a.sync();
  await a.removeDevice(x.deviceId, new FakeCourier());
  assert.ok(hub.mail.some((m) => m.recipient === d.deviceId), "the new key is in d's mailbox");
  const store = d.store as RecordingKeyStore;
  const putsBefore = store.puts.length;
  const hold = holdNext(hub, (request) => request.startsWith("GET /v1/mailbox"));
  const receiving = d.receiveMail().then(
    (n) => n,
    (error: unknown) => error,
  );
  await until(() => hold.held !== "", "d catches up after reading its mail");
  d.life.mail.stop();
  hold.release();
  const outcome = await receiving;
  assert.ok(outcome instanceof AccountStopped, String(outcome));
  assert.deepEqual(
    store.puts.slice(putsBefore).filter((p) => p.name.startsWith("uk/")),
    [],
    "no user key kept",
  );
});

test("key requests read from the mailbox before a sign-out stopped it are answered no further", async () => {
  const { hub, a, b } = await account();
  const c = await pairBrowser(hub, a, { admin: false });
  await a.sync();
  await admit(a, b.deviceId, c.deviceId);
  // Both lost their mail (say), and ask again; `a` may answer both at once.
  hub.mail = hub.mail.filter((m) => m.recipient !== b.deviceId && m.recipient !== c.deviceId);
  for (const x of [b, c]) {
    await x.sync();
    await x.requestHostKeys(true);
    const storage = (a as unknown as { storage: { getItem(k: string): string | null; setItem(k: string, v: string): void } }).storage;
    const key = `rh.hub.hostkeysent.${a.account}.${a.deviceId}.${x.deviceId}`;
    const sent = JSON.parse(storage.getItem(key) ?? '{"atMs":0,"through":{}}') as { atMs: number };
    storage.setItem(key, JSON.stringify({ ...sent, atMs: Date.now() - KEY_REQUEST_EVERY_MS - 1 }));
  }
  const answered = () => hub.mail.filter((m) => m.recipient === b.deviceId || m.recipient === c.deviceId).length;
  // The first answer is held at the hub, and `a`'s mailbox stopped meanwhile.
  let first = true;
  const hold = holdNext(hub, () => false);
  hub.gate = async (request) => {
    hold.seen.push(request);
    if (request === "POST /v1/mailbox" && first) {
      first = false;
      hold.held = request;
      await new Promise<void>((resolve) => (hold.release = resolve));
    }
  };
  const receiving = a.receiveMail().then(
    (n) => n,
    (error: unknown) => error,
  );
  await until(() => hold.held !== "", "a answers the first request");
  a.life.mail.stop();
  hold.release();
  const outcome = await receiving;
  assert.ok(outcome instanceof AccountStopped, String(outcome));
  assert.equal(answered(), 1, "only the answer under way went");
});

test("user key requests read from the mailbox before a sign-out stopped it are answered no further", async () => {
  const { hub, a } = await account();
  const c = await pairBrowser(hub, a, { admin: true });
  const d = await pairBrowser(hub, a, { admin: true });
  for (const x of [c, d]) await x.receiveMail();
  await a.sync();
  for (const x of [c, d]) await x.requestUserKeys(0, true);
  // Who was sent user keys (every epoch `a` holds, a mail each).
  const answered = () => new Set(hub.mail.filter((m) => (m.recipient === c.deviceId || m.recipient === d.deviceId) && m.purpose === MAIL_USER_KEY).map((m) => m.recipient));
  assert.equal(answered().size, 0);
  // The first answer is held at the hub, and `a`'s mailbox stopped meanwhile.
  let release!: () => void;
  let held = false;
  hub.gate = async (request) => {
    if (request === "POST /v1/mailbox" && !held) {
      held = true;
      await new Promise<void>((resolve) => (release = resolve));
    }
  };
  const receiving = a.receiveMail().then(
    (n) => n,
    (error: unknown) => error,
  );
  await until(() => held, "a answers the first request");
  a.life.mail.stop();
  release();
  const outcome = await receiving;
  assert.ok(outcome instanceof AccountStopped, String(outcome));
  assert.equal(answered().size, 1, "only the answer under way went");
});
