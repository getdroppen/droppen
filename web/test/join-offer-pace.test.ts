// A page that shows a join code and is forgotten (`lib/hub/join-offer.ts`):
// how often it asks the hub, and when it stops, by the clock of a whole
// night — each step ends by itself, with the hub there or not — and what a
// click that comes too late does: nothing is signed for a phone that waits
// no more.
import assert from "node:assert/strict";
import { afterEach, test, type TestContext } from "node:test";
import { type JoinCode, MemoryKeyStore } from "../src/lib/e2e/index.js";
import type { CloudAccount } from "../src/lib/hub/account.js";
import { CONFIRM_MS, JoinOffer, type JoinOfferDeps, POLL_MS, REJECT_BACKOFF_MS, SCANNED_MS } from "../src/lib/hub/join-offer.js";
import type { JoinPhone } from "../src/lib/hub/join-phone.js";
import { DELIVERY_TIMEOUT_MS } from "../src/lib/hub/pairing.js";
import { JOIN_CODE_TTL_MS } from "../fixtures/join-codes.js";
import { JoinHub, scan } from "./fake-join-codes.js";

const MIN = 60_000;
const NIGHT = 10 * 60 * MIN;
/** The most requests a page left open for a night makes, as `join-offer.ts` says: whatever becomes of the code, and where nobody scans it. */
const MOST = { ever: 1_100, unused: 155 };

const running: { close?(): void; stop?(): void }[] = [];
afterEach(() => {
  for (const r of running.splice(0)) (r.close ?? r.stop)?.call(r);
});

/** The clock on the wall, whatever the tests' own says. */
const real = { setTimeout: globalThis.setTimeout, now: performance.now.bind(performance) };

/** What is under way done, as far as it needs no timer and no cryptography. */
const flush = async (turns = 3) => {
  for (let i = 0; i < turns; i++) await new Promise((r) => setImmediate(r));
};

/** `holds`, with no time going by on the tests' clock: what waits on the cryptography, which runs on threads of its own, takes as long as the machine is busy. */
async function comes(holds: () => boolean, what: string): Promise<void> {
  for (const end = real.now() + 5_000; !holds(); ) {
    if (real.now() > end) assert.fail(`waited for ${what}`);
    await new Promise((r) => real.setTimeout(r, 2));
  }
}

/** A page and its hub on a clock the test winds. */
async function night(t: TestContext) {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_800_000_000_000 });
  const hub = new JoinHub();
  const computer = await hub.computer();
  let hidden = false;
  let back = () => {};
  const page: JoinOfferDeps["page"] = { hidden: () => hidden, onBack: (fn) => ((back = fn), () => {}) };
  const offer = new JoinOffer({ account: computer, link: hub.link, page });
  running.push(offer);
  const from = hub.sent.length;
  /** The computer's requests, so far (`what`: the ones that start so), under every session it had. */
  const asked = (what = "") => hub.sent.slice(from).filter((s) => s.startsWith(what) && s.includes(`Bearer ds-${computer.deviceId}`)).length;
  /** `ms` go by, a second at a time — or until `done`. `both`: the phone has work to do too, whose cryptography gets the time it takes. */
  const pass = async (ms: number, done = () => false, both = false) => {
    for (let at = 0; at < ms; at += 1_000) {
      if (done()) return at;
      t.mock.timers.tick(1_000);
      await (both ? new Promise((r) => real.setTimeout(r, 15)) : flush());
    }
    return ms;
  };
  /** No request to the hub gets through from now on, of those `what` says (`null`: all do again). */
  const gone = (what: ((request: string) => boolean) | null = () => true) => {
    hub.gate =
      what &&
      (async (request) => {
        if (what(request)) throw new TypeError("Failed to fetch");
      });
  };
  const phoneOf = (code: JoinCode): JoinPhone => {
    const phone = hub.phone(code, new MemoryKeyStore(), { pollMs: 1_000 });
    running.push(phone);
    return phone;
  };
  await offer.start();
  assert.equal(offer.state.kind, "waiting");
  return { hub, computer, offer, asked, pass, gone, phoneOf, look: (away: boolean) => ((hidden = away), away || back()), online: () => back() };
}

/** Up to the person's look at the two check codes. */
async function scanned(n: Awaited<ReturnType<typeof night>>): Promise<JoinPhone> {
  const phone = n.phoneOf(scan(n.offer));
  await phone.look();
  await phone.join();
  await n.pass(MIN, () => n.offer.state.kind === "confirm", true);
  assert.equal(n.offer.state.kind, "confirm");
  return phone;
}

test("a code nobody scans: asked about for its five minutes, and no more all night", async (t) => {
  const n = await night(t);
  await n.pass(JOIN_CODE_TTL_MS + 5_000);
  assert.deepEqual(n.offer.state, { kind: "over", why: "expired" });
  const asked = n.asked();
  assert.ok(asked > 100 && asked <= MOST.unused, `${asked}`);
  await n.pass(NIGHT);
  assert.equal(n.asked(), asked);
});

