// Relays on the page (`lib/hub/relays.ts`, `lib/hub/relay-link.ts`,
// `features/cloud/relays.tsx`; relay-and-plans §2.6, §2.14).
//
// What these pin: the automatic choice scores this device's round trip plus
// the machine's, adds half for a loaded relay, keeps the current relay unless
// another is 20% and 15 ms better, and keeps to the account's set when it is
// full (an emergency only when none of the set works) — but not to members
// the Hub filled in itself, which no device used; a manual choice holds
// until the relay leaves the list or fails three times, then the page goes
// back to automatic and says why; the median of a ping drops the first
// sample; a relay connection signs in with a relayDevice signature over the
// relay's own origin, routes frames by ch, measures its round trip with
// ping/pong, tells channels it is going away, and closes them when it drops;
// and the picker greys a third relay on a full free account.
import * as React from "react";
import assert from "node:assert/strict";
import { until } from "./stream-fixtures.js";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider } from "react-i18next";
import {
  AUTO_FAILBACK_COOLDOWN_MS,
  chooseAuto,
  medianAfterFirst,
  PING_TIMEOUT_MS,
  RelayPool,
  RTT_CACHE_KEY,
  RTT_CACHE_TTL_MS,
  type RelayDirectory,
} from "../src/lib/hub/relays.js";
import { evaluateAutoFailback, isFailbackBetter } from "../src/lib/hub/relay-failback.js";
import { RelayLink } from "../src/lib/hub/relay-link.js";
import { RelaySection } from "../src/features/cloud/relays.js";
import { decodeFrame, encodeFrame, fromHex, generateDeviceKeys, hex, verifyHubLogin } from "../src/lib/e2e/index.js";
import { makeI18n } from "./render.js";

const NOW = 1_760_000_000_000;
const DAY = 24 * 60 * 60 * 1000;

/** Wait for `cond`; `ms` only keeps a broken test from hanging (it is no claim about how fast). */
function dir(over: Partial<RelayDirectory> = {}): RelayDirectory {
  return {
    relays: [
      { id: "sin-1", city: "singapore", region: "sin", origin: "wss://sin-1.example", state: "up", load: 0.1 },
      { id: "nrt-1", city: "tokyo", region: "nrt", origin: "wss://nrt-1.example", state: "up", load: 0.1 },
      { id: "fra-1", city: "frankfurt", region: "fra", origin: "wss://fra-1.example", state: "up", load: 0.1 },
    ],
    limit: 2,
    accountSet: [],
    emergency: [],
    agents: {},
    throttled: false,
    ...over,
  };
}

const rtts = (m: Record<string, number>) => (id: string) => m[id] ?? null;

test("automatic: the lowest device-plus-machine round trip, half again for a loaded relay", () => {
  const d = dir({ agents: { "m-1": { "sin-1": 70, "nrt-1": 9, "fra-1": 240 } } });
  const pick = (deviceRtt: (id: string) => number | null, directory = d) =>
    chooseAuto({ directory, machine: "m-1", deviceRtt, usable: () => true, current: null, now: NOW })?.relay.id;
  assert.equal(pick(rtts({ "sin-1": 80, "nrt-1": 20, "fra-1": 250 })), "nrt-1");
  // Tokyo loaded: 29 × 1.5 = 43.5 still beats Singapore's 150.
  const loaded = dir({ ...d, relays: d.relays.map((r) => (r.id === "nrt-1" ? { ...r, load: 0.9 } : r)) });
  assert.equal(pick(rtts({ "sin-1": 80, "nrt-1": 20, "fra-1": 250 }), loaded), "nrt-1");
  // Without the machine's report, only this device's.
  assert.equal(
    chooseAuto({ directory: dir(), machine: "m-9", deviceRtt: rtts({ "sin-1": 30, "nrt-1": 50, "fra-1": 200 }), usable: () => true, current: null, now: NOW })?.relay.id,
    "sin-1",
  );
  // Down and unusable ones are never chosen; nothing usable: none.
  const down = dir({ relays: dir().relays.map((r) => (r.id === "nrt-1" ? { ...r, state: "down" } : r)) });
  assert.equal(pick(rtts({ "sin-1": 80, "nrt-1": 20, "fra-1": 250 }), down), "sin-1");
  assert.equal(chooseAuto({ directory: d, machine: null, deviceRtt: () => 1, usable: () => false, current: null, now: NOW }), null);
});

test("automatic: the current relay stays unless another is 20% and 15 ms better", () => {
  const d = dir();
  const choose = (m: Record<string, number>, current: string) =>
    chooseAuto({ directory: d, machine: null, deviceRtt: rtts(m), usable: () => true, current, now: NOW })?.relay.id;
  assert.equal(choose({ "sin-1": 50, "nrt-1": 41 }, "sin-1"), "sin-1", "18% better: stays");
  assert.equal(choose({ "sin-1": 50, "nrt-1": 39 }, "sin-1"), "sin-1", "22% but 11 ms: stays");
  assert.equal(choose({ "sin-1": 100, "nrt-1": 70 }, "sin-1"), "nrt-1", "30% and 30 ms: moves");
});

test("automatic: a relay the machine is on wins unless another is clearly better", () => {
  const d = dir();
  const pick = (m: Record<string, number>, on: string[]) =>
    chooseAuto({ directory: d, machine: null, deviceRtt: rtts(m), usable: () => true, current: null, now: NOW, on: new Set(on) })?.relay.id;
  assert.equal(pick({ "sin-1": 50, "nrt-1": 45, "fra-1": 200 }, ["sin-1"]), "sin-1", "10% nearer: it stays where the machine is");
  assert.equal(pick({ "sin-1": 100, "nrt-1": 60, "fra-1": 200 }, ["sin-1"]), "nrt-1", "40% and 40 ms nearer: worth the machine moving");
  assert.equal(pick({ "nrt-1": 20 }, ["sin-1"]), "sin-1", "not measured yet: where the machine is");
  assert.equal(pick({ "sin-1": 50, "nrt-1": 45, "fra-1": 200 }, []), "nrt-1", "on none: the best");
  // The current relay's hysteresis gives way to where the machine moved (its set moved: a drain, a failure).
  assert.equal(
    chooseAuto({ directory: d, machine: null, deviceRtt: rtts({ "sin-1": 50, "nrt-1": 52 }), usable: () => true, current: "sin-1", now: NOW, on: new Set(["nrt-1"]) })?.relay.id,
    "nrt-1",
  );
});

