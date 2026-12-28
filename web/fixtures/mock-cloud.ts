/**
 * Lightweight in-memory cloud runtime for previewing `/devices`, `/account`,
 * security alerts, device pairing, and hub-offline states using the real
 * `CloudAccount`, `HubApi`, `HubLink`, `RelayPool`, and `HubShell` — with zero
 * remote connections, zero real Noise/CPace network handshakes, and zero edits
 * to `web/src/`.
 *
 * Pre-seeding `MachineMirror` via an in-memory `Transact` map populates every
 * host's `hostname`, `os`, `agentVersion`, `displayName`, session index, and
 * cached session transcripts immediately so `/devices` and offline copy views
 * render full real data on first paint.
 */
import type { QueryClient } from "@tanstack/react-query";
import type { components as hubComponents } from "@/api/hub-schema";
import { endHubShell, HubShell } from "@/features/cloud/hub-shell";
import { PAIRING_RESUME_KEY } from "@/features/cloud/sign-out";
import { setHubShell } from "@/features/machines/shells";
import {
  type Bytes,
  bytes,
  CHAIN_VERSION,
  CHAIN_VERSION_3,
  context,
  type DeviceV3,
  type Draft,
  type Entry,
  encodeEntry,
  encodeSignedHead,
  entryHash,
  hex,
  importMachineKey,
  indexStream,
  loadDeviceKeys,
  machineKeyCommit,
  MemoryKeyStore,
  recoveryKeyFor,
  recoveryKeys,
  signDraft,
  signStreamHead,
  statusStream,
  streamId,
  userKeyCommit,
  wrapUnder,
} from "@/lib/e2e";
import { CloudAccount } from "@/lib/hub/account";
import {
  type AccountStorage,
  ackKey,
  deviceKey,
  deviceSignKey,
} from "@/lib/hub/account-storage";
import { HubApi, type HubSession } from "@/lib/hub/api";
import { UserKeyVault } from "@/lib/hub/keyring";
import { HubLink } from "@/lib/hub/link";
import { meStore } from "@/lib/hub/me";
import {
  copyAt,
  type KvRequest,
  type KvStore,
  mirrorSeal,
  sealCopy,
  streamRecordKey,
  type Transact,
} from "@/lib/hub/mirror";
import { RelayLink } from "@/lib/hub/relay-link";
import { type RelayEntry, RelayPool } from "@/lib/hub/relays";
import { MemorySeenStore } from "@/lib/hub/seen-store";
import type { SocketLike } from "@/lib/hub/socket-link";
import type { FeedCopy, IndexState, StatusState } from "@/lib/hub/streams";
import { mq } from "@/lib/machines/query";
import { openMachine, type MachineDriver } from "@/lib/machines/registry";
import type { MachineInfo } from "@/lib/machines/runtime";
import { createStore } from "@/lib/machines/store";
import { SwitchingTransport } from "@/lib/transport/switching";
import type { CloudHostSpec, CloudScenarioPreset } from "./datasets/cloud-rich";
import { createClock } from "./datasets/common";
import { createAccounts, createQuota, createSettings } from "./datasets/settings";
import {
  createDefaultMockState,
  createMockServer,
  sessionRecordKey,
  type MockDiagnostic,
  type MockServerHandle,
} from "./mock-transport";
import {
  chainActiveCounts,
  createMockHub,
  type MockHubHandle,
  type MockHubState,
  type MockPairingErrorPreset,
  PREVIEW_HUB_HTTP_ORIGIN,
  PREVIEW_HUB_ORIGIN,
} from "./mock-hub";

export interface MockCloudHandle {
  readonly preset: CloudScenarioPreset;
  readonly hub: MockHubHandle;
  readonly account: CloudAccount;
  readonly link: HubLink;
  readonly relays: RelayPool;
  readonly shell: HubShell | null;
  readonly store: MemoryKeyStore;
  readonly view: "shell" | "pairing" | "signIn";
  setHubOnline(online: boolean): void;
  isHubOnline(): boolean;
  setPairingError(preset: MockPairingErrorPreset): void;
  getPairingError(): MockPairingErrorPreset;
  setHostPresence(hostId: string, state: hubComponents["schemas"]["PresenceState"]): void;
  pushSignInChange(kind: string, label: string, device?: string | null): void;
  diagnostics(): readonly MockDiagnostic[];
  onDiagnostics(listener: (items: readonly MockDiagnostic[]) => void): () => void;
  clearDiagnostics(): void;
  dispose(): void;
}

interface SyntheticKeyPair {
  readonly signPrivate: CryptoKey;
  readonly signPublic: Bytes;
  readonly dhPublic: Bytes;
}

async function generateSyntheticKeyPair(): Promise<SyntheticKeyPair> {
  const signPair = (await crypto.subtle.generateKey({ name: "Ed25519" }, false, [
    "sign",
    "verify",
  ])) as CryptoKeyPair;
  const dhPair = (await crypto.subtle.generateKey({ name: "X25519" }, false, [
    "deriveBits",
  ])) as CryptoKeyPair;
  const signPublic = new Uint8Array(await crypto.subtle.exportKey("raw", signPair.publicKey));
  const dhPublic = new Uint8Array(await crypto.subtle.exportKey("raw", dhPair.publicKey));
  return { signPrivate: signPair.privateKey, signPublic, dhPublic };
}

function createMemoryTransact(backing: Map<string, unknown>): Transact {
  const makeRequest = <T>(result: T): KvRequest<T> => {
    const req: KvRequest<T> = { result, onsuccess: null };
    queueMicrotask(() => req.onsuccess?.());
    return req;
  };
  const kv: KvStore = {
    get: (key) => makeRequest(backing.get(key)),
    put: (value, key) => {
      backing.set(key, value);
      return makeRequest(undefined);
    },
    delete: (key) => {
      backing.delete(key);
      return makeRequest(undefined);
    },
    getAllKeys: (prefix) => {
      const keys = [...backing.keys()].filter((k) => prefix === undefined || k.startsWith(prefix));
      return makeRequest(keys);
    },
  };
  return async (_mode, act) =>
    new Promise((resolve) => {
      act(kv, resolve);
    });
}

