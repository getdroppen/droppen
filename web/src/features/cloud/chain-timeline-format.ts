/*
 * Pure formatting and summary helpers for the `/devices` key state summary and
 * verified device-chain timeline (`key-state-timeline.tsx`).
 *
 * Security invariants (#776 / #943):
 * - Device display names come strictly from `formatAlertDevice(id, names, t)`,
 *   whose `names` map is filtered by `mayNameDevice` (transitive trust back to
 *   genesis).
 * - Joining / self-activating targets of `recoveryJoin`, `recoveryJoin3`,
 *   passkey-signed `addDevice3`, `passkeyActivate`, and `activateRecovered`
 *   ALWAYS render as bare device ids, even if a caller passes a name for them.
 * - All chain methods are accessed defensively via optional chaining so minimal
 *   test doubles never throw.
 */
import {
  ASSURANCE_ON_DEVICE,
  type ChainState,
  type Entry,
  hex,
  PAUSE_CANCELLED,
  PAUSE_COMPLETED,
  PAUSE_START,
  type PauseRemoval,
  type Signer,
} from "@/lib/e2e";
import type { CloudAccount } from "@/lib/hub/account";
import type { StatusState } from "@/lib/hub/streams";
import { formatAlertDevice } from "./device-names";

export type TimelineT = (key: string, opts?: Record<string, unknown>) => string;

/** Minimal chain surface read by the key state summary and timeline formatter. */
export type TimelineChain = Partial<
  Pick<
    ChainState,
    | "isV3"
    | "v3From"
    | "seq"
    | "head"
    | "currentRecoveryKey"
    | "allEntries"
    | "latestUserEpoch"
    | "latestMachineEpoch"
    | "hosts"
    | "allSlots"
    | "openPauses"
    | "pause"
  >
>;

/** Minimal account surface read by `deriveKeyStateSummary`. */
export type SummaryAccount = Pick<CloudAccount, "isAdmin"> &
  Partial<Pick<CloudAccount, "missingUserKey" | "rotationDue" | "userKeyStale" | "missingHostKeys" | "heldBack">>;

export interface KeyStateSummaryData {
  chain: {
    version: "v3" | "v2" | null;
    entryCount: number;
    lastSeq: number | null;
    headShort: string | null;
    heldBackSeq: number | null;
  };
  accountKey: {
    epoch: number | null;
    isAdmin: boolean;
    missing: boolean;
    rotationDue: boolean;
  };
  contentKeys: {
    activeHosts: number;
    lagging: number;
    missing: number;
    uncommitted: number;
    minEpoch: number | null;
    maxEpoch: number | null;
  };
  recovery: {
    hasRecoveryKey: boolean;
    activePasskeySlots: number;
    openPauses: number;
  };
}

/** Derive the 4-cell key state summary synchronously from verified chain and account state. */
export function deriveKeyStateSummary(
  account: SummaryAccount,
  chain: TimelineChain,
  statuses?: ReadonlyMap<string, StatusState | null> | null,
): KeyStateSummaryData {
  const entries = chain.allEntries?.() ?? [];
  const seqNum = typeof chain.seq === "number" && Number.isFinite(chain.seq) ? chain.seq : null;
  const lastSeq = seqNum ?? (entries.length > 0 ? entries[entries.length - 1]!.draft.seq : null);
  const entryCount = entries.length > 0 ? entries.length : seqNum !== null ? seqNum + 1 : 0;
  const version = chain.isV3 === true ? "v3" : chain.isV3 === false ? "v2" : null;
  const headShort = chain.head instanceof Uint8Array && chain.head.length > 0 ? hex(chain.head).slice(0, 8) : null;
  const heldBackSeq = account.heldBack ? account.heldBack.seq : null;

  const latestUk = chain.latestUserEpoch?.() ?? null;
  const isAdmin = Boolean(account.isAdmin);
  const missingUk = isAdmin && account.missingUserKey !== null && account.missingUserKey !== undefined;
  const rotationDue = isAdmin && Boolean(account.rotationDue || account.userKeyStale);

  const activeHosts = (chain.hosts?.() ?? []).filter((d) => d.status.type === "active");
  const activeHostIds = new Set(activeHosts.map((d) => d.info.id));
  let lagging = 0;
  let uncommitted = 0;
  let minEpoch: number | null = null;
  let maxEpoch: number | null = null;
  for (const host of activeHosts) {
    const id = host.info.id;
    const committed = chain.latestMachineEpoch?.(id) ?? null;
    if (committed === null) {
      uncommitted += 1;
      continue;
    }
    minEpoch = minEpoch === null ? committed : Math.min(minEpoch, committed);
    maxEpoch = maxEpoch === null ? committed : Math.max(maxEpoch, committed);
    const reported = statuses?.get(id)?.mkEpoch;
    if (typeof reported === "number" && reported < committed) lagging += 1;
  }
  const missingHosts = (account.missingHostKeys ?? []).filter((id) => activeHostIds.has(id)).length;

  const hasRecoveryKey = Boolean(chain.currentRecoveryKey);
  const activePasskeySlots = (chain.allSlots?.() ?? []).filter((s) => !s.removed).length;
  const openPauses = (chain.openPauses?.() ?? []).length;

  return {
    chain: { version, entryCount, lastSeq, headShort, heldBackSeq },
    accountKey: { epoch: latestUk, isAdmin, missing: missingUk, rotationDue },
    contentKeys: {
      activeHosts: activeHosts.length,
      lagging,
      missing: missingHosts,
      uncommitted,
      minEpoch,
      maxEpoch,
    },
    recovery: { hasRecoveryKey, activePasskeySlots, openPauses },
  };
}

