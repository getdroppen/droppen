// Relay ticket refresh when a device joins after the browser signed in
// (`lib/hub/relay-link.ts`, `lib/hub/relays.ts`, `lib/hub/relay-ticket.ts`,
// `lib/hub/machine.ts`, `features/cloud/hub-shell.ts`, `features/cloud/cloud-bar.tsx`).
import assert from "node:assert/strict";
import test from "node:test";
import {
  bridgeMessage,
  type Bytes,
  ChannelDriver,
  type ChannelStream,
  decodeFrame,
  decodeHelloBody,
  decodeRequestHead,
  DEFAULT_REKEY,
  encodeFrame,
  encodeReplyBody,
  encodeResponseHead,
  enrollProof,
  type Frame,
  fromHex,
  fromUtf8,
  generateDeviceKeys,
  hex,
  MemoryKeyStore,
  MessageReader,
  type NoiseKeyPair,
  Responder,
  utf8,
  verifyHubLogin,
} from "../src/lib/e2e/index.js";
import { connLog } from "../src/lib/connection-log.js";
import { logText } from "../src/features/cloud/connection-log-format.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { HubApi, HubApiError } from "../src/lib/hub/api.js";
import { HubLink } from "../src/lib/hub/link.js";
import { ChannelRefused, MachineChannel } from "../src/lib/hub/machine.js";
import {
  FORCED_TICKET_HOURLY_LIMIT,
  FORCED_TICKET_LIMIT,
  FORCED_TICKET_WINDOW_MS,
  RATE_LIMIT_COOLDOWN_MS,
  type RelayDirectory,
  type RelayEntry,
  RelayPool,
  RelayTicketThrottled,
} from "../src/lib/hub/relays.js";
import { RelayLink, RelayTicketTimeout } from "../src/lib/hub/relay-link.js";
import { ModeController, SwitchingTransport } from "../src/lib/transport/switching.js";
import { tunnelTransport } from "../src/lib/transport/tunnel.js";
import { until } from "./stream-fixtures.js";

const ORIGIN = "wss://hub.test";
const RELAY1: RelayEntry = { id: "r-1", city: "singapore", region: "sin", origin: "wss://r-1.test", state: "up", load: 0 };
const RELAY2: RelayEntry = { id: "r-2", city: "tokyo", region: "nrt", origin: "wss://r-2.test", state: "up", load: 0 };

class MiniAgent {
  attestations = 0;
  private drivers = new Map<string, ChannelDriver>();
  constructor(
    readonly id: string,
    readonly sign: { publicKey: Bytes },
    readonly dh: NoiseKeyPair,
    private readonly sends: Record<string, (f: Frame) => void>,
    readonly account: string,
  ) {}

  static async create(id: string, account: string, sends: Record<string, (f: Frame) => void>): Promise<MiniAgent> {
    const keys = await generateDeviceKeys();
    return new MiniAgent(id, { publicKey: keys.signPublic }, { privateKey: keys.dh.privateKey, publicKey: keys.dhPublic }, sends, account);
  }

  async onFrame(frame: Frame, device: string, via: string): Promise<void> {
    if (frame.type === "attest") {
      this.attestations++;
      return;
    }
    if (frame.type === "open") return;
    const key = `${via}:${frame.ch}`;
    const driver = this.drivers.get(key);
    if (driver) return driver.receive(frame);
    if (frame.type !== "data") return;
    const send = this.sends[via]!;
    const r = await Responder.create(this.dh, { account: this.account, device, machine: this.id });
    const hello = await r.readHello(frame.payload);
    const body = decodeHelloBody(hello.payload);
    const reply = encodeReplyBody({
      status: "accepted",
      chainSeq: body.chainSeq,
      chainHead: body.chainHead,
      needFrom: 0,
      server: utf8(JSON.stringify({ agent: "fake", version: "0", features: ["paths/1"] })),
      entries: [],
    });
    const { message, transport } = await r.writeReply(reply, DEFAULT_REKEY, Date.now());
    send({ type: "data", ch: frame.ch, payload: message });
    const d = new ChannelDriver(frame.ch, transport, "responder", send, Date.now, { paths: { probeRelay: false } });
    d.onincoming = (stream) => this.serve(stream);
    this.drivers.set(key, d);
  }

  private serve(stream: ChannelStream): void {
    const head = decodeRequestHead(stream.meta);
    const reader = new MessageReader();
    const body: number[] = [];
    stream.ondata = (data) => {
      reader.push(data);
      for (let m = reader.next(); m; m = reader.next()) {
        if (m.kind === "binary") body.push(...m.payload);
        if (m.kind === "end") {
          stream.send(bridgeMessage("head", encodeResponseHead({ status: 200, headers: [["content-type", "application/json"]] })));
          stream.send(bridgeMessage("binary", utf8(JSON.stringify({ id: this.id, path: head.path, body: fromUtf8(Uint8Array.from(body)) }))));
          stream.close(0);
        }
      }
    };
  }
}

class MiniHubHttp {
  devices = new Map<string, { sign: string; dh: string }>();
  chain: string[] = [];
  enrollments = new Map<string, { device: string; machine?: string; sign?: Bytes; dh?: Bytes; proof?: Bytes }>();
  keys = new Map<string, string>();
  nonces = new Map<string, string>();
  sessionSeq = 0;
  refuseSessionRenew = false;
  relayTicketHandler: ((req: { token: string; relays: string[] }) => Promise<Response> | Response) | null = null;