test("a full set keeps to its members, unless one is idle a week or none of them works", () => {
  const set = [
    { id: "sin-1", lastUsedMs: NOW - DAY },
    { id: "nrt-1", lastUsedMs: NOW - DAY },
  ];
  const near = rtts({ "sin-1": 80, "nrt-1": 60, "fra-1": 5 });
  const choose = (d: RelayDirectory) => chooseAuto({ directory: d, machine: null, deviceRtt: near, usable: () => true, current: null, now: NOW });
  assert.equal(choose(dir({ accountSet: set }))?.relay.id, "nrt-1", "Frankfurt is nearer but the set is full");
  const idle = [set[0]!, { id: "nrt-1", lastUsedMs: NOW - 8 * DAY }];
  assert.equal(choose(dir({ accountSet: idle }))?.relay.id, "fra-1", "a member idle for a week may be replaced");
  const down = dir({ accountSet: set, relays: dir().relays.map((r) => (r.id === "fra-1" ? r : { ...r, state: "down" })) });
  const urgent = choose(down);
  assert.equal(urgent?.relay.id, "fra-1");
  assert.equal(urgent?.emergency, true);
});

test("a set the Hub filled itself (never used: last used 0) keeps no relay from a page, automatic, manual or in the picker", async () => {
  // relay-and-plans §2.7: the Hub keeps two relays in the set for the agents; no device has used either.
  const filled = [
    { id: "sin-1", lastUsedMs: 0 },
    { id: "nrt-1", lastUsedMs: 0 },
  ];
  const near = rtts({ "sin-1": 80, "nrt-1": 60, "fra-1": 5 });
  const auto = chooseAuto({ directory: dir({ accountSet: filled }), machine: null, deviceRtt: near, usable: () => true, current: null, now: NOW });
  assert.equal(auto?.relay.id, "fra-1", "the nearest, though the set is full");
  assert.equal(auto?.emergency, false, "its ticket makes it a member, not an emergency");
  const { pool, store } = fakePool(dir({ accountSet: filled }));
  await pool.refresh();
  store.set("rh.relays.manual", "fra-1");
  const manual = pool.choose(null);
  assert.equal(manual?.relay.id, "fra-1");
  assert.equal(manual?.mode, "manual");
  const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } }, keySeparator: false, nsSeparator: false });
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <RelaySection pool={pool} machine="m-1" />
    </I18nextProvider>,
  );
  assert.doesNotMatch(html, /data-disabled/, "no relay is greyed");
  assert.ok(!html.includes("full, not selectable"));
});

test("a ping's median drops the first sample", () => {
  assert.equal(medianAfterFirst([900, 12, 10, 11]), 11);
  assert.equal(medianAfterFirst([900]), null);
});

function fakePool(directory: RelayDirectory) {
  const store = new Map<string, string>();
  const storage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v), removeItem: (k: string) => void store.delete(k) };
  const api = { relays: async () => directory, relayTickets: async () => ({ tickets: [], errors: [] }) };
  const pool = new RelayPool({
    api: api as never,
    account: { account: "a-1", deviceId: "d-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage,
    now: () => NOW,
  });
  return { pool, store };
}

test("a manual choice holds until its relay fails three times or leaves the list, then the page says why", async () => {
  const d = dir();
  const { pool, store } = fakePool(d);
  await pool.refresh();
  pool.setManual("fra-1");
  assert.equal(store.get("rh.relays.manual"), "fra-1", "kept on this device");
  assert.equal(pool.choose(null)?.relay.id, "fra-1");
  assert.equal(pool.choose(null)?.mode, "manual");
  pool.noteFailure("fra-1", "refused");
  pool.noteFailure("fra-1", "refused");
  assert.equal(pool.choose(null)?.mode, "manual", "two failures: still manual");
  pool.noteFailure("fra-1", "refused");
  assert.equal(pool.choose(null)?.mode, "auto", "three failures: back to automatic");
  assert.equal(store.get("rh.relays.manual"), undefined);
  assert.deepEqual(pool.notice, { relay: "fra-1", city: "frankfurt", why: "failed" });

  pool.setManual("nrt-1");
  assert.equal(pool.notice, null);
  d.relays = d.relays.filter((r) => r.id !== "nrt-1");
  await pool.refresh();
  assert.equal(pool.manual, null, "the relay left the list");
  assert.equal(pool.notice?.why, "gone");
  // A manual choice is never a relay the caller excludes (one going away).
  pool.setManual("sin-1");
  assert.notEqual(pool.choose(null, new Set(["sin-1"]))?.relay.id, "sin-1");
});

test("the picker offers automatic first and greys a third relay on a full free account", async () => {
  const d = dir({
    accountSet: [
      { id: "sin-1", lastUsedMs: Date.now() - DAY },
      { id: "nrt-1", lastUsedMs: Date.now() - DAY },
    ],
  });
  const { pool } = fakePool(d);
  await pool.refresh();
  const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } }, keySeparator: false, nsSeparator: false });
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <RelaySection pool={pool} machine="m-1" />
    </I18nextProvider>,
  );
  assert.match(html, /data-relay="auto"[\s\S]*checked=""/, "automatic by default");
  assert.match(html, /data-relay="fra-1" data-disabled=""/);
  assert.ok(html.includes("full, not selectable"));
  assert.ok(html.includes("At most 2 relays at once · in use: Singapore, Tokyo"));
  assert.doesNotMatch(html, /data-relay="sin-1" data-disabled/);
});