/** Return an ISO timestamp for valid positive `createdMs`, or `null` to omit 1970/missing times. */
export function entryTimestampIso(createdMs: number): string | null {
  if (!Number.isFinite(createdMs) || createdMs <= 0) return null;
  const d = new Date(createdMs);
  return Number.isNaN(d.getTime()) ? null : d.toISOString();
}

/** Format an entry's signer using anti-spoofing device names where applicable. */
export function formatTimelineSigner(
  signer: Signer,
  names: ReadonlyMap<string, string> | null | undefined,
  t: TimelineT,
): string {
  switch (signer.type) {
    case "device":
      return formatAlertDevice(signer.id, names, t);
    case "passkey":
      return t("passkey {{slot}}", { slot: signer.slot });
    case "recovery":
      return t("the recovery words");
    case "account":
      return t("genesis");
  }
}

function formatPauseEdges(
  removals: readonly PauseRemoval[],
  names: ReadonlyMap<string, string> | null | undefined,
  t: TimelineT,
): string {
  return removals
    .map((r) =>
      t("{{ids}} over {{host}}", {
        ids: r.ids.map((id) => formatAlertDevice(id, names, t)).join(", "),
        host: formatAlertDevice(r.host, names, t),
      }),
    )
    .join("; ");
}

/**
 * Format any verified chain entry (covering all 22 chain action kinds / 23 union
 * members) into a single human-readable audit line.
 */
