// The gates an account's sends and writes go through (`lib/hub/account/gate.ts`),
// each on its own: once the account stopped (`AccountLife.stop`, the flag set
// before the signal is aborted) nothing is sent or written, what is under way
// is cut short, and what comes back after lands nowhere.
import assert from "node:assert/strict";
import test from "node:test";
import { generateDeviceKeys, type KeyStore, MemoryKeyStore } from "../src/lib/e2e/index.js";
import { AccountStopped, type Gate, gatedFetch, gatedStorage, gatedStore, gatedTransact, takesMail } from "../src/lib/hub/account/gate.js";
import { AccountLife } from "../src/lib/hub/account/life.js";
import { AccountSession } from "../src/lib/hub/account/session.js";
import { HubApi, type HubSession } from "../src/lib/hub/api.js";
import { HubLink } from "../src/lib/hub/link.js";
import { MANUAL_KEY, RelayPool } from "../src/lib/hub/relays.js";
import { RenewalRunner } from "../src/lib/hub/renewal.js";
import type { SocketLike } from "../src/lib/hub/socket-link.js";
import { FakeKv } from "./stream-fixtures.js";
import { MemoryStorage } from "./storage.js";

const life = () => new AccountLife("life-1", "a-gate", new MemoryKeyStore(), new MemoryStorage());
const stopped = (error: unknown) => error instanceof AccountStopped;
const ok = () => new Response("{}", { status: 200, headers: { "content-type": "application/json" } });

/** A gate whose flag is set by hand, its signal never aborted: what is read between the two. */
function flagOnly(): Gate & { stop(): void } {
  let halted = false;
  return {
    get stopped() {
      return halted;
    },
    signal: new AbortController().signal,
    stop: () => void (halted = true),
  };
}

test("the account's stop sets the flag before the signal is aborted, once and for good", async () => {
  const l = life();
  const seen: boolean[] = [];
  l.signal.addEventListener("abort", () => seen.push(l.stopped));
  assert.equal(l.stopped, false);
  l.stop();
  l.stop();
  assert.deepEqual(seen, [true], "the flag was set when the signal was heard, and the signal went once");
  assert.ok(stopped(l.signal.reason));
  const ended = life();
  await ended.end();
  assert.equal(ended.stopped, true, "ending the sign-in stops the account first");
});

test("a stopped account's fetch sends nothing; one under way is cut short at once, whether or not it heeds the signal", async () => {
  const l = life();
  const sent: (AbortSignal | null | undefined)[] = [];
  // A fetch that never answers and does not heed its signal.
  const deaf = (_input: string, init?: RequestInit) => (sent.push(init?.signal), new Promise<Response>(() => undefined));
  const fetch = gatedFetch(deaf, l);
  const own = new AbortController();
  const asked = fetch("https://hub.test/v1/me", { signal: own.signal });
  assert.equal(sent.length, 1);
  own.abort();
  assert.equal(sent[0]!.aborted, true, "its own signal is kept");
  const live = gatedFetch(deaf, life());
  void live("https://hub.test/v1/me");
  l.stop();
  const cut = await Promise.race([asked.then(() => "answered", (e: unknown) => (stopped(e) ? "stopped" : e)), new Promise((resolve) => setTimeout(() => resolve("still waiting"), 500))]);
  assert.equal(cut, "stopped");
  await assert.rejects(fetch("https://hub.test/v1/me"), stopped);
  assert.equal(sent.length, 2, "nothing sent once stopped (the other account's request was its own)");
});

test("an answer that comes after the account stopped is dropped", async () => {
  const gate = flagOnly();
  let answer!: (res: Response) => void;
  const fetch = gatedFetch(() => new Promise<Response>((resolve) => (answer = resolve)), gate);
  const asked = fetch("https://hub.test/v1/keys");
  gate.stop();
  answer(ok());
  await assert.rejects(asked, stopped);
  const live = gatedFetch(async () => ok(), flagOnly());
  assert.equal((await live("https://hub.test/v1/keys")).status, 200, "a live account's answer is its own");
});