test("a code out as the hub goes away: it runs out by this page's clock, asked for less and less often until then", async (t) => {
  const n = await night(t);
  n.gone();
  const at = await n.pass(NIGHT, () => n.offer.state.kind === "over");
  assert.deepEqual(n.offer.state, { kind: "over", why: "expired" });
  assert.ok(at <= JOIN_CODE_TTL_MS + 1_000, `${at} ms`);
  const asked = n.asked();
  assert.ok(asked <= 25, `${asked}`);
  await n.pass(NIGHT);
  assert.equal(n.asked(), asked);
});

test("a page nobody looks at asks an eighth as often, and at once as somebody does", async (t) => {
  const n = await night(t);
  n.look(true);
  await n.pass(4 * MIN);
  const hiddenFor = n.asked("GET");
  assert.ok(hiddenFor >= 10 && hiddenFor <= (4 * MIN) / (8 * POLL_MS) + 2, `${hiddenFor}`);
  n.look(false);
  await flush();
  assert.equal(n.asked("GET"), hiddenFor + 1);
});

test("the codes left uncompared: over before the phone stops waiting, the code taken back, and a late click signs nobody in", async (t) => {
  assert.ok(CONFIRM_MS < DELIVERY_TIMEOUT_MS);
  const n = await night(t);
  const phone = await scanned(n);
  const { offer } = n;
  const compare = n.asked();
  const at = await n.pass(CONFIRM_MS + MIN, () => offer.state.kind !== "confirm");
  assert.deepEqual(offer.state, { kind: "over", why: "waited" });
  assert.ok(at >= CONFIRM_MS - MIN && at <= CONFIRM_MS, `${at} ms`);
  assert.equal(n.hub.joins.last!.state, "rejected", "taken back at the hub");
  // Where the code stands, and now and then whether the phone still waits.
  assert.ok(n.asked() - compare <= (CONFIRM_MS / POLL_MS) * 1.25 + 10, `${n.asked() - compare}`);
  await offer.add();
  assert.deepEqual(offer.state, { kind: "over", why: "waited" });
  await n.pass(MIN, () => phone.state.kind === "stopped", true);
  assert.ok(phone.state.kind === "stopped" && phone.state.why === "cancelled", JSON.stringify(phone.state));
  await n.computer.sync();
  assert.equal(n.computer.chain!.devices.size, 1);
  const asked = n.asked();
  await n.pass(NIGHT);
  assert.equal(n.asked(), asked);
});

test("a computer that slept past the phone's wait: the click that wakes it signs nobody in, its timers late or not", async (t) => {
  const n = await night(t);
  await scanned(n);
  // Time went by; no timer ran.
  t.mock.timers.setTime(Date.now() + CONFIRM_MS + 1);
  await n.offer.add();
  assert.deepEqual(n.offer.state, { kind: "over", why: "waited" });
  await flush();
  await n.computer.sync();
  assert.equal(n.computer.chain!.devices.size, 1);
  assert.equal(n.asked("DELETE"), 1);
});

test("time running out while the account's plan is read, or while adding it failed: not signed in either", async (t) => {
  const n = await night(t);
  await scanned(n);
  const { offer } = n;
  const late = () => t.mock.timers.setTime(Date.now() + CONFIRM_MS);
  (offer as unknown as { deps: JoinOfferDeps }).deps.me = { plan: null, soon: () => {}, refresh: async () => late() } as unknown as JoinOfferDeps["me"];
  await offer.add();
  assert.deepEqual(offer.state, { kind: "over", why: "waited" });
  await n.computer.sync();
  assert.equal(n.computer.chain!.devices.size, 1);
});

test("added from another device while this page was left: in the account, not “nothing was added”", async (t) => {
  const n = await night(t);
  await scanned(n);
  const device = n.hub.registrations.at(-1)!;
  const { sign, dh } = n.hub.devices.get(device)!;
  const bytes = (h: string) => Uint8Array.from(Buffer.from(h, "hex"));
  await n.computer.append({ type: "addDevice3", device: { id: device, signKey: bytes(sign), dhKey: bytes(dh), flags: { host: false, admin: true } } });
  await n.pass(CONFIRM_MS, () => n.offer.state.kind !== "confirm");
  await comes(() => n.offer.state.kind === "inChain", "the hub's word on it");
  assert.deepEqual(n.offer.state, { kind: "inChain", device });
});

test("a phone that scanned the code and came no further, the hub gone: given up after a while", async (t) => {
  const n = await night(t);
  // It used the code, and never registers.
  n.gone((request) => request === "POST /v1/devices");
  const phone = n.phoneOf(scan(n.offer));
  await phone.look();
  await phone.join();
  await n.pass(5_000, () => n.offer.state.kind === "scanned");
  assert.equal(n.offer.state.kind, "scanned");
  n.gone();
  const before = n.asked();
  const at = await n.pass(NIGHT, () => n.offer.state.kind === "over");
  assert.deepEqual(n.offer.state, { kind: "over", why: "lost" });
  assert.ok(at <= SCANNED_MS + 1_000, `${at} ms`);
  assert.ok(n.asked() - before <= 70, `${n.asked() - before}`);
});

