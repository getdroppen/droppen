/*
 * The page's one connection to its hub: `/v1/client` (docs/hub-api/websocket.md).
 *
 * Text messages are the hub's control plane (docs/hub-api/websocket.md): the
 * sign-in challenge — answered with a `HubLogin` the device key signs, which
 * names the origin this page dialled, never the one the hub claims — then
 * presence, errors, the replies about stream subscriptions
 * (`stream_synced`, `stream_refused`) and a device's new mail (`mail`), handed
 * to {@link HubLink.onControl}. The account's chain, once subscribed to
 * (`chain_sub`), arrives as `chain` frames (`ch` 0, {@link HubLink.onChain}).
 * Binary messages are one frame each (`lib/e2e/frame.ts`), routed by `ch`: a
 * channel's `data`/`credit`/`close`, and a stream subscription's
 * `recs`/`head`/`gone`/`checkpoint`/`ephemeral` (`lib/hub/streams.ts`) — the
 * two share one counter, so a `ch` is never both.
 *
 * A channel goes through a relay when one can carry it; the hub carries it
 * otherwise, while it is configured to (`RH_HUB_CHANNEL_RELAY`, on by
 * default). Switched off, it answers an `OPEN` with `CLOSE`
 * {@link HUB_NO_CHANNELS}: the link remembers that
 * ({@link HubLink.carriesChannels}) until its next connection — a deploy may
 * flip the switch — so nothing asks it again meanwhile.
 *
 * The sign-in names this device's hub session, which must be a device
 * session of this very device (`HubApi.deviceSession`); a sign-in the hub
 * refuses (4401) renews the session once before the next try.
 *
 * It reconnects by itself, with full-jitter backoff (0.5 s doubling to 30 s,
 * reset once a connection has stayed up a while): a hub deploy closes every
 * socket with 1012, and the page should not notice more than a blip. Every
 * channel on a connection that went away is told so (a synthetic `close`
 * with {@link LINK_LOST}); channels re-handshake on the next connection.
 * While it waits out a backoff, {@link HubLink.retryAt} says when the next
 * try is, so the bar can say it rather than "connecting" all along.
 *
 * It pings every {@link HEARTBEAT_MS}, which the hub answers, and a
 * connection that has brought nothing at all for {@link SILENCE_MS} is taken
 * for dead and replaced — a socket a phone's network dropped without a word
 * (a half-open TCP connection) would otherwise sit "open" for minutes, with
 * every frame sent on it lost and every request over it waiting for nothing.
 * A beat that comes far later than due means this page's timers were held (a
 * background tab, a phone asleep): what was not heard meanwhile says nothing
 * about the connection, so it gets one more interval from then. The heartbeat
 * starts at the `welcome`; until then each connection has {@link SIGN_IN_MS}
 * to be signed in, or it is given up and the next one tried — a network that
 * went away between the challenge and the welcome leaves a socket that says
 * nothing and never closes.
 *
 * What the hub says of the machines ({@link HubLink.presence}) is kept across
 * connections, for display, but it is only *fresh* ({@link
 * HubLink.presenceFresh}) once the hub has said it on the connection now
 * signed in — the hub sends it right after its `welcome`, a moment later —
 * and while nothing makes that doubtful: after a late beat (the page was
 * away, and the socket may have died meanwhile) it is not, until the
 * connection answers again. What a page heard before a pause is not where
 * a machine is now: a channel is placed on fresh presence only
 * ({@link HubLink.waitPresence}). {@link HubLink.wake} is for the page coming
 * back (in view, online again): it reconnects at once rather than at the end
 * of a backoff that grew while it was away, or checks the connection now — or
 * gives up a sign-in that has hung since before the pause.
 */
import { decodeFrame, encodeAttestation, type Attestation, type Frame, fromHex, hex, signHubLogin } from "@/lib/e2e";
import { connLog, deltaOf, errorFields, type SampleFn } from "@/lib/connection-log";
import { ClockSkewBackoff, type ClockSkewInfo, parseWsClockSkew, watchClockJump } from "./clock-skew";
import { SocketLink, type SocketLike } from "./socket-link";

