/*
 * In-memory cache of the active enrollment code for this browser tab.
 *
 * The hub has no route to revoke an unused enrollment code (`POST /v1/enrollments`
 * and `GET /v1/enrollments/{token}` only), and waiting codes count toward the
 * account's `hosts.max` limit until they expire. Remembering the unexpired code
 * in memory lets leaving and returning to "add a device that runs AI" reuse the
 * same code instead of consuming another slot.
 *
 * The code and its secret NEVER enter any storage (`localStorage`, `sessionStorage`,
 * IndexedDB, or URL). They live only in this module variable and are dropped and
 * zeroed when expired, used, replaced, signed out, or switched to another account.
 */
import type { EnrollCode } from "@/lib/e2e";

export interface EnrollCodeCacheKey {
  account: string;
  deviceId: string;
  origin: string;
}

interface CachedEntry extends EnrollCodeCacheKey {
  code: EnrollCode;
  deadline: number;
  offAbort: (() => void) | null;
}

let active: CachedEntry | null = null;

function cloneCode(code: EnrollCode): EnrollCode {
  return {
    accountFingerprint: new Uint8Array(code.accountFingerprint),
    secret: new Uint8Array(code.secret),
  };
}

function zeroCode(code: EnrollCode): void {
  code.secret.fill(0);
  code.accountFingerprint.fill(0);
}

/** Drop and zero any cached enrollment code in memory. */
export function clearCachedEnrollCode(): void {
  if (!active) return;
  const old = active;
  active = null;
  old.offAbort?.();
  zeroCode(old.code);
}

/**
 * Remember an unexpired enrollment code in memory for this tab.
 * If `signal` is already aborted, nothing is kept.
 */
export function rememberEnrollCode(
  key: EnrollCodeCacheKey,
  code: EnrollCode,
  deadline: number,
  signal?: AbortSignal,
): void {
  clearCachedEnrollCode();
  if (signal?.aborted) return;
  const stored = cloneCode(code);
  let offAbort: (() => void) | null = null;
  if (signal) {
    const onAbort = () => clearCachedEnrollCode();
    signal.addEventListener("abort", onAbort, { once: true });
    offAbort = () => signal.removeEventListener("abort", onAbort);
  }
  active = {
    account: key.account,
    deviceId: key.deviceId,
    origin: key.origin,
    code: stored,
    deadline,
    offAbort,
  };
}

/**
 * Return the cached unexpired enrollment code for `key`, or `null`.
 * A mismatch (different account, device, or origin) or expiry evicts and zeroes
 * the held entry immediately so one account's code never lingers for another.
 */
export function getCachedEnrollCode(
  key: EnrollCodeCacheKey,
  now = Date.now(),
): { code: EnrollCode; deadline: number } | null {
  if (!active) return null;
  if (
    active.account !== key.account ||
    active.deviceId !== key.deviceId ||
    active.origin !== key.origin ||
    now >= active.deadline
  ) {
    clearCachedEnrollCode();
    return null;
  }
  return { code: cloneCode(active.code), deadline: active.deadline };
}
