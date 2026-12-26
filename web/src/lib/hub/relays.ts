/*
 * The relays this page may use (`docs/relay-and-plans.md` §2.6–§2.8): the
 * Hub's list, this device's round trip to each, which one a new channel goes
 * through, tickets, and the connections themselves.
 *
 * **Automatic (the default, no prompt).** For each new channel the pool
 * scores every relay that is `up` — this device's round trip plus the one
 * the machine reported (`GET /v1/relays` `agents`), half again when its load
 * is over 0.8 — and takes the lowest. When no candidate has a device round
 * trip yet, it orders candidates by the machine's reported RTTs rather than
 * directory order; when the machine reported some relays but missed another,
 * dual-measured relays rank ahead of the missing one instead of treating the
 * missing leg as 0 ms. While the relay it used last still works, a new
 * channel moves only for one at least 20% and 15 ms better; an open `auto`
 * relay channel moves make-before-break after `measure()` only when another
 * relay is at least 30% and 30 ms better (with a 90 s cooldown and skipped
 * while a direct path is active). A relay the machine is signed in on
 * (presence `via`) wins unless another is clearly better: the Hub keeps one
 * relay in the account's set (two with the standby preference) and the
 * machine is on it, so a page goes where the machine already is and need not
 * wait for it to move. With the account's set full (`relay.max`), only
 * members (and relays that may replace a member idle for a week) are
 * candidates. The members the Hub put in the set itself, for the agents
 * (§2.7), have `last_used_ms` 0 — no device used them — so they count as
 * idle: they never keep a page from the relay it would choose.
 *
 * **Manual.** The user may pick a relay; the choice is this device's alone
 * (`localStorage` `rh.relays.manual`) and holds until they go back to
 * automatic, or the relay leaves the list, or it fails (down, three failed
 * sign-ins or channels in a row): then the pool goes back to automatic and
 * says why in one quiet line (`notice`), no dialog.
 *
 * **Measuring.** Four `GET /v1/ping` per relay (2.5 s per-probe timeout, up
 * to one failure tolerated), the first successful sample dropped (DNS, TLS)
 * and the median of the rest kept (and persisted in `rh.relays.rtts` for 24 h
 * as a warm-start prior): at start, when the network changes, when the picker
 * opens, and every 15 minutes; a connected relay's `ping`/`pong` is used as
 * it comes. On a cold start with no cached RTTs, opening a channel waits at
 * most 600 ms for initial measurements before choosing.
 *
 * **Tickets** (`POST /v1/relays/tickets`) last 15 minutes; open connections
 * are renewed every 10 minutes. Each ticket records the account chain sequence
 * when it was requested: when a new AI host joins or a relay answers 4403 on a
 * ticket older than the current chain, the cached ticket is dropped before
 * asking the Hub and the open link is renewed (`ticket_ok`), capped at 3 per
 * 60 s and 20 per hour per relay (plus any Hub 429 cooldown; routine 10-minute
 * renewals do not count toward this cap). **Connections** are made when a
 * channel needs one and let go two minutes after their last channel closed — a
 * phone keeps only its Hub connection up.
 *
 * **Failures** bench a relay for automatic choices after three in a row (a
 * failed sign-in counts once), for {@link FAILURE_FORGET_MS}: then it is a
 * candidate again — a relay that failed while the phone slept or was offline
 * is not kept from the page for good. A channel with nowhere else to go
 * (the hub carries none) may try benched relays anyway
 * (`choose(…, {benched: true})`). {@link RelayPool.wake}, when the page comes
 * back, forgives them all, fetches the list again if it is old, and checks
 * the connections (a dead idle one is let go).
 */
import { connLog, errorFields } from "@/lib/connection-log";
import { safeLocalStorage as defaultStorage } from "@/lib/storage";
import { AccountStopped, eitherSignal } from "./account/gate";
import { type HubApi, HubApiError } from "./api";
import {
  type CachedRtt,
  collectKnownAgentRtts,
  compareScoredRelays,
  readRttCache,
  RTT_CACHE_TTL_MS,
  scoreRelayCandidate,
  validRtt,
  writeRttCache,
} from "./relay-failback";
import { RelayLink, RelayTicketTimeout } from "./relay-link";
import { ForcedTicketBudget, type RefreshTicketResult, RelayRefused } from "./relay-ticket";

export { AUTO_FAILBACK_COOLDOWN_MS, RTT_CACHE_KEY, RTT_CACHE_TTL_MS } from "./relay-failback";
export {
  FORCED_TICKET_HOURLY_LIMIT,
  FORCED_TICKET_HOURLY_WINDOW_MS,
  FORCED_TICKET_LIMIT,
  FORCED_TICKET_WINDOW_MS,
  RATE_LIMIT_COOLDOWN_MS,
  type RefreshTicketResult,
  RelayRefused,
  RelayTicketThrottled,
} from "./relay-ticket";

export interface RelayEntry {
  id: string;
  /** The display name's i18n key, e.g. `singapore`. */
  city: string;
  region: string;
  origin: string;
  state: "up" | "draining" | string;
  load: number | null;
}

