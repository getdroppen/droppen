// Following a renewal of the device this browser's notifications come from
// (`lib/push.ts`) stops with the account (`lib/hub/account/gate.ts`): once it
// stopped, however late what it had under way comes back, the browser makes
// no subscription, the device is told of none, nothing is recorded, and
// nothing is looked at again.
import assert from "node:assert/strict";
import test from "node:test";
import { MemoryKeyStore } from "../src/lib/e2e/index.js";
import { AccountLife } from "../src/lib/hub/account/life.js";
import { followPushRenewals, followRenewedKey, type PushEnv, readPushRecord } from "../src/lib/push.js";
import { MemoryStorage } from "./storage.js";
import { until } from "./stream-fixtures.js";

const RECORD = "rh.hub.push.subscribed";
const SUBSCRIBED = JSON.stringify({ machine: "m-1", vapid: "AAAA", seq: null });

/** Where following a renewal waits: on the device (its key, the subscription handed to it) or on the browser. */
type Step = "vapid" | "ready" | "unsubscribe" | "subscribe" | "post";

/** A held step: `reached` once it was asked for, answered on `release()`. */
function held() {
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  const step = { reached: false, release, wait: async () => ((step.reached = true), await released) };
  return step;
}

/** A browser subscribed for `m-1` against `AAAA`, whose device now has `vapid`; `hold` holds the steps it names. */
function pushEnv(hold: Partial<Record<Step, () => Promise<void>>> = {}, vapid = "BBBB") {
  const values = new Map<string, string>([[RECORD, SUBSCRIBED]]);
  const log: string[] = [];
  const sub = (endpoint: string, old = false) => ({
    endpoint,
    unsubscribe: async () => {
      log.push(`unsubscribe ${endpoint}`);
      if (old) await hold.unsubscribe?.();
      return true;
    },
    toJSON: () => ({ endpoint, keys: { p256dh: "p", auth: "a" } }),
  });
  let current: ReturnType<typeof sub> | null = sub("https://push.example/old", true);
  const env: PushEnv = {
    ready: async () => {
      await hold.ready?.();
      return {
        pushManager: {
          getSubscription: async () => current,
          subscribe: async () => {
            await hold.subscribe?.();
            current = sub("https://push.example/new");
            log.push("subscribe");
            return current;
          },
        },
      } as never;
    },
    permission: () => "granted",
    storage: { getItem: (k) => values.get(k) ?? null, setItem: (k, v) => void values.set(k, v), removeItem: (k) => void values.delete(k) },
    api: () => ({
      GET: async () => {
        log.push("get");
        await hold.vapid?.();
        return { data: { publicKey: vapid } } as never;
      },
      POST: async (_path, init) => {
        log.push(`post ${init.body.endpoint}`);
        await hold.post?.();
        return {};
      },
      DELETE: async (_path, init) => (log.push(`delete ${init.body.endpoint}`), {}),
    }),
  };
  return { env, log, values };
}

/** An account whose chain has `m-1` renewed at 12, and whose changes the test drives. */
function account() {
  const life = new AccountLife("life-1", "a-push", new MemoryKeyStore(), new MemoryStorage());
  const listeners = new Set<() => void>();
  return {
    life,
    listeners,
    chain: { machine: (id: string) => (id === "m-1" ? { rotatedSeq: 12 } : undefined) },
    onChange: (fn: () => void) => (listeners.add(fn), () => void listeners.delete(fn)),
    changed: () => [...listeners].forEach((fn) => fn()),
  };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 30));

test("a renewal followed while the account stops makes no subscription: the device's key coming back after the stop changes nothing", async () => {
  const vapid = held();
  const push = pushEnv({ vapid: vapid.wait });
  const a = account();
  followPushRenewals(a, push.env, [5]);
  await until(() => vapid.reached, "the device was asked for its key");
  a.life.stop();
  vapid.release();
  await settle();
  assert.deepEqual(push.log, ["get"], "the old subscription is kept, no new one made, the device told of none");
  assert.equal(push.values.get(RECORD), SUBSCRIBED, "nothing recorded");
  assert.equal(a.listeners.size, 0, "the account's changes are not followed any more");
  a.changed();
  await settle();
  assert.deepEqual(push.log, ["get"], "nor looked at again");
});

test("whatever a renewal waits on when the account stops, nothing more is done after it: no subscription dropped or made, none handed on, nothing recorded", async () => {
  const old = "unsubscribe https://push.example/old";
  // What was done by the time each step came back, the account stopped meanwhile.
  const done: Record<Step, string[]> = {
    vapid: ["get"],
    ready: ["get"],
    unsubscribe: ["get", old],
    // A subscription made as the account stopped is let go of at once.
    subscribe: ["get", old, "subscribe", "unsubscribe https://push.example/new"],
    post: ["get", old, "subscribe", "post https://push.example/new"],
  };
  for (const [step, log] of Object.entries(done) as [Step, string[]][]) {
    const waiting = held();
    const push = pushEnv({ [step]: waiting.wait });
    const a = account();
    const following = followRenewedKey("m-1", 12, push.env, { gate: a.life });
    await until(() => waiting.reached, `${step} reached`);
    a.life.stop();
    waiting.release();
    assert.equal(await following, "none", step);
    assert.deepEqual(push.log, log, step);
    assert.equal(push.values.get(RECORD), SUBSCRIBED, `${step}: nothing recorded`);
  }
  // A key that did not change, taken as current at the last look: not recorded either once the account stopped.
  const waiting = held();
  const same = pushEnv({ vapid: waiting.wait }, "AAAA");
  const a = account();
  const following = followRenewedKey("m-1", 12, same.env, { acceptUnchanged: true, gate: a.life });
  await until(() => waiting.reached, "the device was asked for its key");
  a.life.stop();
  waiting.release();
  assert.equal(await following, "none");
  assert.equal(same.values.get(RECORD), SUBSCRIBED, "not taken as current");
  // A live account's renewal is followed through (the same steps, unheld).
  const live = pushEnv();
  assert.equal(await followRenewedKey("m-1", 12, live.env, { gate: account().life }), "renewed");
  assert.deepEqual(live.log, ["get", old, "subscribe", "post https://push.example/new"]);
  assert.deepEqual(readPushRecord(live.env), { machine: "m-1", vapid: "BBBB", seq: 12 });
});

test("a look again scheduled for a key not new yet is dropped with the account, and a stopped account's renewal is not followed at all", async () => {
  // The device still has the old key: looked at again later.
  const push = pushEnv({}, "AAAA");
  const a = account();
  followPushRenewals(a, push.env, [40, 40]);
  await until(() => push.log.length === 1, "the device was asked once");
  a.life.stop();
  await new Promise((resolve) => setTimeout(resolve, 120));
  assert.deepEqual(push.log, ["get"], "not asked again");
  assert.equal(push.values.get(RECORD), SUBSCRIBED);
  // An account already stopped: nothing at all.
  const late = pushEnv();
  const b = account();
  b.life.stop();
  followPushRenewals(b, late.env, [5]);
  assert.equal(await followRenewedKey("m-1", 12, late.env, { gate: b.life }), "none");
  await settle();
  assert.deepEqual(late.log, [], "the device is not asked");
  assert.equal(b.listeners.size, 0);
});
