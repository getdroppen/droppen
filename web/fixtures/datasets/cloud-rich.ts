/**
 * 100% synthetic cloud-mode datasets & scenario presets (multi-device, empty
 * devices, outdated agent, full security alerts stack, account settings,
 * pairing in progress, pairing failed, and hub offline).
 *
 * Uses strictly synthetic identifiers, hostnames, and RFC 2606 `.example.test`
 * domains/addresses.
 */
import type { StatusState } from "@/lib/hub/streams";
import type { MockPairingErrorPreset } from "../mock-hub";
import type { MockServerState } from "../mock-transport";
import { createClock, SYNTHETIC_PROJECTS } from "./common";
import {
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
  type SessionRecord,
} from "./sessions";

export const CLOUD_PREVIEW_ACCOUNT = "a-preview";
export const CLOUD_PREVIEW_EMAIL = "alex@example.test";
export const CLOUD_THIS_DEVICE_ID = "d-browser-mac";
export const CLOUD_PEER_ADMIN_ID = "d-browser-peer";
export const CLOUD_STUDIO_HOST_ID = "m-studio-mac";
export const CLOUD_LINUX_HOST_ID = "m-workstation-linux";
export const CLOUD_MINI_HOST_ID = "m-mini-office";
export const CLOUD_LEGACY_HOST_ID = "m-legacy-mini";

export interface CloudHostSpec {
  readonly id: string;
  readonly displayName: string;
  readonly hostname: string;
  readonly os: NonNullable<StatusState["os"]>;
  readonly agentVersion: string;
  readonly presence: "online" | "offline";
  readonly relay?: { readonly id: string; readonly rttMs: number };
  readonly lastSeenAgoMs: number;
  readonly copyAsOfAgoMs?: number;
  readonly copyBytes?: number;
  readonly readsV3?: boolean;
  readonly rotates?: boolean;
  readonly relaysSupported?: boolean;
  readonly main?: boolean;
  readonly sessions: SessionRecord[];
}

export interface CloudBrowserSpec {
  readonly id: string;
  readonly uaLabel: string;
  readonly admin: boolean;
  readonly removed?: boolean;
  readonly pendingRecovery?: boolean;
  /** Password-registered device not yet in the chain (`RegisteredDeviceAlerts`). */
  readonly unjoined?: boolean;
  readonly createdAgoMs?: number;
  readonly lastSeenAgoMs?: number;
}

export interface CloudPasskeySpec {
  readonly id: string;
  readonly label: string;
  readonly provider: string;
  readonly unlock: "on" | "off";
  readonly createdAgoDays: number;
  readonly lastUsedAgoHours: number;
}

