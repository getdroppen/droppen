// A phone that locks, freezes or loses its network while the person compares
// the check codes (`lib/hub/join-phone.ts`), and what the device that showed
// the code says of it (`lib/hub/join-offer.ts`), by a clock the test winds:
// the phone waits on and goes in as it is back, whatever was answered
// meanwhile; one that will not come is told of, never made up; and none of it
// makes a code good for longer, or for anybody else.
import assert from "node:assert/strict";
import { afterEach, test, type TestContext } from "node:test";
import { MemoryKeyStore } from "../src/lib/e2e/index.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { HubApi, loadSession, saveSession } from "../src/lib/hub/api.js";
import { CONFIRM_MS, JoinOffer, type JoinOfferDeps, type JoinOfferState } from "../src/lib/hub/join-offer.js";
import type { JoinPhone, JoinPhoneState } from "../src/lib/hub/join-phone.js";
import { browserOf, browserStorage, HUB_ORIGIN } from "./fake-keys-hub.js";
import { JoinHub, scan } from "./fake-join-codes.js";
import { turn } from "./turn.js";

const SECOND = 1_000;
const MIN = 60 * SECOND;

const running: { close?(): void; stop?(): void }[] = [];
afterEach(async () => {
  for (const r of running.splice(0)) (r.close ?? r.stop)?.call(r);
  // (On this test's clock: see `turn.ts`.)
  await turn();
});

type Fate = "gone" | "hangs" | "unwell" | null;

/** Both ends on one clock, each with a network and a page of its own. */
async function both(t: TestContext, deps: Partial<JoinOfferDeps> = {}) {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_800_000_000_000 });
  t.mock.method(console, "warn", () => {});
  const hub = new JoinHub();
  /** What becomes of a request of the phone's ("<METHOD> <path>"), and of the computer's. */
  let phoneNet: (request: string) => Fate = () => null;
  let computerNet: (request: string) => Fate = () => null;
  /** The phone's requests that got through, and the ones that did not. */
  const heard: string[] = [];
  const missed: string[] = [];
  const store = new MemoryKeyStore();
  const over = (net: () => (request: string) => Fate, log?: { heard: string[]; missed: string[] }) => async (input: string | URL | Request, init?: RequestInit) => {
    const request = `${init?.method ?? "GET"} ${new URL(String(input), "https://hub.test").pathname}`;
    const fate = net()(request);
    if (fate) log?.missed.push(request);
    else log?.heard.push(request);
    if (fate === "gone") throw new TypeError("Failed to fetch");
    if (fate === "hangs") return new Promise<Response>(() => {});
    if (fate === "unwell") return new Response("<html>bad gateway</html>", { status: 502 });
    return hub.fetch(String(input), init);
  };
  const api = new HubApi(HUB_ORIGIN, over(() => phoneNet, { heard, missed }));
  hub.api = () => new HubApi(HUB_ORIGIN, over(() => computerNet));
  const computer = await hub.computer();
  const offer = new JoinOffer({
    account: computer,
    link: hub.link,
    page: { hidden: () => false, onBack: () => () => {} },
    ...deps,
  });
  running.push(offer);
  const backs = new Set<() => void>();
  const saidByPhone: JoinPhoneState[] = [];
  const saidByOffer: JoinOfferState[] = [];
  offer.onState((s) => saidByOffer.push(s));
  /** `s` seconds go by, or until `done`: how many did. */
  const pass = async (ms: number, done = () => false) => {
    let at = 0;
    for (; at < ms && !done(); at += SECOND) {
      t.mock.timers.tick(SECOND);
      await turn();
    }
    return at;
  };
  await offer.start();
  const phone: JoinPhone = hub.phone(scan(offer), store, {
    api,
    pollMs: SECOND,
    open: (session, opts) => CloudAccount.open(api, session, store, { origin: HUB_ORIGIN, onSession: (s) => saveSession(s, browserStorage(store)), ...browserOf(store), ...opts }),
    page: { onBack: (fn: () => void) => (backs.add(fn), () => backs.delete(fn)) },
  } as Parameters<JoinHub["phone"]>[2]);
  running.push(phone);
  phone.onState((s) => saidByPhone.push(s));
  await phone.look();
  return {
    hub, computer, offer, phone, store, pass, heard, missed, saidByPhone, saidByOffer,
    /** The phone's network from now on; `null`: there again, which its page is told of. */
    phoneNet: async (fate: Fate | ((request: string) => Fate)) => {
      phoneNet = typeof fate === "function" ? fate : () => fate;
      if (fate === null) {
        for (const back of [...backs]) back();
        await turn();
      }
    },
    computerNet: (fate: Fate | ((request: string) => Fate)) => {
      computerNet = typeof fate === "function" ? fate : () => fate;
    },
    /** The phone's page frozen for `ms`: the clock goes on, no timer runs. Its page is told as it wakes. */
    freeze: async (ms: number, wakes = true) => {
      t.mock.timers.setTime(Date.now() + ms);
      if (wakes) for (const back of [...backs]) back();
      await turn();
    },
    device: () => hub.registrations.at(-1)!,
    /** What the hub still has of the phone: its sessions and its pairings. */
    left: () => ({
      sessions: [...hub.sessions.values()].filter((w) => w.kind === "device" && w.device === hub.registrations.at(-1)).length,
      pairings: [...hub.pairings.values()].filter((p) => p.device === hub.registrations.at(-1) && Date.now() - p.created_ms < 10 * MIN).length,
    }),
    kept: () => loadSession(browserStorage(store)),
    inChain: async () => {
      await computer.sync();
      return computer.chain!.deviceRecord(hub.registrations.at(-1)!) !== undefined;
    },
    /** The app on the phone, once it is in: it signs in on `/v1/client`. */
    opensApp: () => void hub.lastSeenMs.set(hub.registrations.at(-1)!, Date.now()),
  };
}