export interface RelayDirectory {
  relays: RelayEntry[];
  /** `relay.max`: relays the account may use at once. */
  limit: number;
  /** The relays the account uses now, with when each last got a ticket. */
  accountSet: { id: string; lastUsedMs: number }[];
  /** Relays outside the set the account may use for now (its set does not work). */
  emergency: string[];
  /** Each machine's round trip to each relay (ms), as it reported. */
  agents: Record<string, Record<string, number>>;
  /** The account used up its free transfer: relayed connections are slowed. */
  throttled: boolean;
}

export interface RelayChoice {
  relay: RelayEntry;
  mode: "auto" | "manual";
  /** Outside the account's set while none of its members works. */
  emergency: boolean;
  /** This device's round trip plus the machine's, ms (`null`: not measured yet). */
  score: number | null;
}

/** Why the page went back to choosing automatically. */
export interface RelayNotice {
  relay: string;
  city: string | null;
  why: "gone" | "failed";
}

export const MANUAL_KEY = "rh.relays.manual";
const IDLE_REPLACE_MS = 7 * 24 * 60 * 60 * 1000;
const MEASURE_EVERY_MS = 15 * 60 * 1000;
const RENEW_EVERY_MS = 10 * 60 * 1000;
const IDLE_CLOSE_MS = 2 * 60 * 1000;
const FAILURES_TO_GIVE_UP = 3;
/** How long three failures in a row keep a relay from automatic choices. */
export const FAILURE_FORGET_MS = 60_000;
/** A list older than this is fetched again when the page comes back ({@link RelayPool.wake}). */
const WAKE_REFRESH_MS = 60_000;
/** …and an open connection's ticket with less than this left is renewed then. */
const TICKET_RENEW_WITHIN_MS = 5 * 60 * 1000;
/** A manual relay unreachable this long gives way to automatic. */
const UNREACHABLE_GIVE_UP_MS = 30_000;
const MANUAL_CHECK_EVERY_MS = 10_000;
/** A ticket is fetched again with less than this left. */
const TICKET_MARGIN_MS = 60_000;
/** Per-probe timeout for `GET /v1/ping` so a dead relay never stalls `measure()`. */
export const PING_TIMEOUT_MS = 2500;
/** Max time a cold start without cached RTTs waits for initial measurements before choosing. */
export const INITIAL_MEASURE_WAIT_MS = 600;

interface Ticket {
  ticket: string;
  origin: string;
  expiresMs: number;
  emergency: boolean;
  throttled: boolean;
  seq: number;
  chainSeq: number;
}

export interface RelayPoolOptions {
  api: HubApi;
  account: {
    account: string;
    deviceId: string;
    session: { token: string };
    keys: { sign: { privateKey: CryptoKey } };
    readonly chain?: { readonly seq: number } | null;
  };
  fetchImpl?: (input: string, init?: RequestInit) => Promise<Response>;
  now?: () => number;
  storage?: Pick<Storage, "getItem" | "setItem" | "removeItem"> | null;
  makeLink?: (relay: RelayEntry, ticket: () => Promise<string>) => RelayLink;
  /** Per-probe timeout override for `GET /v1/ping` (defaults to {@link PING_TIMEOUT_MS}). */
  pingTimeoutMs?: number;
  /** The account's stop: the pool stops with it, and from then on opens, pings and keeps nothing. */
  signal?: AbortSignal;
}

/** `wss://x` → `https://x`. */
export function httpOf(origin: string): string {
  if (origin.startsWith("ws://")) return `http://${origin.slice(5)}`;
  if (origin.startsWith("wss://")) return `https://${origin.slice(6)}`;
  return origin;
}

/** The median of the last `n - 1` of `samples` (the first is dropped: DNS, TLS). */
export function medianAfterFirst(samples: number[]): number | null {
  const rest = samples.slice(1).sort((a, b) => a - b);
  if (rest.length === 0) return null;
  const mid = Math.floor(rest.length / 2);
  return rest.length % 2 === 1 ? rest[mid]! : (rest[mid - 1]! + rest[mid]!) / 2;
}

/** Whether a relay scored `a` is clearly better than one scored `b`: 20% and 15 ms. */
function clearlyBetter(a: number, b: number): boolean {
  return a < b * 0.8 && b - a >= 15;
}

/**
 * The automatic choice (§2.6), pure: candidates, scores, hysteresis.
 * `current` is the relay the last channel went through; `on`, the relays the
 * machine is signed in on now (presence `via`).
 */