/** A socket the test plays the relay's side of. */
class FakeSocket {
  binaryType = "arraybuffer";
  readyState = 1;
  sent: (string | Uint8Array)[] = [];
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: { code?: number; reason?: string }) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  send(data: string | ArrayBufferLike | ArrayBufferView): void {
    this.sent.push(typeof data === "string" ? data : new Uint8Array(data as ArrayBuffer));
  }
  close(): void {
    this.readyState = 3;
  }
  text(v: unknown) {
    this.onmessage?.({ data: JSON.stringify(v) });
  }
  frame(bytes: Uint8Array) {
    this.onmessage?.({ data: bytes.slice().buffer });
  }
}

test("a relay connection signs in with relayDevice over the relay's origin, routes by ch, times pings and closes channels when it drops", async () => {
  const keys = await generateDeviceKeys();
  const socket = new FakeSocket();
  const link = new RelayLink({
    relay: "nrt-1",
    origin: "wss://nrt-1.example",
    account: "a-1",
    deviceId: "d-1",
    signKey: keys.sign.privateKey,
    ticket: async () => "TICKET",
    makeSocket: () => socket as never,
  });
  const opened = link.open();
  const nonce = new Uint8Array(32).fill(7);
  socket.text({ t: "challenge", nonce: hex(nonce), relay: "nrt-1", origin: "wss://nrt-1.example", version: 1 });
  // Signed with WebCrypto, which takes as long as the machine makes it.
  await until(() => socket.sent.length > 0, "the login");
  assert.equal(socket.sent.length, 1, "the login, and nothing before it");
  const login = JSON.parse(socket.sent[0] as string) as { t: string; ticket: string; time_ms: number; sig: string };
  assert.equal(login.t, "login");
  assert.equal(login.ticket, "TICKET");
  const signed = { role: "relayDevice" as const, account: "a-1", id: "d-1", hub: "wss://nrt-1.example", nonce, timeMs: login.time_ms };
  assert.ok(await verifyHubLogin(signed, keys.signPublic, fromHex(login.sig)), "a relayDevice signature over the relay's own origin");
  assert.equal(await verifyHubLogin({ ...signed, role: "device" }, keys.signPublic, fromHex(login.sig)), false, "never a hub sign-in");
  socket.text({ t: "welcome", relay: "nrt-1", id: "d-1", expires_ms: NOW });
  await opened;
  assert.equal(link.state, "open");
  socket.text({ t: "presence", machines: [{ id: "m-1", state: "online" }] });
  assert.equal(link.presence.get("m-1"), "online");

  // A ping went out at sign-in; its pong is the round trip.
  const ping = socket.sent.map((s) => (typeof s === "string" ? null : decodeFrame(s))).find((f) => f?.type === "ping");
  assert.ok(ping && ping.type === "ping");
  socket.frame(encodeFrame({ type: "pong", nonce: ping.nonce }));
  assert.ok(link.rttMs !== null && link.rttMs >= 0);

  const got: string[] = [];
  const ch = link.reserve((f) => got.push(f.type));
  assert.ok(link.send({ type: "open", ch, peer: "m-1" }));
  socket.frame(encodeFrame({ type: "data", ch, payload: new Uint8Array([1]) }));
  assert.deepEqual(got, ["data"]);
  let away = "";
  link.onGoaway((g) => (away = g.reason));
  socket.text({ t: "goaway", retry_ms: 1000, reason: "restart" });
  assert.equal(away, "restart");
  assert.ok(link.goingAway);
  socket.onclose?.({ code: 1012, reason: "restart" });
  assert.deepEqual(got, ["data", "close"], "its channels are told the connection went");
  assert.equal(link.state, "closed");
});

test("a manual relay that does not answer for 30 s gives way to automatic", async () => {
  let now = NOW;
  const store = new Map<string, string>([["rh.relays.manual", "nrt-1"]]);
  const storage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v), removeItem: (k: string) => void store.delete(k) };
  const pool = new RelayPool({
    api: { relays: async () => dir(), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "a-1", deviceId: "d-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage,
    now: () => now,
    fetchImpl: async () => {
      throw new Error("unreachable");
    },
  });
  await pool.refresh();
  await pool.checkManualReachable();
  assert.equal(pool.manual, "nrt-1", "not yet");
  now += 20_000;
  await pool.checkManualReachable();
  assert.equal(pool.manual, "nrt-1");
  now += 11_000;
  await pool.checkManualReachable();
  assert.equal(pool.manual, null, "30 s without an answer");
  assert.deepEqual(pool.notice, { relay: "nrt-1", city: "tokyo", why: "failed" });
});

function synthDir(over: Partial<RelayDirectory> = {}): RelayDirectory {
  return {
    relays: [
      { id: "a-1", city: "alpha", region: "a", origin: "wss://a-1.example", state: "up", load: 0.1 },
      { id: "b-1", city: "beta", region: "b", origin: "wss://b-1.example", state: "up", load: 0.1 },
      { id: "c-1", city: "gamma", region: "c", origin: "wss://c-1.example", state: "up", load: 0.1 },
    ],
    limit: 3,
    accountSet: [],
    emergency: [],
    agents: {},
    throttled: false,
    ...over,
  };
}