type Both = Awaited<ReturnType<typeof both>>;

/** Up to the person's look at the two check codes. */
async function compared(t: TestContext, deps: Partial<JoinOfferDeps> = {}): Promise<Both & { code: string }> {
  const n = await both(t, deps);
  await n.phone.join();
  await n.pass(MIN, () => n.offer.state.kind === "confirm" && n.phone.state.kind === "check" && n.heard.some((r) => r.endsWith("/messages") && r.startsWith("POST")));
  await n.pass(2 * SECOND);
  assert.ok(n.phone.state.kind === "check" && n.offer.state.kind === "confirm", `${n.phone.state.kind} ${n.offer.state.kind}`);
  assert.equal(n.offer.state.fingerprint, n.phone.state.fingerprint);
  return { ...n, code: n.phone.state.fingerprint };
}

/** The phone waits, its check code the one it had. */
function waits(n: Both & { code: string }, trouble: string | null, what: string): void {
  assert.equal(n.phone.state.kind, "check", `${what}: ${JSON.stringify(n.phone.state)}`);
  const state = n.phone.state as Extract<JoinPhoneState, { kind: "check" }>;
  assert.equal(state.fingerprint, n.code, what);
  assert.equal(state.trouble, trouble, what);
}

for (const [name, away] of [["70 seconds", 70 * SECOND], ["216 seconds", 216 * SECOND], ["9 minutes", 9 * MIN]] as const) {
  test(`offline for ${name}: the phone says so and waits on, and as it is back it goes in like any other`, async (t) => {
    const n = await compared(t);
    await n.phoneNet("gone");
    await n.pass(5 * SECOND);
    waits(n, "offline", "said, after a moment");
    await n.pass(away - 5 * SECOND);
    waits(n, "offline", "and still waiting");
    assert.equal(n.offer.state.kind, "confirm");
    const asked = n.heard.length;
    await n.phoneNet(null);
    await turn();
    assert.ok(n.heard.length > asked, "it asks the moment it is back, no time gone by");
    waits(n, null, "the hub answers");
    await n.offer.add();
    await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
    assert.equal(n.phone.state.kind, "joined");
    assert.ok(await n.inChain());
    assert.equal(n.kept()?.device, n.device(), "with the sign-in it had");
  });
}

