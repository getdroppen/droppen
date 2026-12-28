// A new device that locks or loses its network while its 8 digits, or its QR
// code, are on the screen (`lib/hub/pairing.ts`), by a clock the test winds.
// It waits on, and pairs as it is back. What a code is good for stays what it
// was: ten minutes by the hub's clock and one guess, however long the device
// was away — and a device that is not there is told of as soon as ever.
import assert from "node:assert/strict";
import { afterEach, test, type TestContext } from "node:test";
import type { CloudAccount } from "../src/lib/hub/account.js";
import { HubApi, HubApiError } from "../src/lib/hub/api.js";
import { candidateFromOffer, DELIVERY_TIMEOUT_MS, PairingResponder, runCodeInitiator } from "../src/lib/hub/pairing.js";
import { FakeKeysHub, HUB_ORIGIN } from "./fake-keys-hub.js";
import { turn } from "./turn.js";

const SECOND = 1_000;
const MIN = 60 * SECOND;

const made: PairingResponder[] = [];
afterEach(async () => {
  for (const r of made.splice(0)) r.stop();
  // (On this test's clock: see `turn.ts`.)
  await turn();
});

/** A device of the account, and a phone signed in to it that is not in its chain, on a network of its own. */
async function pair(t: TestContext, deps: Partial<ConstructorParameters<typeof PairingResponder>[0]> = {}) {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_800_000_000_000 });
  t.mock.method(console, "warn", () => {});
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  await a.createGenesis(true);
  let there = true;
  /** Which of its requests never get an answer. */
  let hangs: (request: string) => boolean = () => false;
  const inner = hub.api.bind(hub);
  hub.api = () =>
    new HubApi(HUB_ORIGIN, async (input, init) => {
      if (!there) throw new TypeError("Load failed");
      if (hangs(`${init?.method ?? "GET"} ${new URL(String(input), "https://hub.test").pathname}`)) return new Promise<Response>(() => {});
      return hub.fetch(String(input), init);
    });
  const b: CloudAccount = await hub.device("tok");
  hub.api = inner;
  const backs = new Set<() => void>();
  const phone = new PairingResponder({
    api: b.api,
    token: b.session.token,
    account: b.account,
    device: b.deviceId,
    signPublic: b.keys.signPublic,
    noise: b.noiseKeys,
    chain: async () => {
      await b.sync();
      return b.chain;
    },
    storeUserKeys: (keys) => b.storeUserKeys(keys),
    page: { onBack: (fn) => (backs.add(fn), () => backs.delete(fn)) },
    ...deps,
  });
  made.push(phone);
  const pass = async (ms: number, done = () => false) => {
    let at = 0;
    for (; at < ms && !done(); at += SECOND) {
      t.mock.timers.tick(SECOND);
      await turn();
    }
    return at;
  };
  return {
    hub, a, b, phone, pass,
    hangs: (which: typeof hangs) => (hangs = which),
    /** The page is looked at again. */
    back: async () => {
      for (const back of [...backs]) back();
      await turn();
    },
    listening: () => backs.size,
    network: async (up: boolean) => {
      there = up;
      if (up) for (const back of [...backs]) back();
      await turn();
    },
    /** `digits` typed on the account's device, as `add-device.tsx` runs them: how that ended, and after how long. */
    types: (digits: string, pairing = [...hub.pairings.keys()].at(-1)!) => {
      const from = Date.now();
      const run: { candidate: Awaited<ReturnType<typeof runCodeInitiator>> | null; error: unknown; ms: number } = { candidate: null, error: null, ms: -1 };
      const ended = () => (run.ms = Date.now() - from);
      void runCodeInitiator({ api: a.api, token: a.session.token, account: a.account }, { id: pairing, device: b.deviceId, createdMs: from }, digits).then(
        (c) => (ended(), (run.candidate = c)),
        (e: unknown) => (ended(), (run.error = e)),
      );
      return run;
    },
    inChain: async () => {
      await a.sync();
      return a.chain!.deviceRecord(b.deviceId) !== undefined;
    },
  };
}

/** Other eight digits than `code`. */
const other = (code: string) => `${code[0] === "9" ? "0" : "9"}${code.slice(1)}`;

