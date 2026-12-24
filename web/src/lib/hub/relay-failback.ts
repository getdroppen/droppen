/*
 * Warm-start RTT caching, relay scoring, and controlled live-channel
 * auto-failback (`lib/hub/relays.ts`, `lib/hub/machine.ts`).
 */
import type { PathStats } from "@/lib/e2e";
import type { ChannelRoute } from "./machine";
import type { RelayChoice, RelayDirectory, RelayEntry, RelayPool } from "./relays";

export const RTT_CACHE_KEY = "rh.relays.rtts";
/** How long cached device RTT priors stay valid across page reloads. */
export const RTT_CACHE_TTL_MS = 24 * 60 * 60 * 1000;
/** Minimum interval between live-channel automatic failbacks (anti-ping-pong). */
export const AUTO_FAILBACK_COOLDOWN_MS = 90_000;
/** Conservative penalty added when an agent reported other relays but missed this one (ms). */
const MISSING_AGENT_PENALTY_MS = 500;
/** Minimum absolute improvement required to move an open channel (ms). */
export const AUTO_FAILBACK_MIN_SAVING_MS = 30;

export interface CachedRtt {
  rtt: number;
  at: number;
  origin: string;
}

interface RttCachePayload {
  v: 1;
  entries: Record<string, CachedRtt>;
}

export type RelayStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;

/** Return `v` if it is a finite non-negative number (ms), else `null`. */
export function validRtt(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null;
}

function isPlainRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/** Read unexpired warm-start RTT entries from `storage`; never throws on bad JSON or storage errors. */
export function readRttCache(storage: RelayStorage | null | undefined, now: number): Map<string, CachedRtt> {
  const out = new Map<string, CachedRtt>();
  if (!storage) return out;
  let raw: string | null;
  try {
    raw = storage.getItem(RTT_CACHE_KEY);
  } catch {
    return out;
  }
  if (!raw) return out;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return out;
  }
  if (!isPlainRecord(parsed) || parsed.v !== 1 || !isPlainRecord(parsed.entries)) return out;
  for (const [id, item] of Object.entries(parsed.entries)) {
    if (!id || !isPlainRecord(item)) continue;
    const rtt = validRtt(item.rtt);
    const at = typeof item.at === "number" && Number.isFinite(item.at) && item.at > 0 ? item.at : null;
    const origin = typeof item.origin === "string" && item.origin.length > 0 ? item.origin : null;
    if (rtt === null || at === null || origin === null) continue;
    if (now - at >= RTT_CACHE_TTL_MS || at > now + RTT_CACHE_TTL_MS) continue;
    out.set(id, { rtt, at, origin });
  }
  return out;
}

/** Persist unexpired RTT priors to `storage`; ignores quota or availability errors. */
export function writeRttCache(storage: RelayStorage | null | undefined, entries: Map<string, CachedRtt>, now: number): void {
  if (!storage) return;
  const kept: Record<string, CachedRtt> = {};
  let count = 0;
  for (const [id, item] of entries) {
    if (validRtt(item.rtt) === null || !Number.isFinite(item.at) || item.at <= 0 || !item.origin) continue;
    if (now - item.at >= RTT_CACHE_TTL_MS || item.at > now + RTT_CACHE_TTL_MS) continue;
    kept[id] = { rtt: item.rtt, at: item.at, origin: item.origin };
    count += 1;
  }
  try {
    if (count === 0) {
      storage.removeItem(RTT_CACHE_KEY);
    } else {
      const payload: RttCachePayload = { v: 1, entries: kept };
      storage.setItem(RTT_CACHE_KEY, JSON.stringify(payload));
    }
  } catch {
    // storage unavailable or quota exceeded
  }
}

/** Collect finite non-negative agent RTTs reported for `candidates`. */
export function collectKnownAgentRtts(agent: Record<string, number> | undefined, candidates: readonly RelayEntry[]): number[] {
  const out: number[] = [];
  if (!agent) return out;
  for (const r of candidates) {
    const ms = validRtt(agent[r.id]);
    if (ms !== null) out.push(ms);
  }
  return out;
}

export interface ScoredRelay {
  r: RelayEntry;
  /** Ranking score (`null` when unmeasured). */
  s: number | null;
  /** True when both ends were measured (or when the agent reported no RTTs at all). */
  complete: boolean;
}

function relayLoadFactor(r: RelayEntry): number {
  return (r.load ?? 0) > 0.8 ? 1.5 : 1;
}

/**
 * Best-possible score for an active relay: uses both legs when the agent
 * reported this relay, or treats a missing agent leg as 0 ms (device RTT only)
 * so one missed agent probe is never treated as proof that a working relay got
 * slower. Load factor (> 0.8 -> 1.5x) still applies.
 */
export function bestPossibleRelayScore(
  r: RelayEntry,
  mine: number | null,
  agent: Record<string, number> | undefined,
): number | null {
  const validMine = validRtt(mine);
  if (validMine === null) return null;
  const theirs = validRtt(agent?.[r.id]) ?? 0;
  return (validMine + theirs) * relayLoadFactor(r);
}

