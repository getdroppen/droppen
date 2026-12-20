/*
 * Per-account cache of last-seen AI host (`m-…`) display names.
 *
 * Host display names originate from end-to-end encrypted status streams. When a
 * host is removed or stops running AI, its offline copy leaves the active shell
 * list, so its last known name is kept in `localStorage` under
 * `hostNamesKey(account)` (and included in move bundles via `MOVED_PREFIXES`).
 * This is the only E2E-derived data stored in plaintext in `localStorage`; it
 * is low-sensitivity, bounded (at most 128 hosts × 64 code points), and sealed
 * and cleared immediately on sign-out, account deletion, and browser wipe.
 *
 * Security lifecycle:
 * - Names are sanitized (control characters and Unicode bidi overrides removed)
 *   and capped at `MAX_ALERT_NAME_LEN` (64 code points).
 * - On sign-out or browser wipe (`forgetBrowser`), the account is sealed first
 *   and then cleared from both `localStorage` and the in-memory fallback, and a
 *   `BroadcastChannel` seal message notifies any other open tabs on this origin
 *   (backed up by the `storage` event) so neither this tab nor another tab can
 *   write names back before navigation completes. A subsequent `HubShell.start()`
 *   unseals the account in the newly signed-in tab.
 * - Every tab hears those seals from the moment this module loads (where there
 *   is `localStorage`), not only once it wrote or read a name itself: a tab
 *   that never named a host must not write names back after another tab
 *   signed out. And an account that stopped in this tab (`gate`, `gate.ts`)
 *   writes none.
 */
import { type AccountStorage, forgetIn, hostNamesKey, readFrom, writeTo } from "./account-storage";
import type { Gate } from "./account/gate";

export const MAX_ALERT_NAME_LEN = 64;
const MAX_REMEMBERED_HOSTS = 128;
export const HOST_NAMES_CHANNEL = "rh.hub.host-names";
const HOST_NAMES_PREFIX = "rh.hub.host-names.";
/**
 * Short window after sealing during which a tab deletes stray cross-tab writes
 * racing sign-out. After this window, a write from another tab is treated as a
 * fresh signed-in session and left intact so an unrefreshed signed-out tab
 * cannot break host-name caching or cascade a seal back to the new session.
 */
export const SEAL_RACE_GRACE_MS = 5_000;

// Control characters (Cc), Unicode bidi marks/overrides/isolates, line/paragraph separators, and BOM.
const UNSAFE_NAME_CHARS = /[\p{Cc}\u061C\u200E\u200F\u2028-\u202E\u2066-\u2069\uFEFF]/gu;

let rememberedVersion = 0;
const rememberedWatchers = new Set<() => void>();
const sealedAt = new Map<string, number>();
const memoryFallback = new Map<string, string>();
const fallbackStorage: AccountStorage = {
  getItem: (k) => memoryFallback.get(k) ?? null,
  setItem: (k, v) => void memoryFallback.set(k, v),
  removeItem: (k) => void memoryFallback.delete(k),
};

let crossTabChannelReady = false;
let crossTabStorageReady = false;
let crossTabChannel: BroadcastChannel | null = null;

function unrefChannel(channel: BroadcastChannel): BroadcastChannel {
  (channel as unknown as { unref?: () => void }).unref?.();
  return channel;
}

function defaultLocalStorage(): Storage | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

function hostNameStorage(): AccountStorage {
  return defaultLocalStorage() ?? fallbackStorage;
}

function notifyRemembered(): void {
  rememberedVersion++;
  for (const watch of [...rememberedWatchers]) watch();
}

function applyCrossTabSeal(account: string, storage: AccountStorage | null = defaultLocalStorage(), now = Date.now()): void {
  sealedAt.set(account, now);
  const key = hostNamesKey(account);
  if (storage) forgetIn(storage, key);
  memoryFallback.delete(key);
  notifyRemembered();
}

/**
 * Handle a cross-tab `storage` event for remembered host names:
 * - key removal (`newValue === null`) seals the account and clears any raced key;
 * - a write (`newValue !== null`) for an account sealed within
 *   `SEAL_RACE_GRACE_MS` deletes the stray raced key; past that grace window,
 *   writes are left alone so a stale signed-out tab never clobbers or re-seals
 *   a new session after re-login;
 * - full storage clear (`key === null`) clears the in-memory fallback.
 */
export function handleHostNameStorageEvent(
  ev: { key?: string | null; newValue?: string | null },
  storage: AccountStorage | null = defaultLocalStorage(),
  now = Date.now(),
): void {
  if (ev.key === null) {
    memoryFallback.clear();
    notifyRemembered();
    return;
  }
  if (typeof ev.key === "string" && ev.key.startsWith(HOST_NAMES_PREFIX)) {
    const acct = ev.key.slice(HOST_NAMES_PREFIX.length);
    const sealedSince = acct ? sealedAt.get(acct) : undefined;
    if (acct && ev.newValue === null) {
      applyCrossTabSeal(acct, storage, now);
    } else if (acct && sealedSince !== undefined) {
      const age = now - sealedSince;
      if (age >= 0 && age <= SEAL_RACE_GRACE_MS) {
        // Within the sign-out race grace window: delete the stray raced key.
        if (storage) forgetIn(storage, ev.key);
        memoryFallback.delete(ev.key);
      }
      notifyRemembered();
    } else {
      notifyRemembered();
    }
  }
}

