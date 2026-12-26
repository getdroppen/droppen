/*
 * Recovery and per-relay refresh budgeting when a relay closes `OPEN` with 4403
 * (`RELAY_FORBIDDEN`): a browser whose cached ticket pre-dates a newly enrolled
 * device gets one fresh ticket, renews the current relay link (`ticket_ok`),
 * and retries `OPEN` once without surfacing a refusal. When the link's ticket
 * is already at or newer than the browser's known chain sequence, automatic
 * retries report the refusal directly without hitting the Hub; the user's
 * "Try again" forces one fresh ticket check.
 */
import { AccountStopped } from "./account/gate";
import type { RelayPool } from "./relays";

/** Per-relay rolling caps on forced ticket refreshes (e.g. after `RELAY_FORBIDDEN` or new hosts). */
export const FORCED_TICKET_LIMIT = 3;
export const FORCED_TICKET_WINDOW_MS = 60_000;
export const FORCED_TICKET_HOURLY_LIMIT = 20;
export const FORCED_TICKET_HOURLY_WINDOW_MS = 60 * 60 * 1000;
/** Minimum pause for forced ticket refreshes on a relay after the Hub answers 429. */
export const RATE_LIMIT_COOLDOWN_MS = 15_000;

export type RefreshTicketResult =
  | { status: "renewed"; ticketSeq: number }
  | { status: "alreadyFresh"; ticketSeq: number }
  | { status: "upToDate" }
  | { status: "throttled"; reason: "rate_limit" | "cap" | "hourly_cap"; retryAfterMs: number };

/** A refusal of a ticket (`relay.max` full, the relay down…). */
export class RelayRefused extends Error {
  constructor(
    readonly relay: string,
    readonly code: string,
    readonly accountSet: string[] = [],
  ) {
    super(`no ticket for ${relay}: ${code}`);
    this.name = "RelayRefused";
  }
}

/** Local throttle on forced ticket refreshes (Hub 429 cooldown, 3/60 s cap, or 20/h cap). */
export class RelayTicketThrottled extends Error {
  constructor(
    readonly relay: string,
    readonly reason: "rate_limit" | "cap" | "hourly_cap",
    readonly retryAfterMs: number,
  ) {
    super("waiting before asking for another relay ticket");
    this.name = "RelayTicketThrottled";
  }
}

/** Per-relay budget for forced ticket refreshes (routine 10-minute renewals do not use this budget). */
export class ForcedTicketBudget {
  private readonly forcedAt = new Map<string, number[]>();
  private readonly blockedUntil = new Map<string, number>();

  noteRateLimit(id: string, now: number, retryAfterMs?: number): void {
    this.blockedUntil.set(id, now + Math.max(retryAfterMs ?? 0, RATE_LIMIT_COOLDOWN_MS));
  }

  /** Consume one forced-refresh slot for `id`, or return the throttle reason and wait duration. */
  take(id: string, now: number): { reason: "rate_limit" | "cap" | "hourly_cap"; retryAfterMs: number } | null {
    const blocked = this.blockedUntil.get(id) ?? 0;
    if (blocked > now) return { reason: "rate_limit", retryAfterMs: blocked - now };
    const hourly = (this.forcedAt.get(id) ?? []).filter((t) => now - t < FORCED_TICKET_HOURLY_WINDOW_MS);
    if (hourly.length >= FORCED_TICKET_HOURLY_LIMIT) {
      this.forcedAt.set(id, hourly);
      return { reason: "hourly_cap", retryAfterMs: Math.max(0, hourly[0]! + FORCED_TICKET_HOURLY_WINDOW_MS - now) };
    }
    const minute = hourly.filter((t) => now - t < FORCED_TICKET_WINDOW_MS);
    if (minute.length >= FORCED_TICKET_LIMIT) {
      this.forcedAt.set(id, hourly);
      return { reason: "cap", retryAfterMs: Math.max(0, minute[0]! + FORCED_TICKET_WINDOW_MS - now) };
    }
    hourly.push(now);
    this.forcedAt.set(id, hourly);
    return null;
  }
}

export type RelayForbiddenAction =
  | { kind: "retry"; requiredTicketSeq: number }
  | { kind: "skip" }
  | { kind: "blocked" }
  | { kind: "refused" };

export interface RelayForbiddenContext {
  pool: RelayPool;
  relay: string;
  seenTicketSeq: number;
  chainSeq: number;
  force: boolean;
  onlyRelay: string | undefined;
  wasRefused: boolean;
  stale: () => boolean;
}

/** Per-channel memory of a `RELAY_FORBIDDEN` that persisted even after an up-to-date ticket. */
export class RelayForbiddenTracker {
  private refused: { relay: string; chainSeq: number } | null = null;
  private forceNext = false;

  reset(): void {
    this.refused = null;
    this.forceNext = false;
  }

  /** Allow the next connect attempt to force one fresh Hub ticket even at the same chain seq. */
  forceRefresh(): void {
    this.refused = null;
    this.forceNext = true;
  }

  consumeForce(): boolean {
    const force = this.forceNext;
    this.forceNext = false;
    return force;
  }

  shouldRefresh(relay: string, chainSeq: number, onlyRelay: string | undefined): boolean {
    return this.forceNext || onlyRelay !== undefined || this.refused?.relay !== relay || this.refused.chainSeq !== chainSeq;
  }

  noteRefused(relay: string, chainSeq: number, onlyRelay: string | undefined): void {
    if (!onlyRelay) this.refused = { relay, chainSeq };
  }
}

/**
 * Refresh the relay ticket after `RELAY_FORBIDDEN` and decide what
 * `MachineChannel.openChannel` does next:
 * - `{ kind: "retry", requiredTicketSeq }`: fresh ticket confirmed on the
 *   current link (or cached after it closed); retry `OPEN`.
 * - `{ kind: "skip" }`: Hub refused a ticket for this relay (`RelayRefused`).
 * - `{ kind: "blocked" }`: Hub refused a ticket for the target of `onlyRelay`.
 * - `{ kind: "refused" }`: link already holds a ticket at the current chain seq
 *   (or an already-refused channel hit a local cap); report the refusal.
 * - throws on transient Hub errors (network, 429, 5xx, 401), local throttle
 *   ({@link RelayTicketThrottled}), `AccountStopped`, stale close, `bad_ticket`,
 *   or renewal timeout — never falsely reporting `notAccepted`.
 */
export async function recoverRelayForbidden(ctx: RelayForbiddenContext): Promise<RelayForbiddenAction> {
  const { pool, relay, seenTicketSeq, chainSeq, force, onlyRelay, wasRefused, stale } = ctx;
  try {
    const res = await pool.refreshLinkTicket(relay, { seenTicketSeq, force, chainSeq });
    if (stale()) throw new Error("the device is no longer open on this page");
    if (res.status === "renewed" || res.status === "alreadyFresh") {
      return { kind: "retry", requiredTicketSeq: res.ticketSeq };
    }
    if (res.status === "upToDate") return { kind: "refused" };
    if (res.reason === "rate_limit" || !wasRefused) {
      throw new RelayTicketThrottled(relay, res.reason, res.retryAfterMs);
    }
    return { kind: "refused" };
  } catch (error) {
    if (stale()) throw new Error("the device is no longer open on this page");
    if (error instanceof AccountStopped) throw error;
    if (error instanceof RelayRefused) return { kind: onlyRelay ? "blocked" : "skip" };
    throw error;
  }
}