export interface CloudScenarioPreset {
  /** What the page shows: the account's app, a browser waiting to be let in, or one that has not signed in yet. */
  readonly view: "shell" | "pairing" | "signIn";
  readonly pairingStartMode?: "qr" | "code";
  readonly pairingError?: MockPairingErrorPreset;
  readonly hubOnline?: boolean;
  readonly initialFocusHost?: string | null;
  /**
   * When set, the main host starts disconnected (`copy` / `offline` transport)
   * and transitions `copy -> connecting -> live` after this delay once held
   * (when its presence is `online`), backed by an in-memory `MockServer`.
   */
  readonly mainLiveConnectMs?: number;
  /** Once live, the strip shows the main host's `relay` as the way to it; without this it goes on saying what it connects through. */
  readonly mainLivePath?: boolean;
  /** The main host's server once live, without its sessions (they are `hosts`'); the default workspace otherwise. */
  readonly createMainState?: () => MockServerState;
  readonly account: string;
  readonly email: string;
  readonly emailVerified: boolean;
  readonly emailGraceDays?: number;
  readonly planId: "free" | "pro";
  readonly downgradeGraceDays?: number;
  readonly storageFull?: boolean;
  /** Chain version to construct (`2` models a pre-v3 account blocked on an outdated host). Defaults to `3`. */
  readonly chainVersion?: 2 | 3;
  readonly thisDeviceId: string;
  readonly thisDeviceUa: string;
  readonly peerAdminId?: string;
  readonly peerAlerts?: readonly ("addLimited" | "promoteAdmin" | "setRecovery")[];
  readonly rotationDue?: boolean;
  readonly missingUserKey?: boolean;
  readonly hosts: readonly CloudHostSpec[];
  readonly browsers: readonly CloudBrowserSpec[];
  readonly signInChanges?: readonly {
    readonly kind: string;
    readonly label: string | null;
    readonly agoMs: number;
    readonly device?: string | null;
  }[];
  readonly hasPassword?: boolean;
  readonly passkeys?: readonly CloudPasskeySpec[];
  /** The hub sends links to sign in with. */
  readonly emailSignIn?: boolean;
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

function createStudioHostSessions(): SessionRecord[] {
  const clock = createClock();
  const s1Summary = createSessionSummary({
    id: "sess-cloud-rate-limit",
    source: "claude",
    title: "Add rate limiting to the orders API",
    cwd: SYNTHETIC_PROJECTS.shopApi,
    gitBranch: "feat/orders-rate-limit",
    activity: "working",
    status: "running",
    asking: true,
    unread: true,
    unreadCount: 1,
    accountId: "acct-claude-work",
    createdAt: clock.minutesAgo(120),
    updatedAt: clock.minutesAgo(2),
    attentionAt: clock.minutesAgo(2),
    resident: createResident({
      phase: "working",
      turnStartedAt: clock.minutesAgo(4),
    }),
  });
  const s1Items = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Add a token-bucket rate limiter to POST /orders with per-tenant burst limits.",
      timestamp: clock.minutesAgo(14),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text:
        "Implemented `TokenBucketLimiter` in `src/middleware/rate-limit.ts` with 60 req/min steady rate and burst 15.\n\n" +
        "Before running the load test, should rejected requests return `Retry-After` in whole seconds or milliseconds?",
      timestamp: clock.minutesAgo(2),
    }),
  ];

  const s2Summary = createSessionSummary({
    id: "sess-cloud-mobile-nav",
    source: "claude",
    title: "Tighten mobile nav safe-area padding",
    cwd: SYNTHETIC_PROJECTS.webApp,
    gitBranch: "fix/mobile-safe-area",
    activity: "working",
    status: "running",
    accountId: "acct-claude-work",
    createdAt: clock.minutesAgo(50),
    updatedAt: clock.minutesAgo(1),
    resident: createResident({
      phase: "working",
      turnStartedAt: clock.minutesAgo(6),
    }),
  });
  const s2Items = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Check bottom nav inset padding at 390px on iOS home-indicator screens.",
      timestamp: clock.minutesAgo(8),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Auditing `.pb-safe` rules across `root-layout.tsx` and `composer-box.tsx`.",
      timestamp: clock.minutesAgo(1),
    }),
  ];

  const s3Summary = createSessionSummary({
    id: "sess-cloud-logging",
    source: "claude",
    title: "Tidy structured logging keys",
    cwd: SYNTHETIC_PROJECTS.shopApi,
    gitBranch: "chore/structured-logs",
    activity: "idle",
    status: "idle",
    createdAt: clock.minutesAgo(240),
    updatedAt: clock.minutesAgo(45),
  });
  const s3Items = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Standardize trace_id and tenant_id fields across HTTP middleware logs.",
      timestamp: clock.minutesAgo(60),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Unified structured log fields across 6 handlers; all unit tests pass.",
      timestamp: clock.minutesAgo(45),
    }),
  ];

  return [
    createSessionRecord(s1Summary, s1Items),
    createSessionRecord(s2Summary, s2Items),
    createSessionRecord(s3Summary, s3Items),
  ];
}

function createLinuxHostSessions(): SessionRecord[] {
  const clock = createClock();
  const s1Summary = createSessionSummary({
    id: "sess-cloud-node-bump",
    source: "codex",
    title: "Upgrade CI container image to Node 22 LTS",
    cwd: SYNTHETIC_PROJECTS.shopApi,
    gitBranch: "chore/node-22",
    activity: "idle",
    status: "idle",
    unread: true,
    unreadCount: 3,
    createdAt: clock.minutesAgo(95),
    updatedAt: clock.minutesAgo(6),
    attentionAt: clock.minutesAgo(6),
  });
  const s1Items = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Bump the worker image to Node 22 LTS and re-run the benchmark suite.",
      timestamp: clock.minutesAgo(20),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Updated Dockerfile and CI workflow; cold start dropped 14% and all 42 integration checks passed.",
      timestamp: clock.minutesAgo(6),
    }),
  ];

  const s2Summary = createSessionSummary({
    id: "sess-cloud-docs-deploy",
    source: "claude",
    title: "Write multi-region relay rollout notes",
    cwd: SYNTHETIC_PROJECTS.docsSite,
    gitBranch: "docs/relay-rollout",
    activity: "working",
    status: "running",
    accountId: "acct-claude-work",
    createdAt: clock.minutesAgo(30),
    updatedAt: clock.minutesAgo(1),
    resident: createResident({
      phase: "working",
      turnStartedAt: clock.minutesAgo(3),
    }),
  });
  const s2Items = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Draft the operator guide for draining Tokyo and Singapore relays.",
      timestamp: clock.minutesAgo(4),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Writing the drain checklist and expected client fallback behavior.",
      timestamp: clock.minutesAgo(1),
    }),
  ];

  return [createSessionRecord(s1Summary, s1Items), createSessionRecord(s2Summary, s2Items)];
}