test("a network that comes back without a word: tried again within seconds, however long it was away", async (t) => {
  const n = await compared(t);
  await n.phoneNet("gone");
  await n.pass(6 * MIN);
  await n.phoneNet(() => null);
  const at = await n.pass(MIN, () => (n.phone.state as { trouble?: unknown }).trouble === null);
  assert.ok(at <= 6 * SECOND, `${at} ms`);
});

test("they match, said while the phone is offline: added is not “in”; and back, the phone goes straight in", async (t) => {
  const n = await compared(t);
  await n.phoneNet("gone");
  await n.pass(20 * SECOND);
  await n.offer.add();
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "coming" });
  assert.ok(await n.inChain());
  await n.pass(50 * SECOND);
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "coming" });
  await n.pass(15 * SECOND);
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "late" }, "after a minute, what to do is said");
  await n.pass(3 * MIN);
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "late" });
  waits(n, "offline", "it knows of nothing");
  await n.phoneNet(null);
  await n.pass(3 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
  await n.pass(MIN);
  assert.equal((n.offer.state as { phone?: string }).phone, "late", "it holds the keys; that it does is not known before it signed in with them");
  n.opensApp();
  await n.pass(20 * SECOND);
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "in" });
});

test("an answer given while the phone is there: “in” as soon as it has signed in, and nothing is asked after that", async (t) => {
  const n = await compared(t);
  await n.offer.add();
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "coming" });
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
  n.opensApp();
  await n.pass(3 * SECOND);
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "in" });
  const sent = n.hub.sent.length;
  await n.pass(5 * MIN);
  assert.equal(n.hub.sent.length, sent);
});

test("“not mine” while the phone is offline: out at once at the hub, and the phone says so as it is back", async (t) => {
  const n = await compared(t);
  await n.phoneNet("gone");
  await n.pass(2 * MIN);
  await n.offer.reject();
  assert.deepEqual(n.offer.state, { kind: "rejected", why: "notMine" });
  assert.deepEqual(n.left(), { sessions: 0, pairings: 0 });
  await n.pass(MIN);
  waits(n, "offline", "it cannot know");
  await n.phoneNet(null);
  await n.pass(5 * SECOND, () => n.phone.state.kind === "stopped");
  assert.ok(n.phone.state.kind === "stopped" && n.phone.state.why === "cancelled", JSON.stringify(n.phone.state));
  assert.equal(n.kept(), null);
  assert.equal(await n.inChain(), false);
});

test("frozen for five minutes with a request out: awake, that one is not waited for, and it goes on", async (t) => {
  const n = await compared(t);
  // The last thing it asked before it slept is never answered.
  await n.phoneNet("hangs");
  await n.pass(3 * SECOND);
  await n.phoneNet(() => "gone");
  await n.freeze(5 * MIN);
  await n.pass(2 * SECOND);
  assert.equal(n.phone.state.kind, "check", JSON.stringify(n.phone.state));
  await n.phoneNet(null);
  waits(n, null, "awake, its network there a moment later");
  await n.offer.add();
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
});

test("awake with the network there: asked again that moment, whatever was out before it slept", async (t) => {
  const n = await compared(t);
  await n.phoneNet("hangs");
  await n.pass(3 * SECOND);
  await n.phoneNet(() => null);
  const asked = n.heard.length;
  await n.freeze(5 * MIN);
  assert.ok(n.heard.length > asked, "no time gone by since it woke");
  waits(n, null, "awake");
});

test("a request that is never answered is given up after a while, and said as offline", async (t) => {
  const n = await compared(t);
  await n.phoneNet("hangs");
  await n.pass(20 * SECOND);
  waits(n, "offline", "said");
  await n.phoneNet(() => null);
  await n.pass(20 * SECOND);
  waits(n, null, "asked again by itself");
});