test("a key store write whose transaction opens after the stop writes nothing — an update, a put, a delete; one asked after it neither", async () => {
  const mem = new MemoryKeyStore();
  await mem.put("kept", 1);
  let open!: () => void;
  const opened = new Promise<void>((resolve) => (open = resolve));
  // A store whose transactions open later (IndexedDB's): every write is asked for before the stop, and decided after.
  const slow: KeyStore = {
    get: (n) => mem.get(n),
    put: async (n, v) => (await opened, mem.put(n, v)),
    delete: async (n) => (await opened, mem.delete(n)),
    update: async (read, change) => (await opened, mem.update(read, change)),
  };
  const l = life();
  const gated = gatedStore(slow, l);
  assert.equal(gatedStore(slow, l), gated, "one per store and gate");
  const live = gatedStore(slow, life()).put("live", 1);
  const asked = [gated.update({}, () => ({ put: [["k", 1]] })), gated.put("k", 2), gated.delete("kept")];
  l.stop();
  open();
  for (const write of asked) await assert.rejects(write, stopped);
  await live;
  assert.equal(await mem.get("live"), 1, "a live account's write lands");
  assert.equal(await mem.get("k"), undefined, "nothing written");
  assert.equal(await mem.get("kept"), 1, "nothing removed");
  await assert.rejects(gated.update({}, () => ({ put: [["k", 3]] })), stopped);
  await assert.rejects(gated.put("k", 4), stopped);
  await assert.rejects(gated.delete("kept"), stopped);
  assert.equal(await mem.get("k"), undefined);
  assert.equal(await gated.get("kept"), 1, "reads are the store's own");
});

test("a stopped account's notes are neither written nor removed", () => {
  const storage = new MemoryStorage({ kept: "1" });
  const l = life();
  const notes = gatedStorage(storage, l);
  notes.setItem("written", "1");
  l.stop();
  notes.setItem("late", "1");
  notes.removeItem("kept");
  assert.deepEqual([...storage.values.keys()].sort(), ["kept", "written"]);
  assert.equal(notes.getItem("kept"), "1");
});

test("a session renewal answered after the stop is neither kept nor handed on", async () => {
  const l = life();
  const keys = await generateDeviceKeys();
  let answer!: (session: HubSession) => void;
  let sent!: () => void;
  const onItsWay = new Promise<void>((resolve) => (sent = resolve));
  const api = {
    sessionChallenge: async () => new Uint8Array(32),
    deviceSession: () => new Promise<HubSession>((resolve) => ((answer = resolve), sent())),
  } as unknown as HubApi;
  const session: HubSession = { account: "a-gate", token: "stale", expiresMs: 0, device: "d-1" };
  const handed: HubSession[] = [];
  let note: string | null = null;
  const flow = new AccountSession({ account: "a-gate", deviceId: "d-1", emit: () => undefined } as never, {
    api,
    life: l,
    session,
    keys,
    origin: "wss://hub.test",
    deviceSignNote: { read: () => note, write: (v) => void (note = v), forget: () => void (note = null) },
    onSession: (s) => void handed.push(s),
    getRefusal: () => null,
    setRefusalValue: () => undefined,
    onKeepFresh: () => undefined,
    onStop: () => undefined,
  });
  const renewed = flow.renewAfter401("stale");
  // Once the renewal is signed and on its way to the hub (however long signing takes): then the account stops.
  await onItsWay;
  l.stop();
  answer({ account: "a-gate", token: "fresh", expiresMs: Date.now() + 3_600_000, device: "d-1" });
  assert.equal(await renewed, null, "no token to send the request again with");
  assert.equal(session.token, "stale", "not kept");
  assert.deepEqual(handed, [], "not handed to the page to save");
  assert.equal(note, null);
  assert.equal(await flow.renewAfter401("stale"), null, "nor renewed again");
});

test("an account's hub requests stop with it; its sign-out's logout still goes", async () => {
  const sent: string[] = [];
  const page = new HubApi("https://hub.test", async (input, init) => (sent.push(`${init?.method ?? "GET"} ${new URL(input).pathname}`), ok()));
  const l = life();
  const api = page.gated(l);
  await api.me("tok").catch(() => undefined);
  l.stop();
  await assert.rejects(api.me("tok"), stopped);
  await api.logout("tok");
  assert.deepEqual(sent, ["GET /v1/me", "POST /v1/logout"]);
});

test("an answer read across the stop keeps no known-client token for the account; a deleted account's is still forgotten", async () => {
  const items = new Map<string, string>();
  const storage = { getItem: (k: string) => items.get(k) ?? null, setItem: (k: string, v: string) => void items.set(k, v), removeItem: (k: string) => void items.delete(k) };
  // The hub's answer comes in before the stop; its body is read after it.
  let finish!: () => void;
  const me = JSON.stringify({ account: "a-gate", email: { address: "someone@example.test", verified: true }, known_client: "kc1.a-gate.1.tag" });
  const body = new ReadableStream<Uint8Array>({ start: (c) => void (finish = () => (c.enqueue(new TextEncoder().encode(me)), c.close())) });
  const page = new HubApi("https://hub.test", async () => new Response(body, { status: 200, headers: { "content-type": "application/json" } }), storage);
  const l = life();
  const api = page.gated(l);
  const asked = api.me("tok").catch(() => undefined);
  await new Promise((resolve) => setTimeout(resolve, 10));
  l.stop();
  finish();
  await asked;
  assert.deepEqual([...items.keys()], [], "no token kept for the stopped account");
  // A live account's is kept, and forgotten through the stopped one's API (its account deleted).
  const live = new HubApi("https://hub.test", async () => new Response(me, { status: 200, headers: { "content-type": "application/json" } }), storage).gated(life());
  await live.me("tok");
  assert.equal(items.size, 1, "a live account's token is kept");
  await api.forgetKnownClient("someone@example.test");
  assert.equal(items.size, 0, "forgotten");
});