  fetch = async (input: string, init?: RequestInit): Promise<Response> => {
    const url = new URL(input, "https://hub.test");
    const body = init?.body ? JSON.parse(init.body as string) : null;
    const auth = new Headers(init?.headers).get("authorization") ?? "";
    const token = auth.startsWith("Bearer ") ? auth.slice(7) : "";
    const json = (status: number, value: unknown) => new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });
    if (url.pathname === "/v1/relays/tickets" && this.relayTicketHandler) {
      return this.relayTicketHandler({ token, relays: body.relays ?? [] });
    }
    if (url.pathname === "/v1/devices") {
      const id = `d-${this.devices.size + 1}`;
      this.devices.set(id, { sign: body.sign_key, dh: body.dh_key });
      return json(200, { device: id });
    }
    if (url.pathname === "/v1/session/challenge") {
      if (this.refuseSessionRenew) return json(401, { error: "unauthorized", message: "device removed" });
      const nonce = hex(crypto.getRandomValues(new Uint8Array(32)));
      this.nonces.set(nonce, body.device);
      return json(200, { nonce });
    }
    if (url.pathname === "/v1/session") {
      if (this.refuseSessionRenew) return json(401, { error: "unauthorized", message: "device removed" });
      const reg = this.devices.get(body.device);
      const ok =
        !!reg &&
        this.nonces.get(body.nonce) === body.device &&
        (await verifyHubLogin({ role: "deviceSession", account: body.account, id: body.device, hub: ORIGIN, nonce: fromHex(body.nonce), timeMs: body.time_ms }, fromHex(reg.sign), fromHex(body.signature)));
      this.nonces.delete(body.nonce);
      if (!ok) return json(401, { error: "denied", message: "bad signature" });
      return json(200, { account: body.account, device: body.device, token: `dev-${body.device}-${++this.sessionSeq}`, expires_ms: Date.now() + 3_600_000 });
    }
    if (url.pathname === "/v1/keys" && (init?.method ?? "GET") === "GET") {
      return json(200, { keys: [...this.keys].map(([name, blob]) => ({ name, blob, updated_ms: 1 })) });
    }
    if (url.pathname.startsWith("/v1/keys/")) {
      this.keys.set(url.pathname.slice("/v1/keys/".length), body.blob);
      return json(200, { name: url.pathname.slice("/v1/keys/".length), stored: true });
    }
    if (url.pathname === "/v1/me") {
      const seq = this.chain.length ? this.chain.length - 1 : null;
      return json(200, { account: "a-1", email: { address: "test@example.test", verified: true, verification: "off" }, plan: null, chain_seq: seq, chain_v3: { mode: "write", writable: true, waiting: [], in_use: seq !== null }, devices: [], machines: [] });
    }
    if (url.pathname === "/v1/chain" && init?.method === "POST") {
      this.chain.push(...(body.entries as string[]));
      return json(200, { seq: this.chain.length - 1 });
    }
    if (url.pathname === "/v1/chain") {
      const from = Number(url.searchParams.get("from") ?? 0);
      return json(200, { entries: this.chain.slice(from), seq: this.chain.length ? this.chain.length - 1 : null });
    }
    if (url.pathname === "/v1/enrollments") {
      this.enrollments.set(body.token, { device: body.device });
      return json(200, { expires_ms: Date.now() + 600_000 });
    }
    if (url.pathname.startsWith("/v1/enrollments/")) {
      const e = this.enrollments.get(url.pathname.split("/").pop()!);
      if (!e) return json(404, { error: "not_found" });
      if (!e.proof) return json(200, { state: "waiting" });
      return json(200, { state: "proved", machine: e.machine, sign_key: hex(e.sign!), dh_key: hex(e.dh!), proof: hex(e.proof) });
    }
    return json(404, { error: "not_found" });
  };
}

/** A relay that enforces ticket peer lists like `crates/droppen-relay-core/src/server.rs:open` and `client.rs:Ticket`. */
class EnforcingRelay {
  sockets: EnforcingRelaySocket[] = [];
  agents = new Map<string, MiniAgent>();
  ticketPeers = new Map<string, Set<string>>();
  device = "";
  deviceSignKey = new Uint8Array();
  renews: string[] = [];
  opens: { machine: string; allowed: boolean }[] = [];
  events: string[] = [];
  /** Optional hook to delay or control `ticket_ok` reply. */
  holdRenew: ((release: () => void) => void) | null = null;
  /** If true, refuse the next ticket renewal with `bad_ticket`. */
  rejectNextRenew = false;
  /** If true, drop the relay socket on the next OPEN before answering it. */
  dropNextOpen = false;

  constructor(readonly id = "r-1", readonly origin = RELAY1.origin) {}

  make = (): EnforcingRelaySocket => {
    const s = new EnforcingRelaySocket(this);
    this.sockets.push(s);
    return s;
  };

  get live(): EnforcingRelaySocket {
    return this.sockets.at(-1)!;
  }

  async received(socket: EnforcingRelaySocket, data: string | Uint8Array): Promise<void> {
    if (typeof data === "string") {
      const m = JSON.parse(data) as { t: string; ticket?: string; time_ms?: number; sig?: string };
      if (m.t === "login") {
        const peers = this.ticketPeers.get(m.ticket ?? "");
        if (!peers) return socket.close(4401, "sign-in refused");
        const ok = await verifyHubLogin(
          { role: "relayDevice", account: "a-test", id: this.device, hub: this.origin, nonce: socket.nonce, timeMs: m.time_ms! },
          this.deviceSignKey,
          fromHex(m.sig!),
        );
        assert.ok(ok);
        socket.peers = new Set(peers);
        socket.text({ t: "welcome", relay: this.id, id: this.device, expires_ms: Date.now() + 900_000 });
        socket.text({ t: "presence", machines: [...socket.peers].map((id) => ({ id, state: "online" })) });
        return;
      }
      if (m.t === "ticket") {
        this.renews.push(m.ticket ?? "");
        this.events.push(`renew:${m.ticket}`);
        if (this.rejectNextRenew) {
          this.rejectNextRenew = false;
          socket.text({ t: "error", code: "bad_ticket", message: "ticket rejected" });
          return;
        }
        const peers = this.ticketPeers.get(m.ticket ?? "");
        if (!peers) {
          socket.text({ t: "error", code: "bad_ticket", message: "unknown ticket" });
          return;
        }
        const complete = () => {
          socket.peers = new Set(peers);
          this.events.push(`ticket_ok:${m.ticket}`);
          socket.text({ t: "ticket_ok", expires_ms: Date.now() + 900_000 });
        };
        if (this.holdRenew) {
          const hook = this.holdRenew;
          this.holdRenew = null;
          hook(complete);
        } else {
          complete();
        }
        return;
      }
      return;
    }
    const frame = decodeFrame(data);
    if (frame.type === "ping") return socket.frame({ type: "pong", nonce: frame.nonce });
    if (frame.type === "open") {
      if (this.dropNextOpen) {
        this.dropNextOpen = false;
        queueMicrotask(() => socket.close(1006, "network blip"));
        return;
      }
      const allowed = socket.peers.has(frame.peer);
      this.opens.push({ machine: frame.peer, allowed });
      this.events.push(`open:${frame.peer}:${allowed ? "ok" : "4403"}`);
      if (!allowed) {
        queueMicrotask(() => socket.frame({ type: "close", ch: frame.ch, code: 4403, reason: "the ticket does not name that device" }));
        return;
      }
      socket.routes.set(frame.ch, frame.peer);
      await this.agents.get(frame.peer)?.onFrame(frame, this.device, this.id);
      return;
    }
    if ("ch" in frame) {
      const peer = socket.routes.get(frame.ch);
      if (peer) await this.agents.get(peer)?.onFrame(frame, this.device, this.id);
    }
  }
}