test("signed in at the fifth minute, the phone back at the fourteenth: in, for its keys were there all along", async (t) => {
  const n = await compared(t);
  await n.phoneNet("gone");
  await n.pass(5 * MIN);
  await n.offer.add();
  await n.freeze(9 * MIN, false);
  await n.pass(5 * SECOND);
  waits(n, "offline", "past its time, and not known to be over");
  await n.phoneNet(null);
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
});

test("nobody answered in ten minutes: over on both sides, and nothing of the phone is left — whether the other page was there to take it back or not", async (t) => {
  await t.test("there", async (t) => {
    const n = await compared(t);
    await n.phoneNet("gone");
    await n.pass(CONFIRM_MS + 5 * SECOND, () => n.offer.state.kind === "over");
    assert.deepEqual(n.offer.state, { kind: "over", why: "waited" });
    await n.offer.add();
    assert.deepEqual(n.offer.state, { kind: "over", why: "waited" }, "a late yes adds nobody");
    await n.phoneNet(null);
    await n.pass(5 * SECOND, () => n.phone.state.kind === "stopped");
    assert.ok(n.phone.state.kind === "stopped" && n.phone.state.why === "cancelled");
    assert.deepEqual(n.left(), { sessions: 0, pairings: 0 });
    assert.equal(await n.inChain(), false);
  });
  await t.test("gone too", async (t) => {
    const n = await compared(t);
    await n.phoneNet("gone");
    n.computerNet("gone");
    await n.pass(11 * MIN);
    waits(n, "offline", "past its time, and not known to be over");
    await n.phoneNet(null);
    await n.pass(5 * SECOND, () => n.phone.state.kind === "stopped");
    assert.ok(n.phone.state.kind === "stopped" && n.phone.state.why === "lapsed", JSON.stringify(n.phone.state));
    await turn();
    assert.deepEqual(n.left(), { sessions: 0, pairings: 0 });
    assert.equal(n.kept(), null);
  });
});

test("back to a hub that is unwell: said as that, waited through, and gone on from", async (t) => {
  const n = await compared(t);
  await n.phoneNet("gone");
  await n.pass(90 * SECOND);
  await n.phoneNet(() => "unwell");
  await n.pass(10 * SECOND);
  waits(n, "unavailable", "its own words");
  await n.phoneNet(() => null);
  await n.pass(6 * SECOND);
  waits(n, null, "well again");
  await n.offer.add();
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
});

test("the network goes as the check code comes up: the phone's pairing is opened as it is back, and compared then", async (t) => {
  const n = await both(t);
  await n.phoneNet((r) => (r === "POST /v1/pairings" ? "gone" : null));
  await n.phone.join();
  assert.equal(n.phone.state.kind, "check", "its check code is up before the hub is asked for anything more");
  await n.pass(MIN);
  assert.ok(n.phone.state.kind === "check" && n.phone.state.trouble === "offline", JSON.stringify(n.phone.state));
  await n.pass(10 * SECOND);
  assert.deepEqual(n.offer.state, { kind: "scanned", slow: true, gone: true, offline: false }, "no later than ever, and with a way on for both");
  await n.pass(4 * MIN);
  await n.phoneNet(null);
  const at = await n.pass(20 * SECOND, () => n.offer.state.kind === "confirm");
  assert.equal(n.offer.state.kind, "confirm");
  assert.ok(at <= 15 * SECOND, `${at} ms`);
  assert.equal(n.phone.state.trouble, null);
  await n.pass(9 * MIN);
  assert.equal(n.offer.state.kind, "confirm", "the whole time to compare them, from there on");
  await n.offer.add();
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
});

