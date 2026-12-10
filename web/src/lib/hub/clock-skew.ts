/*
 * Clock-skew refusal handling for the hub and relay clients:
 *
 * - parsing `code: "clock_skew"` + `server_time_ms` from HTTP (`HubApiError`)
 *   and WebSocket `error` frames;
 * - slow equal-jitter backoff (30 s -> 60 s -> 120 s -> 300 s) so a device
 *   whose system clock is off does not hammer sign-in endpoints;
 * - wall-vs-monotonic clock jump detection (`|(now - mono) - base| > 15 s`,
 *   checked every 10 s) so fixing the device's clock interrupts backoff at once;
 * - friendly skew direction and span formatting for the UI.
 */
import { clockSkewParts, formatClockSkewSpan, type ClockSkewParts } from "@/lib/format";
import { HubApiError } from "./api-views";

export { clockSkewParts, formatClockSkewSpan, type ClockSkewParts };

const CLOCK_SKEW_CODE = "clock_skew";

/** Equal-jitter backoff caps for `clock_skew` refusals: 30 s -> 60 s -> 120 s -> 300 s. */
export const CLOCK_SKEW_BACKOFF_CAPS_MS = [30_000, 60_000, 120_000, 300_000] as const;

/** How often a waiting client checks whether the system wall clock jumped relative to monotonic time. */
export const CLOCK_JUMP_CHECK_MS = 10_000;

/** Minimum wall-vs-monotonic drift (ms) treated as a clock correction jump. */
export const CLOCK_JUMP_THRESHOLD_MS = 15_000;

/** Snapshot of a `clock_skew` refusal reported by the hub or a relay. */
export interface ClockSkewInfo {
  /** Server Unix epoch clock in ms, or `null` when omitted by the server. */
  serverTimeMs: number | null;
  /** Estimated local clock offset in ms (`localMs - serverTimeMs`; positive = local ahead, negative = local behind). */
  offsetMs: number | null;
}

/** Validate a server epoch timestamp field (`server_time_ms`). */
function parseServerTimeMs(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

/** Whether `error` is a `HubApiError` carrying `code === "clock_skew"`. */
export function isClockSkewError(error: unknown): error is HubApiError & { readonly code: "clock_skew" } {
  return error instanceof HubApiError && error.code === CLOCK_SKEW_CODE;
}

/** Build `ClockSkewInfo` from an HTTP `clock_skew` `HubApiError`. */
export function clockSkewInfoFromError(error: HubApiError, nowMs = Date.now()): ClockSkewInfo {
  const serverTimeMs = parseServerTimeMs(error.serverTimeMs);
  return { serverTimeMs, offsetMs: serverTimeMs !== null ? nowMs - serverTimeMs : null };
}

const accountClockSkews = new Map<string, ClockSkewInfo>();
const accountClockSkewListeners = new Set<() => void>();

/** Latest HTTP `clock_skew` refusal observed for `account` (`null` when clear). */
export function accountClockSkew(account: string): ClockSkewInfo | null {
  return accountClockSkews.get(account) ?? null;
}

/** Update or clear the active HTTP `clock_skew` state for `account` and notify listeners. */
export function noteAccountClockSkew(account: string, info: ClockSkewInfo | null): void {
  const prev = accountClockSkews.get(account) ?? null;
  if (info === null) {
    if (prev === null) return;
    accountClockSkews.delete(account);
  } else {
    if (prev && prev.serverTimeMs === info.serverTimeMs && prev.offsetMs === info.offsetMs) return;
    accountClockSkews.set(account, info);
  }
  for (const fn of [...accountClockSkewListeners]) fn();
}

/** Subscribe to changes in any account's HTTP `clock_skew` state. */
export function onAccountClockSkew(fn: () => void): () => void {
  accountClockSkewListeners.add(fn);
  return () => {
    accountClockSkewListeners.delete(fn);
  };
}

/** Extract `ClockSkewInfo` from a WebSocket control frame (`{ t: "error", code: "clock_skew", server_time_ms? }`). */
export function parseWsClockSkew(message: Record<string, unknown>, nowMs = Date.now()): ClockSkewInfo | null {
  if (message.t !== "error" || message.code !== CLOCK_SKEW_CODE) return null;
  const serverTimeMs = parseServerTimeMs(message.server_time_ms);
  return { serverTimeMs, offsetMs: serverTimeMs !== null ? nowMs - serverTimeMs : null };
}

/**
 * Equal-jitter slow backoff (`[0.5 * cap, cap]`) stepping through
 * `30 s -> 60 s -> 120 s -> 300 s`.
 */
export class ClockSkewBackoff {
  private step = 0;

  nextDelayMs(random: () => number = Math.random): number {
    const cap = CLOCK_SKEW_BACKOFF_CAPS_MS[Math.min(this.step, CLOCK_SKEW_BACKOFF_CAPS_MS.length - 1)]!;
    this.step = Math.min(this.step + 1, CLOCK_SKEW_BACKOFF_CAPS_MS.length - 1);
    const r = Math.min(1, Math.max(0, random()));
    return Math.round(cap * (0.5 + 0.5 * r));
  }

  reset(): void {
    this.step = 0;
  }
}

export interface ClockJumpOptions {
  now?: () => number;
  mono?: () => number;
  thresholdMs?: number;
}

/**
 * Tracks the baseline `Date.now() - performance.now()` difference and reports
 * when wall time jumps by more than `thresholdMs` (15 s by default) relative
 * to monotonic time, re-anchoring on each detected jump.
 */
export class ClockJumpDetector {
  private readonly now: () => number;
  private readonly mono: () => number;
  private readonly thresholdMs: number;
  private base: number;

  constructor(opts: ClockJumpOptions = {}) {
    this.now = opts.now ?? Date.now;
    this.mono = opts.mono ?? (() => performance.now());
    this.thresholdMs = opts.thresholdMs ?? CLOCK_JUMP_THRESHOLD_MS;
    this.base = this.now() - this.mono();
  }

  reanchor(): void {
    this.base = this.now() - this.mono();
  }

  check(): boolean {
    const current = this.now() - this.mono();
    if (Math.abs(current - this.base) > this.thresholdMs) {
      this.base = current;
      return true;
    }
    return false;
  }
}

export interface WatchClockJumpOptions extends ClockJumpOptions {
  intervalMs?: number;
}

/** Poll `ClockJumpDetector` every `intervalMs` (default 10 s) and invoke `onJump` on wall-clock correction. */
export function watchClockJump(onJump: () => void, opts: WatchClockJumpOptions = {}): () => void {
  const detector = new ClockJumpDetector(opts);
  const timer = setInterval(() => {
    if (detector.check()) onJump();
  }, opts.intervalMs ?? CLOCK_JUMP_CHECK_MS);
  (timer as { unref?: () => void }).unref?.();
  return () => clearInterval(timer);
}