function createMemoryStorage(): AccountStorage {
  const map = new Map<string, string>();
  return {
    getItem: (key) => map.get(key) ?? null,
    setItem: (key, value) => {
      map.set(key, value);
    },
    removeItem: (key) => {
      map.delete(key);
    },
  };
}

/** No-op socket for `RelayPool` so preview never opens remote relay WebSockets. */
class ClosedRelaySocket implements SocketLike {
  readyState = 3;
  binaryType = "arraybuffer";
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: { code?: number }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;

  constructor() {
    queueMicrotask(() => this.onclose?.({ code: 1000 }));
  }

  send(): void {
    // intentionally no-op
  }

  close(): void {
    // already closed
  }
}

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;
const TIB = 1024 ** 4;

interface HubPlanValues {
  readonly retentionDays: number;
  readonly storageBytes: number;
  readonly relayMax: number;
  readonly devicesMax: number;
  readonly hostsMax: number;
  readonly transferIncludedBytes: number;
  readonly transferOverage: number;
  readonly transferHardCapBytes: number;
  readonly connBytesPerSec: number;
  readonly streamsRecordsPerSec: number;
  readonly relayBeta: number;
  readonly chainEntries: number;
}

/** Exact copy of `FREE` and `PRO` in `rh-hub/src/plans.rs` and `PLAN_TABLE` in `web/src/lib/hub/plan.ts`. */
const HUB_PLAN_VALUES: Record<"free" | "pro", HubPlanValues> = {
  free: {
    retentionDays: 7,
    storageBytes: 5 * GIB,
    relayMax: 2,
    devicesMax: 8,
    hostsMax: 3,
    transferIncludedBytes: 10 * GIB,
    transferOverage: 0,
    transferHardCapBytes: 10 * GIB,
    connBytesPerSec: 4 * MIB,
    streamsRecordsPerSec: 100,
    relayBeta: 0,
    chainEntries: 5_000,
  },
  pro: {
    retentionDays: 30,
    storageBytes: 100 * GIB,
    relayMax: 8,
    devicesMax: 40,
    hostsMax: 20,
    transferIncludedBytes: 100 * GIB,
    transferOverage: 1,
    transferHardCapBytes: 2 * TIB,
    connBytesPerSec: 8 * MIB,
    streamsRecordsPerSec: 200,
    relayBeta: 0,
    chainEntries: 20_000,
  },
};

function effectiveHubPlan(preset: CloudScenarioPreset): {
  baseId: "free" | "pro";
  gracePlan: "pro" | null;
  values: HubPlanValues;
} {
  const hasGrace = Boolean(preset.downgradeGraceDays);
  const baseId: "free" | "pro" = hasGrace ? "free" : preset.planId;
  const gracePlan: "pro" | null = hasGrace ? "pro" : null;
  const base = HUB_PLAN_VALUES[baseId];
  if (!gracePlan) {
    return { baseId, gracePlan: null, values: base };
  }
  const grace = HUB_PLAN_VALUES[gracePlan];
  // Real hub (`plans.rs:resolve`): effective value during grace is max(plan[k], grace_plan[k]).
  return {
    baseId,
    gracePlan,
    values: {
      retentionDays: Math.max(base.retentionDays, grace.retentionDays),
      storageBytes: Math.max(base.storageBytes, grace.storageBytes),
      relayMax: Math.max(base.relayMax, grace.relayMax),
      devicesMax: Math.max(base.devicesMax, grace.devicesMax),
      hostsMax: Math.max(base.hostsMax, grace.hostsMax),
      transferIncludedBytes: Math.max(base.transferIncludedBytes, grace.transferIncludedBytes),
      transferOverage: Math.max(base.transferOverage, grace.transferOverage),
      transferHardCapBytes: Math.max(base.transferHardCapBytes, grace.transferHardCapBytes),
      connBytesPerSec: Math.max(base.connBytesPerSec, grace.connBytesPerSec),
      streamsRecordsPerSec: Math.max(base.streamsRecordsPerSec, grace.streamsRecordsPerSec),
      relayBeta: Math.max(base.relayBeta, grace.relayBeta),
      chainEntries: Math.max(base.chainEntries, grace.chainEntries),
    },
  };
}