test("automatic cold start: zero device RTT sorts by agents[machine] instead of lexicographic first relay", () => {
  const d = synthDir({
    agents: { "m-1": { "a-1": 180, "b-1": 12, "c-1": 80 } },
  });
  const choice = chooseAuto({
    directory: d,
    machine: "m-1",
    deviceRtt: () => null,
    usable: () => true,
    current: null,
    now: NOW,
    on: new Set(["a-1", "b-1", "c-1"]),
  });
  assert.equal(choice?.relay.id, "b-1", "picks fastest agent-reported relay rather than directory index 0");
  assert.equal(choice?.score, null, "device RTT is still unmeasured");

  // Load penalty (> 0.8 -> x1.5) applies during agent-only fallback too.
  const loaded = synthDir({
    relays: d.relays.map((r) => (r.id === "b-1" ? { ...r, load: 0.9 } : r)),
    agents: { "m-1": { "a-1": 180, "b-1": 60, "c-1": 80 } },
  });
  assert.equal(
    chooseAuto({ directory: loaded, machine: "m-1", deviceRtt: () => null, usable: () => true, current: null, now: NOW })?.relay.id,
    "c-1",
    "60 * 1.5 = 90 loses to c-1's 80",
  );

  // Only when both sides have no RTTs at all does it preserve directory order.
  assert.equal(
    chooseAuto({ directory: synthDir(), machine: "m-1", deviceRtt: () => null, usable: () => true, current: null, now: NOW })?.relay.id,
    "a-1",
  );
});

test("automatic: missing agent RTT is never rewarded as 0 ms; empty agent report degrades to deviceRtt", () => {
  const d = synthDir({
    relays: synthDir().relays.slice(0, 2),
    agents: { "m-1": { "b-1": 15 } },
  });
  // Old formula scored a-1 as 45 + 0 = 45 < b-1 (35 + 15 = 50).
  assert.equal(
    chooseAuto({ directory: d, machine: "m-1", deviceRtt: rtts({ "a-1": 45, "b-1": 35 }), usable: () => true, current: null, now: NOW })?.relay.id,
    "b-1",
    "dual-measured b-1 beats a-1 missing agent RTT",
  );
  // Even if a-1 has a lower device RTT, dual-measured b-1 strictly outranks single-ended a-1.
  assert.equal(
    chooseAuto({ directory: d, machine: "m-1", deviceRtt: rtts({ "a-1": 5, "b-1": 35 }), usable: () => true, current: "a-1", now: NOW })?.relay.id,
    "b-1",
  );
  // Empty/absent agent report degrades cleanly to pure deviceRtt.
  const noAgent = synthDir({ relays: synthDir().relays.slice(0, 2), agents: { "m-1": {} } });
  assert.equal(
    chooseAuto({ directory: noAgent, machine: "m-1", deviceRtt: rtts({ "a-1": 45, "b-1": 35 }), usable: () => true, current: null, now: NOW })?.relay.id,
    "b-1",
  );
  assert.equal(
    chooseAuto({ directory: noAgent, machine: "m-1", deviceRtt: rtts({ "a-1": 20, "b-1": 35 }), usable: () => true, current: null, now: NOW })?.relay.id,
    "a-1",
  );
});

test("localStorage warm-start RTT cache: read/write, origin change invalidation, 24h TTL expiry, and corrupt/throwing storage fallback", async () => {
  let now = NOW;
  const store = new Map<string, string>();
  const storage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => void store.set(k, v),
    removeItem: (k: string) => void store.delete(k),
  };
  const d = synthDir({ relays: synthDir().relays.slice(0, 2) });
  const delay = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
  const first = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage,
    now: () => now,
    fetchImpl: async (url) => {
      await delay(url.includes("a-1") ? 45 : 2);
      return new Response(null, { status: 204 });
    },
  });
  await first.refresh();
  await first.measure();
  const rttA = first.rtt("a-1");
  const rttB = first.rtt("b-1");
  assert.ok(store.has(RTT_CACHE_KEY), "measure() persists RTT priors");
  assert.ok(rttA !== null && rttB !== null && rttA > rttB + 20, `expected a-1 (${rttA}) slower than b-1 (${rttB})`);

  // A fresh pool reloads warm priors immediately before measuring.
  const warm = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage,
    now: () => now + 60_000,
  });
  await warm.refresh();
  assert.equal(warm.rtt("b-1"), rttB);
  assert.equal(warm.choose("m-1")?.relay.id, "b-1", "warm prior picks b-1 immediately");

  // Origin change invalidates the stale entry for b-1.
  const changedOrigin = synthDir({
    relays: [
      d.relays[0]!,
      { ...d.relays[1]!, origin: "wss://b-1-new.example" },
    ],
  });
  const afterOriginChange = new RelayPool({
    api: { relays: async () => structuredClone(changedOrigin), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage,
    now: () => now + 60_000,
  });
  await afterOriginChange.refresh();
  assert.equal(afterOriginChange.rtt("b-1"), null, "origin change drops stale cached RTT");
  assert.equal(afterOriginChange.rtt("a-1"), rttA, "unchanged origin stays cached");

  // 24h TTL expiry evicts stale entries.
  const expired = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage,
    now: () => now + RTT_CACHE_TTL_MS + 1,
  });
  await expired.refresh();
  assert.equal(expired.rtt("a-1"), null);
  assert.equal(expired.rtt("b-1"), null);

  // Corrupt JSON and throwing storage degrade silently without throwing.
  store.set(RTT_CACHE_KEY, "{not valid json");
  const corrupt = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage,
    now: () => now,
  });
  await corrupt.refresh();
  assert.equal(corrupt.rtt("a-1"), null);

  const brokenStorage = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("quota");
    },
    removeItem: () => {
      throw new Error("denied");
    },
  };
  const safePool = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage: brokenStorage,
    now: () => now,
    fetchImpl: async () => new Response(null, { status: 204 }),
  });
  await safePool.refresh();
  await safePool.measure();
  assert.ok(safePool.rtt("a-1") !== null, "measure still succeeds when storage throws");

  // L5: an all-null measure() round (offline/DNS not ready) preserves persisted warm cache,
  // while a partial round where another relay succeeds removes only the failed relay.
  const l5Store = new Map<string, string>([
    [
      RTT_CACHE_KEY,
      JSON.stringify({
        v: 1,
        entries: {
          "a-1": { rtt: 180, at: now, origin: "wss://a-1.example" },
          "b-1": { rtt: 15, at: now, origin: "wss://b-1.example" },
        },
      }),
    ],
  ]);
  const l5Storage = {
    getItem: (k: string) => l5Store.get(k) ?? null,
    setItem: (k: string, v: string) => void l5Store.set(k, v),
    removeItem: (k: string) => void l5Store.delete(k),
  };
  let failMode: "all" | "b-only" = "all";
  const l5Pool = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage: l5Storage,
    now: () => now + 1000,
    fetchImpl: async (url) => {
      if (failMode === "all" || url.includes("b-1")) return new Response(null, { status: 503 });
      return new Response(null, { status: 204 });
    },
  });
  await l5Pool.refresh();
  const rawBefore = l5Store.get(RTT_CACHE_KEY);
  await l5Pool.measure();
  assert.equal(l5Store.get(RTT_CACHE_KEY), rawBefore, "all-null measure() round keeps persisted warm cache intact");
  failMode = "b-only";
  await l5Pool.measure();
  const persistedAfterPartial = JSON.parse(l5Store.get(RTT_CACHE_KEY)!) as { entries: Record<string, unknown> };
  assert.ok("a-1" in persistedAfterPartial.entries, "healthy relay stays persisted");
  assert.equal("b-1" in persistedAfterPartial.entries, false, "failed relay evicted when another relay succeeded");

  // L6: refresh() prunes unlisted relay IDs from storage and readRttCache rejects entries missing origin.
  const l6Store = new Map<string, string>([
    [
      RTT_CACHE_KEY,
      JSON.stringify({
        v: 1,
        entries: {
          "a-1": { rtt: 40, at: now, origin: "wss://a-1.example" },
          "b-1": { rtt: 15, at: now }, // missing origin -> rejected on read
          "private-1": { rtt: 12, at: now, origin: "wss://private-1.example" }, // unlisted -> pruned on refresh
        },
      }),
    ],
  ]);
  const l6Storage = {
    getItem: (k: string) => l6Store.get(k) ?? null,
    setItem: (k: string, v: string) => void l6Store.set(k, v),
    removeItem: (k: string) => void l6Store.delete(k),
  };
  const l6Pool = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage: l6Storage,
    now: () => now + 1000,
  });
  assert.equal(l6Pool.rtt("b-1"), null, "entry missing origin is rejected on load");
  await l6Pool.refresh();
  assert.equal(l6Pool.rtt("a-1"), 40, "listed relay with valid origin kept");
  assert.equal(l6Pool.rtt("private-1"), null, "unlisted relay pruned on refresh");
  const l6Persisted = JSON.parse(l6Store.get(RTT_CACHE_KEY)!) as { entries: Record<string, unknown> };
  assert.deepEqual(Object.keys(l6Persisted.entries), ["a-1"], "unlisted relay scrubbed from localStorage on refresh");
});