function createMiniHostSessions(): SessionRecord[] {
  const clock = createClock();
  const s1Summary = createSessionSummary({
    id: "sess-cloud-image-opt",
    source: "claude",
    title: "Compress product thumbnails to WebP",
    cwd: SYNTHETIC_PROJECTS.webApp,
    gitBranch: "perf/webp-assets",
    activity: "idle",
    status: "idle",
    createdAt: clock.minutesAgo(1_800),
    updatedAt: clock.minutesAgo(1_580),
  });
  const s1Items = [
    createTranscriptItem({
      role: "user",
      kind: "text",
      text: "Convert oversized PNG thumbnails in docs assets to lossless WebP.",
      timestamp: clock.minutesAgo(1_600),
    }),
    createTranscriptItem({
      role: "assistant",
      kind: "text",
      text: "Converted 18 assets; total payload dropped from 6.4 MB to 1.9 MB.",
      timestamp: clock.minutesAgo(1_580),
    }),
  ];
  return [createSessionRecord(s1Summary, s1Items, { fromCopy: true })];
}

function defaultPasskeys(): CloudPasskeySpec[] {
  return [
    {
      id: "pk-macbook-touchid",
      label: "MacBook Touch ID",
      provider: "iCloud Keychain",
      unlock: "on",
      createdAgoDays: 42,
      lastUsedAgoHours: 3,
    },
    {
      id: "pk-iphone-faceid",
      label: "iPhone Face ID",
      provider: "iCloud Keychain",
      unlock: "off",
      createdAgoDays: 18,
      lastUsedAgoHours: 28,
    },
  ];
}

function createDefaultHosts(): CloudHostSpec[] {
  return [
    {
      id: CLOUD_STUDIO_HOST_ID,
      displayName: "Studio Mac",
      hostname: "studio-mac.local",
      os: { name: "macos", distro: null, version: "15.3.1", arch: "aarch64" },
      agentVersion: "0.2.153",
      presence: "online",
      relay: { id: "nrt-1", rttMs: 18 },
      lastSeenAgoMs: 15_000,
      copyAsOfAgoMs: 45_000,
      copyBytes: 18_400_000,
      readsV3: true,
      rotates: true,
      relaysSupported: true,
      main: true,
      sessions: createStudioHostSessions(),
    },
    {
      id: CLOUD_LINUX_HOST_ID,
      displayName: "Linux Workstation",
      hostname: "workstation-linux.local",
      os: { name: "linux", distro: "Ubuntu", version: "24.04", arch: "x86_64" },
      agentVersion: "0.2.153",
      presence: "online",
      relay: { id: "sin-1", rttMs: 24 },
      lastSeenAgoMs: 20_000,
      copyAsOfAgoMs: 60_000,
      copyBytes: 9_600_000,
      readsV3: true,
      rotates: true,
      relaysSupported: true,
      sessions: createLinuxHostSessions(),
    },
    {
      id: CLOUD_MINI_HOST_ID,
      displayName: "Office Mini",
      hostname: "mini-office.local",
      os: { name: "macos", distro: null, version: "14.7.2", arch: "aarch64" },
      agentVersion: "0.2.153",
      presence: "offline",
      lastSeenAgoMs: 26 * HOUR,
      copyAsOfAgoMs: 26 * HOUR,
      copyBytes: 4_100_000,
      readsV3: true,
      rotates: true,
      relaysSupported: true,
      sessions: createMiniHostSessions(),
    },
  ];
}