/** The monotonic clock round trips are measured on. */
const perf = () => performance.now();

export type PresenceState = "online" | "offline" | "unknown";
export type LinkState = "connecting" | "open" | "closed";

/** A relay a machine says it is signed in on, and its round trip to it (relay-and-plans §2.9: information, never authority). */
export interface Via {
  relay: string;
  rttMs: number | null;
}

/** What the hub says of a machine. */
export interface MachinePresence {
  state: PresenceState;
  sinceMs: number;
  /** The relays it is on (empty: none, or an agent from before relays). */
  via: Via[];
  /** Whether its agent attaches to relays at all (`false`: too old to be reached; `undefined`: not said yet). */
  relays?: boolean;
}

/** The close a channel hears when the connection under it went away. */
export const LINK_LOST = 4410;

/** The hub's close for an `OPEN` while it carries no channels (`RH_HUB_CHANNEL_RELAY=off`): channels go through a relay. */
export const HUB_NO_CHANNELS = 4426;

/** The frame types routed to a `ch`'s owner; anything else on a `ch` is dropped. */
const ROUTED = new Set<Frame["type"]>(["data", "credit", "close", "recs", "head", "gone", "checkpoint", "ephemeral"]);

const BACKOFF_MIN = 500;
const BACKOFF_MAX = 30_000;
const STABLE_MS = 30_000;
/** How often the page pings the hub (it answers every ping). */
export const HEARTBEAT_MS = 10_000;
/** No message at all from the hub for this long, and the connection is taken for dead. */
export const SILENCE_MS = 25_000;
/**
 * How long a wake-up ping (`wake`) has to be answered before the connection is
 * replaced. A phone's pause can leave a socket that looks open and carries
 * nothing; waiting the whole {@link SILENCE_MS} for a connection the page has
 * just come back to is what made every wake cost tens of seconds.
 */
export const WAKE_PROBE_MS = 2_000;
/**
 * How long a connection has, from the dial, to be signed in (the hub's
 * `welcome`) before it is given up and the next one tried: the heartbeat that
 * finds a dead connection only starts at the welcome. As long as a caller of
 * {@link HubLink.waitOpen} waits, so a slow network that is still getting
 * there is not cut off sooner than that.
 */
export const SIGN_IN_MS = 15_000;
/** The hub's close for a refused sign-in (a bad or expired session among other things). */
export const SIGN_IN_REFUSED = 4401;
/** At most one session renewal per this long for refused sign-ins. */
const RENEW_EVERY_MS = 30_000;

export interface LinkOptions {
  /** `wss://hub/v1/client`. */
  url: string;
  /** The origin sign-ins name (the page's own hub, `wss://hub`). */
  origin: string;
  account: string;
  deviceId: string;
  /** This device's session token (asked for at each sign-in: it is renewed as it goes). */
  token: string | (() => string);
  signKey: CryptoKey;
  /** Renew the device session (after the hub refused a sign-in with 4401). */
  renew?: () => Promise<void>;
  /** The account's stop (`AccountLife.signal`): the link stops with it, for good — no connection, no frame after. */
  signal?: AbortSignal;
  makeSocket?: (url: string) => SocketLike;
  random?: () => number;
  now?: () => number;
  /** Monotonic clock for wall-clock jump detection during `clock_skew` backoff; `performance.now` by default. */
  mono?: () => number;
  /** Polling interval (ms) for clock-jump detection during `clock_skew` backoff; 10 s by default. */
  clockJumpCheckMs?: number;
  /** Drift threshold (ms) for clock-jump detection; 15 s by default. */
  clockJumpThresholdMs?: number;
  /** {@link HEARTBEAT_MS} and {@link SILENCE_MS} unless a test says otherwise. */
  heartbeatMs?: number;
  silenceMs?: number;
  /** How long a connection must keep answering to reset the backoff; 30 s unless a test says otherwise. */
  stableMs?: number;
  /** How long the wake-up ping waits for an answer; {@link WAKE_PROBE_MS} unless a test says otherwise. */
  probeMs?: number;
  /** How long a connection has to be signed in; {@link SIGN_IN_MS} unless a test says otherwise. */
  signInMs?: number;
}