class EnforcingRelaySocket {
  binaryType = "blob";
  readyState = 1;
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: { code?: number; reason?: string }) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  readonly nonce = crypto.getRandomValues(new Uint8Array(32));
  peers = new Set<string>();
  routes = new Map<number, string>();

  constructor(private readonly relay: EnforcingRelay) {
    queueMicrotask(() => this.text({ t: "challenge", nonce: hex(this.nonce), relay: relay.id, origin: relay.origin, version: 1 }));
  }
  text(v: unknown): void { this.onmessage?.({ data: JSON.stringify(v) }); }
  frame(f: Frame): void { this.onmessage?.({ data: encodeFrame(f).slice().buffer }); }
  send(data: string | Uint8Array): void { void this.relay.received(this, data); }
  close(code = 1000, reason = ""): void { this.readyState = 3; this.onclose?.({ code, reason }); }
}

class MiniHubLink {
  sockets: MiniHubSocket[] = [];
  device = "";
  deviceSignKey = new Uint8Array();
  machines: { id: string; via: { relay: string; rtt_ms: number }[] }[] = [];

  make = (): MiniHubSocket => {
    const s = new MiniHubSocket(this);
    this.sockets.push(s);
    return s;
  };
  get live(): MiniHubSocket { return this.sockets.at(-1)!; }
  announce(): void {
    this.live.text({ t: "presence", machines: this.machines.map((m) => ({ id: m.id, state: "online", since_ms: 1, via: m.via, relays: true })) });
  }
  async received(socket: MiniHubSocket, data: string | Uint8Array): Promise<void> {
    if (typeof data === "string") {
      const m = JSON.parse(data);
      if (m.t === "login") {
        socket.text({ t: "welcome", account: m.account, id: m.id, chain_seq: 1 });
        this.announce();
      }
      return;
    }
    const frame = decodeFrame(data);
    if (frame.type === "ping") return socket.frame({ type: "pong", nonce: frame.nonce });
    if (frame.type === "open") {
      // Production: hub carries no channels (4426).
      queueMicrotask(() => socket.frame({ type: "close", ch: frame.ch, code: 4426, reason: "channels go through a relay" }));
    }
  }
}

class MiniHubSocket {
  binaryType = "blob";
  readyState = 1;
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: { code?: number; reason?: string }) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  readonly nonce = crypto.getRandomValues(new Uint8Array(32));
  constructor(private readonly hub: MiniHubLink) {
    queueMicrotask(() => this.text({ t: "challenge", nonce: hex(this.nonce), hub: ORIGIN, version: 1 }));
  }
  text(v: unknown): void { this.onmessage?.({ data: JSON.stringify(v) }); }
  frame(f: Frame): void { this.onmessage?.({ data: encodeFrame(f).slice().buffer }); }
  send(data: string | Uint8Array): void { void this.hub.received(this, data); }
  close(code = 1000): void { this.readyState = 3; this.onclose?.({ code }); }
}

interface HarnessOptions {
  relays?: RelayEntry[];
  now?: () => number;
  useRealTicketHttp?: boolean;
  renewTimeoutMs?: number;
  fetchImpl?: (input: string, init?: RequestInit) => Promise<Response>;
}

async function setupHarness(t: { after(fn: () => void): void }, opts: HarnessOptions = {}) {
  const http = new MiniHubHttp();
  const api = new HubApi("https://hub.test", http.fetch);
  const store = new MemoryKeyStore();
  const account = await CloudAccount.open(api, { account: "a-test", token: "login-tok", expiresMs: Date.now() + 60_000 }, store, { origin: ORIGIN });
  await account.createGenesis(false);

  const hub = new MiniHubLink();
  hub.device = account.deviceId;
  hub.deviceSignKey = account.keys.signPublic;
  const entries = opts.relays ?? [RELAY1];
  const relayMap = new Map<string, EnforcingRelay>();
  for (const r of entries) {
    const relay = new EnforcingRelay(r.id, r.origin);
    relay.device = account.deviceId;
    relay.deviceSignKey = account.keys.signPublic;
    relayMap.set(r.id, relay);
  }
  const relay = relayMap.get(entries[0]!.id)!;

  const enrollHost = async (id: string, onRelays: string[] = [entries[0]!.id]) => {
    const sends: Record<string, (f: Frame) => void> = {};
    for (const rid of onRelays) {
      const r = relayMap.get(rid)!;
      sends[rid] = (f) => queueMicrotask(() => r.live.frame(f));
    }
    const agent = await MiniAgent.create(id, account.account, sends);
    for (const rid of onRelays) relayMap.get(rid)!.agents.set(id, agent);
    const code = await account.startEnrollment();
    const token = [...http.enrollments.keys()].at(-1)!;
    const proof = await enrollProof(code, account.account, id, agent.sign.publicKey, agent.dh.publicKey);
    http.enrollments.set(token, { device: account.deviceId, machine: id, sign: agent.sign.publicKey, dh: agent.dh.publicKey, proof });
    await account.completeEnrollment(code, undefined, 5, undefined, { writable: true });
    hub.machines.push({ id, via: onRelays.map((rid) => ({ relay: rid, rtt_ms: 1 })) });
    return agent;
  };

  await enrollHost("m-1", entries.map((e) => e.id));
  const link = new HubLink({
    url: "wss://hub.test/v1/client",
    origin: ORIGIN,
    account: account.account,
    deviceId: account.deviceId,
    token: () => account.session.token,
    signKey: account.keys.sign.privateKey,
    makeSocket: hub.make,
    random: () => 0,
  });
  t.after(() => link.stop());
  link.start();
  await link.waitOpen(10_000);

  let ticketSeq = 0;
  let ticketCalls = 0;
  let allowedPeers = ["m-1"];
  let nextTicketError: (() => Promise<never> | never) | null = null;
  let holdTicket: ((release: () => void) => void) | null = null;
  const dir: RelayDirectory = {
    relays: entries,
    limit: entries.length,
    accountSet: entries.map((e) => ({ id: e.id, lastUsedMs: Date.now() })),
    emergency: [],
    agents: {},
    throttled: false,
  };

  const makeTicketResponse = (ids: string[], peers: readonly string[] = allowedPeers) => ({
    tickets: ids.map((id) => {
      const r = relayMap.get(id)!;
      const ticket = `TICKET-${id}-${++ticketSeq}`;
      r.ticketPeers.set(ticket, new Set(peers));
      return { relay: id, origin: r.origin, ticket, expiresMs: (opts.now ?? Date.now)() + 900_000, emergency: false, throttled: false };
    }),
    errors: [],
  });

  const poolApi = opts.useRealTicketHttp
    ? {
        relays: async () => structuredClone(dir),
        relayTickets: (token: string, ids: string[]) => api.relayTickets(token, ids),
      }
    : {
        relays: async () => structuredClone(dir),
        relayTickets: async (_token: string, ids: string[]) => {
          ticketCalls++;
          const snapshotPeers = [...allowedPeers];
          if (holdTicket) {
            const hook = holdTicket;
            holdTicket = null;
            await new Promise<void>((resolve) => hook(resolve));
          }
          if (nextTicketError) {
            const fail = nextTicketError;
            nextTicketError = null;
            return await fail();
          }
          return makeTicketResponse(ids, snapshotPeers);
        },
      };

  const pool = new RelayPool({
    api: poolApi as never,
    account,
    storage: null,
    now: opts.now,
    fetchImpl: opts.fetchImpl ?? (async () => new Response(null, { status: 204 })),
    makeLink: (entry, ticket) =>
      new RelayLink({
        relay: entry.id,
        origin: entry.origin,
        account: account.account,
        deviceId: account.deviceId,
        signKey: account.keys.sign.privateKey,
        ticket,
        now: opts.now,
        renewTimeoutMs: opts.renewTimeoutMs,
        makeSocket: relayMap.get(entry.id)!.make as never,
      }),
  });
  t.after(() => pool.stop());

  return {
    http,
    api,
    account,
    hub,
    link,
    relay,
    relayMap,
    pool,
    enrollHost,
    dir,
    makeTicketResponse,
    get ticketCalls() { return ticketCalls; },
    setAllowedPeers(peers: string[]) { allowedPeers = peers; },
    setNextTicketError(fn: (() => Promise<never> | never) | null) { nextTicketError = fn; },
    setHoldTicket(fn: ((release: () => void) => void) | null) { holdTicket = fn; },
  };
}