export function createCloudDevicesPreset(): CloudScenarioPreset {
  return {
    view: "shell",
    hubOnline: true,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: true,
    planId: "pro",
    thisDeviceId: CLOUD_THIS_DEVICE_ID,
    thisDeviceUa: "Mac · Chrome",
    hosts: createDefaultHosts(),
    browsers: [
      { id: "d-phone-ios", uaLabel: "iPhone · Safari", admin: false, lastSeenAgoMs: 12 * MINUTE },
      { id: "d-old-ipad", uaLabel: "iPad · Safari", admin: false, removed: true, lastSeenAgoMs: 14 * 24 * HOUR },
    ],
    hasPassword: true,
    passkeys: defaultPasskeys(),
  };
}

export function createCloudEmptyDevicesPreset(): CloudScenarioPreset {
  return {
    view: "shell",
    hubOnline: true,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: true,
    planId: "free",
    thisDeviceId: CLOUD_THIS_DEVICE_ID,
    thisDeviceUa: "Mac · Chrome",
    hosts: [],
    browsers: [],
    hasPassword: true,
    passkeys: defaultPasskeys().slice(0, 1),
  };
}

export function createCloudOutdatedPreset(): CloudScenarioPreset {
  return {
    view: "shell",
    hubOnline: true,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: true,
    planId: "pro",
    chainVersion: 2,
    thisDeviceId: CLOUD_THIS_DEVICE_ID,
    thisDeviceUa: "Mac · Chrome",
    hosts: [
      createDefaultHosts()[0]!,
      {
        id: CLOUD_LEGACY_HOST_ID,
        displayName: "Legacy Mini",
        hostname: "legacy-mini.local",
        os: { name: "macos", distro: null, version: "13.6.7", arch: "aarch64" },
        agentVersion: "0.1.94",
        presence: "online",
        relay: { id: "fra-1", rttMs: 42 },
        lastSeenAgoMs: 30_000,
        copyAsOfAgoMs: 180_000,
        copyBytes: 5_200_000,
        readsV3: false,
        rotates: false,
        relaysSupported: false,
        sessions: createMiniHostSessions(),
      },
    ],
    browsers: [{ id: "d-phone-ios", uaLabel: "iPhone · Safari", admin: false, lastSeenAgoMs: 25 * MINUTE }],
    hasPassword: true,
    passkeys: defaultPasskeys(),
  };
}

export function createCloudSecurityAlertsPreset(): CloudScenarioPreset {
  return {
    view: "shell",
    hubOnline: true,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: false,
    emailGraceDays: 5,
    planId: "pro",
    downgradeGraceDays: 4,
    thisDeviceId: CLOUD_THIS_DEVICE_ID,
    thisDeviceUa: "Mac · Chrome",
    peerAdminId: CLOUD_PEER_ADMIN_ID,
    peerAlerts: ["addLimited", "promoteAdmin"],
    rotationDue: true,
    missingUserKey: true,
    hosts: createDefaultHosts().slice(0, 2),
    browsers: [
      { id: CLOUD_PEER_ADMIN_ID, uaLabel: "Mac · Safari", admin: true, lastSeenAgoMs: 5 * MINUTE },
      { id: "d-recovery-pending", uaLabel: "Linux · Firefox", admin: true, pendingRecovery: true, createdAgoMs: 40 * MINUTE },
      { id: "d-unjoined-edge", uaLabel: "Windows · Edge", admin: false, unjoined: true, createdAgoMs: 14 * MINUTE },
    ],
    signInChanges: [
      { kind: "passkey_added", label: "iPad Passkey", agoMs: 18 * MINUTE, device: CLOUD_PEER_ADMIN_ID },
      { kind: "password_changed", label: "Password updated", agoMs: 52 * MINUTE, device: CLOUD_PEER_ADMIN_ID },
    ],
    hasPassword: true,
    passkeys: defaultPasskeys(),
  };
}

export function createCloudAccountPreset(): CloudScenarioPreset {
  return {
    ...createCloudDevicesPreset(),
    signInChanges: [
      { kind: "passkey_added", label: "iPhone Face ID", agoMs: 3 * HOUR, device: CLOUD_THIS_DEVICE_ID },
    ],
  };
}

