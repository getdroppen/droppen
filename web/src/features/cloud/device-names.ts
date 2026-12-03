/*
 * Device names for account security alerts (`account-alerts.tsx`, `plan.tsx`)
 * and removed-host history (`devices.tsx`).
 *
 * - Browsers and phones (`d-…`) are named by `/v1/me`'s `devices[].uaLabel`,
 *   filtered through `uaLabelOf` (fixed allowlist); the hub keeps `uaLabel` on
 *   removed rows too, so removed browsers stay named.
 * - Devices that run AI (`m-…`) are named by their encrypted status stream
 *   (`useShellMachines` / `shownName`). Because removed or stopped hosts leave
 *   the active shell list, their last known names are cached per account in
 *   `localStorage` (`hostNamesKey`) and cleared on sign-out and wipe.
 * - Anti-spoofing rule: a device whose chain status is `pending` (recovery or
 *   passkey join awaiting approval) NEVER displays a self-reported UA label —
 *   it always falls back to its bare full device id.
 */
import { useEffect, useMemo, useSyncExternalStore } from "react";
import type { ChainState } from "@/lib/e2e";
import type { CloudAccount } from "@/lib/hub/account";
import { type AccountStorage, forgetIn, hostNamesKey, readFrom, writeTo } from "@/lib/hub/account-storage";
import type { HubLink } from "@/lib/hub/link";
import { type MeStore, meStore } from "@/lib/hub/me";
import { uaLabel, uaLabelOf } from "@/lib/hub/ua-label";
import { useShellMachines } from "@/features/machines/shells";

type T = (key: string, opts?: Record<string, unknown>) => string;

const MAX_REMEMBERED_NAME_LEN = 200;
const MAX_REMEMBERED_HOSTS = 128;

let rememberedVersion = 0;
const rememberedWatchers = new Set<() => void>();
const memoryFallback = new Map<string, string>();
const fallbackStorage: AccountStorage = {
  getItem: (k) => memoryFallback.get(k) ?? null,
  setItem: (k, v) => void memoryFallback.set(k, v),
  removeItem: (k) => void memoryFallback.delete(k),
};

function hostNameStorage(): AccountStorage {
  try {
    if (globalThis.localStorage) return globalThis.localStorage;
  } catch {
    // fall back to in-memory storage shared across this tab
  }
  return fallbackStorage;
}

function notifyRemembered(): void {
  rememberedVersion++;
  for (const watch of [...rememberedWatchers]) watch();
}

/** This page's own browser label ("Mac · Safari"), as the hub would make it of its User-Agent. */
export function ownBrowserLabel(): string | null {
  return typeof navigator === "undefined" ? null : uaLabel(navigator.userAgent, (navigator.maxTouchPoints ?? 0) > 1);
}

/**
 * Format a device reference for a security alert: `Name (id)` (or `Name（id）`
 * in CJK via i18n) when a verified name is known, else the complete device id
 * without truncation or empty parentheses.
 */
export function formatAlertDevice(id: string, names: ReadonlyMap<string, string> | null | undefined, t: T): string {
  const raw = names?.get(id)?.trim();
  const name = raw && raw !== id ? raw : null;
  if (!name) return id;
  return t("{{name}} ({{id}})", { name, id });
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
      const trimmed = value.trim().slice(0, MAX_REMEMBERED_NAME_LEN);
      if (id && trimmed && trimmed !== id) out.set(id, trimmed);
    }
  } catch {
    // ignore corrupt storage
  }
  return out;
}