/** Score a relay candidate given device RTT, agent RTT map, and whether the agent reported any candidate RTTs. */
export function scoreRelayCandidate(
  r: RelayEntry,
  mine: number | null,
  agent: Record<string, number> | undefined,
  knownAgentRtts: readonly number[],
  agentOnly: boolean,
): ScoredRelay {
  const loadFactor = relayLoadFactor(r);
  const theirs = validRtt(agent?.[r.id]);
  if (agentOnly) {
    if (theirs === null) return { r, s: null, complete: false };
    return { r, s: theirs * loadFactor, complete: true };
  }
  if (mine === null) return { r, s: null, complete: false };
  if (knownAgentRtts.length === 0) return { r, s: mine * loadFactor, complete: true };
  if (theirs !== null) return { r, s: (mine + theirs) * loadFactor, complete: true };
  const penalty = Math.max(...knownAgentRtts, 0) + MISSING_AGENT_PENALTY_MS;
  return { r, s: (mine + penalty) * loadFactor, complete: false };
}

/** Sort dual-measured relays first, then single-ended penalized relays, then unmeasured (preserving directory order on ties). */
export function compareScoredRelays(a: ScoredRelay, b: ScoredRelay): number {
  const rank = (x: ScoredRelay) => (x.s === null ? 2 : x.complete ? 0 : 1);
  const diff = rank(a) - rank(b);
  if (diff !== 0) return diff;
  return (a.s ?? Number.POSITIVE_INFINITY) - (b.s ?? Number.POSITIVE_INFINITY);
}

/** Whether `nextScore` beats `currentScore` by at least 30% and at least 30 ms (integer-exact 7/10 check). */
export function isFailbackBetter(nextScore: number, currentScore: number): boolean {
  return nextScore * 10 <= currentScore * 7 && currentScore - nextScore >= AUTO_FAILBACK_MIN_SAVING_MS;
}

export interface AutoFailbackInput {
  status: string;
  live: boolean;
  moving: boolean;
  connecting: boolean;
  route: ChannelRoute | null;
  manual: string | null;
  paths: PathStats | null;
  directory: RelayDirectory | null;
  machine: string;
  now: number;
  lastFailbackAt: number | null;
  openedUnmeasured: boolean;
  on: ReadonlySet<string>;
  /** Fresh device RTT for `id` (from measurement/cache or open link for `current`). */
  deviceRtt: (id: string) => number | null;
  /** Session-measured HTTP ping RTT for `id` (excludes unmeasured priors). */
  measuredRtt: (id: string) => number | null;
  usable: (id: string) => boolean;
  choose: () => RelayChoice | null;
}

export interface AutoFailbackDecision {
  target: string | null;
  /** Clear the one-time cold-start unmeasured exemption once current/target have been evaluated. */
  clearUnmeasured: boolean;
}

/** Decide whether a live `auto` relay channel should seamlessly move to a faster relay after `measure()`. */
export function evaluateAutoFailback(input: AutoFailbackInput): AutoFailbackDecision {
  const { status, live, moving, connecting, route, manual, paths, directory, machine, now, lastFailbackAt, openedUnmeasured } = input;
  if (status !== "open" || !live || moving || connecting) return { target: null, clearUnmeasured: false };
  if (!route || route.kind !== "relay" || route.mode !== "auto" || manual !== null) return { target: null, clearUnmeasured: false };
  if (paths?.direct === true || !directory) return { target: null, clearUnmeasured: false };

  const currentId = route.relay.id;
  const currentEntry = directory.relays.find((r) => r.id === currentId);
  const currentMeasured = input.measuredRtt(currentId);

  const inCooldown = lastFailbackAt !== null && now - lastFailbackAt < AUTO_FAILBACK_COOLDOWN_MS;
  if (inCooldown && !openedUnmeasured) return { target: null, clearUnmeasured: false };

  const choice = input.choose();
  if (!choice || choice.mode !== "auto" || choice.relay.id === currentId) {
    return { target: null, clearUnmeasured: openedUnmeasured && currentMeasured !== null };
  }
  const targetEntry = choice.relay;
  if (targetEntry.state !== "up" || !input.usable(targetEntry.id)) {
    return { target: null, clearUnmeasured: openedUnmeasured && currentMeasured !== null };
  }

  const targetMine = input.measuredRtt(targetEntry.id);
  if (targetMine === null) return { target: null, clearUnmeasured: false };

  const upCandidates = directory.relays.filter((r) => r.state === "up" && input.usable(r.id));
  const agent = directory.agents[machine];
  const knownAgentRtts = collectKnownAgentRtts(agent, upCandidates);
  const targetScored = scoreRelayCandidate(targetEntry, targetMine, agent, knownAgentRtts, false);
  if (targetScored.s === null || !targetScored.complete) {
    return { target: null, clearUnmeasured: openedUnmeasured && currentMeasured !== null };
  }

  const currentMine = currentMeasured ?? validRtt(input.deviceRtt(currentId));
  if (currentEntry && currentMine !== null) {
    const currentScore = bestPossibleRelayScore(currentEntry, currentMine, agent);
    if (currentScore !== null && isFailbackBetter(targetScored.s, currentScore)) {
      return { target: targetEntry.id, clearUnmeasured: true };
    }
    return { target: null, clearUnmeasured: openedUnmeasured };
  }

  // Current relay has no device RTT at all: only move when target is dual-measured and clearly healthier.
  if (knownAgentRtts.length > 0 && currentEntry) {
    const currentAgent = validRtt(agent?.[currentId]);
    if (currentAgent === null) return { target: targetEntry.id, clearUnmeasured: true };
    const currentAgentScore = currentAgent * relayLoadFactor(currentEntry);
    if (isFailbackBetter(targetScored.s, currentAgentScore)) return { target: targetEntry.id, clearUnmeasured: true };
  }
  return { target: null, clearUnmeasured: false };
}