test("passive link.rttMs on one open link does not suppress unmeasured peers before measure()", async () => {
  const d = synthDir({
    relays: synthDir().relays.slice(0, 2),
    agents: { "m-1": { "a-1": 180, "b-1": 12 } },
  });
  const fakeLink = {
    relay: "a-1",
    state: "open",
    rttMs: 210,
    channels: 1,
    presence: new Map<string, "online" | "offline">(),
    onState: () => () => undefined,
    onPresence: () => () => undefined,
    open: async () => undefined,
    close: () => undefined,
  } as unknown as RelayLink;
  const pool = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage: null,
    now: () => NOW,
    makeLink: () => fakeLink,
  });
  await pool.refresh();
  await pool.link(d.relays[0]!);
  assert.equal(pool.rtt("a-1"), 210, "display rtt still shows open link heartbeat");
  assert.equal(
    pool.choose("m-1", new Set(), new Set(["a-1", "b-1"]))?.relay.id,
    "b-1",
    "passive link.rttMs alone does not suppress unmeasured faster peer b-1",
  );
});

test("ping() per-probe timeout prevents deadlock and 4 probes tolerate 1 failure but reject >=2 failures", async (t) => {
  const d = synthDir({
    relays: [
      ...synthDir().relays,
      { id: "d-1", city: "delta", region: "d", origin: "wss://d-1.example", state: "up", load: 0.1 },
      { id: "e-1", city: "epsilon", region: "e", origin: "wss://e-1.example", state: "up", load: 0.1 },
      { id: "f-1", city: "foxtrot", region: "f", origin: "wss://f-1.example", state: "up", load: 0.1 },
    ],
  });
  const counts = new Map<string, number>();
  let abortedCount = 0;
  const origPerfNow = performance.now;
  let fakePerf = 100;
  performance.now = () => fakePerf;
  try {
    const pool = new RelayPool({
      api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
      account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
      storage: null,
      now: () => NOW,
      pingTimeoutMs: 40,
      fetchImpl: (url, init) => {
        const id = d.relays.find((r) => url.includes(r.id))!.id;
        const n = (counts.get(id) ?? 0) + 1;
        counts.set(id, n);
        if (id === "a-1") {
          // Hanging relay: never resolves unless aborted by per-probe timeout.
          return new Promise<Response>((_resolve, reject) => {
            init?.signal?.addEventListener("abort", () => {
              abortedCount++;
              reject(new Error("aborted"));
            });
          });
        }
        if (id === "b-1") {
          // 1 transient 502 on 2nd probe; remaining 3 probes succeed -> valid post-warmup median.
          if (n === 2) return Promise.resolve(new Response(null, { status: 502 }));
          fakePerf += n === 1 ? 90 : n === 3 ? 20 : 30;
          return Promise.resolve(new Response(null, { status: 204 }));
        }
        if (id === "c-1") {
          // 3 failures out of 4 -> null.
          if (n === 1) {
            fakePerf += 15;
            return Promise.resolve(new Response(null, { status: 204 }));
          }
          return Promise.resolve(new Response(null, { status: 503 }));
        }
        if (id === "d-1") {
          // Exactly 2 failures (probes 1 and 4) -> null.
          if (n === 1 || n === 4) return Promise.resolve(new Response(null, { status: 502 }));
          fakePerf += 12;
          return Promise.resolve(new Response(null, { status: 204 }));
        }
        if (id === "e-1") {
          // Exactly 2 failures (probes 2 and 3) -> null.
          if (n === 2 || n === 3) return Promise.resolve(new Response(null, { status: 502 }));
          fakePerf += 14;
          return Promise.resolve(new Response(null, { status: 204 }));
        }
        // f-1: 1 failure on probe 1; probe 2 is warmup, probes 3+4 yield valid median.
        if (n === 1) return Promise.resolve(new Response(null, { status: 502 }));
        fakePerf += n === 2 ? 80 : n === 3 ? 16 : 24;
        return Promise.resolve(new Response(null, { status: 204 }));
      },
    });
    t.after(() => pool.stop());
    await pool.refresh();
    const started = Date.now();
    await pool.measure();
    assert.ok(Date.now() - started < 1000, "measure() finishes promptly instead of deadlocking on hanging relay");
    assert.ok(abortedCount >= 1, "per-probe timeout aborts hanging fetch");
    assert.equal(PING_TIMEOUT_MS, 2500);
    assert.equal(pool.rtt("a-1"), null, "hanging relay resolves to null");
    assert.ok(pool.rtt("b-1") !== null, "single failure on probe 2 still produces valid median");
    assert.equal(pool.rtt("c-1"), null, "3 failures out of 4 returns null");
    assert.equal(pool.rtt("d-1"), null, "2 failures (probes 1+4) returns null");
    assert.equal(pool.rtt("e-1"), null, "2 failures (probes 2+3) returns null");
    assert.ok(pool.rtt("f-1") !== null, "single failure on probe 1 still produces valid median");

    // Deterministic single-relay pools: verify exact medians and that warmup drops the first *successful* sample.
    const measureSingle = async (id: string, deltas: (number | "fail")[]) => {
      let step = 0;
      let clock = 100;
      performance.now = () => clock;
      const single = new RelayPool({
        api: {
          relays: async () => synthDir({ relays: [{ id, city: id, region: "x", origin: `wss://${id}.example`, state: "up", load: 0.1 }] }),
          relayTickets: async () => ({ tickets: [], errors: [] }),
        } as never,
        account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
        storage: null,
        now: () => NOW,
        fetchImpl: async () => {
          const item = deltas[step++];
          if (item === "fail") return new Response(null, { status: 502 });
          clock += item ?? 0;
          return new Response(null, { status: 204 });
        },
      });
      await single.refresh();
      await single.measure();
      return single.rtt(id);
    };
    assert.equal(
      await measureSingle("b-1", [90, "fail", 20, 30]),
      25,
      "b-1: probe 1 (90ms) dropped as warmup, probe 2 fails -> exact median of [20, 30] = 25",
    );
    assert.equal(
      await measureSingle("f-1", ["fail", 80, 16, 24]),
      20,
      "f-1: probe 1 fails, probe 2 (80ms) dropped as first successful warmup sample -> exact median of [16, 24] = 20",
    );
  } finally {
    performance.now = origPerfNow;
  }
});