/** Record seen display names of hosts for `account` so removed or stopped hosts retain their names. Returns whether anything changed. */
export function rememberHostNames(
  account: string | null | undefined,
  entries: Iterable<readonly [string, string | null | undefined]>,
  opts: { storage?: AccountStorage; allowed?: (id: string) => boolean } = {},
): boolean {
  if (!account) return false;
  const storage = opts.storage ?? hostNameStorage();
  const current = readRememberedHostNames(account, storage);
  let changed = false;
  for (const [id, raw] of entries) {
    if (!id || typeof raw !== "string") continue;
    const name = raw.trim().slice(0, MAX_REMEMBERED_NAME_LEN);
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
export function rememberHostName(account: string | null | undefined, id: string, name: string | null | undefined, storage?: AccountStorage): boolean {
  return rememberHostNames(account, [[id, name]], { storage });
}

/** Forget remembered host names for `account` (called on sign-out). */
export function forgetRememberedHostNames(account: string | null | undefined, storage: AccountStorage = hostNameStorage()): void {
  if (!account) return;
  forgetIn(storage, hostNamesKey(account));
  notifyRemembered();
}

/** Live view of remembered host names for `account`. */
export function useRememberedHostNames(account: string | null | undefined): ReadonlyMap<string, string> {
  const version = useSyncExternalStore(
    (notify) => {
      rememberedWatchers.add(notify);
      return () => rememberedWatchers.delete(notify);
    },
    () => rememberedVersion,
    () => rememberedVersion,
  );
  return useMemo(() => readRememberedHostNames(account), [account, version]);
}

/** The live `/v1/me` for `account` (read when first shown, then kept current through `link`). */
export function useMe(account: CloudAccount | null | undefined, link?: HubLink | null): MeStore | null {
  const valid = account && account.account && account.api && typeof account.api.me === "function" && account.session ? account : null;
  const meLink = link && typeof link.onControl === "function" && typeof link.onPresence === "function" && typeof link.onState === "function" ? link : null;
  const store = valid ? meStore(valid, meLink) : null;
  useSyncExternalStore(
    (notify) => (store ? store.onChange(notify) : () => undefined),
    () => store?.version ?? 0,
    () => 0,
  );
  useEffect(() => {
    store?.refreshIfStale();
  }, [store]);
  return store;
}

/**
 * Pure name resolver combining `/v1/me` browser UA labels, live host names,
 * and remembered host names while enforcing the anti-spoofing rule for
 * `pending` devices.
 */
export function resolveAccountDeviceNames(input: {
  meDevices?: readonly { id: string; uaLabel?: string | null }[] | null;
  shellMachines?: readonly { key: string; name: string }[] | null;
  rememberedHosts?: ReadonlyMap<string, string> | null;
  selfId?: string | null;
  selfLabel?: string | null;
  chain?: Partial<Pick<ChainState, "deviceRecord">> | null;
  /** When true, only devices already recorded on `chain` (and not `pending`) receive names. */
  chainOnly?: boolean;
}): Map<string, string> {
  const { meDevices, shellMachines, rememberedHosts, selfId, selfLabel, chain, chainOnly = false } = input;
  const names = new Map<string, string>();
  const recordOf = (id: string) => chain?.deviceRecord?.(id);
  const mayName = (id: string): boolean => {
    const rec = recordOf(id);
    if (rec?.status.type === "pending") return false;
    if (chainOnly && !rec) return false;
    return true;
  };
  if (rememberedHosts) {
    for (const [id, raw] of rememberedHosts) {
      const trimmed = raw.trim();
      if (trimmed && trimmed !== id && mayName(id)) names.set(id, trimmed);
    }
  }
  if (meDevices) {
    for (const d of meDevices) {
      const label = uaLabelOf(d.uaLabel);
      if (!label || !mayName(d.id)) continue;
      if (!recordOf(d.id)?.host) names.set(d.id, label);
    }
  }
  if (selfId && selfLabel && !names.has(selfId) && mayName(selfId) && !recordOf(selfId)?.host) {
    names.set(selfId, selfLabel);
  }
  if (shellMachines) {
    for (const m of shellMachines) {
      const trimmed = m.name.trim();
      if (trimmed && trimmed !== m.key && mayName(m.key)) names.set(m.key, trimmed);
    }
  }
  return names;
}

/**
 * Resolve every device's display name for security alerts on `account`.
 * Safe to call even with minimal test doubles.
 */
export function useAccountDeviceNames(
  account: CloudAccount | null | undefined,
  link?: HubLink | null,
  opts: { chainOnly?: boolean } = {},
): ReadonlyMap<string, string> {
  const me = useMe(account, link);
  const machines = useShellMachines();
  const remembered = useRememberedHostNames(account?.account);
  const chain = account?.chain ?? null;

  useEffect(() => {
    if (!account?.account || !machines.length) return;
    rememberHostNames(
      account.account,
      machines.map((m) => [m.key, m.name] as const),
      {
        allowed: (id) => {
          const rec = chain?.deviceRecord?.(id);
          return rec?.status.type !== "pending";
        },
      },
    );
  }, [account?.account, chain, machines]);

  return useMemo(
    () =>
      resolveAccountDeviceNames({
        meDevices: me?.view?.devices,
        shellMachines: machines,
        rememberedHosts: remembered,
        selfId: account?.deviceId,
        selfLabel: ownBrowserLabel(),
        chain,
        chainOnly: opts.chainOnly,
      }),
    [me?.view?.devices, machines, remembered, account?.deviceId, chain, opts.chainOnly],
  );
}