test("new device added after browser signed into relay: waits for ticket_ok before retrying OPEN, fetches 1 extra ticket, no refusal flash", async (t) => {
  const h = await setupHarness(t);

  // Connect m-1 -> open link on r-1 with TICKET-r-1-1 (peers = [m-1]).
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();
  assert.equal(h.ticketCalls, 1);

  // Enroll m-2 after browser signed in.
  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1", "m-2"]);
  h.hub.announce();

  // Hold ticket_ok to prove OPEN is NOT sent before the relay confirms the renewed ticket.
  let releaseTicketOk: (() => void) | null = null;
  h.relay.holdRenew = (release) => { releaseTicketOk = release; };

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  const seenRefusals: unknown[] = [];
  ch2.onStatus(() => {
    if (ch2.refusal) seenRefusals.push(ch2.refusal);
  });

  const opening = ch2.ensure();
  await until(() => releaseTicketOk !== null, "ticket renewal sent to relay");
  assert.deepEqual(h.relay.opens.filter((o) => o.machine === "m-2"), [{ machine: "m-2", allowed: false }], "second OPEN waits for ticket_ok");
  releaseTicketOk!();
  await opening;

  assert.equal(ch2.status, "open");
  assert.equal(ch2.refusal, null);
  assert.deepEqual(seenRefusals, [], "UI never flashes refused");
  assert.equal(h.ticketCalls, 2, "at most one extra ticket fetched");
  assert.equal(h.relay.renews.length, 1);
  const idxOk = h.relay.events.findIndex((e) => e.startsWith("ticket_ok:"));
  const idxOpenOk = h.relay.events.indexOf("open:m-2:ok");
  assert.ok(idxOk !== -1 && idxOpenOk > idxOk, `OPEN sent only after ticket_ok (${h.relay.events.join(" -> ")})`);
  const res = await tunnelTransport(ch2).fetch(new Request("http://machine/api/ping", { method: "POST", body: "hi" }));
  assert.deepEqual(await res.json(), { id: "m-2", path: "/api/ping", body: "hi" });
});

test("device still not in fresh ticket: reports refusal, logs raw relay reason, and stops requesting tickets on automatic retries until Try again", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  await h.enrollHost("m-2");
  // m-2 is genuinely NOT allowed even in fresh tickets (e.g. limited device / removed).
  h.setAllowedPeers(["m-1"]);
  h.hub.announce();

  const since = connLog.events().at(-1)?.seq ?? 0;
  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());

  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
  assert.deepEqual(ch2.refusal, { kind: "notAccepted", by: "relay", why: "the ticket does not name that device" });
  assert.equal(h.ticketCalls, 2, "initial ticket + 1 forced refresh");

  // Connection log retains the relay's constant reason ("the ticket does not name that device").
  const exported = logText(connLog.events().filter((e) => e.seq > since), { build: "b", userAgent: "", loadedAt: 0, exportedAt: 0, network: {}, filter: "all", total: 0 });
  assert.ok(exported.includes("the ticket does not name that device"), "raw relay reason kept in connection log");

  // ModeController automatic retries must NOT ask Hub for more tickets while persistently refused.
  const transport = new SwitchingTransport({ live: tunnelTransport(ch2), offline: tunnelTransport(ch2) }, "offline");
  let autoTries = 0;
  ch2.onStatus((s) => { if (s === "connecting") autoTries++; });
  const controller = new ModeController({ link: h.link, channel: ch2, machine: "m-2", transport, downMs: 20, retryMs: () => 5, relayOnline: () => h.pool.online("m-2"), resume: () => () => undefined });
  t.after(() => controller.stop());
  controller.start();
  await until(() => autoTries >= 4, "automatic backoff retries ran");
  assert.equal(h.ticketCalls, 2, "0 extra tickets requested across automatic retries");
  assert.equal(ch2.refusal?.kind, "notAccepted");

  // Now the user fixes access and clicks "Try again" -> fetches one fresh ticket and connects!
  h.setAllowedPeers(["m-1", "m-2"]);
  ch2.retryWithFreshTicket();
  controller.poke();
  await until(() => transport.current === "live" && ch2.status === "open", "connected after Try again");
  assert.equal(h.ticketCalls, 3, "Try again requested 1 fresh ticket");
  assert.equal(ch2.refusal, null);
});