test("a phone that registered and says nothing, for as long as it may: asked after less often once it was said, and no more than ever in all", async (t) => {
  const n = await night(t);
  await n.pass(JOIN_CODE_TTL_MS - 5_000);
  n.gone((request) => request === "POST /v1/pairings");
  const phone = n.phoneOf(scan(n.offer));
  await phone.look();
  await phone.join();
  await n.pass(5_000, () => n.offer.state.kind === "scanned");
  const before = n.asked();
  await n.pass(70_000);
  assert.ok(n.offer.state.kind === "scanned" && n.offer.state.gone, "said as soon as ever");
  await n.pass(SCANNED_MS - 90_000);
  assert.equal(n.offer.state.kind, "scanned");
  assert.ok(n.asked() - before <= 400, `${n.asked() - before}`);
  n.gone(null);
  await n.pass(20_000, () => n.offer.state.kind === "confirm", true);
  // Then the longest wait for an answer, and a night of "not mine" that does not get through.
  const most = n.asked() + (CONFIRM_MS / POLL_MS) * 1.25 + NIGHT / REJECT_BACKOFF_MS;
  t.diagnostic(`asked ${n.asked()}; at most ${most}`);
  assert.ok(most <= MOST.ever, `${most}`);
});

test("“not mine”, the hub gone all night: asked for less and less often; back, it is tried once more at once, and then it is the person's", async (t) => {
  const n = await night(t);
  await scanned(n);
  const { offer } = n;
  n.gone();
  await offer.reject();
  assert.deepEqual(offer.state, { kind: "rejecting", offline: true });
  const before = n.asked();
  await n.pass(NIGHT);
  assert.deepEqual(offer.state, { kind: "rejecting", offline: true });
  const asked = n.asked() - before;
  assert.ok(asked > 50 && asked <= NIGHT / REJECT_BACKOFF_MS + 10, `${asked}`);
  assert.equal(n.asked("DELETE"), 1, "the question, not the answer again");
  // Back, and gone again for the answer.
  n.gone((request) => request === "DELETE /v1/join-codes/jc-1");
  n.online();
  await comes(() => offer.state.kind === "rejectFailed", "the second try to fail");
  assert.equal(n.asked("DELETE"), 2);
  const failed = n.asked();
  await n.pass(NIGHT);
  n.online();
  await flush();
  assert.equal(n.asked(), failed, "nothing is asked for it by itself any more");
  n.gone(null);
  await offer.reject();
  assert.equal(offer.state.kind, "rejected");
});

test("back while a question is still out: asked again as soon as that one has failed, not after the wait it adds", async (t) => {
  const n = await night(t);
  await scanned(n);
  const { offer } = n;
  n.gone();
  await offer.reject();
  await n.pass(60 * MIN);
  assert.deepEqual(offer.state, { kind: "rejecting", offline: true });
  // The next one hangs, as on a network that is just going.
  let fail = () => {};
  n.hub.gate = (request) => (request.startsWith("GET /v1/join-codes/") ? new Promise((_, reject) => (fail = () => reject(new TypeError("Failed to fetch")))) : Promise.resolve());
  const before = n.asked("GET");
  await n.pass(REJECT_BACKOFF_MS + 1_000, () => n.asked("GET") > before);
  assert.equal(n.asked("GET"), before + 1);
  n.online();
  await flush();
  n.gone(null);
  fail();
  await comes(() => offer.state.kind === "rejected", "“not mine” to be done, with no time going by");
});

test("the longest a code can take, with nobody there: every step to its end — no more requests than is said", async (t) => {
  const n = await night(t);
  await n.pass(JOIN_CODE_TTL_MS - 5_000);
  // Used in its last seconds; registered in the last ones its sign-in is good for.
  let go = () => {};
  const held = new Promise<void>((r) => (go = r));
  n.hub.gate = async (request) => (request === "POST /v1/devices" ? held : undefined);
  const phone = n.phoneOf(scan(n.offer));
  await phone.look();
  const joining = phone.join();
  await comes(() => n.hub.joins.last!.state !== "waiting", "the code to be used, in the time it has left");
  await n.pass(SCANNED_MS - 20_000);
  assert.equal(n.offer.state.kind, "scanned");
  go();
  await joining;
  await n.pass(20_000, () => n.offer.state.kind === "confirm", true);
  assert.equal(n.offer.state.kind, "confirm");
  await n.pass(NIGHT);
  assert.deepEqual(n.offer.state, { kind: "over", why: "waited" });
  // And what a "not mine" at its very end, with the hub gone for the night, would add.
  const most = n.asked() + NIGHT / REJECT_BACKOFF_MS;
  t.diagnostic(`asked ${n.asked()}; at most ${most}`);
  assert.ok(n.asked() > 800 && most <= MOST.ever, `${most}`);
});