test("the phone locked before it answered, for five minutes: compared once it is back, with the whole time to do it in", async (t) => {
  const n = await both(t);
  const waiting = () => [...n.hub.pairings.values()].at(-1)?.messages.length === 1;
  await n.phoneNet(() => (waiting() ? "gone" : null));
  await n.phone.join();
  await n.pass(20 * SECOND, waiting);
  await n.pass(5 * MIN);
  assert.ok(n.offer.state.kind === "scanned" && n.offer.state.gone);
  assert.equal(n.phone.state.kind, "check");
  await n.phoneNet(null);
  await n.pass(15 * SECOND, () => n.offer.state.kind === "confirm");
  assert.equal(n.offer.state.kind, "confirm");
  await n.pass(9 * MIN);
  assert.equal(n.offer.state.kind, "confirm");
  await n.offer.add();
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
});

for (const [name, arrives] of [["on its way", false], ["on its way back", true]] as const) {
  test(`the phone's answer lost ${name}: sent once more, one run all the same`, async (t) => {
    const n = await both(t);
    let lost = 0;
    const gate = async (request: string) => {
      if (!/^POST .*\/messages$/.test(request)) return;
      const pairing = [...n.hub.pairings.values()].at(-1)!;
      // The second message is the phone's.
      if (pairing.messages.length !== 1 || lost > 0) return;
      lost++;
      throw new TypeError("Failed to fetch");
    };
    if (arrives) {
      const fetch = n.hub.fetch;
      n.hub.fetch = async (input, init) => {
        const answered = init?.method === "POST" && String(input).endsWith("/messages") && [...n.hub.pairings.values()].at(-1)!.messages.length === 1;
        const res = await fetch(input, init);
        if (!answered || lost > 0) return res;
        lost++;
        throw new TypeError("Failed to fetch");
      };
    } else n.hub.gate = gate;
    await n.phone.join();
    await n.pass(20 * SECOND, () => n.offer.state.kind === "confirm");
    await n.pass(5 * SECOND);
    assert.equal(lost, 1);
    assert.equal(n.offer.state.kind, "confirm");
    const messages = [...n.hub.pairings.values()].at(-1)!.messages;
    assert.deepEqual(messages.map((m) => m.from), ["initiator", "responder"], "the hub has it once");
    await n.offer.add();
    await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
    assert.equal(n.phone.state.kind, "joined");
  });
}

test("the keys taken, and the network gone before the hub's word on it: in all the same", async (t) => {
  const n = await compared(t);
  const fetch = n.hub.fetch;
  let lost = 0;
  n.hub.fetch = async (input, init) => {
    const res = await fetch(input, init);
    if (init?.method !== "DELETE" || !String(input).includes("/v1/mailbox/")) return res;
    lost++;
    throw new TypeError("Failed to fetch");
  };
  await n.offer.add();
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(lost, 1);
  assert.equal(n.phone.state.kind, "joined");
});

test("a phone that gave up while it was offline tells the hub as soon as it can: no sign-in, no pairing, and the other device says so", async (t) => {
  const n = await compared(t);
  await n.phoneNet("gone");
  await n.pass(10 * SECOND);
  // The page says stop by itself: here, as the account it verified turns out to be another.
  await (n.phone as unknown as { end(why: string): Promise<void> }).end("mismatch");
  assert.ok(n.phone.state.kind === "stopped" && n.phone.state.why === "mismatch");
  assert.equal(n.kept(), null, "here it is undone at once");
  await n.pass(2 * MIN);
  assert.deepEqual(n.left(), { sessions: 1, pairings: 1 }, "the hub was not reached");
  assert.equal((n.offer.state as { left?: boolean }).left, false);
  await n.phoneNet(null);
  await turn();
  assert.deepEqual(n.left(), { sessions: 0, pairings: 0 }, "and is told as it is");
  const told = n.heard.filter((r) => r.startsWith("DELETE /v1/pairings/") || r === "POST /v1/logout").slice(-3).map((r) => r.replace(/p-\d+/, "p"));
  assert.deepEqual(told, ["DELETE /v1/pairings/p", "POST /v1/logout", "POST /v1/logout"], "in the order that lets both through");
  await n.pass(10 * SECOND);
  const said = n.offer.state;
  assert.ok(said.kind === "confirm" && said.left, JSON.stringify(said));
  assert.equal(n.hub.joins.last!.state, "registered", "the person's to end");
  // A new code instead: what the old one gave goes with it.
  await n.offer.start();
  assert.equal(n.offer.state.kind, "waiting");
  assert.equal(await n.inChain(), false);
});