test("waitMeasured(600): immediate 0ms with cache, bounded wait without cache, no dangling timers", async (t) => {
  const d = synthDir({ relays: synthDir().relays.slice(0, 2) });
  // 1) With warm cache: returns immediately without starting slow wait.
  const store = new Map<string, string>([
    [RTT_CACHE_KEY, JSON.stringify({ v: 1, entries: { "b-1": { rtt: 15, at: NOW, origin: "wss://b-1.example" } } })],
  ]);
  const storage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => void store.set(k, v),
    removeItem: (k: string) => void store.delete(k),
  };
  let fetchCalls = 0;
  const warmPool = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage,
    now: () => NOW,
    fetchImpl: async () => {
      fetchCalls++;
      return new Response(null, { status: 204 });
    },
  });
  t.after(() => warmPool.stop());
  await warmPool.refresh();
  const t0 = Date.now();
  await warmPool.waitMeasured(600);
  assert.ok(Date.now() - t0 < 50, "warm cache resolves waitMeasured immediately");
  assert.equal(fetchCalls, 0, "no blocking probe started when warm prior exists");

  // 2) Cold start with slow/hanging relay: waitMeasured(60) bounds wait and picks already-finished fast peer.
  const coldPool = new RelayPool({
    api: { relays: async () => structuredClone(d), relayTickets: async () => ({ tickets: [], errors: [] }) } as never,
    account: { account: "acct-1", deviceId: "dev-1", session: { token: "t" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    storage: null,
    now: () => NOW,
    pingTimeoutMs: 500,
    fetchImpl: (url, init) => {
      if (url.includes("a-1")) {
        return new Promise<Response>((_res, rej) => {
          init?.signal?.addEventListener("abort", () => rej(new Error("aborted")));
        });
      }
      return Promise.resolve(new Response(null, { status: 204 }));
    },
  });
  t.after(() => coldPool.stop());
  await coldPool.refresh();
  const coldStart = Date.now();
  await coldPool.waitMeasured(60);
  const elapsed = Date.now() - coldStart;
  assert.ok(elapsed < 350, `bounded by waitMeasured timeout (took ${elapsed} ms)`);
  assert.equal(coldPool.choose("m-1")?.relay.id, "b-1", "fast relay finished within window and is selected over hanging a-1");
});

