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
 *   `localStorage` (`hostNamesKey`, the only E2E-derived plaintext note;
 *   bounded, low-sensitivity, sealed across tabs and cleared on sign-out/wipe).
 * - Anti-spoofing rules:
 *   1. Only devices recorded on the verified chain may be named (never
 *      off-chain devices, such as new-password registrations).
 *   2. Devices currently `pending` NEVER receive a name.
 *   3. Trust is transitive back to the genesis device (`addedSeq === 0`):
 *      - a recovery/passkey joiner is trusted only if explicitly approved by a
 *        device-signed `approveDevice` entry whose signer is itself trusted;
 *      - a device added by `addDevice` / `addDevice3` / `addMachine` is trusted
 *        only if the adding signer is itself trusted (so a self-activated
 *        unapproved admin cannot bless or add named devices).
 */
import { useEffect, useMemo, useSyncExternalStore } from "react";
import type { ChainState } from "@/lib/e2e";
import type { CloudAccount } from "@/lib/hub/account";
import {
  forgetRememberedHostNames,
  isRememberedHostNamesSealed,
  MAX_ALERT_NAME_LEN,
  readRememberedHostNames,
  rememberedHostNamesVersion,
  rememberHostName,
  rememberHostNames,
  sanitizeDeviceName,
  sealRememberedHostNames,
  subscribeRememberedHostNames,
  unsealRememberedHostNames,
} from "@/lib/hub/host-names";
import type { HubLink } from "@/lib/hub/link";
import { type MeStore, meStore } from "@/lib/hub/me";
import { uaLabel, uaLabelOf } from "@/lib/hub/ua-label";
import { useShellMachines } from "@/features/machines/shells";

export {
  forgetRememberedHostNames,
  isRememberedHostNamesSealed,
  MAX_ALERT_NAME_LEN,
  readRememberedHostNames,
  rememberHostName,
  rememberHostNames,
  sanitizeDeviceName,
  sealRememberedHostNames,
  unsealRememberedHostNames,
};

type T = (key: string, opts?: Record<string, unknown>) => string;

/** Minimal chain surface needed to verify whether a device may be named. */
export type DeviceNameChain = Partial<Pick<ChainState, "deviceRecord" | "entryAt">>;

/** This page's own browser label ("Mac · Safari"), as the hub would make it of its User-Agent. */
export function ownBrowserLabel(): string | null {
  return typeof navigator === "undefined" ? null : uaLabel(navigator.userAgent, (navigator.maxTouchPoints ?? 0) > 1);
}

/**
 * Whether `id` is a chain-verified, transitively trusted device that may show a
 * display name or allowlisted UA label in security alerts.
 *
 * Traces the approval / addition chain back to the genesis device
 * (`addedSeq === 0`):
 * - off-chain and `pending` devices return `false`;
 * - recovery/passkey joiners require a device-signed `approveDevice` entry
 *   whose signer is itself trusted (never self-activated or unapproved);
 * - normally added devices (`addedSeq > 0`) require their adding signer
 *   (`addDevice` / `addDevice3` / `addMachine`) to itself be trusted.
 */
export function mayNameDevice(chain: DeviceNameChain | null | undefined, id: string): boolean {
  return checkDeviceTrusted(chain, id, new Set());
}

function checkDeviceTrusted(chain: DeviceNameChain | null | undefined, id: string, visiting: Set<string>): boolean {
  if (visiting.has(id)) return false;
  const rec = chain?.deviceRecord?.(id);
  if (!rec || rec.status.type === "pending") return false;
  visiting.add(id);
  if (rec.viaRecovery || rec.viaPasskey !== null) {
    if (rec.activatedSeq === null) return false;
    const entry = chain?.entryAt?.(rec.activatedSeq);
    if (entry?.draft.signer.type !== "device" || entry.draft.action.type !== "approveDevice" || entry.draft.action.id !== id) {
      return false;
    }
    return checkDeviceTrusted(chain, entry.draft.signer.id, visiting);
  }
  if (rec.addedSeq === 0) return true;
  const entry = chain?.entryAt?.(rec.addedSeq);
  if (entry?.draft.signer.type !== "device") return false;
  const action = entry.draft.action;
  const addsThis =
    (action.type === "addDevice" && action.device.id === id) ||
    (action.type === "addDevice3" && action.device.id === id) ||
    (action.type === "addMachine" && action.machine.id === id);
  if (!addsThis) return false;
  return checkDeviceTrusted(chain, entry.draft.signer.id, visiting);
}

