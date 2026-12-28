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
 * zeroed when expired (by an active deadline timer as well as on read), used,
 * replaced, signed out, or switched to another account.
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
  timer: ReturnType<typeof setTimeout> | null;
}

let active: CachedEntry | null = null;
let pendingCommit: (EnrollCodeCacheKey & { machine: string; promise: Promise<void> }) | null = null;

function sameKey(a: EnrollCodeCacheKey, b: EnrollCodeCacheKey): boolean {
  return a.account === b.account && a.deviceId === b.deviceId && a.origin === b.origin;
}

function cloneCode(code: EnrollCode): EnrollCode {
  return {
    accountFingerprint: new Uint8Array(code.accountFingerprint),
    secret: new Uint8Array(code.secret),
  };
}

/** Overwrite the secret and fingerprint bytes of an enrollment code with zeroes. */
export function zeroEnrollCode(code: EnrollCode): void {
  code.secret.fill(0);
  code.accountFingerprint.fill(0);
}

/** Drop and zero any cached enrollment code in memory. */
export function clearCachedEnrollCode(): void {
  pendingCommit = null;
  if (!active) return;
  const old = active;
  active = null;
  if (old.timer !== null) clearTimeout(old.timer);
  old.offAbort?.();
  zeroEnrollCode(old.code);
}

/** Remember an in-flight chain commit for `key` so an immediate return waits for its outcome instead of asking again. */
export function trackEnrollCommit(key: EnrollCodeCacheKey, machine: string, promise: Promise<void>): void {
  const entry = { account: key.account, deviceId: key.deviceId, origin: key.origin, machine, promise };
  pendingCommit = entry;
  void promise.finally(() => {
    if (pendingCommit === entry) pendingCommit = null;
  });
}

/** Return the in-flight chain commit for `key`, or `null`. */
export function getEnrollCommit(key: EnrollCodeCacheKey): { machine: string; promise: Promise<void> } | null {
  if (!pendingCommit || !sameKey(pendingCommit, key)) return null;
  return { machine: pendingCommit.machine, promise: pendingCommit.promise };
}

/**
 * Remember an unexpired enrollment code in memory for this tab.
 * If `signal` is already aborted or `deadline` has already passed, nothing is kept.
 */
export function rememberEnrollCode(
  key: EnrollCodeCacheKey,
  code: EnrollCode,
  deadline: number,
  signal?: AbortSignal,
): void {
  clearCachedEnrollCode();
  if (signal?.aborted) return;
  const delay = deadline - Date.now();
  if (!Number.isFinite(delay) || delay <= 0) return;
  const stored = cloneCode(code);
  let offAbort: (() => void) | null = null;
  if (signal) {
    const onAbort = () => clearCachedEnrollCode();
    signal.addEventListener("abort", onAbort, { once: true });
    offAbort = () => signal.removeEventListener("abort", onAbort);
  }
  const timer = setTimeout(() => {
    if (active?.timer === timer) clearCachedEnrollCode();
  }, delay);
  (timer as { unref?: () => void }).unref?.();
  active = {
    account: key.account,
    deviceId: key.deviceId,
    origin: key.origin,
    code: stored,
    deadline,
    offAbort,
    timer,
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