function buildPlanView(
  preset: CloudScenarioPreset,
  nowMs: number,
  chainHex: readonly string[],
): hubComponents["schemas"]["PlanView"] {
  const { baseId, gracePlan, values } = effectiveHubPlan(preset);
  const counts = chainActiveCounts(chainHex);
  const hostCount = counts ? counts.hosts : preset.hosts.length;
  const activeDevices = counts
    ? counts.devices
    : 1 +
      preset.browsers.filter((b) => !b.removed && !b.unjoined && !b.pendingRecovery).length +
      hostCount;
  const chainEntryCount = chainHex.length;
  const copyBytes = preset.hosts.reduce((sum, h) => sum + (h.copyBytes ?? 4_000_000), 0);
  const graceMs = preset.downgradeGraceDays ? preset.downgradeGraceDays * 86_400_000 : null;
  const periodStart = nowMs - 14 * 86_400_000;
  const periodEnd = nowMs + 16 * 86_400_000;
  const isProOrGrace = baseId === "pro" || gracePlan === "pro";
  return {
    id: baseId,
    // Real hub (`rh-hub/src/plans.rs`): `admin` | `invite` | `default` (`stripe` is not written by hub).
    source: baseId === "pro" ? "admin" : "default",
    status: "active",
    period_start_ms: periodStart,
    period_end_ms: periodEnd,
    grace_plan: gracePlan,
    grace_until_ms: graceMs ? nowMs + graceMs : null,
    entitlements: {
      "storage.retention_days": values.retentionDays,
      "storage.bytes": values.storageBytes,
      "relay.max": values.relayMax,
      "devices.max": values.devicesMax,
      "hosts.max": values.hostsMax,
      "machines.max": values.hostsMax,
      "transfer.included_bytes": values.transferIncludedBytes,
      "transfer.overage": values.transferOverage,
      "transfer.hard_cap_bytes": values.transferHardCapBytes,
      "conn.bytes_per_sec": values.connBytesPerSec,
      "streams.records_per_sec": values.streamsRecordsPerSec,
      "relay.beta": values.relayBeta,
      "chain.entries": values.chainEntries,
    },
    usage: {
      chain_entries: chainEntryCount,
      devices: activeDevices,
      hosts: hostCount,
      machines: hostCount,
      relays: isProOrGrace ? 2 : 1,
      storage_bytes: preset.storageFull ? values.storageBytes : copyBytes,
      transfer: {
        bytes: isProOrGrace ? 1_420_000_000 : 184_000_000,
        included: values.transferIncludedBytes,
        overage_bytes: 0,
        period_start_ms: periodStart,
        period_end_ms: periodEnd,
        throttled: false,
      },
    },
    warnings: chainEntryCount * 5 >= values.chainEntries * 4 ? ["chain.entries"] : [],
  };
}

function buildRelays(preset: CloudScenarioPreset, nowMs: number): hubComponents["schemas"]["RelayList"] {
  const { values, baseId, gracePlan } = effectiveHubPlan(preset);
  const isProOrGrace = baseId === "pro" || gracePlan === "pro";
  const agents: Record<string, Record<string, number>> = {};
  for (const host of preset.hosts) {
    if (host.presence === "online" && host.relaysSupported !== false) {
      agents[host.id] = {
        "nrt-1": host.relay?.id === "nrt-1" ? host.relay.rttMs : 28,
        "sin-1": host.relay?.id === "sin-1" ? host.relay.rttMs : 46,
        "fra-1": host.relay?.id === "fra-1" ? host.relay.rttMs : 162,
      };
    }
  }
  return {
    relays: [
      { id: "nrt-1", city: "tokyo", region: "ap-northeast", origin: "https://nrt-1.relay.example.test", state: "up", load: 0.24 },
      { id: "sin-1", city: "singapore", region: "ap-southeast", origin: "https://sin-1.relay.example.test", state: "up", load: 0.31 },
      { id: "fra-1", city: "frankfurt", region: "eu-central", origin: "https://fra-1.relay.example.test", state: "up", load: 0.19 },
    ],
    limit: values.relayMax,
    account_set: [
      { id: "nrt-1", last_used_ms: nowMs - 45_000 },
      ...(isProOrGrace ? [{ id: "sin-1", last_used_ms: nowMs - 120_000 }] : []),
    ],
    emergency: [],
    agents,
    throttled: false,
  };
}

function buildFeedCopyFromRecord(record: CloudHostSpec["sessions"][number]): FeedCopy {
  const items = record.items;
  return {
    started: true,
    startIndex: 0,
    endIndex: items.length,
    items,
    fp: `preview-fp:${record.summary.id}:${items.length}`,
    prefixFp: `preview-pfp:${record.summary.id}:${Math.max(0, items.length - 3)}`,
  };
}

function buildHostStatusState(host: CloudHostSpec, nowMs: number): StatusState {
  const clock = createClock(nowMs);
  const settings = {
    ...createSettings(clock),
    hostname: host.hostname,
    serverVersion: host.agentVersion,
    platform: host.os.name === "macos" ? "darwin" : host.os.name,
  };
  return {
    asOf: nowMs - (host.copyAsOfAgoMs ?? 30_000),
    settings: settings as Record<string, unknown>,
    accounts: createAccounts(clock) as Record<string, unknown>,
    quota: createQuota(clock) as Record<string, unknown>,
    cli: { claude: "2.1.48", codex: "0.38.0" },
    mkEpoch: 0,
    displayName: host.displayName,
    os: host.os,
    agentVersion: host.agentVersion,
  };
}