test("two devices refused simultaneously on the same relay share one ticket refresh", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();
  assert.equal(h.ticketCalls, 1);

  await h.enrollHost("m-2");
  await h.enrollHost("m-3");
  h.setAllowedPeers(["m-1", "m-2", "m-3"]);
  h.hub.announce();

  // Hold the single ticket fetch so both devices are guaranteed in-flight together.
  let releaseTicket: (() => void) | null = null;
  h.setHoldTicket((release) => { releaseTicket = release; });

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  const ch3 = new MachineChannel(h.link, h.account, "m-3", { relays: h.pool });
  t.after(() => { ch2.close(); ch3.close(); });

  const p2 = ch2.ensure();
  const p3 = ch3.ensure();
  await until(() => releaseTicket !== null, "coalesced ticket request started");
  // Wait a tick so both OPENs have received 4403 and joined the refresh.
  await new Promise((r) => setTimeout(r, 15));
  releaseTicket!();
  await Promise.all([p2, p3]);

  assert.equal(ch2.status, "open");
  assert.equal(ch3.status, "open");
  assert.equal(h.ticketCalls, 2, "only 1 refresh ticket for both machines combined");
  assert.equal(h.relay.renews.length, 1, "only 1 renew frame sent to relay");
});

test("ticket refresh failures (network error, 429 with cooldown, 5xx) do not falsely report notAccepted or bench the relay", async (t) => {
  let clock = 1_760_000_000_000;
  const h = await setupHarness(t, { now: () => clock });
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  await h.enrollHost("m-2");
  h.hub.announce();
  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());

  // 1. Network error (offline)
  h.setNextTicketError(() => { throw new TypeError("Failed to fetch"); });
  await assert.rejects(ch2.ensure(), /Failed to fetch/);
  assert.equal(ch2.refusal, null, "network error does not falsely report notAccepted");
  assert.equal(h.pool.failure("r-1"), null, "Hub network error does not blame the relay");

  // 2. 5xx from Hub
  h.setNextTicketError(() => { throw new HubApiError(503, "unavailable", "hub temporarily unavailable"); });
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof HubApiError && e.status === 503);
  assert.equal(ch2.refusal, null, "5xx does not falsely report notAccepted");
  assert.equal(h.pool.failure("r-1"), null);

  // 3. 429 from Hub -> respects retryAfterMs cooldown without hitting Hub again during cooldown
  const callsBefore429 = h.ticketCalls;
  h.setNextTicketError(() => { throw new HubApiError(429, "rate", "rate limited", { retryAfterMs: 25_000 }); });
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof HubApiError && e.status === 429);
  assert.equal(ch2.refusal, null, "429 does not falsely report notAccepted");
  assert.equal(h.ticketCalls, callsBefore429 + 1);

  // Immediate retry during 429 cooldown makes 0 Hub calls (local throttle, not HubApiError)
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof RelayTicketThrottled && e.reason === "rate_limit");
  assert.equal(h.ticketCalls, callsBefore429 + 1, "cooldown suppressed Hub call");
  assert.equal(ch2.refusal, null);

  // Even after the 25 s 429 cooldown passes, the 3/60 s cap still throttles without falsely reporting notAccepted.
  clock += Math.max(25_000, RATE_LIMIT_COOLDOWN_MS) + 1;
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof RelayTicketThrottled && e.reason === "cap");
  assert.equal(h.ticketCalls, callsBefore429 + 1, "60 s cap suppressed Hub call");
  assert.equal(ch2.refusal, null, "cap after transient failures never falsely reports notAccepted");

  // Once the 60 s window elapses, refresh succeeds and connects.
  clock += FORCED_TICKET_WINDOW_MS;
  h.setAllowedPeers(["m-1", "m-2"]);
  await ch2.ensure();
  assert.equal(ch2.status, "open");
  assert.equal(h.ticketCalls, callsBefore429 + 2);
});

test("ticket refresh on 401 session expired: auto-renews session and connects; if renew fails, propagates 401 without notAccepted", async (t) => {
  const h = await setupHarness(t, { useRealTicketHttp: true });
  let ticketHttpCalls = 0;
  let ticketSeq = 0;
  let allowedPeers = ["m-1"];
  let expireFirstRefresh = false;
  let expiredToken = "";

  h.http.relayTicketHandler = ({ token, relays }) => {
    ticketHttpCalls++;
    if (expireFirstRefresh && token === expiredToken) {
      return new Response(JSON.stringify({ error: "unauthorized", message: "session expired" }), { status: 401, headers: { "content-type": "application/json" } });
    }
    return new Response(
      JSON.stringify({
        tickets: relays.map((id) => {
          const ticket = `TICKET-${id}-${++ticketSeq}`;
          h.relay.ticketPeers.set(ticket, new Set(allowedPeers));
          return { relay: id, origin: RELAY1.origin, ticket, expires_ms: Date.now() + 900_000, emergency: false, throttled: false };
        }),
        errors: [],
      }),
      { status: 200, headers: { "content-type": "application/json" } },
    );
  };

  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  // Case A: 401 triggers HubApi session renew, retry succeeds, channel opens.
  await h.enrollHost("m-2");
  allowedPeers = ["m-1", "m-2"];
  h.hub.announce();
  expiredToken = h.account.session.token;
  expireFirstRefresh = true;

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  await ch2.ensure();
  assert.equal(ch2.status, "open");
  assert.notEqual(h.account.session.token, expiredToken, "device session was renewed on 401");
  assert.equal(ch2.refusal, null);

  // Case B: 401 when session renewal itself is refused -> propagates 401, never reports notAccepted.
  await h.enrollHost("m-3");
  h.hub.announce();
  expiredToken = h.account.session.token;
  h.http.refuseSessionRenew = true;
  const ch3 = new MachineChannel(h.link, h.account, "m-3", { relays: h.pool });
  t.after(() => ch3.close());
  await assert.rejects(ch3.ensure(), (e: unknown) => e instanceof HubApiError && e.status === 401);
  assert.equal(ch3.refusal, null, "expired session does not report device notAccepted");
  assert.ok(ticketHttpCalls >= 3);
});