export function createCloudPairingPreset(): CloudScenarioPreset {
  return {
    view: "pairing",
    pairingStartMode: "qr",
    pairingError: "none",
    hubOnline: true,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: true,
    planId: "pro",
    thisDeviceId: "d-new-browser",
    thisDeviceUa: "Mac · Chrome",
    hosts: createDefaultHosts().slice(0, 1),
    browsers: [],
    hasPassword: true,
    passkeys: [],
  };
}

export function createCloudPairingFailedPreset(): CloudScenarioPreset {
  return {
    view: "pairing",
    pairingStartMode: "code",
    pairingError: "tooMany",
    hubOnline: true,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: true,
    planId: "pro",
    thisDeviceId: "d-new-browser",
    thisDeviceUa: "Mac · Chrome",
    hosts: createDefaultHosts().slice(0, 1),
    browsers: [],
    hasPassword: true,
    passkeys: [],
  };
}

export function createCloudHubOfflinePreset(): CloudScenarioPreset {
  return {
    view: "shell",
    hubOnline: false,
    initialFocusHost: CLOUD_STUDIO_HOST_ID,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: true,
    planId: "pro",
    thisDeviceId: CLOUD_THIS_DEVICE_ID,
    thisDeviceUa: "Mac · Chrome",
    hosts: createDefaultHosts(),
    browsers: [{ id: "d-phone-ios", uaLabel: "iPhone · Safari", admin: false, lastSeenAgoMs: 18 * MINUTE }],
    hasPassword: true,
    passkeys: defaultPasskeys(),
  };
}

export function createCloudSecondComputerPreset(): CloudScenarioPreset {
  return {
    view: "shell",
    hubOnline: true,
    initialFocusHost: CLOUD_LINUX_HOST_ID,
    mainLiveConnectMs: 250,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: true,
    planId: "pro",
    thisDeviceId: CLOUD_THIS_DEVICE_ID,
    thisDeviceUa: "Mac · Chrome",
    hosts: createDefaultHosts(),
    browsers: [{ id: "d-phone-ios", uaLabel: "iPhone · Safari", admin: false, lastSeenAgoMs: 12 * MINUTE }],
    hasPassword: true,
    passkeys: defaultPasskeys(),
  };
}

export function createCloudSecondComputerOfflinePreset(): CloudScenarioPreset {
  const hosts = createDefaultHosts().map((host) =>
    host.id === CLOUD_STUDIO_HOST_ID
      ? { ...host, presence: "offline" as const, relay: undefined, lastSeenAgoMs: 3 * HOUR }
      : host,
  );
  return {
    ...createCloudSecondComputerPreset(),
    hosts,
  };
}

/**
 * An account made with a passkey, on the device it was made on, which runs AI
 * too: no password, so a phone the passkey does not sync to cannot sign in
 * until one is set here.
 */
export function createCloudPasskeyOnlyPreset(): CloudScenarioPreset {
  return {
    view: "shell",
    hubOnline: true,
    account: CLOUD_PREVIEW_ACCOUNT,
    email: CLOUD_PREVIEW_EMAIL,
    emailVerified: true,
    planId: "free",
    thisDeviceId: CLOUD_THIS_DEVICE_ID,
    thisDeviceUa: "Mac · Chrome",
    hosts: createDefaultHosts().slice(0, 1),
    browsers: [],
    hasPassword: false,
    passkeys: defaultPasskeys().slice(0, 1),
  };
}

/** The same account from a device that has not signed in yet (and does not hold its passkey). */
export function createCloudSignInPreset(): CloudScenarioPreset {
  return {
    ...createCloudPasskeyOnlyPreset(),
    view: "signIn",
    thisDeviceId: "d-new-browser",
  };
}

/** An account with a password alone, its owner having forgotten it, where the hub sends links to sign in with: from a new device. */
export function createCloudEmailSignInPreset(): CloudScenarioPreset {
  return {
    ...createCloudSignInPreset(),
    hasPassword: true,
    passkeys: [],
    emailSignIn: true,
  };
}

/** That account on a device already in it, just after a link signed someone in. */
export function createCloudEmailSignInUsedPreset(): CloudScenarioPreset {
  return {
    ...createCloudDevicesPreset(),
    hasPassword: true,
    passkeys: [],
    emailSignIn: true,
    signInChanges: [{ kind: "email_link_used", label: null, agoMs: 4 * MINUTE, device: null }],
  };
}