test("the 8 digits up, and the phone away for 9 minutes: said, counted down all the while, and typed after that they pair", async (t) => {
  const n = await pair(t);
  const code = await n.phone.startCode();
  await n.pass(3 * SECOND);
  await n.network(false);
  await n.pass(8 * SECOND);
  assert.equal(n.phone.trouble, "offline");
  await n.pass(9 * MIN);
  assert.ok(n.phone.state.kind === "code" && n.phone.state.code === code, JSON.stringify(n.phone.state));
  await n.network(true);
  assert.equal(n.phone.trouble, null, "it asks the moment it is back");
  const run = n.types(code);
  await n.pass(5 * SECOND, () => run.ms >= 0);
  assert.ok(run.candidate, String(run.error));
  await n.a.pairDevice(run.candidate, { admin: true });
  await n.pass(5 * SECOND, () => n.phone.state.kind === "paired");
  assert.equal(n.phone.state.kind, "paired");
});

test("typed while the phone is locked, and compared once it is back in time: paired — approved while it is locked again, the same", async (t) => {
  const n = await pair(t);
  const code = await n.phone.startCode();
  await n.network(false);
  await n.pass(10 * SECOND);
  const run = n.types(code);
  await n.pass(100 * SECOND);
  assert.equal(run.ms, -1, "the other device waits for its answer as long as ever");
  await n.network(true);
  await n.pass(4 * SECOND, () => run.ms >= 0);
  assert.ok(run.candidate, String(run.error));
  await n.network(false);
  await n.pass(4 * MIN);
  await n.a.pairDevice(run.candidate, { admin: true });
  await n.pass(4 * MIN);
  assert.equal(n.phone.state.kind, "answered");
  await n.network(true);
  await n.pass(3 * SECOND, () => n.phone.state.kind === "paired");
  assert.equal(n.phone.state.kind, "paired");
});

test("however long it was away, a code that ran out pairs nobody: over on the phone by its own clock, refused at the hub", async (t) => {
  for (const back of [false, true]) {
    await t.test(back ? "back after it" : "still away", async (t) => {
      const n = await pair(t);
      const code = await n.phone.startCode();
      const pairing = [...n.hub.pairings.keys()].at(-1)!;
      await n.network(false);
      const at = await n.pass(12 * MIN, () => n.phone.state.kind === "failed");
      assert.ok(Math.abs(at - DELIVERY_TIMEOUT_MS) <= 2 * SECOND, `${at} ms: not before its time, and not after`);
      assert.equal((n.phone.state as { cause?: string }).cause, "expired");
      if (back) await n.network(true);
      const run = n.types(code, pairing);
      await n.pass(5 * SECOND, () => run.ms >= 0);
      assert.ok(run.error instanceof HubApiError && run.error.status === 404, String(run.error));
      await n.pass(20 * MIN);
      assert.equal((n.phone.state as { cause?: string }).cause, "expired", "and it does not come back to life");
      assert.equal(await n.inChain(), false);
    });
  }
});

test("a phone that slept past its code: over the moment it wakes, network or not", async (t) => {
  const n = await pair(t);
  await n.phone.startCode();
  await n.network(false);
  await n.pass(5 * SECOND);
  t.mock.timers.setTime(Date.now() + 11 * MIN);
  await n.pass(6 * SECOND);
  assert.equal((n.phone.state as { cause?: string }).cause, "expired");
});

test("a wrong guess is the one guess, away or not: the phone answers that run alone, once, and the right digits come too late", async (t) => {
  const n = await pair(t);
  const code = await n.phone.startCode();
  await n.network(false);
  await n.pass(20 * SECOND);
  const wrong = n.types(other(code));
  await n.pass(10 * SECOND);
  // Before the phone has seen any of it: the first run is the one that counts.
  const right = n.types(code);
  await n.pass(10 * SECOND);
  await n.network(true);
  await n.pass(4 * SECOND, () => wrong.ms >= 0 && right.ms >= 0);
  assert.ok(wrong.error && !wrong.candidate, "the wrong digits check nothing out");
  assert.ok(right.error && !right.candidate, "the answer to another run is none to this one");
  const again = n.types(code);
  await n.pass(3 * MIN, () => again.ms >= 0);
  assert.ok(again.error && !again.candidate);
  const messages = [...n.hub.pairings.values()].at(-1)!.messages;
  assert.equal(messages.filter((m) => m.from === "responder").length, 1);
  assert.equal(n.phone.state.kind, "answered");
  await n.pass(10 * MIN, () => n.phone.state.kind === "failed");
  assert.equal((n.phone.state as { cause?: string }).cause, "wrongCode");
  assert.equal(await n.inChain(), false);
});