test("evaluateAutoFailback: enforces >=30% & >=30ms threshold, 90s cooldown with cold-start exemption, manual & direct guards", () => {
  const d = synthDir({ relays: synthDir().relays.slice(0, 2) });
  assert.equal(isFailbackBetter(70, 100), true, "exact 30% and 30ms boundary passes");
  assert.equal(isFailbackBetter(49, 70), false, "30% but only 21ms saving does not pass");
  assert.equal(isFailbackBetter(85, 100), false, "15% saving does not pass");
  assert.equal(isFailbackBetter(10, 20), false, "50% but only 10ms saving does not pass");

  const base = (over: Partial<Parameters<typeof evaluateAutoFailback>[0]> = {}) =>
    evaluateAutoFailback({
      status: "open",
      live: true,
      moving: false,
      connecting: false,
      route: { kind: "relay", relay: d.relays[0]!, mode: "auto" },
      manual: null,
      paths: { direct: false, relayRttMs: 200, directRttMs: null, relayProbeAgeMs: 0, relayQuietMs: 0, resent: 0 },
      directory: d,
      machine: "m-1",
      now: NOW,
      lastFailbackAt: null,
      openedUnmeasured: false,
      on: new Set(["a-1", "b-1"]),
      deviceRtt: rtts({ "a-1": 200, "b-1": 20 }),
      measuredRtt: rtts({ "a-1": 200, "b-1": 20 }),
      usable: () => true,
      choose: () =>
        chooseAuto({
          directory: d,
          machine: "m-1",
          deviceRtt: rtts({ "a-1": 200, "b-1": 20 }),
          usable: () => true,
          current: "a-1",
          now: NOW,
          on: new Set(["a-1", "b-1"]),
        }),
      ...over,
    });

  assert.equal(base().target, "b-1", "200ms -> 20ms triggers failback");
  assert.equal(
    base({
      deviceRtt: rtts({ "a-1": 100, "b-1": 85 }),
      measuredRtt: rtts({ "a-1": 100, "b-1": 85 }),
    }).target,
    null,
    "15% better is below 30% threshold",
  );
  assert.equal(
    base({
      deviceRtt: rtts({ "a-1": 20, "b-1": 10 }),
      measuredRtt: rtts({ "a-1": 20, "b-1": 10 }),
    }).target,
    null,
    "10ms better is below 30ms threshold",
  );
  assert.equal(base({ lastFailbackAt: NOW - AUTO_FAILBACK_COOLDOWN_MS + 1000 }).target, null, "blocked within 90s cooldown");
  assert.equal(
    base({ lastFailbackAt: NOW - AUTO_FAILBACK_COOLDOWN_MS + 1000, openedUnmeasured: true }).target,
    "b-1",
    "unmeasured cold-start channel is exempt from initial cooldown",
  );
  assert.equal(base({ lastFailbackAt: NOW - AUTO_FAILBACK_COOLDOWN_MS }).target, "b-1", "allowed once 90s cooldown elapses");
  assert.equal(base({ route: { kind: "relay", relay: d.relays[0]!, mode: "manual" } }).target, null, "manual route never auto-fails back");
  assert.equal(base({ manual: "a-1" }).target, null, "pending manual preference never auto-fails back");
  assert.equal(
    base({ paths: { direct: true, relayRttMs: 200, directRttMs: 12, relayProbeAgeMs: 0, relayQuietMs: 0, resent: 0 } }).target,
    null,
    "active direct path skips relay failback",
  );
});