type Listener<T> = (value: T) => void;

export class HubLink extends SocketLink<LinkState> {
  /** The last close code from the hub (4401: the sign-in was refused). */
  lastClose: number | null = null;
  readonly presence = new Map<string, MachinePresence>();
  /**
   * Whether the hub may carry a channel on this connection: `false` once it
   * answered an `OPEN` with {@link HUB_NO_CHANNELS}, until the next connection
   * signs in (a deploy may have turned relaying back on) or the page reloads.
   */
  carriesChannels = true;
  /**
   * When the next connection is tried (the page's clock, ms), while the link
   * waits out its backoff; `null` while a connection is being made, is open,
   * or the link is stopped.
   */
  retryAt: number | null = null;
  /** Latest `clock_skew` refusal from the hub while disconnected; cleared once a sign-in succeeds or another refusal replaces it. */
  clockSkew: ClockSkewInfo | null = null;
  /** Whether the hub last refused this connection with `error.code === "too_many_connections"`; cleared on `welcome` or any other close. */
  tooManyConnections = false;

  private stopped = true;
  private backoff = BACKOFF_MIN;
  private readonly clockSkewBackoff = new ClockSkewBackoff();
  private socketClockSkew: ClockSkewInfo | null = null;
  private socketTooManyConnections = false;
  private stopClockJump: (() => void) | null = null;
  private openedAt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  /** The deadline of the sign-in now in progress (from the dial to the `welcome`). */
  private signInTimer: ReturnType<typeof setTimeout> | null = null;
  private heartbeat: ReturnType<typeof setInterval> | null = null;
  private nonce = 0;
  /** When each ping still unanswered went (`perf`), for the connection log's round trips. */
  private readonly pings = new Map<number, number>();
  /** Connections tried since the page started this link, and when the one now being made started. */
  private attempt = 0;
  private dialledAt = 0;
  /** The connection log's sampler of the open connection. */
  private offSample: (() => void) | null = null;
  private lastRenewMs = 0;
  /** The hub said where the machines are on this connection. */
  private presenceHeard = false;
  /** A late beat: the page was away, and this connection may have died meanwhile — until it answers. */
  private doubted = false;
  /** Those waiting for presence to be fresh ({@link waitPresence}). */
  private readonly freshWaiters = new Set<() => void>();
  private readonly presenceListeners = new Set<Listener<Map<string, MachinePresence>>>();
  private readonly controlListeners = new Set<Listener<Record<string, unknown>>>();
  private readonly chainListeners = new Set<Listener<Uint8Array[]>>();
  private readonly retryListeners = new Set<Listener<number | null>>();
  private readonly clockSkewListeners = new Set<Listener<ClockSkewInfo | null>>();
  private readonly tooManyConnectionsListeners = new Set<Listener<boolean>>();

  constructor(private readonly opts: LinkOptions) {
    super();
    // The connection log never writes the account's or this device's id (`connection-log.ts`, PRIVACY).
    connLog.hide(opts.account);
    connLog.hide(opts.deviceId);
    opts.signal?.addEventListener("abort", () => this.stop(), { once: true });
  }

  start(): void {
    if (!this.stopped || this.opts.signal?.aborted) return;
    this.stopped = false;
    this.connect();
  }

  stop(): void {
    this.stopped = true;
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this.stopJumpWatch();
    this.clockSkewBackoff.reset();
    this.socketClockSkew = null;
    this.socketTooManyConnections = false;
    this.setTooManyConnections(false);
    this.setRetryAt(null);
    if (this.socket) this.logDrop(1000, "bye");
    this.socket?.close(1000, "bye");
    this.dropConnection();
  }

  /** The connection log's word for a connection this page let go of itself (`by: page`; one the hub or the network closed is `socket.onclose`'s). */
  private logDrop(code: number, reason: string): void {
    const now = this.now();
    connLog.emit("hub.close", {
      code,
      reason,
      by: "page",
      openMs: this.openedAt > 0 ? now - this.openedAt : null,
      heardMs: this.lastHeard > 0 ? now - this.lastHeard : null,
      attempt: this.attempt,
    });
  }