test("“they match” for a phone that has just left: said first, and signed in only if it is said again", async (t) => {
  const n = await compared(t);
  n.phone.stop();
  await turn();
  assert.equal(n.left().pairings, 0);
  assert.equal((n.offer.state as { left?: boolean }).left, false, "not looked yet");
  await n.offer.add();
  assert.ok(n.offer.state.kind === "confirm" && n.offer.state.left, JSON.stringify(n.offer.state));
  assert.equal(await n.inChain(), false);
  await n.offer.add();
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "coming" });
  await n.pass(70 * SECOND);
  assert.equal((n.offer.state as { phone?: string }).phone, "late");
});

test("a phone whose page was closed offline: never “in”, whatever was said, and not asked after for good", async (t) => {
  await t.test("they match", async (t) => {
    const n = await compared(t);
    await n.phoneNet("gone");
    n.phone.stop();
    await n.offer.add();
    await n.pass(12 * MIN);
    assert.deepEqual(n.saidByOffer.filter((s) => s.kind === "added").map((s) => (s as { phone?: string }).phone), ["coming", "late"]);
    const sent = n.hub.sent.length;
    await n.pass(20 * MIN);
    assert.equal(n.hub.sent.length, sent, "its wait is over: nothing more is asked");
  });
  await t.test("no answer", async (t) => {
    const n = await compared(t);
    await n.phoneNet("gone");
    n.phone.stop();
    await n.pass(10 * MIN);
    assert.deepEqual(n.offer.state, { kind: "over", why: "waited" });
    assert.deepEqual(n.left(), { sessions: 0, pairings: 0 });
    assert.equal(await n.inChain(), false);
  });
});

test("the hub restarted while the codes are compared: the person is asked to look, and the phone is not turned away", async (t) => {
  const n = await compared(t);
  n.hub.pairings.clear();
  await n.pass(10 * SECOND);
  assert.ok(n.offer.state.kind === "confirm" && n.offer.state.left);
  waits(n, null, "it waits for its keys, whatever became of the pairing");
  await n.offer.add();
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
});

test("the computer's own network: a look that fails says nothing of the phone, which stays", async (t) => {
  const n = await compared(t);
  n.computerNet((r) => (r === "GET /v1/pairings" ? "gone" : null));
  await n.pass(MIN);
  assert.deepEqual(n.offer.state, { kind: "confirm", fingerprint: n.code, left: false, limit: null, error: null });
  await n.offer.add();
  assert.equal(n.offer.state.kind, "added", "it is signed in as it would be without the look");
  assert.equal(n.hub.sent.filter((s) => s.startsWith("DELETE ") && !s.includes("/mailbox/")).length, 0, "nobody is turned away");
});

test("a pairing that may have lapsed by itself says nothing of a phone that waits for its keys", async (t) => {
  const n = await compared(t);
  // Opened a while before it was answered: gone at the hub before the phone's own wait is over.
  for (const p of n.hub.pairings.values()) p.created_ms -= 2 * MIN;
  (n.offer as unknown as { shown: { notBeforeMs: number } }).shown.notBeforeMs -= 2 * MIN;
  await n.pass(8 * MIN + 30 * SECOND);
  assert.equal(n.left().pairings, 0);
  assert.ok(n.offer.state.kind === "confirm" && !n.offer.state.left, JSON.stringify(n.offer.state));
  waits(n, null, "it waits");
  await n.offer.add();
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
});