export function formatChainEntry(
  entry: Entry,
  opts: {
    chain?: Pick<TimelineChain, "v3From" | "pause"> | null;
    names?: ReadonlyMap<string, string> | null;
    fingerprint?: string;
    t: TimelineT;
  },
): string {
  const { chain, names, fingerprint, t } = opts;
  const { seq, signer, action } = entry.draft;
  const fmt = (id: string) => formatAlertDevice(id, names, t);
  const by = formatTimelineSigner(signer, names, t);

  switch (action.type) {
    case "genesis":
    case "genesis3": {
      const version = action.type === "genesis3" ? "v3" : "v2";
      const device = fmt(action.device.id);
      return action.recoveryKey
        ? t("Account created ({{version}}) by {{by}} with {{device}} and recovery words", { version, by, device })
        : t("Account created ({{version}}) by {{by}} with {{device}} (no recovery words)", { version, by, device });
    }
    case "addDevice": {
      const device = fmt(action.device.id);
      return action.device.full
        ? t("{{by}} added {{device}} to this account", { by, device })
        : t("{{by}} added {{device}} to this account as a limited device", { by, device });
    }
    case "addMachine":
      return t("{{by}} added {{device}} to this account: it can run AI", { by, device: fmt(action.machine.id) });
    case "addDevice3": {
      if (signer.type === "passkey") {
        // Anti-spoofing: passkey-signed joins always render the joining device as a bare id.
        return t("{{by}} added {{device}} to this account (waiting for approval)", { by, device: action.device.id });
      }
      const device = fmt(action.device.id);
      if (action.device.flags.host) return t("{{by}} added {{device}} to this account: it can run AI", { by, device });
      if (action.device.flags.admin) return t("{{by}} added {{device}} to this account", { by, device });
      return t("{{by}} added {{device}} to this account as a limited device", { by, device });
    }
    case "removeDevice":
    case "removeDevice3":
      return t("{{by}} removed {{device}} from this account", { by, device: fmt(action.id) });
    case "removeMachine":
      return t("{{by}} removed {{subject}} (can run AI)", { by, subject: fmt(action.id) });
    case "setAdmin":
      return action.admin
        ? t("{{by}} made {{device}} a full device", { by, device: fmt(action.id) })
        : t("{{by}} made {{device}} a limited device", { by, device: fmt(action.id) });
    case "setHost":
      return action.host
        ? t("{{device}} runs AI again ({{by}} restarted it)", { by, device: fmt(action.id) })
        : t("{{device}} no longer runs AI ({{by}} stopped it)", { by, device: fmt(action.id) });
    case "setAccept": {
      const host = fmt(action.host);
      if (action.from.type === "all") return t("{{by}} let every device of this account control {{host}}", { by, host });
      if (action.from.type === "devices") {
        const ids = action.from.ids.map((id) => fmt(id)).join(", ");
        return t("{{by}} let {{ids}} control {{host}}", { by, host, ids });
      }
      return t("{{by}} set {{host}} to take control only from your full devices", { by, host });
    }
    case "recoveryJoin":
    case "recoveryJoin3":
      // Anti-spoofing: recovery joins always render the joining device as a bare id.
      return t("{{device}} came back into this account with the recovery words", { device: action.device.id });
    case "approveDevice":
      return t("{{by}} approved {{subject}}", { by, subject: fmt(action.id) });
    case "activateRecovered":
      // Anti-spoofing: self-activated recovery devices always render as a bare id.
      return t("{{device}} activated itself with the recovery words", { device: action.id });
    case "setRecoveryKey":
      return action.key !== null
        ? t("{{by}} made new recovery words for this account", { by })
        : t("{{by}} cleared the account's recovery words", { by });
    case "passkeySlotSet":
      return t("{{by}} added passkey unlock slot {{slot}}", { by, slot: action.slot.slot });
    case "passkeySlotRemove":
      return t("{{by}} removed passkey unlock slot {{slot}}", { by, slot: action.slot });
    case "passkeyActivate":
      // Anti-spoofing: passkey self-activations always render the activating device as a bare id.
      return t("{{device}} activated itself with {{by}}", { device: action.id, by });
    case "keyEpochs": {
      const parts: string[] = [];
      if (action.user) parts.push(t("account key gen {{n}}", { n: action.user.epoch }));
      for (const m of action.machines) {
        parts.push(t("{{device}} content key gen {{n}}", { device: fmt(m.machine), n: m.epoch }));
      }
      const keys = parts.join(" · ");
      const v3From = chain?.v3From;
      const isV3Upgrade = typeof v3From === "number" && v3From > 0 && seq === v3From;
      if (isV3Upgrade) {
        return keys
          ? t("{{by}} upgraded this account to chain v3 ({{keys}})", { by, keys })
          : t("{{by}} upgraded this account to chain v3 (with a new user key)", { by });
      }
      return keys ? t("{{by}} committed new keys: {{keys}}", { by, keys }) : t("{{by}} made new keys", { by });
    }
    case "rotateHostKey": {
      const device = fmt(action.rotation.host);
      const onDevice = action.rotation.assurance === ASSURANCE_ON_DEVICE;
      const detail = onDevice
        ? fingerprint
          ? t("{{device}} renewed its identity key, confirmed on the device · new fingerprint {{fingerprint}}", { device, fingerprint })
          : t("{{device}} renewed its identity key, confirmed on the device", { device })
        : fingerprint
          ? t("{{device}} renewed its identity key · new fingerprint {{fingerprint}}", { device, fingerprint })
          : t("{{device}} renewed its identity key", { device });
      return t("{{detail}} (by {{by}})", { detail, by });
    }
    case "setRenewalPolicy":
      return action.alwaysAssured
        ? t("identity key renewals must now be confirmed on the device (set by {{by}})", { by })
        : t("identity key renewals may now be automatic (set by {{by}})", { by });
    case "renewalPause": {
      const removals = action.phase === PAUSE_START ? action.removals : (chain?.pause?.(action.op)?.removals ?? []);
      const edges = formatPauseEdges(removals, names, t);
      if (action.phase === PAUSE_COMPLETED) {
        if (!edges) return t("a renewal pause was completed; none of the control it paused comes back (by {{by}})", { by });
        return t("control by {{edges}} resumes (by {{by}})", { edges, by });
      }
      if (action.phase === PAUSE_CANCELLED) {
        if (!edges) return t("a renewal pause was ended (by {{by}})", { by });
        return t("the pause of control by {{edges}} was ended (by {{by}})", { edges, by });
      }
      return t("control by {{edges}} is paused while identity keys are renewed (by {{by}})", { edges: edges || "?", by });
    }
    default: {
      const _exhaustive: never = action;
      return String(_exhaustive);
    }
  }
}