test("onlyRelay move refreshes stale ticket on target relay and moves cleanly without disturbing refusal state", async (t) => {
  let allowR2Ping = false;
  const h = await setupHarness(t, {
    relays: [RELAY1, RELAY2],
    // Keep r-2 unmeasured during the initial connect so m-2 deterministically lands on r-1 instead of racing ping jitter.
    fetchImpl: async (input) => new Response(null, { status: !allowR2Ping && input.startsWith("https://r-2.test/") ? 503 : 204 }),
  });
  // Open both r-1 and r-2 while only m-1 exists (so r-2 holds an open link with peers = [m-1]).
  const r2 = h.relayMap.get("r-2")!;
  await h.pool.ready();
  await h.pool.link(RELAY2);
  assert.equal(r2.sockets.length, 1);

  // Now m-2 joins; m-2 initially connects over r-1 (which gets a fresh ticket including m-2).
  await h.enrollHost("m-2", ["r-1", "r-2"]);
  h.setAllowedPeers(["m-1", "m-2"]);
  h.hub.announce();

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  await ch2.ensure();
  assert.equal(ch2.route?.kind === "relay" ? ch2.route.relay.id : null, "r-1");

  // Auto-failback moves ch2 onto r-2 via onlyRelay="r-2" (r-2 still holds the old [m-1] ticket!).
  allowR2Ping = true;
  const moved = await ch2.move(new Set(["r-1"]), "r-2");
  assert.equal(moved, true, "onlyRelay move refreshed r-2 ticket and succeeded");
  assert.equal(ch2.route?.kind === "relay" ? ch2.route.relay.id : null, "r-2");
  assert.equal(r2.renews.length, 1, "r-2 renewed once on its open link");
  assert.equal(ch2.refusal, null);
});

test("per-relay forced refresh cap (3 per 60 s) stops Hub flooding even on repeated Try again", async (t) => {
  let clock = 1_760_000_000_000;
  const h = await setupHarness(t, { now: () => clock });
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();
  assert.equal(h.ticketCalls, 1);

  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1"]);
  h.hub.announce();

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());

  for (let i = 0; i < FORCED_TICKET_LIMIT + 3; i++) {
    ch2.retryWithFreshTicket();
    await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
  }
  assert.equal(h.ticketCalls, 1 + FORCED_TICKET_LIMIT, `capped at ${FORCED_TICKET_LIMIT} forced refreshes per 60 s`);

  // Once the 60 s rolling window moves on, Try again works again.
  clock += FORCED_TICKET_WINDOW_MS + 1;
  h.setAllowedPeers(["m-1", "m-2"]);
  ch2.retryWithFreshTicket();
  await ch2.ensure();
  assert.equal(ch2.status, "open");
  assert.equal(h.ticketCalls, 1 + FORCED_TICKET_LIMIT + 1);
});

test("proactive onHostAdded renews open relay links so switching to a newly joined device succeeds on first OPEN (0 4403s)", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();
  assert.equal(h.ticketCalls, 1);

  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1", "m-2"]);
  h.hub.announce();

  // Trigger the proactive host-added hook (called by HubShell.sync() on account.onChange).
  h.pool.onHostAdded();
  await until(() => h.relay.events.some((e) => e.startsWith("ticket_ok:")), "proactive renewal confirmed");
  assert.equal(h.ticketCalls, 2);

  // Switching to m-2 now succeeds on the very first OPEN with zero 4403s and zero extra tickets.
  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  await ch2.ensure();
  assert.equal(ch2.status, "open");
  assert.equal(h.ticketCalls, 2);
  assert.deepEqual(h.relay.opens.filter((o) => o.machine === "m-2"), [{ machine: "m-2", allowed: true }]);
});

test("no leaks when channel closes or pool stops mid-refresh or mid-ticket_ok", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1", "m-2"]);
  h.hub.announce();

  // 1. Channel closed (user switched away) while waiting for Hub ticket -> no retry OPEN sent after close.
  let releaseTicket: (() => void) | null = null;
  h.setHoldTicket((release) => { releaseTicket = release; });
  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  const p2 = ch2.ensure();
  await until(() => releaseTicket !== null, "ticket refresh in flight");
  ch2.close();
  releaseTicket!();
  await assert.rejects(p2, /no longer open on this page/);
  assert.equal(ch2.status, "idle");
  assert.equal(h.relay.opens.filter((o) => o.machine === "m-2").length, 1, "no OPEN sent after channel closed");

  // 2. Pool stopped (page closed / sign-out) while waiting for ticket_ok -> waiter rejects immediately and clears timers.
  const openLink = h.pool.openLinks()[0]!;
  let held = false;
  h.relay.holdRenew = () => { held = true; };
  const pendingRenew = openLink.renew("TICKET-r-1-1", 60_000);
  await until(() => held, "renew in flight");
  h.pool.stop();
  await assert.rejects(pendingRenew, /done|connection to the relay was lost/);
  assert.equal(openLink.state, "closed");
});

test("relay disconnects mid-refresh and another device reconnects first -> refused device still connects with new ticket, no false refusal", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();
  assert.equal(h.ticketCalls, 1);

  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1", "m-2"]);
  h.hub.announce();

  // Hold m-2's fresh ticket fetch mid-flight.
  let releaseTicket: (() => void) | null = null;
  h.setHoldTicket((release) => { releaseTicket = release; });

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  const opening2 = ch2.ensure();
  await until(() => releaseTicket !== null, "m-2 ticket refresh in flight");

  // While m-2 is waiting for the new ticket, the old relay socket drops and m-1 reconnects first!
  h.relay.live.close(1006, "network switch");
  const reconnect1 = ch1.ensure();
  await new Promise((r) => setTimeout(r, 20));
  releaseTicket!();

  await Promise.all([reconnect1, opening2]);
  assert.equal(ch2.status, "open", "m-2 connects on the new relay link");
  assert.equal(ch2.refusal, null, "no false notAccepted");
  assert.equal(ch1.status, "open");
});