/** A socket that never opens. */
function socket(): SocketLike {
  return { binaryType: "arraybuffer", readyState: 0, send: () => undefined, close: () => undefined, onopen: null, onmessage: null, onclose: null, onerror: null };
}

test("the hub connection stops with the account, and is not started for a stopped one", async () => {
  const keys = await generateDeviceKeys();
  const link = (signal: AbortSignal, made: string[]) =>
    new HubLink({ url: "wss://hub.test/v1/client", origin: "wss://hub.test", account: "a-gate", deviceId: "d-1", token: "tok", signKey: keys.sign.privateKey, signal, makeSocket: (url) => (made.push(url), socket()) });
  const l = life();
  const made: string[] = [];
  const live = link(l.signal, made);
  live.start();
  assert.equal(made.length, 1);
  l.stop();
  assert.equal(live.state, "closed", "stopped with the account");
  live.start();
  const late: string[] = [];
  link(l.signal, late).start();
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(made.length, 1, "not started again");
  assert.deepEqual(late, [], "nor one made after the stop");
});

test("the relays stop with the account: nothing pinged, opened or kept after", async () => {
  const l = life();
  const pinged: string[] = [];
  const storage = new MemoryStorage();
  const pool = new RelayPool({
    api: { relays: async () => ({ relays: [], accountSet: [], limit: 1 }) } as unknown as HubApi,
    account: { account: "a-gate", deviceId: "d-1", session: { token: "tok" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    fetchImpl: async (url) => (pinged.push(url), ok()),
    storage,
    signal: l.signal,
  });
  l.stop();
  pool.start();
  pool.setManual("r-1");
  assert.equal(storage.getItem(MANUAL_KEY), null);
  assert.deepEqual([...storage.values.keys()], [], "nothing kept");
  await assert.rejects(pool.link({ id: "r-1", origin: "wss://r1.test", city: null, state: "up" } as never), stopped);
  assert.deepEqual(pinged, []);
});

test("a relay check under way stops with the account: no more probes, nothing it heard kept; nothing measured or refreshed after", async () => {
  const l = life();
  let clock = 1_000_000;
  const pinged: string[] = [];
  let asked = 0;
  let answer: (() => void) | null = null;
  let probing!: () => void;
  const probed = new Promise<void>((resolve) => (probing = resolve));
  const relay = { id: "r-1", origin: "wss://r1.test", city: null, state: "up" };
  const pool = new RelayPool({
    api: { relays: async () => (asked++, { relays: [relay], accountSet: [], limit: 1, emergency: [], throttled: false }) } as unknown as HubApi,
    account: { account: "a-gate", deviceId: "d-1", session: { token: "tok" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    // The first probe is answered when the test says (a fetch that does not heed its signal); the others at once.
    fetchImpl: (url) => (pinged.push(url), pinged.length === 1 ? (probing(), new Promise<Response>((resolve) => (answer = () => resolve(ok())))) : Promise.resolve(ok())),
    storage: new MemoryStorage(),
    now: () => clock,
    pingTimeoutMs: 5_000,
    signal: l.signal,
  });
  await pool.refresh();
  pool.setManual("r-1");
  let measured = 0;
  pool.onMeasure(() => measured++);
  const checking = pool.checkManualReachable();
  // Until its first probe is sent, however long that takes.
  await probed;
  assert.equal(pinged.length, 1, "the check's first probe is under way");
  l.stop();
  answer!();
  await checking;
  assert.equal(pinged.length, 1, "no probe after the stop");
  assert.equal(pool.rtt("r-1"), null, "what came back is kept nowhere");
  clock += 120_000;
  pool.wake();
  await pool.measure();
  await new Promise((resolve) => setTimeout(resolve, 10));
  assert.equal(asked, 1, "the list is not fetched again");
  assert.equal(measured, 0, "nothing measured");
  assert.equal(pinged.length, 1);
  // The check's last probe answered as the account stops: what it heard is kept nowhere either.
  const late = life();
  let probes = 0;
  const answered = new RelayPool({
    api: { relays: async () => ({ relays: [relay], accountSet: [], limit: 1, emergency: [], throttled: false }) } as unknown as HubApi,
    account: { account: "a-gate", deviceId: "d-1", session: { token: "tok" }, keys: { sign: { privateKey: {} as CryptoKey } } },
    fetchImpl: async () => {
      if (++probes === 4) late.stop();
      return ok();
    },
    storage: new MemoryStorage(),
    signal: late.signal,
  });
  await answered.refresh();
  answered.setManual("r-1");
  await answered.checkManualReachable();
  assert.equal(probes, 4);
  assert.equal(answered.rtt("r-1"), null, "the answers that came before the stop are kept nowhere");
});

test("the renewal runner stops with the account: nothing it hears reads the hub again; one started for a stopped account reads nothing", async () => {
  let read = 0;
  const heard = new Set<(m?: Record<string, unknown>) => void>();
  const on = (fn: (m?: Record<string, unknown>) => void) => (heard.add(fn), () => void heard.delete(fn));
  const runnerFor = (l: AccountLife) => {
    const account = {
      life: l,
      chain: null,
      isAdmin: false,
      session: { token: "tok" },
      api: { rotations: async () => (read++, { enabled: false, hosts: [], disputes: [], nowMs: null }) },
      onChange: on,
      keepDisputes: () => undefined,
      keptDisputes: () => [],
      noteRenewals: () => undefined,
    };
    return new RenewalRunner({ account: account as never, link: { onControl: on, onState: on, onPresence: on } as never, courier: () => assert.fail("nothing renewed") });
  };
  const l = life();
  const runner = runnerFor(l);
  runner.start();
  await runner.idle();
  assert.equal(read, 1);
  l.stop();
  assert.equal(heard.size, 0, "it listens to nothing any more");
  await runner.refresh();
  await runner.idle();
  const stoppedLife = life();
  stoppedLife.stop();
  const late = runnerFor(stoppedLife);
  late.start();
  await late.idle();
  assert.equal(read, 1, "the hub is not read again");
  assert.equal(heard.size, 0);
});

test("what takes from the mailbox stops first: a read and an acknowledgement, not a mail sent nor anything else", async () => {
  assert.equal(takesMail("https://hub.test/v1/mailbox?after=0&limit=50"), true);
  assert.equal(takesMail("/v1/mailbox/42", "delete"), true);
  assert.equal(takesMail("https://hub.test/v1/mailbox", "POST"), false, "sending mail");
  assert.equal(takesMail("https://hub.test/v1/mailboxes"), false);
  assert.equal(takesMail("https://hub.test/v1/me"), false);
  const sent: string[] = [];
  const page = new HubApi("https://hub.test", async (input, init) => (sent.push(`${init?.method ?? "GET"} ${new URL(input).pathname}`), init?.method === "POST" ? new Response(JSON.stringify({ id: 1 }), { status: 200, headers: { "content-type": "application/json" } }) : new Response("[]", { status: 200, headers: { "content-type": "application/json" } })));
  const l = life();
  const api = page.gated(l, l.mail);
  l.mail.stop();
  assert.equal(l.stopped, false, "the account itself goes on");
  await assert.rejects(api.mailbox("tok"), stopped);
  await assert.rejects(api.ackMail("tok", "7"), stopped);
  await api.mail("tok", { recipient: "d-2", sender: "d-1", purpose: 1, epoch: 0, sealed: new Uint8Array(0) }).catch(() => undefined);
  await api.me("tok").catch(() => undefined);
  assert.deepEqual(sent, ["POST /v1/mailbox", "GET /v1/me"]);
  const whole = life();
  whole.stop();
  assert.equal(whole.mail.stopped, true, "the account's stop stops its mail too");
});

test("an account's copies are not written once it stopped, a write inside a transaction under way included; reads go on", async () => {
  const kv = new FakeKv();
  const gate = flagOnly();
  const transact = gatedTransact(kv.transact, gate);
  await transact<void>("readwrite", (store) => void store.put(1, "live"));
  assert.equal(kv.data.get("live"), 1);
  // A read-modify-write whose write comes after the stop, in the same transaction.
  const late = transact<void>("readwrite", (store) => {
    const read = store.get("live");
    read.onsuccess = () => {
      gate.stop();
      store.put(2, "late");
      store.delete("live");
    };
  });
  await late;
  assert.deepEqual([...kv.data.entries()], [["live", 1]]);
  assert.equal(await transact<void>("readwrite", (store) => void store.put(3, "after")), undefined);
  assert.equal(kv.data.has("after"), false);
  assert.equal(await transact<unknown>("readonly", (store, done) => {
    const read = store.get("live");
    read.onsuccess = () => done(read.result);
  }), 1, "reads are the store's own");
});
