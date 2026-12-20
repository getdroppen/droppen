// An account that stopped on this page (`CloudAccount.stopSession`: a
// sign-out, a wipe, a refusal) sends nothing more and writes nothing more,
// however late what it had under way comes back (`lib/hub/account/gate.ts`).
// Against the fake hub, with requests held back at it:
// - a session renewal under way is neither kept nor saved, and the request it
//   was renewing for is not sent again;
// - a key request in flight across a wipe writes no throttle record back, and
//   a key handed over by mailbox across a stop notes no re-encryption;
// - a sign-out waiting on the hub takes no mail and acknowledges none.
import assert from "node:assert/strict";
import test from "node:test";
import { MemoryKeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { hostKeyRequestKey } from "../src/lib/hub/account-storage.js";
import { ChannelUnavailable, forgetPendingReencrypts, pendingReencrypts } from "../src/lib/hub/deliver.js";
import { ChainFollower, type FollowLink } from "../src/lib/hub/follow.js";
import { setHubShell } from "../src/features/machines/shells.js";
import { signOut } from "../src/features/cloud/sign-out.js";
import { browserOf, browserStorage, createV2Genesis, FakeCourier, FakeKeysHub, HUB_ORIGIN, pairBrowser } from "./fake-keys-hub.js";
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