export async function createMockCloud(
  preset: CloudScenarioPreset,
  queryClient: QueryClient,
): Promise<MockCloudHandle> {
  const nowMs = Date.now();
  const store = new MemoryKeyStore();
  const seen = new MemorySeenStore();
  const storage = createMemoryStorage();
  const mirrorBacking = new Map<string, unknown>();
  const transact = createMemoryTransact(mirrorBacking);

  // 1. Load/generate real WebCrypto device keys for this browser inside MemoryKeyStore
  const { keys: thisKeys } = await loadDeviceKeys(store);
  storage.setItem(deviceKey(preset.account), preset.thisDeviceId);
  storage.setItem(deviceSignKey(preset.account), hex(thisKeys.signPublic));

  // Ensure signInChanges show up immediately rather than being swallowed as baseline
  try {
    if (typeof globalThis.localStorage !== "undefined") {
      globalThis.localStorage.setItem(
        `rh.hub.sign-in-changes.${preset.account}`,
        JSON.stringify({ baseline: 0, dismissed: [] }),
      );
    }
  } catch {
    // ignore in Node without localStorage
  }

  // Handle pairing start mode via PAIRING_RESUME_KEY in sessionStorage
  try {
    if (typeof globalThis.sessionStorage !== "undefined") {
      if (preset.view === "pairing" && preset.pairingStartMode) {
        globalThis.sessionStorage.setItem(PAIRING_RESUME_KEY, preset.pairingStartMode);
      } else {
        globalThis.sessionStorage.removeItem(PAIRING_RESUME_KEY);
      }
    }
  } catch {
    // ignore in Node without sessionStorage
  }

  // 2. Build a real verified v3 chain with zero network calls
  const akPair = await generateSyntheticKeyPair();
  const rkSecret = crypto.getRandomValues(bytes(32));
  const rk = await recoveryKeys(rkSecret);
  const recoveryKeyEntry = await recoveryKeyFor(rk, preset.account, akPair.signPublic);

  const entries: Entry[] = [];
  let prevHash: Bytes = bytes(32);
  let seq = 0;
  let ts = nowMs - (preset.rotationDue ? 105 : 21) * 86_400_000;

  const useV2Chain = preset.chainVersion === 2;
  const draftVersion = useV2Chain ? CHAIN_VERSION : CHAIN_VERSION_3;

  const appendSigned = async (
    signer: Draft["signer"],
    signerKey: CryptoKey,
    action: Draft["action"],
    atMs?: number,
  ): Promise<Entry> => {
    const createdMs = atMs ?? (ts += 60_000);
    const draft: Draft = {
      version: draftVersion,
      account: preset.account,
      seq,
      prev: prevHash,
      createdMs,
      signer,
      action,
    };
    const entry = await signDraft(draft, signerKey);
    entries.push(entry);
    prevHash = await entryHash(entry);
    seq += 1;
    return entry;
  };

  // In the pairing and sign-in views, this browser is NOT in the chain yet: another device ("d-anchor-admin") owns genesis.
  const anchorPair = preset.view === "shell" ? null : await generateSyntheticKeyPair();
  const genesisDeviceId = preset.view === "shell" ? preset.thisDeviceId : "d-anchor-admin";
  const genesisSignPublic = anchorPair ? anchorPair.signPublic : thisKeys.signPublic;
  const genesisDhPublic = anchorPair ? anchorPair.dhPublic : thisKeys.dhPublic;
  const genesisDevice: DeviceV3 = {
    id: genesisDeviceId,
    signKey: genesisSignPublic,
    dhKey: genesisDhPublic,
    flags: { host: false, admin: true },
  };
  const genesisAdminKey = anchorPair ? anchorPair.signPrivate : thisKeys.sign.privateKey;
  const genesisEntry = await signDraft(
    {
      version: draftVersion,
      account: preset.account,
      seq: 0,
      prev: bytes(32),
      createdMs: ts,
      signer: { type: "account" },
      action: useV2Chain
        ? {
            type: "genesis",
            accountKey: akPair.signPublic,
            device: {
              id: genesisDeviceId,
              signKey: genesisSignPublic,
              dhKey: genesisDhPublic,
              full: true,
            },
            recoveryKey: recoveryKeyEntry,
          }
        : {
            type: "genesis3",
            accountKey: akPair.signPublic,
            device: genesisDevice,
            recoveryKey: recoveryKeyEntry,
          },
    },
    akPair.signPrivate,
  );
  entries.push(genesisEntry);
  const genesisHash = await entryHash(genesisEntry);
  prevHash = genesisHash;
  seq = 1;

  // Commit UK_0 first, then enroll each host immediately followed by its MK_0 commitment
  const uk0 = crypto.getRandomValues(bytes(32));
  const uk0Commit = await userKeyCommit(preset.account, 0, uk0);
  await appendSigned(
    { type: "device", id: genesisDeviceId },
    genesisAdminKey,
    {
      type: "keyEpochs",
      user: { epoch: 0, hash: uk0Commit },
      machines: [],
    },
    preset.rotationDue ? nowMs - 102 * 86_400_000 : nowMs - 18 * 86_400_000,
  );

  // Add hosts and immediately commit each host's MK_0 epoch (v2 addMachine / v3 addDevice3)
  const hostMaterials = new Map<string, { pair: SyntheticKeyPair; mkRaw: Bytes }>();
  for (const host of preset.hosts) {
    const pair = await generateSyntheticKeyPair();
    const mkRaw = crypto.getRandomValues(bytes(32));
    hostMaterials.set(host.id, { pair, mkRaw });
    await appendSigned(
      { type: "device", id: genesisDeviceId },
      genesisAdminKey,
      useV2Chain
        ? {
            type: "addMachine",
            machine: {
              id: host.id,
              signKey: pair.signPublic,
              dhKey: pair.dhPublic,
            },
          }
        : {
            type: "addDevice3",
            device: {
              id: host.id,
              signKey: pair.signPublic,
              dhKey: pair.dhPublic,
              flags: { host: true, admin: false },
            },
          },
    );
    await appendSigned(
      { type: "device", id: genesisDeviceId },
      genesisAdminKey,
      {
        type: "keyEpochs",
        user: null,
        machines: [
          {
            machine: host.id,
            epoch: 0,
            hash: await machineKeyCommit(preset.account, host.id, 0, mkRaw),
          },
        ],
      },
    );
  }

  // Add non-pending browsers (including peer admin + removed devices)
  const peerPairs = new Map<string, SyntheticKeyPair>();
  for (const browser of preset.browsers) {
    const pair = await generateSyntheticKeyPair();
    peerPairs.set(browser.id, pair);
    if (browser.unjoined || browser.pendingRecovery) continue;
    await appendSigned(
      { type: "device", id: genesisDeviceId },
      genesisAdminKey,
      useV2Chain
        ? {
            type: "addDevice",
            device: {
              id: browser.id,
              signKey: pair.signPublic,
              dhKey: pair.dhPublic,
              full: browser.admin,
            },
          }
        : {
            type: "addDevice3",
            device: {
              id: browser.id,
              signKey: pair.signPublic,
              dhKey: pair.dhPublic,
              flags: { host: false, admin: browser.admin },
            },
          },
      nowMs - 10 * 86_400_000,
    );
    if (browser.removed) {
      await appendSigned(
        { type: "device", id: genesisDeviceId },
        genesisAdminKey,
        useV2Chain ? { type: "removeDevice", id: browser.id } : { type: "removeDevice3", id: browser.id },
        nowMs - 5 * 86_400_000,
      );
    }
  }

  // Pin ack/seen BEFORE peer-signed security alerts so they surface immediately as unacknowledged ChainAlerts
  const ackThroughSeq = seq - 1;

  // Peer-signed alerts + pending recovery join + missing user key epoch
  const peerAdminId = preset.peerAdminId;
  const peerAdminPair = peerAdminId ? peerPairs.get(peerAdminId) : undefined;
  let promotedLimitedId: string | null = null;
  let promotedLimitedPair: SyntheticKeyPair | null = null;
  if (peerAdminId && peerAdminPair && preset.peerAlerts?.length) {
    for (const alertKind of preset.peerAlerts) {
      if (alertKind === "addLimited") {
        const addedPair = await generateSyntheticKeyPair();
        promotedLimitedId = "d-added-by-peer";
        promotedLimitedPair = addedPair;
        await appendSigned(
          { type: "device", id: peerAdminId },
          peerAdminPair.signPrivate,
          {
            type: "addDevice3",
            device: {
              id: promotedLimitedId,
              signKey: addedPair.signPublic,
              dhKey: addedPair.dhPublic,
              flags: { host: false, admin: false },
            },
          },
          nowMs - 25 * 60_000,
        );
      } else if (alertKind === "promoteAdmin" && promotedLimitedId) {
        await appendSigned(
          { type: "device", id: peerAdminId },
          peerAdminPair.signPrivate,
          {
            type: "setAdmin",
            id: promotedLimitedId,
            admin: true,
          },
          nowMs - 12 * 60_000,
        );
      }
    }
  }

  // Pending recovery join device(s)
  for (const browser of preset.browsers) {
    if (!browser.pendingRecovery) continue;
    const recPair = peerPairs.get(browser.id)!;
    await appendSigned(
      { type: "recovery" },
      rk.signing,
      {
        type: "recoveryJoin3",
        device: {
          id: browser.id,
          signKey: recPair.signPublic,
          dhKey: recPair.dhPublic,
          flags: { host: false, admin: true },
        },
      },
      nowMs - (browser.createdAgoMs ?? 30 * 60_000),
    );
  }

  // Missing user key alert: commit UK_1 in the chain without storing UK_1 in this device's vault
  if (preset.missingUserKey && peerAdminId && peerAdminPair) {
    const uk1 = crypto.getRandomValues(bytes(32));
    const uk1Commit = await userKeyCommit(preset.account, 1, uk1);
    await appendSigned(
      { type: "device", id: peerAdminId },
      peerAdminPair.signPrivate,
      {
        type: "keyEpochs",
        user: { epoch: 1, hash: uk1Commit },
        machines: [],
      },
      nowMs - 8 * 60_000,
    );
  }

  // 3. Seed UK_0 into UserKeyVault & wrap MK_0 blobs into hub keyring (when in shell view)
  const hubKeys = new Map<string, hubComponents["schemas"]["KeyEntry"]>();
  if (preset.view === "shell") {
    const vault = new UserKeyVault(store, preset.account);
    await vault.put(0, uk0);
    for (const host of preset.hosts) {
      const mat = hostMaterials.get(host.id)!;
      const wrapped = await wrapUnder(
        uk0,
        context.machineKeyUnderUserKey(preset.account, host.id, 0, 0),
        mat.mkRaw,
      );
      const name = `mk/${host.id}/0/0`;
      hubKeys.set(name, {
        name,
        blob: hex(wrapped),
        writer: genesisDeviceId,
        updated_ms: nowMs - 3_600_000,
      });
    }
  }

  // 4. Pin genesis + ack in MemorySeenStore / storage for shell view so ChainAlerts + standing activate cleanly
  if (preset.view === "shell") {
    await seen.update(preset.account, () => ({
      v: 1,
      genesis: hex(genesisHash),
      seen: null,
    }));
    storage.setItem(
      ackKey(preset.account, preset.thisDeviceId),
      JSON.stringify({ through: ackThroughSeq, extra: [] }),
    );
  }

  // 5. Pre-seal MachineMirror offline copies (status, index, and sessions) in memory
  if (preset.view === "shell") {
    const seal = mirrorSeal(store);
    for (const host of preset.hosts) {
      const mat = hostMaterials.get(host.id)!;
      const mk = await importMachineKey(mat.mkRaw);
      const asOfMs = nowMs - (host.copyAsOfAgoMs ?? 30_000);

      const writeMirrorStream = async (
        streamBytes: Bytes,
        kind: "status" | "index" | "session",
        state: unknown,
        extra?: { source?: string; id?: string },
      ) => {
        const signed = await signStreamHead(
          { stream: streamBytes, nextSeq: 1, epoch: 0, link: bytes(32), timeMs: asOfMs },
          mat.pair.signPrivate,
        );
        const streamHex = hex(streamBytes);
        const at = copyAt(preset.account, host.id, streamHex);
        const stored = await sealCopy(seal, at, {
          kind,
          ...(extra?.source ? { source: extra.source } : {}),
          ...(extra?.id ? { id: extra.id } : {}),
          head: hex(encodeSignedHead(signed)),
          state,
          freshestMs: asOfMs,
          savedAt: asOfMs,
        });
        mirrorBacking.set(streamRecordKey(preset.account, host.id, streamHex), stored);
      };

      // Status stream (populates hostname, os, agentVersion, displayName, settings, accounts, quota)
      await writeMirrorStream(await statusStream(mk), "status", buildHostStatusState(host, nowMs));

      // Index stream (populates DeviceRow session counts & NeedsYouLedger)
      const indexState: IndexState = {
        rows: Object.fromEntries(
          host.sessions.map((s) => [`${s.summary.source}/${s.summary.id}`, s.summary]),
        ),
        asOf: asOfMs,
      };
      await writeMirrorStream(await indexStream(mk), "index", indexState);

      // Session streams (populates cached transcripts when opening a machine)
      for (const sessionRec of host.sessions) {
        const sid = await streamId(mk, sessionRec.summary.source, sessionRec.summary.id);
        await writeMirrorStream(sid, "session", buildFeedCopyFromRecord(sessionRec), {
          source: sessionRec.summary.source,
          id: sessionRec.summary.id,
        });
      }
    }
  }

  // 6. Build OpenAPI-locked MockHubState
  const meDevices: hubComponents["schemas"]["MeDevice"][] = [
    {
      id: preset.thisDeviceId,
      in_chain: preset.view === "shell",
      online: true,
      sign_key: hex(thisKeys.signPublic),
      dh_key: hex(thisKeys.dhPublic),
      ua_label: preset.thisDeviceUa,
      created_ms: nowMs - 2 * 60_000,
      last_seen_ms: nowMs - 5_000,
      removed_ms: null,
    },
    ...(anchorPair
      ? [
          {
            id: genesisDeviceId,
            in_chain: true,
            online: true,
            sign_key: hex(anchorPair.signPublic),
            dh_key: hex(anchorPair.dhPublic),
            ua_label: "Mac · Safari",
            created_ms: nowMs - 30 * 86_400_000,
            last_seen_ms: nowMs - 30_000,
            removed_ms: null,
          },
        ]
      : []),
    ...preset.browsers.map((b) => {
      const pair = peerPairs.get(b.id)!;
      return {
        id: b.id,
        in_chain: !b.unjoined,
        online: !b.removed && !b.unjoined && !b.pendingRecovery,
        sign_key: hex(pair.signPublic),
        dh_key: hex(pair.dhPublic),
        ua_label: b.uaLabel,
        created_ms: nowMs - (b.createdAgoMs ?? 12 * 86_400_000),
        last_seen_ms: nowMs - (b.lastSeenAgoMs ?? 20 * 60_000),
        removed_ms: b.removed ? nowMs - 5 * 86_400_000 : null,
      };
    }),
    ...(promotedLimitedId && promotedLimitedPair
      ? [
          {
            id: promotedLimitedId,
            in_chain: true,
            online: true,
            sign_key: hex(promotedLimitedPair.signPublic),
            dh_key: hex(promotedLimitedPair.dhPublic),
            ua_label: "Linux · Chromium",
            created_ms: nowMs - 25 * 60_000,
            last_seen_ms: nowMs - 10 * 60_000,
            removed_ms: null,
          },
        ]
      : []),
  ];

  const meMachines: hubComponents["schemas"]["MeMachine"][] = preset.hosts.map((host) => {
    const mat = hostMaterials.get(host.id)!;
    const via =
      host.presence === "online" && host.relay && host.relaysSupported !== false
        ? [{ relay: host.relay.id, rtt_ms: host.relay.rttMs }]
        : [];
    return {
      id: host.id,
      in_chain: true,
      created_ms: nowMs - 20 * 86_400_000,
      last_seen_ms: nowMs - host.lastSeenAgoMs,
      sign_key: hex(mat.pair.signPublic),
      dh_key: hex(mat.pair.dhPublic),
      reads_v3: host.readsV3 !== false,
      rotates: host.rotates !== false,
      presence: {
        id: host.id,
        state: host.presence,
        since_ms: nowMs - host.lastSeenAgoMs,
        relays: host.relaysSupported !== false,
        ...(via.length > 0 ? { via } : {}),
      },
      copy: {
        bytes: host.copyBytes ?? 4_000_000,
        streams: 2 + host.sessions.length,
        last_write_ms: nowMs - (host.copyAsOfAgoMs ?? 30_000),
      },
    };
  });

  const chainHex = entries.map((e) => hex(encodeEntry(e)));
  const mainHost = preset.hosts.find((h) => h.main) ?? preset.hosts[0] ?? null;
  const waitingHosts = preset.hosts.filter((h) => h.readsV3 === false).map((h) => h.id);
  const chainV3InUse = !useV2Chain;
  const chainV3Mode = "write";
  // Exact real hub formula (`rh-hub/src/api/me.rs:180`):
  // `writable = (mode == "write") && (in_use || waiting.is_empty())`
  const chainV3Writable = chainV3Mode === "write" && (chainV3InUse || waitingHosts.length === 0);

  const hubState: MockHubState = {
    account: preset.account,
    email: {
      address: preset.email,
      verified: preset.emailVerified,
      verification: "required",
      delivery: preset.emailVerified ? null : "sent",
      delivery_error: null,
      due_ms:
        !preset.emailVerified && preset.emailGraceDays
          ? nowMs + preset.emailGraceDays * 86_400_000
          : null,
    },
    devices: meDevices,
    machines: meMachines,
    chain: chainHex,
    chainV3: {
      in_use: chainV3InUse,
      mode: chainV3Mode,
      waiting: waitingHosts,
      writable: chainV3Writable,
    },
    plan: buildPlanView(preset, nowMs, chainHex),
    relayPrefs: { standby: preset.planId === "pro" },
    relays: buildRelays(preset, nowMs),
    rotations: {
      enabled: true,
      window_ms: 15 * 60_000,
      now_ms: nowMs,
      hosts: [],
      disputes: [],
    },
    meRotations: {
      enabled: true,
      window_ms: 15 * 60_000,
      active: [],
    },
    signInChanges: (preset.signInChanges ?? []).map((item, idx) => ({
      id: idx + 1,
      kind: item.kind,
      label: item.label,
      at_ms: nowMs - item.agoMs,
      device: item.device ?? null,
    })),
    passkeys: {
      max: 10,
      password: preset.hasPassword !== false,
      passkeys: (preset.passkeys ?? []).map((pk, idx) => ({
        id: pk.id,
        label: pk.label,
        provider: pk.provider,
        credential_id: `preview-cred-${idx + 1}`,
        cred_hash: `${(idx + 1).toString(16).padStart(64, "0")}`,
        backup_eligible: true,
        backup_state: true,
        prf: "yes",
        transports: ["internal"],
        unlock: pk.unlock,
        created_by: preset.thisDeviceId,
        created_ms: nowMs - pk.createdAgoDays * 86_400_000,
        last_used_ms: nowMs - pk.lastUsedAgoHours * 3_600_000,
      })),
    },
    password: null,
    emailSignIn: preset.emailSignIn === true,
    keys: hubKeys,
    mailbox: [],
    pairings: new Map(),
    mainDevice: {
      machine: mainHost?.id ?? null,
      set_ms: mainHost ? nowMs - 86_400_000 : null,
    },
    // Always hydrate while online first, then switch offline below if `preset.hubOnline === false`
    hubOnline: true,
    pairingError: preset.pairingError ?? "none",
    latestVersion: "0.2.153",
  };

  const hub = createMockHub(hubState);

  // 7. Open real CloudAccount, HubLink, RelayPool, and HubShell
  const api = new HubApi(PREVIEW_HUB_HTTP_ORIGIN, (input, init) => hub.fetch(input, init));
  const session: HubSession = {
    account: preset.account,
    token: `preview-session-${preset.thisDeviceId}`,
    expiresMs: nowMs + 3_600_000,
    device: preset.thisDeviceId,
  };
  const account = await CloudAccount.open(api, session, store, {
    origin: PREVIEW_HUB_ORIGIN,
    storage,
    seen,
    locks: null,
    crossTab: null,
  });

  const link = new HubLink({
    url: `${PREVIEW_HUB_ORIGIN}/v1/client`,
    origin: PREVIEW_HUB_ORIGIN,
    account: account.account,
    deviceId: account.deviceId,
    token: () => account.session.token,
    signKey: account.keys.sign.privateKey,
    renew: () => account.renewSession(),
    makeSocket: (url) => hub.makeSocket(url),
  });

  const relays = new RelayPool({
    api,
    account,
    fetchImpl: (input, init) => {
      const parsed = new URL(input, PREVIEW_HUB_HTTP_ORIGIN);
      const method = (init?.method ?? "GET").toUpperCase();
      // `/v1/ping` is a relay-only health/RTT probe (`relays.ts`), never a hub route.
      if (parsed.hostname.endsWith(".relay.example.test") && parsed.pathname === "/v1/ping" && method === "GET") {
        if (!hub.isHubOnline()) {
          return Promise.reject(new TypeError("Failed to fetch: preview relay is offline"));
        }
        return Promise.resolve(new Response("ok", { status: 200 }));
      }
      return hub.fetch(input, init);
    },
    storage: null,
    makeLink: (relay, ticket) =>
      new RelayLink({
        relay: relay.id,
        origin: relay.origin.replace(/^http/, "ws"),
        account: account.account,
        deviceId: account.deviceId,
        ticket,
        signKey: account.keys.sign.privateKey,
        makeSocket: () => new ClosedRelaySocket(),
      }),
  });

  // Hydrate `/v1/me` and relay list while online so even `hub-offline` renders cached devices cleanly
  const me = meStore(account, link);
  await me.refresh();
  await relays.refresh().catch(() => undefined);

  // Flip hub offline AFTER initial hydration when modeling hub-offline state
  if (preset.hubOnline === false) {
    hub.setHubOnline(false);
  }

  let shell: HubShell | null = null;
  let liveMainServer: MockServerHandle | null = null;
  let liveMainTimer: ReturnType<typeof setTimeout> | null = null;
  let onMainPresenceChange: ((next: hubComponents["schemas"]["PresenceState"]) => void) | null = null;
  if (preset.view === "shell") {
    link.start();
    shell = new HubShell({
      api,
      account,
      link,
      relays,
      store,
      queryClient,
      transact,
    });
    shell.start();
    setHubShell(shell);

    // Wait briefly for MachineMirrors to read their pre-seeded status & index from the in-memory Transact
    await Promise.all(
      preset.hosts.map((host) => {
        const machine = shell?.machine(host.id);
        return machine ? machine.mirror.whenLoaded() : Promise.resolve();
      }),
    );

    if (preset.mainLiveConnectMs !== undefined && mainHost) {
      const mainMachine = shell.machine(mainHost.id);
      if (mainMachine) {
        const mainClock = createClock();
        const mainState = preset.createMainState?.() ?? createDefaultMockState(mainClock);
        mainState.sessions.clear();
        for (const rec of mainHost.sessions) {
          mainState.sessions.set(sessionRecordKey(rec.summary.source, rec.summary.id), rec);
        }
        mainState.screens = {
          listRevision: 1,
          screens: [
            {
              id: "scr-studio-split",
              title: "Workspace",
              emoji: "🖥️",
              revision: 1,
              layout: { type: "leaf", id: "pane-studio-1", content: { kind: "picker" } },
              createdAt: mainClock.minutesAgo(60),
              updatedAt: mainClock.minutesAgo(15),
            },
          ],
        };
        liveMainServer = createMockServer(mainState, { replyDelayMs: 0 });
        queryClient.setQueryData(mq(mainHost.id, "screens"), mainState.screens);

        let mainPresence: hubComponents["schemas"]["PresenceState"] = mainHost.presence;
        let holds = 0;
        let disposedMain = false;
        let connectPaused = false;
        const switching = new SwitchingTransport(
          { live: liveMainServer.transport, offline: mainMachine.transport },
          "offline",
        );
        const info = createStore<MachineInfo>({
          ...mainMachine.info.get(),
          state: mainPresence,
          live: "copy",
        });
        const cancelConnect = () => {
          if (liveMainTimer !== null) {
            clearTimeout(liveMainTimer);
            liveMainTimer = null;
          }
        };
        const finishConnect = () => {
          liveMainTimer = null;
          if (disposedMain || mainPresence !== "online") return;
          switching.setMode("live");
          info.set({ ...info.get(), state: "online", live: "live", retrying: undefined });
          const known = preset.mainLivePath ? (buildRelays(preset, Date.now()).relays as RelayEntry[]) : [];
          const relay = known.find((r) => r.id === mainHost.relay?.id);
          if (relay) {
            const { channel, transport } = mainMachine;
            // The app's own channel has nobody to answer it here: end its try, and say what an open one would.
            channel.close();
            channel.route = { kind: "relay", relay, mode: "auto" };
            channel.paths = { direct: false, relayRttMs: mainHost.relay!.rttMs, directRttMs: null, relayProbeAgeMs: null, relayQuietMs: null, ups: 0, downs: 0, resent: 0, duplicates: 0 };
            transport.setMode("live");
            channel["setStatus"]("open");
          }
        };
        const beginConnect = () => {
          if (disposedMain || mainPresence !== "online" || switching.current === "live") return;
          const cur = info.get();
          if (cur.live === "stale" || cur.live === "refused") {
            if (!cur.retrying) info.set({ ...cur, state: "online", retrying: true });
          } else if (cur.live !== "connecting") {
            info.set({ ...cur, state: "online", live: "connecting", retrying: undefined });
          }
          if (connectPaused || liveMainTimer !== null) return;
          liveMainTimer = setTimeout(finishConnect, preset.mainLiveConnectMs);
        };
        const previewControl = {
          pause: () => {
            connectPaused = true;
            cancelConnect();
          },
          release: () => {
            connectPaused = false;
            if (holds > 0 && switching.current !== "live") {
              finishConnect();
            }
          },
          fail: (kind: "stale" | "refused" | "offline") => {
            cancelConnect();
            if (kind === "offline") {
              onMainPresenceChange?.("offline");
              return;
            }
            switching.setMode("offline");
            info.set({
              ...info.get(),
              state: "online",
              live: kind,
              retrying: undefined,
              ...(kind === "refused" ? { canManage: false } : {}),
            });
          },
          isWaiting: () => {
            const cur = info.get();
            return holds > 0 && (cur.live === "connecting" || cur.retrying === true);
          },
        };
        (globalThis as { __previewMainConnect?: typeof previewControl }).__previewMainConnect = previewControl;
        const mainDriver: MachineDriver = {
          info,
          ensureLive: () => beginConnect(),
          hold: () => {
            holds += 1;
            beginConnect();
            let released = false;
            return () => {
              if (released || disposedMain) return;
              released = true;
              holds = Math.max(0, holds - 1);
              if (holds === 0 && switching.current !== "live") {
                cancelConnect();
                const cur = info.get();
                if (cur.live === "stale" || cur.live === "refused") {
                  info.set({ ...cur, state: mainPresence, retrying: undefined });
                } else {
                  info.set({ ...cur, state: mainPresence, live: "copy", retrying: undefined });
                }
              }
            };
          },
          dispose: () => {
            disposedMain = true;
            cancelConnect();
            if ((globalThis as { __previewMainConnect?: typeof previewControl }).__previewMainConnect === previewControl) {
              delete (globalThis as { __previewMainConnect?: typeof previewControl }).__previewMainConnect;
            }
            switching.dispose();
          },
        };
        onMainPresenceChange = (next) => {
          mainPresence = next;
          if (next === "offline") {
            cancelConnect();
            switching.setMode("offline");
            info.set({ ...info.get(), state: "offline", live: "copy", retrying: undefined });
          } else {
            info.set({ ...info.get(), state: next, live: switching.current === "live" ? "live" : "copy", retrying: undefined });
            if (holds > 0) beginConnect();
          }
        };
        openMachine(mainHost.id, switching, mainDriver);
      }
    }

    if (preset.initialFocusHost) {
      const hostSpec = preset.hosts.find((h) => h.id === preset.initialFocusHost);
      const firstSess = hostSpec?.sessions[0]?.summary;
      const focusPath = firstSess ? `/sessions/${firstSess.source}/${firstSess.id}` : "/sessions";
      shell.openAt(preset.initialFocusHost, focusPath);
    } else {
      shell.select(null);
    }
  }

  const dispose = () => {
    if (liveMainTimer !== null) {
      clearTimeout(liveMainTimer);
      liveMainTimer = null;
    }
    liveMainServer?.dispose();
    liveMainServer = null;
    me.stop();
    if (shell) {
      endHubShell();
    }
    relays.stop();
    link.stop();
    account.stopSession();
    hub.dispose();
  };

  return {
    preset,
    hub,
    account,
    link,
    relays,
    shell,
    store,
    view: preset.view,
    setHubOnline: (online) => {
      hub.setHubOnline(online);
      if (online) {
        link.wake();
        void me.refresh().catch(() => undefined);
      }
    },
    isHubOnline: () => hub.isHubOnline(),
    setPairingError: (next) => hub.setPairingError(next),
    getPairingError: () => hub.getPairingError(),
    setHostPresence: (hostId, next) => {
      hub.setHostPresence(hostId, next);
      if (mainHost && hostId === mainHost.id) onMainPresenceChange?.(next);
    },
    pushSignInChange: (kind, label, device) => hub.pushSignInChange(kind, label, device),
    diagnostics: () => [...hub.diagnostics(), ...(liveMainServer?.diagnostics() ?? [])],
    onDiagnostics: (listener) => hub.onDiagnostics(listener),
    clearDiagnostics: () => {
      hub.clearDiagnostics();
      liveMainServer?.clearDiagnostics();
    },
    dispose,
  };
}