test("Hub refuses ticket renewal -> cached ticket is dropped so reconnecting after drop must ask Hub again and fails", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();
  assert.equal(h.ticketCalls, 1);

  await h.enrollHost("m-2");
  h.hub.announce();

  // Hub refuses the forced renewal (403).
  h.setNextTicketError(() => { throw new HubApiError(403, "denied", "device removed"); });
  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof HubApiError && e.status === 403);
  assert.equal(h.ticketCalls, 2);

  // Now the old relay link drops and m-1 tries to reconnect; Hub keeps refusing (403).
  // Security boundary: cached old ticket MUST be gone so reconnecting MUST ask Hub and MUST fail.
  h.relay.live.close(1006, "dropped");
  h.setNextTicketError(() => { throw new HubApiError(403, "denied", "device removed"); });
  await assert.rejects(ch1.ensure(), "cannot re-dial relay with stale cached ticket after Hub refused renewal");
  assert.equal(h.ticketCalls, 3, "reconnect asked Hub again instead of reusing stale cached ticket");

  // Also verify routine renewOpen (triggered via wake() with <5 min left) drops cached ticket before asking Hub.
  let clock = 1_760_000_000_000;
  const h2 = await setupHarness(t, { now: () => clock });
  const ch1b = new MachineChannel(h2.link, h2.account, "m-1", { relays: h2.pool });
  t.after(() => ch1b.close());
  await ch1b.ensure();
  assert.equal(h2.ticketCalls, 1);
  clock += 11 * 60_000;
  h2.setNextTicketError(() => { throw new HubApiError(403, "denied", "device removed"); });
  h2.pool.wake();
  await until(() => h2.ticketCalls === 2, "wake triggered renewOpen");
  h2.relay.live.close(1006, "dropped");
  h2.setNextTicketError(() => { throw new HubApiError(403, "denied", "device removed"); });
  await assert.rejects(ch1b.ensure(), "cannot re-dial with stale cached ticket after routine renewOpen failed");
  assert.equal(h2.ticketCalls, 3, "reconnect after failed renewOpen asked Hub again");
});

test("bad_ticket and ticket_ok timeout do not report notAccepted, clean timers, and record only 1 relay failure across 3 coalesced waiters", async (t) => {
  const h = await setupHarness(t, { renewTimeoutMs: 50 });
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();
  const openLink = h.pool.openLinks()[0]!;

  await h.enrollHost("m-2");
  await h.enrollHost("m-3");
  await h.enrollHost("m-4");
  h.setAllowedPeers(["m-1", "m-2", "m-3", "m-4"]);
  h.hub.announce();

  // Part A: bad_ticket from relay -> rejects cleanly without reporting notAccepted or benching relay.
  h.relay.rejectNextRenew = true;
  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  await assert.rejects(ch2.ensure(), /ticket rejected/);
  assert.equal(ch2.refusal, null, "bad_ticket does not falsely report notAccepted");
  assert.equal(openLink.pendingRenewCount, 0, "bad_ticket cleared renew waiter & timer");
  assert.equal(h.pool.usable("r-1"), true);

  // Part B: 3 devices share 1 timed-out ticket renewal -> relay failure counted ONCE (not 3x), so relay stays usable.
  const ch3 = new MachineChannel(h.link, h.account, "m-3", { relays: h.pool });
  const ch4 = new MachineChannel(h.link, h.account, "m-4", { relays: h.pool });
  t.after(() => { ch3.close(); ch4.close(); });
  // Never answer ticket_ok -> triggers RelayTicketTimeout.
  h.relay.holdRenew = () => {};
  const results = await Promise.allSettled([ch2.ensure(), ch3.ensure(), ch4.ensure()]);
  for (const r of results) {
    assert.equal(r.status, "rejected");
    assert.ok(r.reason instanceof RelayTicketTimeout, `expected RelayTicketTimeout, got ${String(r.reason)}`);
  }
  assert.equal(ch2.refusal, null, "renewal timeout does not falsely report notAccepted");
  assert.equal(ch3.refusal, null);
  assert.equal(ch4.refusal, null);
  assert.equal(openLink.pendingRenewCount, 0, "timeout cleared renew waiter & timer");
  assert.equal(h.pool.usable("r-1"), true, "one timed-out renewal counts as 1 failure, not 3 (relay not benched)");
});

test("per-relay hourly cap (20 forced refreshes per hour) stops Hub requests on the 21st attempt, while normal 10m renewOpen does not consume it", async (t) => {
  let clock = 1_760_000_000_000;
  const h = await setupHarness(t, { now: () => clock, renewTimeoutMs: 25 });
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();
  assert.equal(h.ticketCalls, 1);

  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1"]);
  h.hub.announce();

  // Normal renewal via wake() when <5 min remain on the 15 min ticket must NOT consume the 20/hour forced cap.
  clock += 11 * 60_000;
  h.pool.wake();
  await until(() => h.ticketCalls === 2 && h.relay.events.some((e) => e.startsWith("ticket_ok:")), "normal wake renewal completed");

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());

  // Trigger 20 forced refreshes spread across >60s intervals (so the 3/60s cap does not trigger first),
  // mixing 5xx, bad_ticket, confirmation timeout, and still-refused refreshes — all count toward 20/hour.
  const startCalls = h.ticketCalls;
  for (let i = 0; i < FORCED_TICKET_HOURLY_LIMIT; i++) {
    clock += 65_000; // advance past 60s window, staying within 1 hour (20 * 65s = ~21.7 min)
    ch2.retryWithFreshTicket();
    if (i === 1) {
      h.relay.rejectNextRenew = true;
      await assert.rejects(ch2.ensure(), /ticket rejected/);
    } else if (i === 2) {
      h.relay.holdRenew = () => {};
      await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof RelayTicketTimeout);
    } else if (i % 4 === 0) {
      h.setNextTicketError(() => { throw new HubApiError(503, "unavailable", "hub down"); });
      await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof HubApiError && e.status === 503);
    } else {
      await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
    }
  }
  assert.equal(h.ticketCalls, startCalls + FORCED_TICKET_HOURLY_LIMIT, "normal renewal did not reduce the 20/hour forced quota");

  // 21st forced refresh within the same hour MUST NOT hit Hub!
  clock += 65_000;
  ch2.retryWithFreshTicket();
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
  assert.equal(h.ticketCalls, startCalls + FORCED_TICKET_HOURLY_LIMIT, "21st forced refresh within 1 hour made 0 Hub requests");
});