  /** Hear {@link retryAt} change: a backoff starts, or ends in a try. */
  onRetry(fn: Listener<number | null>): () => void {
    this.retryListeners.add(fn);
    return () => this.retryListeners.delete(fn);
  }

  private setRetryAt(at: number | null): void {
    if (this.retryAt === at) return;
    this.retryAt = at;
    for (const fn of [...this.retryListeners]) fn(at);
  }

  /** Hear {@link clockSkew} change: a `clock_skew` refusal landed or cleared. */
  onClockSkew(fn: Listener<ClockSkewInfo | null>): () => void {
    this.clockSkewListeners.add(fn);
    return () => this.clockSkewListeners.delete(fn);
  }

  private setClockSkew(info: ClockSkewInfo | null): void {
    if (this.clockSkew === info) return;
    if (this.clockSkew && info && this.clockSkew.serverTimeMs === info.serverTimeMs && this.clockSkew.offsetMs === info.offsetMs) return;
    this.clockSkew = info;
    for (const fn of [...this.clockSkewListeners]) fn(info);
  }

  /** Hear {@link tooManyConnections} change: a `too_many_connections` refusal landed or cleared. */
  onTooManyConnections(fn: Listener<boolean>): () => void {
    this.tooManyConnectionsListeners.add(fn);
    return () => this.tooManyConnectionsListeners.delete(fn);
  }

  private setTooManyConnections(next: boolean): void {
    if (this.tooManyConnections === next) return;
    this.tooManyConnections = next;
    for (const fn of [...this.tooManyConnectionsListeners]) fn(next);
  }

  private stopJumpWatch(): void {
    this.stopClockJump?.();
    this.stopClockJump = null;
  }

  onPresence(fn: Listener<Map<string, MachinePresence>>): () => void {
    this.presenceListeners.add(fn);
    return () => this.presenceListeners.delete(fn);
  }

  onControl(fn: Listener<Record<string, unknown>>): () => void {
    this.controlListeners.add(fn);
    return () => this.controlListeners.delete(fn);
  }

  /**
   * Chain entries the hub pushes (`chain` frames, after a `chain_sub`): the
   * account's new entries as they land, encoded, unverified.
   */
  onChain(fn: Listener<Uint8Array[]>): () => void {
    this.chainListeners.add(fn);
    return () => this.chainListeners.delete(fn);
  }