test("the QR code up, and the phone away for half an hour: read after that, it pairs", async (t) => {
  const n = await pair(t);
  const text = await n.phone.startOffer();
  await n.network(false);
  await n.pass(30 * MIN);
  assert.equal(n.phone.state.kind, "offer");
  const c = await candidateFromOffer(text, n.a.chain!);
  await n.a.pairDevice(c, { admin: true });
  await n.network(true);
  await n.pass(3 * SECOND, () => n.phone.state.kind === "paired");
  assert.equal(n.phone.state.kind, "paired");
});

test("nobody at the other end, the network there: told as soon as ever, on both sides", async (t) => {
  await t.test("nobody types it: over as the hub drops it, after ten minutes", async (t) => {
    const n = await pair(t);
    await n.phone.startCode();
    const at = await n.pass(12 * MIN, () => n.phone.state.kind === "failed");
    assert.ok(Math.abs(at - DELIVERY_TIMEOUT_MS) <= 3 * SECOND, `${at} ms`);
    assert.equal((n.phone.state as { cause?: string }).cause, "expired");
  });
  await t.test("the phone is gone: the device it was typed on says so after two minutes", async (t) => {
    const n = await pair(t);
    const code = await n.phone.startCode();
    await n.network(false);
    n.phone.stop();
    const run = n.types(code);
    await n.pass(5 * MIN, () => run.ms >= 0);
    assert.match(String(run.error), /did not answer/);
    assert.ok(run.ms >= 120 * SECOND && run.ms <= 123 * SECOND, `${run.ms} ms`);
  });
});

test("no network as the code is asked for: said at once, for there is nothing on the screen to wait with", async (t) => {
  const n = await pair(t);
  await n.network(false);
  await assert.rejects(n.phone.startCode());
  assert.ok(n.phone.state.kind === "failed" && n.phone.state.cause === "offline");
});

test("the screen goes away with a request out that is never answered: nothing of it is left, at once", async (t) => {
  const n = await pair(t);
  await n.phone.startCode();
  await n.pass(3 * SECOND);
  n.hangs((r) => r === "GET /v1/mailbox");
  await n.pass(10 * SECOND);
  assert.equal(n.listening(), 1);
  const said: unknown[] = [];
  n.phone.onTrouble((trouble) => said.push(trouble));
  n.phone.stop();
  await turn();
  assert.equal(n.listening(), 0);
  await n.pass(MIN);
  assert.deepEqual(said, [], "and nothing is said of it any more");
});

test("the keys there, and the account's chain never answered: asked for again after a while, and at once as the page is back", async (t) => {
  for (const [how, wait] of [["after a while", 25 * SECOND], ["as the page is back", 0]] as const) {
    await t.test(how, async (t) => {
      const n = await pair(t);
      const code = await n.phone.startCode();
      const run = n.types(code);
      await n.pass(10 * SECOND, () => run.ms >= 0);
      assert.ok(run.candidate, String(run.error));
      await n.a.pairDevice(run.candidate, { admin: true });
      n.hangs((r) => r === "GET /v1/chain");
      await n.pass(5 * SECOND);
      assert.equal(n.phone.state.kind, "verifying");
      n.hangs(() => false);
      if (!wait) await n.back();
      await n.pass(wait, () => n.phone.state.kind === "paired");
      assert.equal(n.phone.state.kind, "paired");
    });
  }
});

test("a device that waits for keys mailed to it, that look never answered: asked again, and in — the pairing closed or not", async (t) => {
  let asked = 0;
  const n = await pair(t, { adopted: () => (++asked < 3 ? (asked === 2 ? new Promise(() => {}) : Promise.resolve(null)) : Promise.resolve([0])) });
  await n.phone.startCode();
  await n.pass(5 * SECOND);
  assert.equal(asked, 2);
  n.hangs((r) => r.startsWith("DELETE /v1/pairings/"));
  await n.pass(20 * SECOND);
  assert.equal(n.phone.state.kind, "paired");
});