test("four genuinely refused devices opened sequentially within 60 s all report notAccepted immediately", async (t) => {
  let clock = 1_760_000_000_000;
  const h = await setupHarness(t, { now: () => clock });
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  // Four hosts enrolled, none accepting this browser (e.g. limited browser).
  for (const id of ["m-2", "m-3", "m-4", "m-5"]) await h.enrollHost(id);
  h.setAllowedPeers(["m-1"]);
  h.hub.announce();

  for (const id of ["m-2", "m-3", "m-4", "m-5"]) {
    const ch = new MachineChannel(h.link, h.account, id, { relays: h.pool });
    t.after(() => ch.close());
    await assert.rejects(ch.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay", `${id} reports ChannelRefused`);
    assert.deepEqual(ch.refusal, { kind: "notAccepted", by: "relay", why: "the ticket does not name that device" }, `${id} sets refusal for banner + Try again button`);
  }
  assert.equal(h.ticketCalls, 2, "only 1 forced refresh for all 4 refused devices at the same chainSeq");
});

test("new device joins while a ticket renewal is already in flight -> does not settle for the stale in-flight ticket", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  // Start a renewal while only m-1 and m-2 exist (m-3 has NOT joined yet!).
  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1", "m-2"]);
  h.hub.announce();

  let releaseFirstRefresh: (() => void) | null = null;
  h.setHoldTicket((release) => { releaseFirstRefresh = release; });

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  const p2 = ch2.ensure();
  await until(() => releaseFirstRefresh !== null, "first refresh (for chainSeq with m-2) is in flight");

  // While that first refresh is in flight, m-3 joins the account!
  await h.enrollHost("m-3");
  h.hub.announce();
  // The first in-flight response was already computed on Hub before m-3 joined;
  // only the SECOND ticket request includes m-3.
  const ch3 = new MachineChannel(h.link, h.account, "m-3", { relays: h.pool });
  t.after(() => ch3.close());
  const p3 = ch3.ensure();
  await new Promise((r) => setTimeout(r, 15));

  // Release the first in-flight ticket (contains only [m-1, m-2]), then Hub now issues [m-1, m-2, m-3] for subsequent requests.
  releaseFirstRefresh!();
  // Immediately update Hub's peer set for the second request (which m-3 must trigger after the stale one finishes).
  h.setAllowedPeers(["m-1", "m-2", "m-3"]);

  await Promise.all([p2, p3]);
  assert.equal(ch2.status, "open");
  assert.equal(ch3.status, "open", "m-3 fetched a newer ticket after the stale in-flight one finished");
  assert.equal(ch3.refusal, null);
  assert.equal(h.ticketCalls, 3, "initial + first refresh (pre-m-3) + second refresh (post-m-3)");
});

test("Try again preserves its refresh request when the relay drops before answering OPEN", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1"]);
  h.hub.announce();

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
  assert.equal(h.ticketCalls, 2);

  // Permissions now allow m-2 (without advancing chainSeq), user clicks Try again,
  // but the relay link drops before answering OPEN.
  h.setAllowedPeers(["m-1", "m-2"]);
  h.relay.dropNextOpen = true;
  ch2.retryWithFreshTicket();
  await assert.rejects(ch2.ensure());
  assert.equal(h.ticketCalls, 2, "dropped attempt did not reach Hub yet");

  // Next automatic retry still honors the Try again click, asks Hub, and connects.
  await ch2.ensure();
  assert.equal(ch2.status, "open", "automatic retry after drop refreshed ticket and connected");
  assert.equal(ch2.refusal, null);
  assert.equal(h.ticketCalls, 3);
});

test("Try again preserves its refresh request when the Hub answers 503 and connects on automatic retry after recovery", async (t) => {
  const h = await setupHarness(t);
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1"]);
  h.hub.announce();

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
  assert.equal(h.ticketCalls, 2);

  // User clicks Try again while the Hub transiently answers 503.
  h.setNextTicketError(() => { throw new HubApiError(503, "unavailable", "hub temporarily unavailable"); });
  ch2.retryWithFreshTicket();
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof HubApiError && e.status === 503);
  assert.equal(h.ticketCalls, 3);

  // Hub recovers and now allows m-2 (same chainSeq): automatic retry asks Hub again and connects.
  h.setAllowedPeers(["m-1", "m-2"]);
  await ch2.ensure();
  assert.equal(ch2.status, "open", "automatic retry after 503 refreshed ticket and connected");
  assert.equal(ch2.refusal, null);
  assert.equal(h.ticketCalls, 4);
});

test("4th Try again within 60 s marks refusal throttled with 0 Hub requests, then auto-retries and clears throttled once the window opens", async (t) => {
  let clock = 1_760_000_000_000;
  const h = await setupHarness(t, { now: () => clock });
  const ch1 = new MachineChannel(h.link, h.account, "m-1", { relays: h.pool });
  t.after(() => ch1.close());
  await ch1.ensure();

  await h.enrollHost("m-2");
  h.setAllowedPeers(["m-1"]);
  h.hub.announce();

  const ch2 = new MachineChannel(h.link, h.account, "m-2", { relays: h.pool });
  t.after(() => ch2.close());

  // First 3 forced refreshes hit Hub and are NOT throttled.
  for (let i = 0; i < FORCED_TICKET_LIMIT; i++) {
    ch2.retryWithFreshTicket();
    await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
    assert.equal(ch2.refusal?.kind, "notAccepted");
    assert.equal(ch2.refusal?.kind === "notAccepted" ? ch2.refusal.throttled : undefined, undefined, `attempt ${i + 1} is not throttled`);
  }
  assert.equal(h.ticketCalls, 1 + FORCED_TICKET_LIMIT);

  // 4th Try again within 60 s: 0 Hub requests, refusal carries throttled=true.
  ch2.retryWithFreshTicket();
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
  assert.equal(h.ticketCalls, 1 + FORCED_TICKET_LIMIT, "4th click makes 0 Hub requests");
  assert.equal(ch2.refusal?.kind === "notAccepted" && ch2.refusal.throttled === true, true, "refusal marked throttled");

  // Automatic retry while still inside the 60 s window: still 0 Hub requests, still throttled.
  clock += 10_000;
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
  assert.equal(h.ticketCalls, 1 + FORCED_TICKET_LIMIT, "automatic retry inside window makes 0 Hub requests");
  assert.equal(ch2.refusal?.kind === "notAccepted" && ch2.refusal.throttled === true, true, "remains throttled inside window");

  // Once 60 s elapses, automatic retry (without another Try again click) actually asks Hub and restores non-throttled refusal.
  clock += FORCED_TICKET_WINDOW_MS;
  await assert.rejects(ch2.ensure(), (e: unknown) => e instanceof ChannelRefused && e.by === "relay");
  assert.equal(h.ticketCalls, 1 + FORCED_TICKET_LIMIT + 1, "automatic retry after 60 s asked Hub");
  assert.equal(ch2.refusal?.kind, "notAccepted");
  assert.equal(ch2.refusal?.kind === "notAccepted" ? ch2.refusal.throttled : undefined, undefined, "throttled cleared once a real try ran");
});