test("missing agent RTT on an active relay: keep near current without weakening far failback or cold-start", async (t) => {
  const twoRelays = synthDir().relays.slice(0, 2);
  const nearDir = synthDir({ relays: twoRelays, agents: { "m-1": { "b-1": 80 } } });
  const nearRtts = rtts({ "a-1": 10, "b-1": 70 });
  const farDir = synthDir({ relays: twoRelays, agents: { "m-1": { "b-1": 10 } } });
  const farRtts = rtts({ "a-1": 180, "b-1": 10 });
  const openNearBase = {
    status: "open",
    live: true,
    moving: false,
    connecting: false,
    route: { kind: "relay" as const, relay: nearDir.relays[0]!, mode: "auto" as const },
    manual: null,
    paths: { direct: false, relayRttMs: 10, directRttMs: null, relayProbeAgeMs: 0, relayQuietMs: 0, resent: 0 },
    directory: nearDir,
    machine: "m-1",
    now: NOW,
    lastFailbackAt: null,
    openedUnmeasured: false,
    on: new Set(["a-1", "b-1"]),
    deviceRtt: nearRtts,
    measuredRtt: nearRtts,
    usable: () => true,
  };

  await t.test("T1: open channel on near relay stays put when agent misses one probe", () => {
    assert.equal(
      evaluateAutoFailback({
        ...openNearBase,
        choose: () => ({ relay: nearDir.relays[1]!, mode: "auto", emergency: false, score: 150 }),
      }).target,
      null,
      "evaluateAutoFailback does not move open near channel to far relay",
    );
    assert.equal(
      evaluateAutoFailback({
        ...openNearBase,
        choose: () =>
          chooseAuto({
            directory: nearDir,
            machine: "m-1",
            deviceRtt: nearRtts,
            usable: () => true,
            current: "a-1",
            now: NOW,
            on: new Set(["a-1", "b-1"]),
          }),
      }).target,
      null,
      "open channel with live chooseAuto stays on near relay",
    );
  });

  await t.test("T2: reconnect keeps attached near current relay when agent misses one probe", () => {
    assert.equal(
      chooseAuto({
        directory: nearDir,
        machine: "m-1",
        deviceRtt: nearRtts,
        usable: () => true,
        current: "a-1",
        now: NOW,
        on: new Set(["a-1", "b-1"]),
      })?.relay.id,
      "a-1",
      "keeps attached near current relay when both relays are in on",
    );
    assert.equal(
      chooseAuto({
        directory: nearDir,
        machine: "m-1",
        deviceRtt: nearRtts,
        usable: () => true,
        current: "a-1",
        now: NOW,
        on: new Set(["a-1"]),
      })?.relay.id,
      "a-1",
      "keeps attached near current relay when only current is in on",
    );
  });

  await t.test("T3: far current relay missing agent RTT still moves to clearly faster dual-measured relay", () => {
    assert.equal(
      evaluateAutoFailback({
        ...openNearBase,
        route: { kind: "relay", relay: farDir.relays[0]!, mode: "auto" },
        paths: { direct: false, relayRttMs: 180, directRttMs: null, relayProbeAgeMs: 0, relayQuietMs: 0, resent: 0 },
        directory: farDir,
        deviceRtt: farRtts,
        measuredRtt: farRtts,
        choose: () =>
          chooseAuto({
            directory: farDir,
            machine: "m-1",
            deviceRtt: farRtts,
            usable: () => true,
            current: "a-1",
            now: NOW,
            on: new Set(["a-1", "b-1"]),
          }),
      }).target,
      "b-1",
      "open channel on far relay moves to clearly faster dual-measured relay",
    );
    assert.equal(
      chooseAuto({
        directory: farDir,
        machine: "m-1",
        deviceRtt: farRtts,
        usable: () => true,
        current: "a-1",
        now: NOW,
        on: new Set(["a-1", "b-1"]),
      })?.relay.id,
      "b-1",
      "reconnect on far current relay moves to clearly faster dual-measured relay",
    );
    // Load factor (> 0.8 -> x1.5) still applies to best-possible score: loaded a-1 (100 * 1.5 = 150) moves to b-1 (50 + 50 = 100).
    const loadedFarDir = synthDir({
      relays: twoRelays.map((r) => (r.id === "a-1" ? { ...r, load: 0.9 } : r)),
      agents: { "m-1": { "b-1": 50 } },
    });
    const loadedRtts = rtts({ "a-1": 100, "b-1": 50 });
    assert.equal(
      evaluateAutoFailback({
        ...openNearBase,
        route: { kind: "relay", relay: loadedFarDir.relays[0]!, mode: "auto" },
        directory: loadedFarDir,
        deviceRtt: loadedRtts,
        measuredRtt: loadedRtts,
        choose: () => ({ relay: loadedFarDir.relays[1]!, mode: "auto", emergency: false, score: 100 }),
      }).target,
      "b-1",
      "load factor applies to current relay best-possible score in failback",
    );
    assert.equal(
      chooseAuto({
        directory: loadedFarDir,
        machine: "m-1",
        deviceRtt: loadedRtts,
        usable: () => true,
        current: "a-1",
        now: NOW,
        on: new Set(["a-1", "b-1"]),
      })?.relay.id,
      "b-1",
      "load factor applies to current relay best-possible score in chooseAuto",
    );
  });

  await t.test("T4: unattached current relay missing agent RTT moves away as before", () => {
    assert.equal(
      chooseAuto({
        directory: nearDir,
        machine: "m-1",
        deviceRtt: nearRtts,
        usable: () => true,
        current: "a-1",
        now: NOW,
        on: new Set(["b-1"]),
      })?.relay.id,
      "b-1",
      "moves to dual-measured b-1 when machine is only on b-1",
    );
    assert.equal(
      chooseAuto({
        directory: nearDir,
        machine: "m-1",
        deviceRtt: nearRtts,
        usable: () => true,
        current: "a-1",
        now: NOW,
        on: new Set(),
      })?.relay.id,
      "b-1",
      "moves to dual-measured b-1 when on set is empty",
    );
  });

  await t.test("T5: never-used relay missing agent RTT still ranks behind dual-measured relays", () => {
    assert.equal(
      chooseAuto({
        directory: nearDir,
        machine: "m-1",
        deviceRtt: nearRtts,
        usable: () => true,
        current: null,
        now: NOW,
        on: new Set(["a-1", "b-1"]),
      })?.relay.id,
      "b-1",
      "never-used a-1 stays behind dual-measured b-1",
    );
    const threeDir = synthDir({ agents: { "m-1": { "b-1": 80, "c-1": 200 } } });
    assert.equal(
      chooseAuto({
        directory: threeDir,
        machine: "m-1",
        deviceRtt: rtts({ "a-1": 10, "b-1": 70, "c-1": 200 }),
        usable: () => true,
        current: "c-1",
        now: NOW,
        on: new Set(["a-1", "b-1", "c-1"]),
      })?.relay.id,
      "b-1",
      "switching away from slow current picks dual-measured b-1 over unverified a-1",
    );
  });

  await t.test("T6: cold-start openedUnmeasured one-time failback is unchanged", () => {
    const withinCooldown = NOW - AUTO_FAILBACK_COOLDOWN_MS + 1000;
    assert.deepEqual(
      evaluateAutoFailback({
        ...openNearBase,
        route: { kind: "relay", relay: farDir.relays[0]!, mode: "auto" },
        directory: farDir,
        lastFailbackAt: withinCooldown,
        openedUnmeasured: true,
        deviceRtt: farRtts,
        measuredRtt: farRtts,
        choose: () => ({ relay: farDir.relays[1]!, mode: "auto", emergency: false, score: 20 }),
      }),
      { target: "b-1", clearUnmeasured: true },
      "openedUnmeasured cold-start channel moves once inside cooldown",
    );
    assert.deepEqual(
      evaluateAutoFailback({
        ...openNearBase,
        route: { kind: "relay", relay: farDir.relays[0]!, mode: "auto" },
        directory: farDir,
        lastFailbackAt: withinCooldown,
        openedUnmeasured: false,
        deviceRtt: farRtts,
        measuredRtt: farRtts,
        choose: () => ({ relay: farDir.relays[1]!, mode: "auto", emergency: false, score: 20 }),
      }),
      { target: null, clearUnmeasured: false },
      "once openedUnmeasured is cleared, 90s cooldown blocks another move",
    );
  });
});