  /** Resolves once signed in (now, if already), rejects after `timeoutMs`. */
  waitOpen(timeoutMs = SIGN_IN_MS): Promise<void> {
    if (this.state === "open") return Promise.resolve();
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        off();
        connLog.emit("timeout", { timer: "waitOpen", limitMs: timeoutMs, on: "hub", state: this.state });
        reject(new Error("the hub is not reachable"));
      }, timeoutMs);
      const off = this.onState((s) => {
        if (s !== "open") return;
        clearTimeout(timer);
        off();
        resolve();
      });
    });
  }

  /**
   * Whether {@link presence} is what the hub says now: said on the connection
   * signed in now, and not put in doubt since by a pause the connection may
   * not have survived. Not before the first `presence` after a reconnect.
   */
  get presenceFresh(): boolean {
    return this.state === "open" && this.presenceHeard && !this.doubted;
  }

  /** Resolves `true` once presence is fresh (now, if it is), `false` if it is not after `timeoutMs`. */
  waitPresence(timeoutMs: number): Promise<boolean> {
    if (this.presenceFresh) return Promise.resolve(true);
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        this.freshWaiters.delete(check);
        resolve(this.presenceFresh);
      };
      const check = () => {
        if (this.presenceFresh) done();
      };
      const timer = setTimeout(done, timeoutMs);
      this.freshWaiters.add(check);
    });
  }

  private freshened(): void {
    for (const fn of [...this.freshWaiters]) fn();
  }

  /**
   * The page is back (in view again, online again, shown from the back-forward
   * cache): closed, connect now — not at the end of a backoff that grew while
   * it was away; open, ask it to prove it in {@link WAKE_PROBE_MS}: a beat
   * alone would let a socket that died in the pause stand for up to a whole
   * silence, which on a phone is what every return to the app cost. Still
   * signing in after longer than that probe allows, the connection is from
   * before the pause and given up now: a fresh one is the quicker way in than
   * the rest of its deadline. One dialled a moment ago (the page coming back
   * is often two events in a row) is left to finish.
   */
  wake(): void {
    if (this.stopped) return;
    this.logWake();
    if (this.state === "closed") {
      if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
      this.stopJumpWatch();
      this.backoff = BACKOFF_MIN;
      this.clockSkewBackoff.reset();
      this.connect();
      return;
    }
    if (this.state === "connecting" && this.socket) {
      const limitMs = this.opts.probeMs ?? WAKE_PROBE_MS;
      const elapsedMs = this.now() - this.dialledAt;
      if (elapsedMs < limitMs) return;
      connLog.emit("timeout", { timer: "WAKE_PROBE_MS", limitMs, elapsedMs: Math.round(elapsedMs), on: "hub", state: this.state });
      this.giveUp(this.socket, "the sign-in did not finish before the page came back");
      this.reconnectNow();
      return;
    }
    if (this.state !== "open" || !this.socket) return;
    const socket = this.socket;
    this.beat(socket);
    this.probe(socket);
  }

  /** The beat just sent is the probe: unless anything is heard back in `probeMs`, replace the connection at once. */
  private probe(socket: SocketLike): void {
    if (this.socket !== socket || this.state !== "open" || this.probeTimer) return;
    const limitMs = this.opts.probeMs ?? WAKE_PROBE_MS;
    this.startProbe(limitMs, () => {
      if (this.socket !== socket || this.state !== "open") return;
      connLog.emit("timeout", { timer: "WAKE_PROBE_MS", limitMs, elapsedMs: Math.round(this.now() - this.lastHeard), on: "hub" });
      this.giveUp(socket, "the wake-up ping went unanswered");
      this.reconnectNow();
    });
  }

  /**
   * Let go of `socket`, the connection now, as dead: forget it (its channels
   * hear {@link LINK_LOST}) and close it without waiting — a dead connection
   * will not finish a closing handshake, so it goes in its own time. The
   * caller says when the next one is tried.
   */
  private giveUp(socket: SocketLike, reason: string): void {
    this.logDrop(4000, reason);
    this.lastClose = null;
    this.dropConnection();
    try {
      socket.close(4000, reason);
    } catch {
      // already gone
    }
  }

  /** `socket` was not signed in within its deadline: give it up, and try again after the backoff. */
  private signInTimedOut(socket: SocketLike, limitMs: number): void {
    this.signInTimer = null;
    if (this.socket !== socket || this.state !== "connecting") return;
    connLog.emit("timeout", { timer: "SIGN_IN_MS", limitMs, elapsedMs: Math.round(this.now() - this.dialledAt), on: "hub" });
    this.socketTooManyConnections = false;
    this.setTooManyConnections(false);
    this.giveUp(socket, "the hub did not sign this page in in time");
    this.scheduleReconnect();
  }

  private clearSignIn(): void {
    if (this.signInTimer) clearTimeout(this.signInTimer);
    this.signInTimer = null;
  }

  /** The next connection now, not at the end of a backoff that was waiting for a socket this page has given up on. */
  private reconnectNow(): void {
    if (this.stopped) return;
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this.backoff = BACKOFF_MIN;
    this.connect();
  }

  /** Send a control message (a text frame, `{t: …}`) now; `false` when not signed in. */
  sendControl(message: Record<string, unknown>): boolean {
    if (this.state !== "open" || !this.socket) return false;
    this.socket.send(JSON.stringify(message));
    return true;
  }

  /** Hand the hub this device's attestation; it relays it to the account's agents. */
  attest(attestation: Attestation): boolean {
    return this.send({ type: "attest", ch: 0, attestation: encodeAttestation(attestation) });
  }

  private connect(): void {
    if (this.stopped) return;
    // One connection at a time: one still here is let go of as any other (its heartbeat stopped, its channels told), and a retry still waiting is moot.
    if (this.socket) this.giveUp(this.socket, "replaced by a newer connection");
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this.clearSignIn();
    this.stopJumpWatch();
    this.socketClockSkew = null;
    this.socketTooManyConnections = false;
    this.setRetryAt(null);
    this.setState("connecting");
    this.attempt += 1;
    this.dialledAt = this.now();
    connLog.emit("hub.connecting", { attempt: this.attempt });
    const make = this.opts.makeSocket ?? ((url: string) => new WebSocket(url) as unknown as SocketLike);
    let socket: SocketLike;
    try {
      socket = make(this.opts.url);
    } catch (error) {
      connLog.emit("hub.error", { attempt: this.attempt, ...errorFields(error, "why") });
      this.scheduleReconnect();
      return;
    }
    socket.binaryType = "arraybuffer";
    this.socket = socket;
    const signInMs = this.opts.signInMs ?? SIGN_IN_MS;
    this.signInTimer = setTimeout(() => this.signInTimedOut(socket, signInMs), signInMs);
    socket.onmessage = (ev) => {
      if (!this.heard(socket, ev.data)) return;
      if (this.doubted) {
        // It answered after the pause: it lived through it, and told this page every change meanwhile (before this).
        this.doubted = false;
        this.freshened();
      }
      if (typeof ev.data === "string") void this.onText(socket, ev.data);
      else if (ev.data instanceof ArrayBuffer) this.onBinary(new Uint8Array(ev.data));
    };
    socket.onclose = (ev) => {
      if (this.socket !== socket) return;
      this.lastClose = ev.code ?? null;
      const now = (this.opts.now ?? Date.now)();
      connLog.emit("hub.close", {
        code: ev.code ?? null,
        reason: ev.reason ?? "",
        by: "socket",
        clean: ev.wasClean ?? null,
        // How long it was signed in (none: it never was), and since it last brought anything.
        openMs: this.openedAt > 0 ? now - this.openedAt : null,
        heardMs: this.lastHeard > 0 ? now - this.lastHeard : null,
        attempt: this.attempt,
      });
      const wasClockSkew = this.socketClockSkew !== null;
      const wasTooManyConnections = this.socketTooManyConnections;
      this.socketClockSkew = null;
      this.socketTooManyConnections = false;
      this.dropConnection();
      this.setTooManyConnections(wasTooManyConnections);
      if (wasClockSkew) {
        this.scheduleClockSkewReconnect();
        return;
      }
      this.clockSkewBackoff.reset();
      this.setClockSkew(null);
      if (ev.code === SIGN_IN_REFUSED && this.opts.renew && now - this.lastRenewMs > RENEW_EVERY_MS) {
        // The session may have expired or been replaced: a fresh one for the next sign-in, and then the next dial — unless
        // the page dialled again while it was asked for (it came back): that connection is the next one, and is left alone.
        this.lastRenewMs = now;
        connLog.emit("hub.renew");
        const attempt = this.attempt;
        const next = () => {
          if (this.attempt === attempt && !this.socket) this.scheduleReconnect();
        };
        void this.opts.renew().then(next, next);
        return;
      }
      this.scheduleReconnect();
    };
    socket.onerror = () => {
      if (this.socket === socket) connLog.emit("hub.error", { state: this.state, attempt: this.attempt });
    };
  }

  /** What the connection log samples of `socket` once a second while it is signed in. */
  private sampler(socket: SocketLike): SampleFn {
    const tx = deltaOf();
    const rx = deltaOf();
    return () => {
      if (this.socket !== socket) return null;
      const sent = tx(this.bytesSent);
      const got = rx(this.bytesReceived);
      const buf = typeof socket.bufferedAmount === "number" ? socket.bufferedAmount : null;
      return { fields: { tx: sent, rx: got, buf, heardMs: Math.round(this.now() - this.lastHeard) }, busy: sent > 0 || got > 0 || (buf ?? 0) > 0 };
    };
  }

  private async onText(socket: SocketLike, text: string): Promise<void> {
    let message: Record<string, unknown>;
    try {
      message = JSON.parse(text) as Record<string, unknown>;
    } catch {
      return;
    }
    switch (message.t) {
      case "challenge": {
        const nonce = typeof message.nonce === "string" ? fromHex(message.nonce) : null;
        if (!nonce || nonce.length !== 32) return socket.close(4400, "bad challenge");
        const timeMs = (this.opts.now ?? Date.now)();
        const sig = await signHubLogin(
          { role: "device", account: this.opts.account, id: this.opts.deviceId, hub: this.opts.origin, nonce, timeMs },
          this.opts.signKey,
        );
        if (this.socket !== socket) return;
        const session = typeof this.opts.token === "function" ? this.opts.token() : this.opts.token;
        socket.send(JSON.stringify({ t: "login", role: "device", account: this.opts.account, id: this.opts.deviceId, time_ms: timeMs, sig: hex(sig), session }));
        return;
      }
      case "welcome":
        // A new connection: whether this hub carries channels is not known yet,
        // nor where the machines are now (its `presence` comes next).
        this.clearSignIn();
        this.socketClockSkew = null;
        this.socketTooManyConnections = false;
        this.clockSkewBackoff.reset();
        this.stopJumpWatch();
        this.setClockSkew(null);
        this.setTooManyConnections(false);
        this.carriesChannels = true;
        this.presenceHeard = false;
        this.doubted = false;
        this.openedAt = (this.opts.now ?? Date.now)();
        this.lastHeard = this.lastBeat = this.now();
        this.heartbeat = setInterval(() => this.beat(socket), this.opts.heartbeatMs ?? HEARTBEAT_MS);
        connLog.emit("hub.open", { attempt: this.attempt, ms: this.openedAt - this.dialledAt });
        this.offSample?.();
        this.offSample = connLog.addSampler("hub", this.sampler(socket));
        this.setState("open");
        return;
      case "presence": {
        const machines = Array.isArray(message.machines)
          ? (message.machines as { id: string; state: PresenceState; since_ms: number; via?: { relay?: unknown; rtt_ms?: unknown }[]; relays?: unknown }[])
          : [];
        for (const m of machines) {
          const via: Via[] = Array.isArray(m.via)
            ? m.via.filter((v) => typeof v?.relay === "string").map((v) => ({ relay: v.relay as string, rttMs: typeof v.rtt_ms === "number" ? v.rtt_ms : null }))
            : [];
          const known = this.presence.get(m.id)?.relays;
          this.presence.set(m.id, { state: m.state, sinceMs: m.since_ms, via, relays: typeof m.relays === "boolean" ? m.relays : known });
        }
        this.presenceHeard = true;
        connLog.emit("hub.presence", { said: machines.length, online: machines.filter((m) => m.state === "online").length });
        for (const fn of this.presenceListeners) fn(this.presence);
        this.freshened();
        return;
      }
      case "error": {
        const skew = parseWsClockSkew(message, this.now());
        if (skew) {
          this.socketClockSkew = skew;
          this.setClockSkew(skew);
          connLog.emit("hub.error", { code: "clock_skew", serverTimeMs: skew.serverTimeMs, offsetMs: skew.offsetMs, attempt: this.attempt });
        } else if (message.code === "too_many_connections") {
          this.socketTooManyConnections = true;
          connLog.emit("hub.error", { code: "too_many_connections", attempt: this.attempt });
        }
        for (const fn of this.controlListeners) fn(message);
        return;
      }
      default:
        for (const fn of this.controlListeners) fn(message);
    }
  }

  private onBinary(data: Uint8Array): void {
    let frame: Frame;
    try {
      frame = decodeFrame(data);
    } catch {
      return;
    }
    if (frame.type === "chain") {
      for (const fn of this.chainListeners) fn(frame.entries);
      return;
    }
    if (frame.type === "pong") {
      const sent = this.pings.get(frame.nonce);
      if (sent !== undefined) {
        this.pings.delete(frame.nonce);
        connLog.emit("probe.answer", { on: "hub", nonce: frame.nonce, rttMs: perf() - sent });
      }
      return;
    }
    if (!ROUTED.has(frame.type) || !("ch" in frame)) return;
    // Remembered before the channel hears it, whoever asked.
    if (frame.type === "close" && frame.code === HUB_NO_CHANNELS) {
      if (this.carriesChannels) connLog.emit("hub.noChannels", { ch: frame.ch });
      this.carriesChannels = false;
    }
    this.route(frame);
  }

  protected now(): number {
    return (this.opts.now ?? Date.now)();
  }

  protected get logOn(): string {
    return "hub";
  }

  /** Ping the hub — unless the connection has gone silent, when it is replaced. */
  private beat(socket: SocketLike): void {
    if (this.socket !== socket || this.state !== "open") return;
    const heartbeat = this.opts.heartbeatMs ?? HEARTBEAT_MS;
    const silence = this.opts.silenceMs ?? SILENCE_MS;
    const beatBefore = this.lastBeat;
    const { now, late } = this.markBeat(heartbeat, silence);
    if (late) {
      // Until it answers, what it said of the machines may be from before a socket that died in the pause.
      this.doubted = true;
      connLog.emit("link.late", { lateMs: now - beatBefore - heartbeat, heartbeatMs: heartbeat, on: "hub" });
    } else if (now - this.lastHeard >= silence) {
      connLog.emit("timeout", { timer: "SILENCE_MS", limitMs: silence, elapsedMs: now - this.lastHeard, on: "hub" });
      this.giveUp(socket, "the hub went silent");
      this.scheduleReconnect();
      return;
    }
    const nonce = ++this.nonce;
    if (this.send({ type: "ping", nonce })) {
      this.pings.set(nonce, perf());
      if (this.pings.size > 8) this.pings.delete(this.pings.keys().next().value as number);
      connLog.emit("probe.sent", { on: "hub", nonce });
    }
  }

  /** Forget the connection: stop the heartbeat and the sign-in deadline, and tell every channel it is gone. */
  private dropConnection(): void {
    this.clearSignIn();
    if (this.heartbeat) clearInterval(this.heartbeat);
    this.heartbeat = null;
    this.answered();
    this.offSample?.();
    this.offSample = null;
    this.pings.clear();
    // Stable means it kept answering that long, not that it was open that
    // long: a hub that signs the page in and then says nothing is dropped for
    // silence after about as long, and must not reset the backoff each time.
    const stable = this.openedAt > 0 && this.lastHeard - this.openedAt >= (this.opts.stableMs ?? STABLE_MS);
    if (stable) this.backoff = BACKOFF_MIN;
    this.openedAt = 0;
    this.presenceHeard = false;
    this.doubted = false;
    if (this.socket) {
      this.socket.onmessage = null;
      this.socket.onclose = null;
    }
    this.socket = null;
    const routes = [...this.routes.entries()];
    this.routes.clear();
    for (const [ch, route] of routes) route({ type: "close", ch, code: LINK_LOST, reason: "the connection to the hub was lost" });
    this.setState("closed");
  }

  private scheduleReconnect(): void {
    if (this.stopped || this.reconnectTimer) return;
    const wait = Math.floor((this.opts.random ?? Math.random)() * this.backoff);
    connLog.emit("hub.retry", { waitMs: wait, backoffMs: this.backoff, attempt: this.attempt });
    this.backoff = Math.min(this.backoff * 2, BACKOFF_MAX);
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.connect();
    }, wait);
    this.setRetryAt(this.now() + wait);
  }

  private scheduleClockSkewReconnect(): void {
    if (this.stopped || this.reconnectTimer) return;
    const wait = this.clockSkewBackoff.nextDelayMs(this.opts.random);
    connLog.emit("hub.retry", { waitMs: wait, reason: "clock_skew", attempt: this.attempt });
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.stopJumpWatch();
      this.connect();
    }, wait);
    this.stopJumpWatch();
    this.stopClockJump = watchClockJump(
      () => {
        if (this.stopped || this.state !== "closed") return;
        connLog.emit("link.wake", { on: "hub", reason: "clock_jump", attempt: this.attempt });
        if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
        this.reconnectTimer = null;
        this.stopJumpWatch();
        this.clockSkewBackoff.reset();
        this.backoff = BACKOFF_MIN;
        this.connect();
      },
      { now: this.opts.now, mono: this.opts.mono, intervalMs: this.opts.clockJumpCheckMs, thresholdMs: this.opts.clockJumpThresholdMs },
    );
    this.setRetryAt(this.now() + wait);
  }
}