/**
 * Format a device reference for a security alert: `Name (id)` (or `Name（id）`
 * in CJK via i18n) when a verified name is known, else the complete device id
 * without truncation or empty parentheses. Control and bidi characters are
 * stripped and names are capped at 64 code points.
 */
export function formatAlertDevice(id: string, names: ReadonlyMap<string, string> | null | undefined, t: T): string {
  const clean = sanitizeDeviceName(names?.get(id));
  const name = clean && clean !== id ? clean : null;
  if (!name) return id;
  return t("{{name}} ({{id}})", { name, id });
}

/** Live view of remembered host names for `account`. */
export function useRememberedHostNames(account: string | null | undefined): ReadonlyMap<string, string> {
  const version = useSyncExternalStore(subscribeRememberedHostNames, rememberedHostNamesVersion, rememberedHostNamesVersion);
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
 * and remembered host names while enforcing on-chain trust and anti-spoofing
 * rules (`mayNameDevice`).
 */
export function resolveAccountDeviceNames(input: {
  meDevices?: readonly { id: string; uaLabel?: string | null }[] | null;
  shellMachines?: readonly { key: string; name: string }[] | null;
  rememberedHosts?: ReadonlyMap<string, string> | null;
  selfId?: string | null;
  selfLabel?: string | null;
  chain?: DeviceNameChain | null;
}): Map<string, string> {
  const { meDevices, shellMachines, rememberedHosts, selfId, selfLabel, chain } = input;
  const names = new Map<string, string>();
  const recordOf = (id: string) => chain?.deviceRecord?.(id);
  const mayName = (id: string): boolean => mayNameDevice(chain, id);

  if (rememberedHosts) {
    for (const [id, raw] of rememberedHosts) {
      const clean = sanitizeDeviceName(raw);
      if (clean && clean !== id && mayName(id)) names.set(id, clean);
    }
  }
  if (meDevices) {
    for (const d of meDevices) {
      const label = uaLabelOf(d.uaLabel);
      if (!label || !mayName(d.id)) continue;
      const rec = recordOf(d.id);
      if (!rec?.host && !rec?.ranAi) names.set(d.id, label);
    }
  }
  const cleanSelf = uaLabelOf(selfLabel);
  const selfRec = selfId ? recordOf(selfId) : undefined;
  if (selfId && cleanSelf && !names.has(selfId) && mayName(selfId) && !selfRec?.host && !selfRec?.ranAi) {
    names.set(selfId, cleanSelf);
  }
  if (shellMachines) {
    for (const m of shellMachines) {
      const clean = sanitizeDeviceName(m.name);
      if (clean && clean !== m.key && mayName(m.key)) names.set(m.key, clean);
    }
  }
  return names;
}

/**
 * Resolve every trusted on-chain device's display name for security alerts on
 * `account`. Safe to call even with minimal test doubles.
 */
export function useAccountDeviceNames(account: CloudAccount | null | undefined, link?: HubLink | null): ReadonlyMap<string, string> {
  const me = useMe(account, link);
  const machines = useShellMachines();
  const remembered = useRememberedHostNames(account?.account);
  const chain = account?.chain ?? null;
  const machinesKey = machines.map((m) => `${m.key}\t${m.name}`).join("\n");

  useEffect(() => {
    if (!account?.account || !machines.length) return;
    rememberHostNames(
      account.account,
      machines.map((m) => [m.key, m.name] as const),
      { allowed: (id) => mayNameDevice(chain, id) },
    );
    // `machinesKey` captures every `(key, name)` change without re-running on identical snapshots.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [account?.account, chain, machinesKey]);

  return useMemo(
    () =>
      resolveAccountDeviceNames({
        meDevices: me?.view?.devices,
        shellMachines: machines,
        rememberedHosts: remembered,
        selfId: account?.deviceId,
        selfLabel: ownBrowserLabel(),
        chain,
      }),
    [me?.view?.devices, machines, remembered, account?.deviceId, chain],
  );
}