export function chooseAuto(input: {
  directory: RelayDirectory;
  machine: string | null;
  deviceRtt: (id: string) => number | null;
  usable: (id: string) => boolean;
  current: string | null;
  now: number;
  on?: ReadonlySet<string>;
}): RelayChoice | null {
  const { directory, machine, deviceRtt, usable, current, now, on } = input;
  const up = directory.relays.filter((r) => r.state === "up" && usable(r.id));
  if (up.length === 0) return null;
  const members = directory.accountSet.map((m) => m.id);
  const full = members.length >= directory.limit;
  const replaceable = directory.accountSet.some((m) => now - m.lastUsedMs >= IDLE_REPLACE_MS);
  const membersUp = up.filter((r) => members.includes(r.id));
  let candidates = up;
  let emergency = false;
  if (full && !replaceable) {
    if (membersUp.length > 0) candidates = membersUp;
    else emergency = true; // none of the set works: the Hub gives an emergency ticket
  }
  const agent = machine ? directory.agents[machine] : undefined;
  const knownAgentRtts = collectKnownAgentRtts(agent, candidates);
  const deviceRtts = new Map<string, number | null>(candidates.map((r) => [r.id, validRtt(deviceRtt(r.id))]));
  const anyDeviceRtt = [...deviceRtts.values()].some((v) => v !== null);
  const agentOnly = !anyDeviceRtt && knownAgentRtts.length > 0;
  const scored = candidates.map((r) => scoreRelayCandidate(r, deviceRtts.get(r.id) ?? null, agent, knownAgentRtts, agentOnly));
  scored.sort(compareScoredRelays);
  let best = scored[0];
  if (!best) return null;
  const held = scored.find((x) => x.r.id === current);
  if (held && best.r.id !== held.r.id && held.s !== null && best.s !== null) {
    const keepHeld = held.complete === best.complete ? !clearlyBetter(best.s, held.s) : held.complete && !best.complete;
    if (keepHeld) best = held;
  }
  // A relay the machine is signed in on wins unless another is clearly better
  // (both measured): one it is not on means waiting for it to sign in there,
  // and one more relay in the account's set (§2.7: the Hub keeps one).
  const attached = on ? scored.find((x) => on.has(x.r.id)) : undefined;
  if (attached && on && !on.has(best.r.id)) {
    const beatAttached = best.s !== null && attached.s !== null && (best.complete || !attached.complete) && clearlyBetter(best.s, attached.s);
    if (!beatAttached) best = attached;
  }
  return { relay: best.r, mode: "auto", emergency: emergency && !members.includes(best.r.id), score: agentOnly ? null : best.s };
}

export class RelayPool {
  directory: RelayDirectory | null = null;
  /** The notice after a manual choice fell back to automatic. */
  notice: RelayNotice | null = null;
  /** The relay the last channel went through. */
  current: string | null = null;
  private readonly rtts = new Map<string, number | null>();
  private readonly cachedRtts: Map<string, CachedRtt>;
  private readonly failures = new Map<string, { count: number; why: string; atMs: number }>();
  /** When the list was last fetched (the page's clock). */
  private loadedAt: number | null = null;
  private readonly tickets = new Map<string, Ticket>();
  private ticketCounter = 0;
  private readonly ticketRequests = new Map<string, { promise: Promise<Ticket>; chainSeq: number }>();
  private readonly linkRefreshes = new Map<string, { promise: Promise<RefreshTicketResult>; chainSeq: number }>();
  private readonly forcedBudget = new ForcedTicketBudget();
  private readonly links = new Map<string, RelayLink>();
  private readonly idleSince = new Map<string, number>();
  private readonly listeners = new Set<() => void>();
  private readonly measureListeners = new Set<() => void>();
  private readonly timers: ReturnType<typeof setInterval>[] = [];
  private loading: Promise<void> | null = null;
  private measuring: Promise<void> | null = null;
  private measureAbort: AbortController | null = null;
  private measuredOnce = false;
  private stopped = false;
  private readonly onlineHandler = () => void this.measure();
  /** Since when the manual relay has not answered its ping. */
  private unreachableSince: number | null = null;
  /** Bumped on every change, for `useSyncExternalStore`. */
  version = 0;
  /** Bumped each time a {@link measure} pass finishes (lets channels catch up if one completed mid-handshake). */
  measureSeq = 0;

  constructor(private readonly opts: RelayPoolOptions) {
    this.cachedRtts = readRttCache(this.storage(), this.now());
    opts.signal?.addEventListener("abort", () => this.stop(), { once: true });
  }

  private now(): number {
    return (this.opts.now ?? Date.now)();
  }

  /** The pool's clock (ms), shared with auto-failback cooldown checks. */
  nowMs(): number {
    return this.now();
  }

  private storage() {
    if (this.opts.signal?.aborted) return null;
    return this.opts.storage === undefined ? defaultStorage() : this.opts.storage;
  }