test("added, though the answer to it was lost: found out as the phone goes on, and said", async (t) => {
  const n = await compared(t);
  // The keys got there; the word on it did not come back.
  const fetch = n.hub.fetch;
  let lost = false;
  n.hub.fetch = async (input, init) => {
    const res = await fetch(input, init);
    if (lost || init?.method !== "POST" || !String(input).endsWith("/v1/mailbox")) return res;
    lost = true;
    throw new TypeError("Failed to fetch");
  };
  await n.offer.add();
  assert.ok(n.offer.state.kind === "confirm" && n.offer.state.error !== null, `${JSON.stringify(n.offer.state)} ${lost}`);
  await n.pass(5 * SECOND, () => n.phone.state.kind === "joined");
  assert.equal(n.phone.state.kind, "joined");
  n.opensApp();
  await n.pass(10 * SECOND, () => n.offer.state.kind === "added");
  await n.pass(3 * SECOND);
  assert.deepEqual(n.offer.state, { kind: "added", device: n.device(), phone: "in" });
});

test("another code after a phone that never came: that one is asked after no more", async (t) => {
  const n = await compared(t);
  await n.phoneNet("gone");
  n.phone.stop();
  await n.offer.add();
  await n.pass(70 * SECOND);
  assert.equal((n.offer.state as { phone?: string }).phone, "late");
  await n.offer.start();
  const asked = n.hub.sent.filter((s) => s.includes("/v1/me ")).length;
  n.opensApp();
  await n.pass(MIN);
  assert.equal(n.offer.state.kind, "waiting", "and what becomes of it is not said over the new code");
  assert.equal(n.hub.sent.filter((s) => s.includes("/v1/me ")).length, asked);
});

test("added from another device, and gone from here with its keys: said as that one's doing, not as this one's", async (t) => {
  const n = await compared(t);
  const { sign, dh } = n.hub.devices.get(n.device())!;
  const bytes = (h: string) => Uint8Array.from(Buffer.from(h, "hex"));
  await n.computer.append({ type: "addDevice3", device: { id: n.device(), signKey: bytes(sign), dhKey: bytes(dh), flags: { host: false, admin: true } } });
  n.phone.stop();
  await n.pass(10 * SECOND);
  assert.deepEqual(n.offer.state, { kind: "inChain", device: n.device() });
});

test("a computer that is looked at again asks at once whether the phone is in, however long it was left", async (t) => {
  let back = () => {};
  const n = await compared(t, { page: { hidden: () => false, onBack: (fn) => ((back = fn), () => {}) } });
  await n.phoneNet("gone");
  n.phone.stop();
  await n.offer.add();
  await n.pass(30 * MIN);
  assert.equal((n.offer.state as { phone?: string }).phone, "late");
  n.opensApp();
  back();
  await turn();
  assert.equal((n.offer.state as { phone?: string }).phone, "in");
});

test("the phone's pairing asked for over a connection that never answers: said, asked for again, and compared", async (t) => {
  for (const [how, ms] of [["after a while", 17 * SECOND], ["as its page is back", 5 * SECOND]] as const) {
    await t.test(how, async (t) => {
      const n = await both(t);
      await n.phoneNet((r) => (r === "POST /v1/pairings" ? "hangs" : null));
      await n.phone.join();
      await n.pass(ms);
      const trouble = () => (n.phone.state.kind === "check" ? n.phone.state.trouble : n.phone.state);
      if (how === "after a while") {
        assert.equal(trouble(), "offline");
        await n.phoneNet(() => null);
        // (The second one went out before that, and has its time too.)
        await n.pass(25 * SECOND, () => n.offer.state.kind === "confirm");
      } else {
        assert.equal(trouble(), null);
        await n.phoneNet(null);
        await n.pass(8 * SECOND, () => n.offer.state.kind === "confirm");
      }
      assert.equal(n.offer.state.kind, "confirm");
      assert.equal(trouble(), null);
    });
  }
});

