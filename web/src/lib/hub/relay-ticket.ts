/*
 * Recovery when a relay closes `OPEN` with 4403 (`RELAY_FORBIDDEN`): a browser
 * whose cached ticket pre-dates a newly enrolled device gets one fresh ticket,
 * renews the open relay link (`ticket_ok`), and retries `OPEN` once without
 * surfacing a refusal. Persistent refusals stop requesting tickets until the
 * account chain changes, the channel closes/opens, or the user asks to retry.
 */
import { AccountStopped } from "./account/gate";
import { HubApiError } from "./api";
import { type RelayPool, RelayRefused } from "./relays";
import type { RelayLink } from "./relay-link";

export type RelayForbiddenAction = "retry" | "skip" | "blocked" | "refused";

export interface RelayForbiddenContext {
  pool: RelayPool;
  relay: string;
  link: RelayLink;
  ticketVersion: number;
  onlyRelay: string | undefined;
  wasRefused: boolean;
  stale: () => boolean;
}

/** Per-channel memory of a `RELAY_FORBIDDEN` that persisted even after a confirmed fresh ticket. */
export class RelayForbiddenTracker {
  private refused: { relay: string; chainSeq: number } | null = null;

  reset(): void {
    this.refused = null;
  }

  shouldRefresh(relay: string, chainSeq: number, onlyRelay: string | undefined): boolean {
    return onlyRelay !== undefined || this.refused?.relay !== relay || this.refused.chainSeq !== chainSeq;
  }

  noteRefused(relay: string, chainSeq: number, onlyRelay: string | undefined): void {
    if (!onlyRelay) this.refused = { relay, chainSeq };
  }
}

/**
 * Refresh the relay ticket once after `RELAY_FORBIDDEN` and decide what
 * `MachineChannel.openChannel` does next:
 * - `"retry"`: ticket confirmed on `link` (or `link` closed after caching the
 *   fresh ticket), so the next attempt can retry `OPEN`.
 * - `"skip"`: Hub refused a ticket for this relay (`RelayRefused`) and another
 *   carrier may be tried.
 * - `"blocked"`: Hub refused a ticket for the target of an `onlyRelay` move.
 * - `"refused"`: local per-relay refresh cap hit; fall through to the refusal.
 * - throws on transient Hub errors (network, 429, 5xx, 401), `AccountStopped`,
 *   stale channel close, or a relay that rejected/timed out the renewal — never
 *   falsely reporting `notAccepted`.
 */
export async function recoverRelayForbidden(ctx: RelayForbiddenContext): Promise<RelayForbiddenAction> {
  const { pool, relay, link, ticketVersion, onlyRelay, wasRefused, stale } = ctx;
  try {
    const res = await pool.refreshLinkTicket(relay, link, ticketVersion);
    if (stale()) throw new Error("the device is no longer open on this page");
    if (res.status === "renewed" || res.status === "alreadyFresh") return "retry";
    if (res.reason === "rate_limit" || !wasRefused) {
      throw new HubApiError(429, "rate", "rate limited", { retryAfterMs: res.retryAfterMs });
    }
    return "refused";
  } catch (error) {
    if (stale()) throw new Error("the device is no longer open on this page");
    if (error instanceof AccountStopped) throw error;
    if (error instanceof RelayRefused) return onlyRelay ? "blocked" : "skip";
    if (error instanceof HubApiError) throw error;
    if (error instanceof Error && error.message === "the relay did not confirm the renewed ticket in time") {
      pool.noteFailure(relay, error.message);
    }
    throw error;
  }
}