function ensureCrossTab(): void {
  if (!crossTabChannelReady) {
    crossTabChannelReady = true;
    const Channel = (globalThis as { BroadcastChannel?: typeof BroadcastChannel }).BroadcastChannel;
    if (typeof Channel === "function") {
      try {
        const ch = unrefChannel(new Channel(HOST_NAMES_CHANNEL));
        ch.addEventListener("message", (event: MessageEvent) => {
          const data = event.data as { type?: unknown; account?: unknown } | null;
          if (data?.type === "seal" && typeof data.account === "string" && data.account) {
            applyCrossTabSeal(data.account);
          }
        });
        crossTabChannel = ch;
      } catch {
        // BroadcastChannel unavailable in this environment
      }
    }
  }
  if (!crossTabStorageReady) {
    const target = globalThis as unknown as { addEventListener?: (type: string, fn: (e: unknown) => void) => void };
    if (typeof target.addEventListener === "function") {
      crossTabStorageReady = true;
      target.addEventListener("storage", (e: unknown) => {
        handleHostNameStorageEvent(e as { key?: string | null; newValue?: string | null });
      });
    }
  }
}

function broadcastSeal(account: string): void {
  ensureCrossTab();
  try {
    crossTabChannel?.postMessage({ type: "seal", account });
  } catch {
    // other tabs still observe the `storage` event
  }
}

/**
 * Strip control characters and Unicode bidi control characters, trim, and cap
 * to `MAX_ALERT_NAME_LEN` Unicode code points. Returns `null` when empty.
 */
export function sanitizeDeviceName(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const cleaned = raw.replace(UNSAFE_NAME_CHARS, "").trim();
  if (!cleaned) return null;
  const truncated = Array.from(cleaned).slice(0, MAX_ALERT_NAME_LEN).join("").trim();
  return truncated || null;
}

/** Seal `account` so no subsequent write can repopulate its remembered host names until unsealed. */
export function sealRememberedHostNames(account: string | null | undefined, now = Date.now()): void {
  if (account) sealedAt.set(account, now);
}

/** Re-enable remembering host names for `account` (called when a new shell starts on sign-in). */
export function unsealRememberedHostNames(account: string | null | undefined): void {
  if (account) sealedAt.delete(account);
}

/** Whether `account` is currently sealed against host-name writes. */
export function isRememberedHostNamesSealed(account: string | null | undefined): boolean {
  return Boolean(account && sealedAt.has(account));
}

/** Read the last seen names of hosts (`m-…`) cached for `account`. */
export function readRememberedHostNames(account: string | null | undefined, storage: AccountStorage = hostNameStorage()): Map<string, string> {
  const out = new Map<string, string>();
  if (!account) return out;
  const raw = readFrom(storage, hostNamesKey(account));
  if (!raw) return out;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return out;
    for (const [id, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof value !== "string") continue;
      const clean = sanitizeDeviceName(value);
      if (id && clean && clean !== id) out.set(id, clean);
    }
  } catch {
    // ignore corrupt storage
  }
  return out;
}

/**
 * Record seen display names of hosts for `account` so removed or stopped hosts
 * retain their names. No-ops while `account` is sealed, or once the account
 * stopped in this tab (`gate`: `CloudAccount.life`). Returns whether anything
 * changed.
 */
export function rememberHostNames(
  account: string | null | undefined,
  entries: Iterable<readonly [string, string | null | undefined]>,
  opts: { storage?: AccountStorage; allowed?: (id: string) => boolean; gate?: Pick<Gate, "stopped"> } = {},
): boolean {
  if (!account || sealedAt.has(account) || opts.gate?.stopped) return false;
  const storage = opts.storage ?? hostNameStorage();
  if (storage === defaultLocalStorage()) ensureCrossTab();
  const current = readRememberedHostNames(account, storage);
  let changed = false;
  for (const [id, raw] of entries) {
    if (!id) continue;
    const name = sanitizeDeviceName(raw);
    if (!name || name === id) continue;
    if (opts.allowed && !opts.allowed(id)) continue;
    if (current.get(id) !== name) {
      current.delete(id);
      current.set(id, name);
      changed = true;
    }
  }
  if (!changed) return false;
  while (current.size > MAX_REMEMBERED_HOSTS) {
    const oldest = current.keys().next().value;
    if (oldest === undefined) break;
    current.delete(oldest);
  }
  writeTo(storage, hostNamesKey(account), JSON.stringify(Object.fromEntries(current)));
  notifyRemembered();
  return true;
}

/** Record one host's display name for `account`. */
export function rememberHostName(
  account: string | null | undefined,
  id: string,
  name: string | null | undefined,
  opts?: AccountStorage | { storage?: AccountStorage; allowed?: (id: string) => boolean; gate?: Pick<Gate, "stopped"> },
): boolean {
  const resolved = opts && "getItem" in opts ? { storage: opts } : opts;
  return rememberHostNames(account, [[id, name]], resolved);
}

/**
 * Seal `account` against further writes and forget remembered host names from
 * both `storage` and the in-memory fallback (called on sign-out and wipe).
 * When clearing `localStorage`, broadcasts the seal to other same-origin tabs.
 */
export function forgetRememberedHostNames(account: string | null | undefined, storage: AccountStorage = hostNameStorage(), now = Date.now()): void {
  if (!account) return;
  sealedAt.set(account, now);
  const key = hostNamesKey(account);
  forgetIn(storage, key);
  memoryFallback.delete(key);
  if (storage === defaultLocalStorage()) broadcastSeal(account);
  notifyRemembered();
}

/** Subscribe to remembered host-name updates (for `useSyncExternalStore`). */
export function subscribeRememberedHostNames(notify: () => void): () => void {
  if (defaultLocalStorage()) ensureCrossTab();
  rememberedWatchers.add(notify);
  return () => rememberedWatchers.delete(notify);
}

/** Monotonic version counter for `useSyncExternalStore`. */
export function rememberedHostNamesVersion(): number {
  return rememberedVersion;
}

// Heard from the start: another tab's seal reaches this one whether or not it ever named a host.
if (defaultLocalStorage()) ensureCrossTab();