test("the phone's pairing opened, and the phone asleep before it heard so: that one is used, for the other device is at it already", async (t) => {
  const n = await both(t);
  const fetch = n.hub.fetch;
  let answer = () => {};
  n.hub.fetch = async (input, init) => {
    const res = await fetch(input, init);
    if (init?.method === "POST" && String(input).endsWith("/v1/pairings")) await new Promise<void>((r) => (answer = r));
    return res;
  };
  await n.phone.join();
  await n.pass(10 * SECOND, () => [...n.hub.pairings.values()].at(-1)?.messages.length === 1);
  await n.pass(4 * SECOND);
  await n.phoneNet(null);
  await n.pass(SECOND);
  answer();
  await n.pass(10 * SECOND, () => n.offer.state.kind === "confirm");
  assert.equal(n.offer.state.kind, "confirm");
  assert.equal(n.heard.filter((r) => r === "POST /v1/pairings").length, 1);
});

test("a phone that stopped, its word to the hub never answered: told again, and its sign-in ends all the same", async (t) => {
  const n = await compared(t);
  let once = true;
  await n.phoneNet((r) => (r.startsWith("DELETE /v1/pairings/") && once ? ((once = false), "hangs") : null));
  void (n.phone as unknown as { end(why: string): Promise<void> }).end("mismatch");
  await n.pass(20 * SECOND);
  assert.equal(once, false);
  assert.deepEqual(n.left(), { sessions: 0, pairings: 0 });
});

test("the computer's own network gone as the phone answers: of the phone it says nothing, and back, it asks at once", async (t) => {
  for (const how of ["its page is back", "without a word"]) {
    await t.test(how, async (t) => {
      let back = () => {};
      const n = await both(t, { page: { hidden: () => false, onBack: (fn) => ((back = fn), () => {}) } });
      await n.phone.join();
      await n.pass(20 * SECOND, () => n.offer.state.kind === "scanned" && n.heard.includes("POST /v1/pairings"));
      n.computerNet("gone");
      await n.pass(5 * MIN);
      assert.deepEqual(n.offer.state, { kind: "scanned", slow: true, gone: false, offline: true }, "the phone answered, or did not: not known here");
      const from = n.saidByOffer.length;
      n.computerNet(null);
      if (how === "its page is back") back();
      const at = await n.pass(MIN, () => n.offer.state.kind === "confirm");
      assert.equal(n.offer.state.kind, "confirm");
      // Without a word of the network, it is found out at the next ask.
      assert.ok(at <= (how === "its page is back" ? 4 : 20) * SECOND, `${at} ms`);
      assert.ok(!n.saidByOffer.slice(from).some((s) => s.kind === "scanned" && s.gone), "nor in between");
    });
  }
});

test("a phone that does not answer, and the computer offline for some of it: said once it had its minute, the rest not counted", async (t) => {
  const n = await both(t);
  await n.phoneNet((r) => (r === "POST /v1/pairings" ? "gone" : null));
  await n.phone.join();
  await n.pass(10 * SECOND, () => n.offer.state.kind === "scanned");
  const gone = () => n.offer.state.kind === "scanned" && n.offer.state.gone;
  await n.pass(30 * SECOND, gone);
  assert.equal(gone(), false);
  n.computerNet("gone");
  await n.pass(3 * MIN, gone);
  assert.equal(gone(), false);
  n.computerNet(null);
  const at = await n.pass(2 * MIN, gone);
  assert.ok(at >= 20 * SECOND && at <= 50 * SECOND, `${at} ms`);
  // Known, it stays so: and it is asked after less often, a break of the network or not.
  n.computerNet("gone");
  await n.pass(MIN);
  n.computerNet(null);
  await n.pass(20 * SECOND);
  assert.deepEqual(n.offer.state, { kind: "scanned", slow: true, gone: true, offline: false });
});

test("added, and then the computer's own network gone: not “has not come in yet” until the hub says so", async (t) => {
  const n = await compared(t);
  await n.phoneNet("gone");
  await n.offer.add();
  n.computerNet("gone");
  const phone = () => (n.offer.state as { phone?: string }).phone;
  await n.pass(5 * MIN);
  assert.equal(phone(), "coming");
  n.computerNet(null);
  await n.pass(20 * SECOND);
  assert.equal(phone(), "late");
});