  onChange(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** Hear each time {@link measure} finishes a pass over the directory. */
  onMeasure(fn: () => void): () => void {
    this.measureListeners.add(fn);
    return () => this.measureListeners.delete(fn);
  }

  private changed(): void {
    this.version++;
    for (const fn of [...this.listeners]) fn();
  }

  /** Whether a relay this page is connected to has `machine` signed in (relay-and-plans §2.9). */
  online(machine: string): boolean {
    return this.openLinks().some((l) => l.presence.get(machine) === "online");
  }

  start(): void {
    if (this.opts.signal?.aborted) return;
    void this.refresh().then(() => this.measure(), () => undefined);
    this.timers.push(setInterval(() => void this.refresh().then(() => this.measure(), () => undefined), MEASURE_EVERY_MS));
    this.timers.push(setInterval(() => void this.renewOpen(), RENEW_EVERY_MS));
    this.timers.push(setInterval(() => this.sweepIdle(), 30_000));
    this.timers.push(setInterval(() => void this.checkManualReachable(), MANUAL_CHECK_EVERY_MS));
    globalThis.addEventListener?.("online", this.onlineHandler);
  }

  stop(): void {
    this.stopped = true;
    for (const t of this.timers.splice(0)) clearInterval(t);
    globalThis.removeEventListener?.("online", this.onlineHandler);
    this.measureAbort?.abort();
    this.measureAbort = null;
    for (const link of this.links.values()) link.close();
    this.links.clear();
  }

  /** The Hub's list (`GET /v1/relays`). */
  refresh(): Promise<void> {
    this.loading ??= (async () => {
      const asked = this.now();
      try {
        this.directory = await this.opts.api.relays(this.opts.account.session.token);
        this.loadedAt = this.now();
        const dir = this.directory;
        this.pruneCachedRtts(dir);
        connLog.emit("relay.list", {
          ms: this.loadedAt - asked,
          relays: dir.relays.map((r) => (r.state === "up" ? r.id : `${r.id}(${r.state})`)).join(" ") || null,
          set: dir.accountSet.map((m) => m.id).join(",") || null,
          limit: dir.limit,
          emergency: dir.emergency.join(",") || null,
          throttled: dir.throttled,
          manual: this.manual,
        });
        this.checkManual();
        this.changed();
      } catch (error) {
        connLog.emit("relay.list", { ms: this.now() - asked, ...errorFields(error) }, "warn");
        throw error;
      } finally {
        this.loading = null;
      }
    })();
    return this.loading;
  }

  /**
   * Loaded at least once (now, if it already was) — and, with `maxAgeMs`,
   * fetched again if it is older than that (or being fetched now). A list
   * that cannot be had now leaves the one there was.
   */
  async ready(maxAgeMs?: number): Promise<RelayDirectory | null> {
    if (!this.directory || this.loading || (maxAgeMs !== undefined && this.ageMs() > maxAgeMs)) {
      try {
        await this.refresh();
      } catch {
        // no list: no relay
      }
    }
    return this.directory;
  }

  /** How old the list is (ms; infinite before the first). */
  ageMs(): number {
    return this.loadedAt === null ? Number.POSITIVE_INFINITY : this.now() - this.loadedAt;
  }

  /**
   * The page is back (in view, online again, shown from the back-forward
   * cache): what failed before says little about now — every failure is
   * forgiven; a list older than a minute is fetched again (and the relays
   * timed); each connection is checked (`RelayLink.wake`).
   */
  wake(): void {
    if (this.opts.signal?.aborted) return;
    if (this.failures.size > 0) {
      this.failures.clear();
      this.changed();
    }
    if (this.ageMs() > WAKE_REFRESH_MS) void this.refresh().then(() => this.measure(), () => undefined);
    for (const link of [...this.links.values()]) link.wake();
    // Tickets of open connections the renewal (its timer held meanwhile) did not get to.
    void this.renewOpen(TICKET_RENEW_WITHIN_MS);
  }

  /** Warm-start cached RTT for `id`, discarding expired or origin-mismatched entries. */
  private cachedRtt(id: string): number | null {
    const entry = this.cachedRtts.get(id);
    if (!entry) return null;
    const now = this.now();
    if (now - entry.at >= RTT_CACHE_TTL_MS || entry.at > now + RTT_CACHE_TTL_MS) {
      this.cachedRtts.delete(id);
      return null;
    }
    const listed = this.directory?.relays.find((r) => r.id === id);
    if (listed && entry.origin !== listed.origin) {
      this.cachedRtts.delete(id);
      return null;
    }
    return entry.rtt;
  }

  private pruneCachedRtts(dir: RelayDirectory): void {
    const byId = new Map(dir.relays.map((r) => [r.id, r]));
    const now = this.now();
    let changed = false;
    for (const [id, entry] of [...this.cachedRtts]) {
      const listed = byId.get(id);
      if (!listed || now - entry.at >= RTT_CACHE_TTL_MS || entry.at > now + RTT_CACHE_TTL_MS || entry.origin !== listed.origin) {
        this.cachedRtts.delete(id);
        changed = true;
      }
    }
    if (changed) writeRttCache(this.storage(), this.cachedRtts, now);
  }

  /** Session-measured HTTP ping RTT for `id` (`null` if not measured or unreachable). */
  measuredRtt(id: string): number | null {
    return this.rtts.get(id) ?? null;
  }

  /** Device RTT used for scoring: avoids letting one open link's passive RTT suppress unmeasured peers. */
  private choiceRtt(id: string): number | null {
    if (this.rtts.has(id)) {
      const link = this.links.get(id);
      if (link?.state === "open" && link.rttMs !== null) return link.rttMs;
      return this.rtts.get(id) ?? null;
    }
    return this.cachedRtt(id);
  }

  /** Whether any usable `up` relay in the directory has a known device RTT (measured or warm-cached). */
  hasAnyDeviceRtt(): boolean {
    const dir = this.directory;
    if (!dir) return false;
    return dir.relays.some((r) => r.state === "up" && this.usable(r.id) && this.choiceRtt(r.id) !== null);
  }

  /**
   * Wait up to `timeoutMs` for initial measurements when no relay has a known
   * device RTT yet (cold start without warm cache); returns immediately once
   * any usable candidate already has a valid RTT.
   */
  async waitMeasured(timeoutMs = INITIAL_MEASURE_WAIT_MS): Promise<void> {
    if (!this.directory || this.directory.relays.length === 0) return;
    if (this.hasAnyDeviceRtt()) return;
    const pending = this.measuring ?? (this.measuredOnce ? null : this.measure());
    if (!pending || timeoutMs <= 0) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        pending.catch(() => undefined),
        new Promise<void>((resolve) => {
          timer = setTimeout(resolve, timeoutMs);
        }),
      ]);
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }

  /** This device's round trip to `id` (ms): a connected relay's ping, else the last measurement or warm prior. */
  rtt(id: string): number | null {
    const link = this.links.get(id);
    if (link?.state === "open" && link.rttMs !== null) return link.rttMs;
    if (this.rtts.has(id)) return this.rtts.get(id) ?? null;
    return this.cachedRtt(id);
  }

  /** Time every listed relay (`GET /v1/ping` ×4, bounded per probe and tolerant of 1 failure). */
  measure(signal?: AbortSignal): Promise<void> {
    const dir = this.directory;
    if (!dir || this.opts.signal?.aborted) return Promise.resolve();
    this.measuring ??= (async () => {
      const abort = new AbortController();
      this.measureAbort = abort;
      const onExternalAbort = () => abort.abort();
      if (signal) {
        if (signal.aborted) abort.abort();
        else signal.addEventListener("abort", onExternalAbort, { once: true });
      }
      try {
        const round = new Map<string, number | null>();
        await Promise.all(
          dir.relays.map(async (r) => {
            const ms = await this.ping(r.origin, abort.signal);
            if (abort.signal.aborted) return;
            this.rtts.set(r.id, ms);
            round.set(r.id, ms);
          }),
        );
        if (abort.signal.aborted) return;
        this.measuredOnce = true;
        this.measureSeq += 1;
        // An all-null round typically means offline/DNS not ready: preserve the persisted warm prior.
        if ([...round.values()].some((ms) => ms !== null)) {
          const now = this.now();
          const listed = new Set(dir.relays.map((r) => r.id));
          for (const id of [...this.cachedRtts.keys()]) {
            if (!listed.has(id)) this.cachedRtts.delete(id);
          }
          for (const r of dir.relays) {
            const ms = round.get(r.id) ?? null;
            if (ms !== null) this.cachedRtts.set(r.id, { rtt: ms, at: now, origin: r.origin });
            else this.cachedRtts.delete(r.id);
          }
          writeRttCache(this.storage(), this.cachedRtts, now);
        }
        // Each relay's `GET /v1/ping` median (ms; `-`: it did not answer).
        const rtt = (id: string) => {
          const ms = this.rtts.get(id);
          return ms == null ? "-" : String(Math.round(ms));
        };
        connLog.emit("relay.measure", { rtts: dir.relays.map((r) => `${r.id}=${rtt(r.id)}`).join(" ") || null });
        this.changed();
        for (const fn of [...this.measureListeners]) fn();
      } finally {
        signal?.removeEventListener("abort", onExternalAbort);
        if (this.measureAbort === abort) this.measureAbort = null;
        this.measuring = null;
      }
    })();
    return this.measuring;
  }

  private pingOnce(
    fetchImpl: (input: string, init?: RequestInit) => Promise<Response>,
    url: string,
    signal?: AbortSignal,
  ): Promise<number | null> {
    if (signal?.aborted) return Promise.resolve(null);
    const controller = new AbortController();
    const timeoutMs = this.opts.pingTimeoutMs ?? PING_TIMEOUT_MS;
    return new Promise<number | null>((resolve) => {
      let settled = false;
      const finish = (value: number | null) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        signal?.removeEventListener("abort", onAbort);
        resolve(value);
      };
      const onAbort = () => {
        controller.abort();
        finish(null);
      };
      const timer = setTimeout(onAbort, timeoutMs);
      signal?.addEventListener("abort", onAbort, { once: true });
      const t0 = performance.now();
      Promise.resolve()
        .then(() => fetchImpl(url, { cache: "no-store", mode: "cors", credentials: "omit", signal: controller.signal }))
        .then(
          (res) => finish(res.ok ? performance.now() - t0 : null),
          () => finish(null),
        );
    });
  }

  private async ping(origin: string, signal?: AbortSignal): Promise<number | null> {
    const fetchImpl = this.opts.fetchImpl ?? ((input: string, init?: RequestInit) => globalThis.fetch(input, init));
    const url = `${httpOf(origin)}/v1/ping`;
    // A probe under way stops with the account too (`opts.signal`), not only with what asked for it.
    const stop = this.opts.signal ? eitherSignal(signal, this.opts.signal) : signal;
    const samples: number[] = [];
    let failures = 0;
    for (let i = 0; i < 4; i++) {
      if (stop?.aborted) return null;
      const ms = await this.pingOnce(fetchImpl, url, stop);
      if (ms !== null) samples.push(ms);
      else if (++failures > 1) return null;
    }
    if (samples.length < 3) return null;
    return medianAfterFirst(samples);
  }

  /** The manual choice of this device (`null`: automatic). */
  get manual(): string | null {
    try {
      return this.storage()?.getItem(MANUAL_KEY) ?? null;
    } catch {
      return null;
    }
  }

  /** Choose a relay by hand (or go back to automatic with `null`). */
  setManual(id: string | null): void {
    try {
      if (id) this.storage()?.setItem(MANUAL_KEY, id);
      else this.storage()?.removeItem(MANUAL_KEY);
    } catch {
      // nowhere to keep it
    }
    this.notice = null;
    if (id) this.failures.delete(id);
    this.changed();
  }

  /** The manual relay, pinged: unreachable for 30 s in a row, it gives way to automatic. */
  async checkManualReachable(): Promise<void> {
    const manual = this.manual;
    const entry = manual ? this.directory?.relays.find((r) => r.id === manual) : undefined;
    if (!manual || !entry) {
      this.unreachableSince = null;
      return;
    }
    const rtt = await this.ping(entry.origin);
    // The account stopped meanwhile: what the ping said is kept nowhere, and the choice stays.
    if (this.opts.signal?.aborted) return;
    if (rtt !== null) {
      this.unreachableSince = null;
      this.rtts.set(manual, rtt);
      this.cachedRtts.set(manual, { rtt, at: this.now(), origin: entry.origin });
      writeRttCache(this.storage(), this.cachedRtts, this.now());
      return;
    }
    const now = this.now();
    this.unreachableSince ??= now;
    if (now - this.unreachableSince >= UNREACHABLE_GIVE_UP_MS) {
      this.unreachableSince = null;
      this.giveUpManual(manual, entry.city, "failed");
      this.changed();
    }
  }

  private giveUpManual(relay: string, city: string | null, why: RelayNotice["why"]): void {
    connLog.emit("relay.failure", { relay, why: `the manual choice gave way to automatic: ${why}` });
    this.notice = { relay, city, why };
    try {
      this.storage()?.removeItem(MANUAL_KEY);
    } catch {
      // nowhere to keep it
    }
  }

  /** A manual choice that left the list, or failed, falls back to automatic, saying why. */
  private checkManual(): void {
    const manual = this.manual;
    if (!manual || !this.directory) return;
    const entry = this.directory.relays.find((r) => r.id === manual);
    const failed = (this.failures.get(manual)?.count ?? 0) >= FAILURES_TO_GIVE_UP;
    if (!entry || entry.state !== "up" || failed) this.giveUpManual(manual, entry?.city ?? null, entry ? "failed" : "gone");
  }

  /** Whether `id` can be used: not given up on after failures (three in a row, within {@link FAILURE_FORGET_MS}). */
  usable(id: string): boolean {
    const f = this.failures.get(id);
    return !f || f.count < FAILURES_TO_GIVE_UP || this.now() - f.atMs >= FAILURE_FORGET_MS;
  }

  /** The relays given up on for now ({@link usable}). */
  benched(): string[] {
    return [...this.failures.keys()].filter((id) => !this.usable(id));
  }

  /** What went wrong with `id` last, if anything (the picker's "last failure"). */
  failure(id: string): string | null {
    return this.failures.get(id)?.why ?? null;
  }

  noteFailure(id: string, why: string): void {
    const f = this.failures.get(id) ?? { count: 0, why, atMs: 0 };
    f.count += 1;
    f.why = why;
    f.atMs = this.now();
    this.failures.set(id, f);
    connLog.emit("relay.failure", { relay: id, why, count: f.count, benched: f.count >= FAILURES_TO_GIVE_UP });
    this.checkManual();
    this.changed();
  }

  noteSuccess(id: string): void {
    this.failures.delete(id);
    this.current = id;
  }

  /**
   * The relay for a new channel to `machine` (§2.6): the manual one while it
   * holds, else the automatic choice — the relays the machine is `on` first;
   * `exclude`d relays (one draining, one that just failed) are never chosen.
   * `benched`: relays given up on after failures are candidates too (a
   * channel with nowhere else to go).
   */
  choose(machine: string | null, exclude: ReadonlySet<string> = new Set(), on?: ReadonlySet<string>, opts: { benched?: boolean } = {}): RelayChoice | null {
    const dir = this.directory;
    if (!dir) return null;
    this.checkManual();
    const manual = this.manual;
    if (manual && !exclude.has(manual)) {
      const entry = dir.relays.find((r) => r.id === manual && r.state === "up");
      const members = dir.accountSet.map((m) => m.id);
      const allowed =
        members.includes(manual) ||
        members.length < dir.limit ||
        dir.accountSet.some((m) => this.now() - m.lastUsedMs >= IDLE_REPLACE_MS);
      if (entry && allowed && this.usable(manual)) {
        const mine = this.rtt(manual);
        return { relay: entry, mode: "manual", emergency: false, score: mine === null ? null : mine + (machine ? (dir.agents[machine]?.[manual] ?? 0) : 0) };
      }
    }
    return chooseAuto({
      directory: dir,
      machine,
      deviceRtt: (id) => this.choiceRtt(id),
      usable: (id) => (opts.benched || this.usable(id)) && !exclude.has(id),
      on,
      current: this.current,
      now: this.now(),
    });
  }

  /** Automatic choice using fresh `measure()` RTTs first (apples-to-apples for auto-failback). */
  chooseMeasured(machine: string | null, on?: ReadonlySet<string>): RelayChoice | null {
    const dir = this.directory;
    if (!dir) return null;
    this.checkManual();
    if (this.manual) return null;
    return chooseAuto({
      directory: dir,
      machine,
      deviceRtt: (id) => this.measuredRtt(id) ?? this.choiceRtt(id),
      usable: (id) => this.usable(id),
      on,
      current: this.current,
      now: this.now(),
    });
  }

  private chainSeq(): number {
    return this.opts.account.chain?.seq ?? -1;
  }

  /** A ticket for `id` (cached while it has a minute left). */
  async ticket(id: string): Promise<Ticket> {
    const held = this.tickets.get(id);
    if (held && held.expiresMs - TICKET_MARGIN_MS > this.now()) return held;
    return this.fetchTicket(id, this.chainSeq());
  }

  /** Fetch a fresh ticket for `id` from the Hub (coalescing callers at the same or older chain seq). */
  private async fetchTicket(id: string, wantChainSeq: number): Promise<Ticket> {
    while (true) {
      const existing = this.ticketRequests.get(id);
      if (!existing) break;
      if (wantChainSeq < 0 || existing.chainSeq >= wantChainSeq) return existing.promise;
      await existing.promise.catch(() => undefined);
      if (this.stopped || this.opts.signal?.aborted) throw new AccountStopped();
      this.tickets.delete(id);
    }
    const reqChainSeq = Math.max(wantChainSeq, this.chainSeq());
    const entry = { chainSeq: reqChainSeq, promise: null as unknown as Promise<Ticket> };
    const run = (async (): Promise<Ticket> => {
      if (this.stopped || this.opts.signal?.aborted) throw new AccountStopped();
      const asked = this.now();
      let got: Awaited<ReturnType<HubApi["relayTickets"]>>;
      try {
        got = await this.opts.api.relayTickets(this.opts.account.session.token, [id]);
      } catch (error) {
        if (error instanceof HubApiError && error.status === 429) this.forcedBudget.noteRateLimit(id, this.now(), error.retryAfterMs);
        connLog.emit("relay.ticket", { relay: id, ms: this.now() - asked, ...errorFields(error) }, "warn");
        throw error;
      }
      if (this.stopped || this.opts.signal?.aborted) throw new AccountStopped();
      const seq = ++this.ticketCounter;
      for (const t of got.tickets) {
        this.tickets.set(t.relay, { ticket: t.ticket, origin: t.origin, expiresMs: t.expiresMs, emergency: t.emergency, throttled: t.throttled, seq, chainSeq: reqChainSeq });
      }
      const mine = this.tickets.get(id);
      const returned = got.tickets.find((t) => t.relay === id);
      connLog.emit(
        "relay.ticket",
        { relay: id, ms: this.now() - asked, emergency: returned?.emergency, throttled: returned?.throttled, refused: returned ? undefined : (got.errors.find((e) => e.relay === id)?.error ?? "unknown") },
        returned ? "info" : "warn",
      );
      if (returned && mine) {
        // The set may have changed (this relay joined it): the list says so.
        void this.refresh().catch(() => undefined);
        return mine;
      }
      const refusal = got.errors.find((e) => e.relay === id);
      throw new RelayRefused(id, refusal?.error ?? "unknown", refusal?.accountSet ?? []);
    })().finally(() => {
      if (this.ticketRequests.get(id) === entry) this.ticketRequests.delete(id);
    });
    entry.promise = run;
    this.ticketRequests.set(id, entry);
    return run;
  }

  /** Drop the cached ticket for `id`, fetch a fresh one, and renew the current link (`ticket_ok`). */
  async refreshLinkTicket(
    id: string,
    opts: { seenTicketSeq?: number; force?: boolean; chainSeq?: number } = {},
  ): Promise<RefreshTicketResult> {
    if (this.stopped || this.opts.signal?.aborted) throw new AccountStopped();
    const force = opts.force === true;
    const wantChainSeq = opts.chainSeq ?? this.chainSeq();
    while (true) {
      const inflight = this.linkRefreshes.get(id);
      if (!inflight) break;
      if (!force && (wantChainSeq < 0 || inflight.chainSeq >= wantChainSeq)) return inflight.promise;
      await inflight.promise.catch(() => undefined);
      if (this.stopped || this.opts.signal?.aborted) throw new AccountStopped();
    }
    const existing = this.links.get(id);
    if (existing?.state === "open") {
      const chainCurrent = wantChainSeq < 0 || existing.ticketChainSeq >= wantChainSeq;
      if (opts.seenTicketSeq !== undefined && existing.ticketSeq > opts.seenTicketSeq && chainCurrent) {
        return { status: "alreadyFresh", ticketSeq: existing.ticketSeq };
      }
      if (!force && wantChainSeq >= 0 && existing.ticketChainSeq >= wantChainSeq) return { status: "upToDate" };
    }
    const throttled = this.forcedBudget.take(id, this.now());
    if (throttled) return { status: "throttled", ...throttled };
    const reqChainSeq = Math.max(wantChainSeq, this.chainSeq());
    const entry = { chainSeq: reqChainSeq, promise: null as unknown as Promise<RefreshTicketResult> };
    const run = (async (): Promise<RefreshTicketResult> => {
      this.tickets.delete(id);
      const fresh = await this.fetchTicket(id, reqChainSeq);
      if (this.stopped || this.opts.signal?.aborted) throw new AccountStopped();
      for (let tries = 0; tries < 2; tries++) {
        let current = this.links.get(id);
        if (current?.state === "connecting") {
          try {
            await current.open();
          } catch {
            // Re-read below: if closed, the fresh ticket is cached for the next dial.
          }
          if (this.stopped || this.opts.signal?.aborted) throw new AccountStopped();
          current = this.links.get(id);
        }
        if (!current || current.state !== "open") return { status: "renewed", ticketSeq: fresh.seq };
        if (current.ticketSeq >= fresh.seq) return { status: "renewed", ticketSeq: current.ticketSeq };
        try {
          await current.renew(fresh.ticket, undefined, { seq: fresh.seq, chainSeq: fresh.chainSeq });
          return { status: "renewed", ticketSeq: fresh.seq };
        } catch (error) {
          if (this.stopped || this.opts.signal?.aborted) throw new AccountStopped();
          if (error instanceof RelayTicketTimeout) {
            this.noteFailure(id, error.message);
            throw error;
          }
          if ((current.state as string) === "closed") continue;
          if (this.tickets.get(id)?.seq === fresh.seq) this.tickets.delete(id);
          throw error;
        }
      }
      return { status: "renewed", ticketSeq: fresh.seq };
    })().finally(() => {
      if (this.linkRefreshes.get(id) === entry) this.linkRefreshes.delete(id);
    });
    entry.promise = run;
    this.linkRefreshes.set(id, entry);
    return run;
  }

  /** Drop stale cached tickets for closed relays and proactively renew open links when a new AI host joins. */
  onHostAdded(): void {
    if (this.stopped || this.opts.signal?.aborted) return;
    for (const id of [...this.tickets.keys()]) {
      if (this.links.get(id)?.state !== "open") this.tickets.delete(id);
    }
    for (const link of this.openLinks()) {
      void this.refreshLinkTicket(link.relay, { seenTicketSeq: link.ticketSeq }).catch(() => undefined);
    }
  }

  /** Whether the ticket for `id` is an emergency one (outside the set). */
  emergency(id: string): boolean {
    return this.tickets.get(id)?.emergency ?? false;
  }

  /** The connection to `id`, signed in (made if there is none). */
  async link(entry: RelayEntry): Promise<RelayLink> {
    if (this.opts.signal?.aborted) throw new AccountStopped();
    let link = this.links.get(entry.id);
    if (!link || link.state === "closed") {
      let created: RelayLink | null = null;
      const ticket = async () => {
        const got = await this.ticket(entry.id);
        created?.setPendingLoginTicket?.(got.seq, got.chainSeq);
        return got.ticket;
      };
      link =
        this.opts.makeLink?.(entry, ticket) ??
        new RelayLink({
          relay: entry.id,
          origin: entry.origin,
          account: this.opts.account.account,
          deviceId: this.opts.account.deviceId,
          signKey: this.opts.account.keys.sign.privateKey,
          ticket,
        });
      created = link;
      this.links.set(entry.id, link);
      const opened = link;
      let signedIn = false;
      opened.onState((state) => {
        if (state === "open") signedIn = true;
        // A connection that went away on its own (not closed by this page) is a failure; one that never got in is counted below, once.
        if (state === "closed" && signedIn && opened.lastClose !== 1000 && this.links.get(entry.id) === opened) {
          this.noteFailure(entry.id, opened.lastError ?? `closed (${opened.lastClose ?? "?"})`);
        }
        this.changed();
      });
      link.onPresence(() => this.changed());
    }
    try {
      await link.open();
    } catch (error) {
      this.noteFailure(entry.id, error instanceof Error ? error.message : String(error));
      throw error;
    }
    this.idleSince.delete(entry.id);
    return link;
  }

  /** The open connections (for presence: a machine on any of them is online). */
  openLinks(): RelayLink[] {
    return [...this.links.values()].filter((l) => l.state === "open");
  }

  /** Renew the tickets of open connections (only those with less than `within` left, if given). */
  private async renewOpen(within?: number): Promise<void> {
    for (const link of this.openLinks()) {
      if (this.stopped || this.opts.signal?.aborted) return;
      const held = this.tickets.get(link.relay);
      if (within !== undefined && held && held.expiresMs - this.now() > within) continue;
      try {
        this.tickets.delete(link.relay);
        const fresh = await this.fetchTicket(link.relay, this.chainSeq());
        if (this.stopped || this.opts.signal?.aborted) return;
        const current = this.links.get(link.relay);
        if (current?.state === "open" && current.ticketSeq < fresh.seq) {
          await current.renew(fresh.ticket, undefined, { seq: fresh.seq, chainSeq: fresh.chainSeq });
        }
      } catch {
        // the relay closes the connection when its ticket runs out
      }
    }
  }

  /** Let go of connections idle for two minutes. */
  private sweepIdle(): void {
    const now = this.now();
    for (const [id, link] of this.links) {
      if (link.state !== "open" || link.channels > 0) {
        this.idleSince.delete(id);
        continue;
      }
      const since = this.idleSince.get(id) ?? now;
      this.idleSince.set(id, since);
      if (now - since >= IDLE_CLOSE_MS) {
        link.close();
        this.links.delete(id);
        this.idleSince.delete(id);
      }
    }
  }
}