/** Convenience wrapper evaluating auto-failback directly against a live {@link RelayPool}. */
export function decidePoolFailback(
  pool: RelayPool,
  state: {
    status: string;
    live: boolean;
    moving: boolean;
    connecting: boolean;
    route: ChannelRoute | null;
    paths: PathStats | null;
    machine: string;
    lastFailbackAt: number | null;
    openedUnmeasured: boolean;
    on: ReadonlySet<string>;
  },
): AutoFailbackDecision {
  return evaluateAutoFailback({
    ...state,
    manual: pool.manual,
    directory: pool.directory,
    now: pool.nowMs(),
    deviceRtt: (id) => pool.rtt(id),
    measuredRtt: (id) => pool.measuredRtt(id),
    usable: (id) => pool.usable(id),
    choose: () => pool.chooseMeasured(state.machine, state.on),
  });
}

export interface FailbackChannelHost {
  pool: () => RelayPool | undefined;
  status: () => string;
  live: () => boolean;
  moving: () => boolean;
  connecting: () => boolean;
  route: () => ChannelRoute | null;
  paths: () => PathStats | null;
  machine: string;
  onRelays: () => ReadonlySet<string>;
  sameDriver: (driver: unknown) => boolean;
  moveTo: (exclude: ReadonlySet<string>, target: string) => void;
}

/** Per-channel controller tracking auto-failback subscriptions, cooldown, and handshake-catchup checks. */
export class AutoFailbackController {
  private offMeasure: (() => void) | null = null;
  lastFailbackAt: number | null = null;
  private openedUnmeasured = false;
  movingOnlyRelay = false;

  constructor(private readonly host: FailbackChannelHost) {}

  watch(): void {
    this.offMeasure ??= this.host.pool()?.onMeasure(() => this.evaluate()) ?? null;
  }

  unwatch(): void {
    this.offMeasure?.();
    this.offMeasure = null;
  }

  onInstall(unmeasured: boolean): void {
    this.openedUnmeasured = unmeasured;
  }

  reset(): void {
    this.openedUnmeasured = false;
    this.unwatch();
  }

  /** Catch up when a `measure()` round completed while this channel was mid-handshake. */
  scheduleCatchup(driver: unknown, openedMeasureSeq: number | undefined): void {
    const pool = this.host.pool();
    if (!pool || openedMeasureSeq === undefined || pool.measureSeq === openedMeasureSeq) return;
    queueMicrotask(() => {
      if (this.host.sameDriver(driver) && pool.measureSeq !== openedMeasureSeq) this.evaluate();
    });
  }

  /** Whether a finished `onlyRelay` failback channel must be discarded instead of installed. */
  isStaleMove(pool: RelayPool | undefined): boolean {
    if (this.host.paths()?.direct === true || pool?.manual !== null) return true;
    const route = this.host.route();
    if (this.host.live()) return route?.kind !== "relay" || route.mode !== "auto";
    // Old channel dropped mid-failback: install the already-opened target unless a fresh connect is already running.
    return this.host.connecting();
  }

  evaluate(): void {
    const pool = this.host.pool();
    if (!pool) return;
    const decision = decidePoolFailback(pool, {
      status: this.host.status(),
      live: this.host.live(),
      moving: this.host.moving(),
      connecting: this.host.connecting(),
      route: this.host.route(),
      paths: this.host.paths(),
      machine: this.host.machine,
      lastFailbackAt: this.lastFailbackAt,
      openedUnmeasured: this.openedUnmeasured,
      on: this.host.onRelays(),
    });
    if (decision.clearUnmeasured) this.openedUnmeasured = false;
    if (!decision.target || !pool.directory) return;
    this.openedUnmeasured = false;
    this.lastFailbackAt = pool.nowMs();
    const exclude = new Set(pool.directory.relays.filter((r) => r.id !== decision.target).map((r) => r.id));
    this.host.moveTo(exclude, decision.target);
  }
}
