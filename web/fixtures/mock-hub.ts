/**
 * OpenAPI-locked in-memory Hub REST server and lightweight `/v1/client` control
 * socket for cloud-mode preview scenarios.
 *
 * All REST routes are statically checked against `openapi/hub.json`
 * (`@/api/hub-schema`) through `createTypedRouter<hubPaths>()` with zero
 * `as any` / `as unknown as` escape hatches. No real Noise XX channel handshake
 * or remote relay connection is performed.
 */
import type { components as hubComponents, paths as hubPaths } from "@/api/hub-schema";
import { decodeEntry, decodeFrame, encodeFrame, fromHex, hex } from "@/lib/e2e";
import { HUB_NO_CHANNELS } from "@/lib/hub/link";
import type { SocketLike } from "@/lib/hub/socket-link";
import { FakeJoinCodes } from "./join-codes";
import { createTypedRouter, type TypedRouter } from "./typed-router";
import { createDiagnosticLog } from "./diagnostics";
import type { MockDiagnostic, MockDiagnosticKind } from "./mock-transport";

export const PREVIEW_HUB_ORIGIN = "wss://hub.example.test";
export const PREVIEW_HUB_HTTP_ORIGIN = "https://hub.example.test";

export type MockPairingErrorPreset =
  | "none"
  | "tooMany"
  | "windowClosed"
  | "expired"
  | "full"
  | "rate"
  | "offline"
  | "unavailable";

export interface MockPairingRecord {
  id: string;
  device: string;
  created_ms: number;
  messages: hubComponents["schemas"]["PairingMessageEntry"][];
}

export interface MockHubState {
  account: string;
  email: hubComponents["schemas"]["MeEmail"];
  devices: hubComponents["schemas"]["MeDevice"][];
  machines: hubComponents["schemas"]["MeMachine"][];
  chain: string[];
  chainV3: hubComponents["schemas"]["MeChainV3"];
  plan: hubComponents["schemas"]["PlanView"];
  relayPrefs: hubComponents["schemas"]["MeRelayPrefs"];
  relays: hubComponents["schemas"]["RelayList"];
  rotations: hubComponents["schemas"]["RotationsView"];
  meRotations: hubComponents["schemas"]["MeRotations"];
  signInChanges: hubComponents["schemas"]["SignInChange"][];
  passkeys: hubComponents["schemas"]["PasskeyList"];
  /** The password that signs in (`null`: none was set in this page, so every sign-in with one is refused). */
  password: string | null;
  /** Whether the hub sends links to sign in with (`email_sign_in`), as it says at `/.well-known/droppen-hub`. */
  emailSignIn: boolean;
  keys: Map<string, hubComponents["schemas"]["KeyEntry"]>;
  mailbox: hubComponents["schemas"]["MailEntry"][];
  pairings: Map<string, MockPairingRecord>;
  mainDevice: hubComponents["schemas"]["MainDevice"];
  hubOnline: boolean;
  pairingError: MockPairingErrorPreset;
  /** Used for synthetic `/v1/releases/latest` answers (zero GitHub requests). */
  latestVersion: string;
}

export interface MockHubHandle {
  readonly state: MockHubState;
  readonly router: TypedRouter<hubPaths>;
  /** The codes a phone joins by, to run out, switch off or answer otherwise. */
  readonly joinCodes: FakeJoinCodes;
  readonly origin: string;
  readonly httpOrigin: string;
  fetch(input: string, init?: RequestInit): Promise<Response>;
  makeSocket(url: string): SocketLike;
  /** Told as a page signs in on `/v1/client`, by its device; {@link clientSignedIn} notes it. */
  onClientSignIn: ((device: string) => void) | null;
  clientSignedIn(device: string): void;
  setHubOnline(online: boolean): void;
  isHubOnline(): boolean;
  setPairingError(preset: MockPairingErrorPreset): void;
  getPairingError(): MockPairingErrorPreset;
  setHostPresence(hostId: string, next: hubComponents["schemas"]["PresenceState"]): void;
  pushSignInChange(kind: string, label: string, device?: string | null): void;
  pushControl(message: Record<string, unknown>): void;
  diagnostics(): readonly MockDiagnostic[];
  onDiagnostics(listener: (items: readonly MockDiagnostic[]) => void): () => void;
  clearDiagnostics(): void;
  dispose(): void;
}

function hubErrorResponse(
  status: number,
  body: hubComponents["schemas"]["ApiErrorBody"],
): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function pairingCreateErrorResponse(preset: MockPairingErrorPreset): Response | null {
  switch (preset) {
    case "tooMany":
      return hubErrorResponse(429, {
        error: "too_many_pairings",
        message: "too many pairings are open for this account",
      });
    case "windowClosed":
      return hubErrorResponse(403, {
        error: "pairing_window_closed",
        message: "this device registered too long ago to open a pairing: sign in again on it",
      });
    case "rate":
      return hubErrorResponse(429, {
        error: "rate",
        message: "rate limited",
        retry_after_ms: 15_000,
      });
    case "unavailable":
      return hubErrorResponse(503, {
        error: "unavailable",
        message: "hub temporarily unavailable",
      });
    case "none":
    case "expired":
    case "full":
    case "offline":
      return null;
  }
}

function pairingMessageErrorResponse(
  preset: MockPairingErrorPreset,
  method: "GET" | "POST",
): Response | null {
  switch (preset) {
    case "expired":
      return hubErrorResponse(404, {
        error: "not_found",
        message: "no such pairing (or it expired)",
      });
    case "full":
      return method === "POST"
        ? hubErrorResponse(429, {
            error: "pairing_full",
            message: "pairing reached its message limit",
          })
        : null;
    case "rate":
      return hubErrorResponse(429, {
        error: "rate",
        message: "rate limited",
        retry_after_ms: 15_000,
      });
    case "unavailable":
      return hubErrorResponse(503, {
        error: "unavailable",
        message: "hub temporarily unavailable",
      });
    case "none":
    case "tooMany":
    case "windowClosed":
    case "offline":
      return null;
  }
}

function syntheticLatestRelease(version: string): Response {
  const tag = `v${version}`;
  const body = {
    tag,
    version,
    published_at: "2026-12-05T12:00:00Z",
    releases_page: `https://github.com/getdroppen/droppen/releases/tag/${tag}`,
    fetched_ms: Date.now(),
    platforms: {
      macos: {
        name: `Droppen-${version}.dmg`,
        url: `https://github.com/getdroppen/droppen/releases/download/${tag}/Droppen-${version}.dmg`,
        size: 48_234_496,
        download_path: "/dl/macos",
      },
      "linux-x86_64": {
        name: `droppen-${tag}-linux-x86_64.tar.gz`,
        url: `https://github.com/getdroppen/droppen/releases/download/${tag}/droppen-${tag}-linux-x86_64.tar.gz`,
        size: 21_495_808,
        download_path: "/dl/linux-x86_64",
      },
      "linux-aarch64": {
        name: `droppen-${tag}-linux-aarch64.tar.gz`,
        url: `https://github.com/getdroppen/droppen/releases/download/${tag}/droppen-${tag}-linux-aarch64.tar.gz`,
        size: 20_971_520,
        download_path: "/dl/linux-aarch64",
      },
    },
  };
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

type ChainMember = { status: "active" | "pending" | "removed"; host: boolean; admin: boolean; viaPasskey?: string };

/** The chain's devices as its entries leave them (unverified: the preview's own chain). */
function chainMembers(chainHex: readonly string[]): Map<string, ChainMember> {
  const records = new Map<string, ChainMember>();
  for (const entryHex of chainHex) {
    const entry = decodeEntry(fromHex(entryHex));
    const a = entry.draft.action;
    switch (a.type) {
      case "genesis":
        records.set(a.device.id, { status: "active", host: false, admin: true });
        break;
      case "genesis3":
        records.set(a.device.id, { status: "active", ...a.device.flags });
        break;
      case "addDevice":
        records.set(a.device.id, { status: "active", host: false, admin: a.device.full });
        break;
      case "addMachine":
        records.set(a.machine.id, { status: "active", host: true, admin: false });
        break;
      case "recoveryJoin":
        records.set(a.device.id, { status: "pending", host: false, admin: true });
        break;
      case "recoveryJoin3":
        records.set(a.device.id, { status: "pending", ...a.device.flags });
        break;
      case "addDevice3":
        if (entry.draft.signer.type === "passkey") {
          const slot = entry.draft.signer.slot;
          for (const rec of records.values()) {
            if (rec.viaPasskey === slot && rec.status === "pending") rec.status = "removed";
          }
          records.set(a.device.id, { status: "pending", host: false, admin: a.device.flags.admin, viaPasskey: slot });
        } else {
          records.set(a.device.id, { status: "active", ...a.device.flags });
        }
        break;
      case "approveDevice":
      case "activateRecovered":
      case "passkeyActivate": {
        const rec = records.get(a.id);
        if (rec && rec.status === "pending") rec.status = "active";
        break;
      }
      case "setHost": {
        const rec = records.get(a.id);
        if (rec && rec.status === "active") rec.host = a.host;
        break;
      }
      case "setAdmin": {
        const rec = records.get(a.id);
        if (rec && rec.status === "active") rec.admin = a.admin;
        break;
      }
      case "removeDevice":
      case "removeMachine":
      case "removeDevice3": {
        const rec = records.get(a.id);
        if (rec) rec.status = "removed";
        break;
      }
      default:
        break;
    }
  }
  return records;
}

/** Whether `device` manages the account now (rh-hub's `device_current_full`). */
function managesAccount(chainHex: readonly string[], device: string): boolean {
  const member = chainMembers(chainHex).get(device);
  return member?.status === "active" && member.admin;
}

/**
 * Count active chain members matching `rh-hub/src/usage.rs:chain_counts`:
 * - `devices`: active devices (hosts included; pending recovery/passkey joins and removed devices excluded).
 * - `hosts`: active devices with `host === true`.
 */
export function chainActiveCounts(
  chainHex: readonly string[],
): { devices: number; hosts: number } | null {
  if (chainHex.length === 0) return null;
  const records = chainMembers(chainHex);
  let devices = 0;
  let hosts = 0;
  for (const rec of records.values()) {
    if (rec.status !== "active") continue;
    devices += 1;
    if (rec.host) hosts += 1;
  }
  return { devices, hosts };
}

function planViewWithCounts(state: MockHubState): hubComponents["schemas"]["PlanView"] {
  const fromChain = chainActiveCounts(state.chain);
  const activeHosts = fromChain ? fromChain.hosts : state.machines.filter((m) => m.in_chain).length;
  const activeDevices = fromChain
    ? fromChain.devices
    : state.devices.filter((d) => d.in_chain && !d.removed_ms).length + activeHosts;
  return {
    ...state.plan,
    usage: {
      ...state.plan.usage,
      // Real hub (`usage.rs:chain_counts`): active chain members only (pending recovery/passkey joins excluded; hosts included).
      devices: activeDevices,
      hosts: activeHosts,
      machines: activeHosts,
      chain_entries: state.chain.length > 0 ? state.chain.length : state.plan.usage.chain_entries,
      transfer: { ...state.plan.usage.transfer },
    },
    warnings: [...state.plan.warnings],
  };
}

function planControlFrameOf(state: MockHubState): string {
  const detail = planViewWithCounts(state);
  const ent =
    typeof detail.entitlements === "object" && detail.entitlements !== null
      ? (detail.entitlements as Record<string, unknown>)
      : {};
  const retentionDays =
    typeof ent["storage.retention_days"] === "number" ? ent["storage.retention_days"] : 7;
  const storageBytes =
    typeof ent["storage.bytes"] === "number" ? ent["storage.bytes"] : null;
  return JSON.stringify({
    t: "plan",
    plan: detail.id,
    retention_days: retentionDays,
    storage_bytes: storageBytes,
    usage_bytes: detail.usage.storage_bytes,
    ...(detail.grace_until_ms != null ? { grace_until_ms: detail.grace_until_ms } : {}),
    detail,
  });
}

function presenceEntryOf(
  presence: hubComponents["schemas"]["MachinePresence"],
): hubComponents["schemas"]["MachinePresence"] {
  return {
    id: presence.id,
    state: presence.state,
    since_ms: presence.since_ms,
    // Real hub (`rh-hub/src/control.rs:MachinePresence`): `#[serde(default, skip_serializing_if = "Vec::is_empty")]`
    ...(presence.via && presence.via.length > 0 ? { via: [...presence.via] } : {}),
    ...(typeof presence.relays === "boolean" ? { relays: presence.relays } : {}),
  };
}

function presenceFrameOf(state: MockHubState): string {
  return JSON.stringify({
    t: "presence",
    machines: state.machines.map((m) => presenceEntryOf(m.presence)),
  });
}

const WS_CONNECTING = 0;
const WS_OPEN = 1;
const WS_CLOSED = 3;

class MockHubLinkSocket implements SocketLike {
  binaryType = "arraybuffer";
  readyState = WS_CONNECTING;
  readonly bufferedAmount = 0;
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: { code?: number; reason?: string; wasClean?: boolean }) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;

  private signedIn = false;

  constructor(
    private readonly state: MockHubState,
    private readonly onClosed: (socket: MockHubLinkSocket) => void,
    private readonly onSignIn: (device: string) => void,
  ) {
    queueMicrotask(() => {
      if (this.readyState === WS_CLOSED) return;
      if (!this.state.hubOnline) {
        this.readyState = WS_CLOSED;
        this.onClosed(this);
        this.onerror?.(new Error("hub offline"));
        this.onclose?.({ code: 1006, reason: "hub offline", wasClean: false });
        return;
      }
      this.readyState = WS_OPEN;
      this.onopen?.({});
      this.deliverText(
        JSON.stringify({
          t: "challenge",
          nonce: "00".repeat(32),
          hub: PREVIEW_HUB_ORIGIN,
          version: 1,
        }),
      );
    });
  }

  deliverText(text: string): void {
    if (this.readyState !== WS_OPEN) return;
    this.onmessage?.({ data: text });
  }

  deliverBinary(bytes: Uint8Array): void {
    if (this.readyState !== WS_OPEN) return;
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    this.onmessage?.({ data: copy.buffer });
  }

  send(data: string | ArrayBufferLike | ArrayBufferView): void {
    if (this.readyState !== WS_OPEN) return;
    if (typeof data === "string") {
      this.handleText(data);
      return;
    }
    const bytes =
      data instanceof ArrayBuffer
        ? new Uint8Array(data)
        : ArrayBuffer.isView(data)
          ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
          : null;
    if (!bytes) return;
    this.handleBinary(bytes);
  }

  close(code = 1000, reason = "closed"): void {
    if (this.readyState === WS_CLOSED) return;
    this.readyState = WS_CLOSED;
    this.signedIn = false;
    this.onClosed(this);
    queueMicrotask(() => this.onclose?.({ code, reason, wasClean: code === 1000 }));
  }

  private handleText(raw: string): void {
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      return;
    }
    if (typeof parsed !== "object" || parsed === null) return;
    const msg = parsed as Record<string, unknown>;
    if (msg.t === "login") {
      if (this.signedIn) return;
      this.signedIn = true;
      const loggedInId =
        typeof msg.id === "string" && msg.id.length > 0
          ? msg.id
          : (this.state.devices[0]?.id ?? "d-browser-mac");
      this.onSignIn(loggedInId);
      queueMicrotask(() => {
        if (this.readyState !== WS_OPEN) return;
        this.deliverText(
          JSON.stringify({
            t: "welcome",
            account: this.state.account,
            id: loggedInId,
            chain_seq: this.state.chain.length > 0 ? this.state.chain.length - 1 : null,
            features: ["rotate/1"],
          }),
        );
        this.deliverText(presenceFrameOf(this.state));
        this.deliverText(planControlFrameOf(this.state));
        this.deliverText(
          JSON.stringify({
            t: "main_device",
            machine: this.state.mainDevice.machine ?? null,
            set_ms: this.state.mainDevice.set_ms ?? null,
          }),
        );
      });
      return;
    }
  }

  private handleBinary(bytes: Uint8Array): void {
    try {
      const frame = decodeFrame(bytes);
      if (frame.type === "ping") {
        const pongFrame = encodeFrame({ type: "pong", nonce: frame.nonce });
        queueMicrotask(() => this.deliverBinary(pongFrame));
      } else if (frame.type === "sub") {
        // Confirm stream synced immediately so MachineMirror renders its pre-seeded copy without waiting.
        queueMicrotask(() => {
          this.deliverText(
            JSON.stringify({
              t: "stream_synced",
              ch: frame.ch,
              stream: hex(frame.stream),
              next_seq: frame.fromSeq,
              exists: true,
            }),
          );
        });
      } else if (frame.type === "open") {
        // Preview never runs Noise XX channel handshakes over the hub.
        const closeFrame = encodeFrame({
          type: "close",
          ch: frame.ch,
          code: HUB_NO_CHANNELS,
          reason: "hub carries no channels",
        });
        queueMicrotask(() => this.deliverBinary(closeFrame));
      }
    } catch {
      // Ignore unrecognized binary frames in lightweight preview hub.
    }
  }
}

export function createMockHub(state: MockHubState): MockHubHandle {
  const diag = createDiagnosticLog(20_000);
  const recordDiagnostic = (kind: MockDiagnosticKind, detail: string, message: string) =>
    diag.record(kind, detail, message);

  const router = createTypedRouter<hubPaths>({
    onNotFound: ({ method, pathname }) => {
      const detail = `${method} ${pathname}`;
      recordDiagnostic(
        "unhandled-route",
        detail,
        `MockHub has no mock route registered for ${detail} (returned 404 mock_not_found)`,
      );
    },
  });
  const sockets = new Set<MockHubLinkSocket>();
  /** The device a request comes from, by its session's token (each names its own), else the account's first. */
  const callerOf = (request: Request): string =>
    /^Bearer preview-(?:dev|session)-(.+)$/i.exec(request.headers.get("authorization") ?? "")?.[1] ??
    state.devices[0]?.id ??
    "d-browser-mac";
  /** As the real hub: a change of the password signs out every device still waiting to be added, for good (`only`: one turned away). */
  const signOutWaiting = (only?: string) => {
    for (const device of state.devices) {
      if (device.in_chain || device.removed_ms || (only !== undefined && device.id !== only)) continue;
      device.removed_ms = Date.now();
      device.online = false;
      for (const [id, pairing] of state.pairings) if (pairing.device === device.id) state.pairings.delete(id);
    }
  };
  const signedOut = (device: string) => state.devices.some((d) => d.id === device && !d.in_chain && !!d.removed_ms);
  const inChain = (device: string) => state.devices.some((d) => d.id === device && d.in_chain);
  let joinSessions = 0;
  /** Login sessions of codes that ended with them. */
  const endedLogins = new Set<string>();
  const joinCodes = new FakeJoinCodes({
    now: () => Date.now(),
    account: () => ({ id: state.account, email: state.email.address, verified: state.email.verified }),
    full: (device) => managesAccount(state.chain, device),
    inChain,
    // `askProof`: this device signed in too long ago. The password, if there is one, or any passkey proves who it is.
    proves: (_device, body) => {
      if (!joinCodes.askProof) return null;
      if (!body.current_password && !body.passkey) return "reauth_required";
      if (body.current_password && body.current_password !== state.password) return "reauth_failed";
      joinCodes.askProof = false;
      return null;
    },
    login: () => ({ token: `preview-join-${++joinSessions}`, expiresMs: Date.now() + 900_000 }),
    endLogin: (token) => void endedLogins.add(token),
    revoke: (device) => signOutWaiting(device),
  });
  /** Who each mail is for: a device reads its own only. */
  const mailFor = new Map<number, string>();
  const tellSignInChange = (change: hubComponents["schemas"]["SignInChange"]) => {
    state.signInChanges.push(change);
    broadcastText(
      JSON.stringify({
        t: "sign_in_changed",
        id: change.id,
        at_ms: change.at_ms,
        kind: change.kind,
        label: change.label,
        device: change.device,
      }),
    );
  };
  let nextMailId = Math.max(0, ...state.mailbox.map((m) => m.id)) + 1;
  let nextPairingSeq = 1;
  let nextDeviceSeq = 1;
  let nextChangeId = Math.max(0, ...state.signInChanges.map((c) => c.id)) + 1;
  let disposed = false;

  const buildMe = (): hubComponents["schemas"]["Me"] => ({
    account: state.account,
    chain_seq: state.chain.length > 0 ? state.chain.length - 1 : null,
    chain_v3: { ...state.chainV3, waiting: [...state.chainV3.waiting] },
    credentials: {
      passkeys: state.passkeys.passkeys.length,
      password: state.passkeys.password,
    },
    devices: state.devices.map((d) => ({ ...d })),
    email: { ...state.email },
    known_client: null,
    machines: state.machines.map((m) => ({
      ...m,
      copy: { ...m.copy },
      presence: presenceEntryOf(m.presence),
    })),
    plan: planViewWithCounts(state),
    relay_prefs: { ...state.relayPrefs },
    rotations: {
      enabled: state.meRotations.enabled,
      window_ms: state.meRotations.window_ms,
      active: state.meRotations.active.map((a) => ({ ...a })),
    },
    sign_in_changes: state.signInChanges.map((c) => ({ ...c })),
  });

  // ---- Account & `/v1/me`
  router.on("get", "/v1/me", () => buildMe());

  router.on("delete", "/v1/account", () => ({ deleted: true, purged: true }));

  router.on("post", "/v1/logout", () => undefined, { successStatus: 204 });

  router.on("post", "/v1/email/resend", () => ({ queued: 1 }));

  router.on("post", "/v1/email/verify", () => {
    state.email = { ...state.email, verified: true };
    return { account: state.account, verified: true };
  });

  // ---- Signing in
  // Refused the same way whatever the reason, as the real hub (docs/hub-api/http.md).
  router.onRaw("post", "/v1/login", async ({ request }) => {
    const body = (await request.json()) as hubComponents["schemas"]["Login"];
    const known = body.email.trim().toLowerCase() === state.email.address.toLowerCase();
    if (!known || !state.passkeys.password || state.password === null || body.password !== state.password) {
      return hubErrorResponse(401, { error: "bad_login", message: "wrong e-mail or password" });
    }
    const signedIn: hubComponents["schemas"]["SignedIn"] = {
      account: state.account,
      email_verified: state.email.verified,
      expires_ms: Date.now() + 600_000,
      known_client: null,
      token: "preview-login",
      verification: state.email.verification,
    };
    return new Response(JSON.stringify(signedIn), { status: 200, headers: { "content-type": "application/json" } });
  });

  // ---- Signing in with a link sent by e-mail (docs/hub-api/http.md "A link sent by e-mail")
  // No mail goes anywhere here: a link's token says itself what becomes of it, `v1.preview-<what>.1.sample`.
  const spentLinks = new Set<string>();
  /** The one device a link's sign-in may register, by its login token. */
  const linkLogins = new Map<string, "open" | "spent">();
  const linkRefusal = (token: string): Response | null => {
    if (!state.emailSignIn) return hubErrorResponse(403, { error: "email_sign_in_off", message: "this hub does not send sign-in links" });
    if (token.startsWith("v1.preview-rate.")) return hubErrorResponse(429, { error: "rate", message: "too many tries", retry_after_ms: 57 * 60_000 });
    if (token.startsWith("v1.preview-human.")) return hubErrorResponse(403, { error: "turnstile_required", message: "complete the human check first" });
    const works = /^v1\.preview-(?:ok|another|added)[^.]*\./.test(token) && !spentLinks.has(token);
    return works ? null : hubErrorResponse(404, { error: "sign_in_link_invalid", message: "this link does not work any more: ask for a new one" });
  };
  router.on("post", "/v1/login/email", () => ({ expires_in_ms: 15 * 60_000 }), { successStatus: 202 });
  router.onRaw("post", "/v1/login/email/look", async ({ request }) => {
    const { token } = (await request.json()) as hubComponents["schemas"]["LinkToken"];
    const link: hubComponents["schemas"]["LinkOf"] = { email: token.startsWith("v1.preview-another") ? "riley@example.test" : state.email.address, expires_in_ms: 14 * 60_000 };
    return linkRefusal(token) ?? new Response(JSON.stringify(link), { status: 200, headers: { "content-type": "application/json" } });
  });
  router.onRaw("post", "/v1/login/email/redeem", async ({ request }) => {
    const { token } = (await request.json()) as hubComponents["schemas"]["LinkToken"];
    const refused = linkRefusal(token);
    if (refused) return refused;
    spentLinks.add(token);
    const login = `preview-link-${spentLinks.size}`;
    linkLogins.set(login, token.startsWith("v1.preview-added") ? "spent" : "open");
    tellSignInChange({ id: nextChangeId++, at_ms: Date.now(), kind: "email_link_used", label: null, device: null });
    const signedIn: hubComponents["schemas"]["SignedIn"] = {
      account: state.account,
      email_verified: true,
      expires_ms: Date.now() + 600_000,
      known_client: null,
      token: login,
      verification: "required",
    };
    return new Response(JSON.stringify(signedIn), { status: 200, headers: { "content-type": "application/json" } });
  });

  const passkeyOptions = (allow: readonly string[]): hubComponents["schemas"]["ChallengeOptions"] => ({
    challenge: "cHJldmlldy1jaGFsbGVuZ2U",
    options: {
      challenge: "cHJldmlldy1jaGFsbGVuZ2U",
      rpId: "hub.example.test",
      timeout: 60_000,
      userVerification: "required",
      allowCredentials: allow.map((id) => ({ type: "public-key", id })),
    },
  });
  router.on("post", "/v1/passkeys/login/options", () => passkeyOptions([]));
  router.on("post", "/v1/passkeys/reauth/options", () => passkeyOptions(state.passkeys.passkeys.map((pk) => pk.credential_id)));

  // ---- Sessions & Device Registration
  router.on("post", "/v1/session/challenge", () => ({ nonce: "11".repeat(32) }));

  router.onRaw("post", "/v1/session", async ({ request }) => {
    const body = (await request.json()) as hubComponents["schemas"]["NewDeviceSession"];
    if (signedOut(body.device)) return hubErrorResponse(403, { error: "device_removed", message: "this device was removed from the account" });
    const session: hubComponents["schemas"]["SignedInDevice"] = {
      account: body.account,
      device: body.device,
      expires_ms: Date.now() + 3_600_000,
      token: `preview-dev-${body.device}`,
    };
    return new Response(JSON.stringify(session), { status: 200, headers: { "content-type": "application/json" } });
  });

  router.onRaw("post", "/v1/devices", async ({ request }) => {
    const body = (await request.json()) as hubComponents["schemas"]["NewDevice"];
    const login = /^Bearer (preview-link-\d+)$/i.exec(request.headers.get("authorization") ?? "")?.[1];
    if (login && linkLogins.get(login) === "spent") {
      return hubErrorResponse(409, { error: "sign_in_link_used", message: "this sign-in link has added its one device already, or was cancelled: ask for a new link" });
    }
    if (login) linkLogins.set(login, "spent");
    const id = `d-preview-${nextDeviceSeq++}`;
    state.devices.push({
      id,
      created_ms: Date.now(),
      dh_key: body.dh_key,
      sign_key: body.sign_key,
      in_chain: false,
      // Both by its first sign-in on `/v1/client`, as the real hub says it.
      online: false,
      last_seen_ms: null,
      replaces: body.replaces ?? null,
      ua_label: "Mac · Chrome",
    });
    broadcastText(JSON.stringify({ t: "device_registered", device: id, created_ms: Date.now() }));
    return new Response(JSON.stringify({ device: id }), { status: 200, headers: { "content-type": "application/json" } });
  });

  router.on("delete", "/v1/devices/{id}", ({ params }) => {
    state.devices = state.devices.filter((d) => d.id !== params.id);
    return undefined;
  }, { successStatus: 204 });

  // ---- Sign-in Methods (Password & Passkeys)
  router.on("get", "/v1/passkeys", () => ({
    max: state.passkeys.max,
    password: state.passkeys.password,
    passkeys: state.passkeys.passkeys.map((pk) => ({ ...pk, transports: [...pk.transports] })),
  }));

  router.on("patch", "/v1/passkeys/{id}", ({ params, body }) => {
    const found = state.passkeys.passkeys.find((pk) => pk.id === params.id);
    if (found) {
      found.label = body.label;
      return { ...found, transports: [...found.transports] };
    }
    return {
      id: params.id,
      label: body.label,
      provider: "iCloud Keychain",
      credential_id: "cHJldmlldy1jcmVk",
      cred_hash: "aa".repeat(32),
      backup_eligible: true,
      backup_state: true,
      prf: "yes",
      created_ms: Date.now() - 86_400_000,
      created_by: state.devices[0]?.id ?? null,
      last_used_ms: Date.now() - 3_600_000,
      transports: ["internal", "hybrid"],
      unlock: "on",
    };
  });

  router.on("delete", "/v1/passkeys/{id}", ({ params }) => {
    state.passkeys.passkeys = state.passkeys.passkeys.filter((pk) => pk.id !== params.id);
    return { id: params.id, removed: true };
  });

  router.on("put", "/v1/password", ({ body, request }) => {
    const had = state.passkeys.password;
    state.passkeys.password = true;
    state.password = body.password;
    joinCodes.voidAll();
    signOutWaiting();
    tellSignInChange({
      id: nextChangeId++,
      at_ms: Date.now(),
      kind: had ? "password_changed" : "password_set",
      label: null,
      device: callerOf(request),
    });
    return { password: true };
  });

  router.on("delete", "/v1/password", () => {
    state.passkeys.password = false;
    state.password = null;
    joinCodes.voidAll();
    signOutWaiting();
    return { password: false };
  });

  // ---- Device Chain, Keyring, Mailbox
  router.on("get", "/v1/chain", ({ query }) => {
    const from = Number.parseInt(query.from ?? "0", 10);
    const start = Number.isFinite(from) && from > 0 ? from : 0;
    return {
      entries: state.chain.slice(start),
      seq: state.chain.length > 0 ? state.chain.length - 1 : null,
    };
  });

  router.on("post", "/v1/chain", ({ body }) => {
    for (const entry of body.entries) {
      state.chain.push(entry);
      const { action } = decodeEntry(fromHex(entry)).draft;
      if (action.type !== "addDevice" && action.type !== "addDevice3") continue;
      const added = state.devices.find((d) => d.id === action.device.id);
      if (added) added.in_chain = true;
    }
    return { seq: state.chain.length - 1 };
  });

  router.on("get", "/v1/keys", () => ({
    keys: [...state.keys.values()].map((k) => ({ ...k })),
  }));

  router.on("put", "/v1/keys/{name}", ({ params, body, request }) => {
    const name = params.name;
    const existing = state.keys.has(name);
    if (!existing) {
      state.keys.set(name, {
        name,
        blob: body.blob,
        updated_ms: Date.now(),
        writer: callerOf(request),
      });
    }
    return { name, stored: !existing };
  });

  router.on("get", "/v1/mailbox", ({ query, request }) => {
    const after = Number.parseInt(query.after ?? "0", 10);
    const floor = Number.isFinite(after) ? after : 0;
    const reader = callerOf(request);
    return {
      mail: state.mailbox.filter((m) => m.id > floor && (mailFor.get(m.id) ?? reader) === reader).map((m) => ({ ...m })),
    };
  });

  router.on("post", "/v1/mailbox", ({ body }) => {
    const id = nextMailId++;
    mailFor.set(id, body.recipient);
    state.mailbox.push({
      id,
      epoch: body.epoch,
      purpose: body.purpose,
      sealed: body.sealed,
      sender: body.sender,
    });
    return { id };
  });

  router.on("delete", "/v1/mailbox/{id}", ({ params }) => {
    const id = Number(params.id);
    state.mailbox = state.mailbox.filter((m) => m.id !== id);
    return undefined;
  }, { successStatus: 204 });

  // ---- Pairings
  router.on("post", "/v1/pairings", ({ body, request }) => {
    const id = `p-preview-${nextPairingSeq++}`;
    state.pairings.set(id, {
      id,
      device: body.device ?? callerOf(request),
      created_ms: Date.now(),
      messages: [],
    });
    return { id };
  });

  router.on("get", "/v1/pairings", () => ({
    pairings: [...state.pairings.values()].map((p) => ({
      id: p.id,
      device: p.device,
      created_ms: p.created_ms,
    })),
  }));

  router.on("get", "/v1/pairings/{id}/messages", ({ params, query }) => {
    const pairing = state.pairings.get(params.id);
    const after = Number.parseInt(query.after ?? "0", 10);
    const floor = Number.isFinite(after) ? after : 0;
    return {
      messages: pairing ? pairing.messages.filter((m) => m.n > floor).map((m) => ({ ...m })) : [],
    };
  });

  router.on("post", "/v1/pairings/{id}/messages", ({ params, body }) => {
    const pairing = state.pairings.get(params.id);
    const n = (pairing?.messages.length ?? 0) + 1;
    if (pairing) {
      pairing.messages.push({ n, from: body.from, body: body.body });
    }
    return { n };
  });

  router.on("delete", "/v1/pairings/{id}", ({ params }) => {
    state.pairings.delete(params.id);
    return undefined;
  }, { successStatus: 204 });

  // ---- Relays, Main Device, Rotations, Enrollments
  router.on("get", "/v1/relays", () => ({
    account_set: state.relays.account_set.map((entry) => ({ ...entry })),
    agents: state.relays.agents,
    emergency: [...state.relays.emergency],
    limit: state.relays.limit,
    relays: [...state.relays.relays],
    throttled: state.relays.throttled,
  }));

  router.on("patch", "/v1/relays/prefs", ({ body }) => {
    const standby = body.standby ?? state.relayPrefs.standby;
    state.relayPrefs = { standby };
    return { standby };
  });

  router.on("post", "/v1/relays/tickets", ({ body }) => ({
    errors: [],
    tickets: body.relays.map((relay) => ({
      relay,
      origin: `wss://${relay}.relay.example.test`,
      ticket: `preview-ticket-${relay}`,
      expires_ms: Date.now() + 900_000,
    })),
  }));

  router.on("get", "/v1/main-device", () => ({ ...state.mainDevice }));

  router.on("put", "/v1/main-device", ({ body }) => {
    if (!body.if_unset || !state.mainDevice.machine) {
      state.mainDevice = { machine: body.machine, set_ms: Date.now() };
    }
    return { ...state.mainDevice };
  });

  router.on("get", "/v1/rotations", () => ({
    ...state.rotations,
    now_ms: Date.now(),
    hosts: state.rotations.hosts.map((h) => ({ ...h })),
    disputes: [...state.rotations.disputes],
  }));

  router.on("put", "/v1/rotations/{host}", () => ({}));
  router.on("delete", "/v1/rotations/{host}", () => ({}));

  router.on("post", "/v1/enrollments", () => ({ expires_ms: Date.now() + 600_000 }));
  router.on("get", "/v1/enrollments/{token}", () => ({
    state: "waiting",
    expires_ms: Date.now() + 600_000,
  }));

  const fetchImpl = async (input: string, init?: RequestInit): Promise<Response> => {
    const url = new URL(input, PREVIEW_HUB_HTTP_ORIGIN);
    const method = (init?.method ?? "GET").toUpperCase();

    if (!state.hubOnline) {
      throw new TypeError("Failed to fetch: preview hub is offline");
    }

    // What the hub says of itself (not one of its API's own routes).
    if (url.pathname === "/.well-known/droppen-hub" && method === "GET") {
      return new Response(JSON.stringify({ origin: PREVIEW_HUB_ORIGIN, app: null, site: null, ...(state.emailSignIn ? { email_sign_in: true } : {}) }), { status: 200, headers: { "content-type": "application/json" } });
    }

    if (url.pathname === "/v1/releases/latest" && method === "GET") {
      return syntheticLatestRelease(state.latestVersion);
    }

    // Pairing failure simulation attached to the exact real hub routes that trigger each error:
    // - `POST /v1/pairings`: `tooMany`, `windowClosed`, `rate`, `unavailable`, `offline`
    // - `GET /v1/pairings/{id}/messages`: `expired` (404), `rate`, `unavailable`, `offline`
    // - `POST /v1/pairings/{id}/messages`: `expired` (404), `full` (429), `rate`, `unavailable`, `offline`
    if (url.pathname === "/v1/pairings" && method === "POST") {
      if (state.pairingError === "offline") {
        throw new TypeError("Failed to fetch: preview hub is offline");
      }
      const errRes = pairingCreateErrorResponse(state.pairingError);
      if (errRes) return errRes;
    }
    const msgMatch =
      method === "GET" || method === "POST"
        ? /^\/v1\/pairings\/([^/]+)\/messages$/.exec(url.pathname)
        : null;
    if (msgMatch) {
      if (state.pairingError === "offline") {
        throw new TypeError("Failed to fetch: preview hub is offline");
      }
      const errRes = pairingMessageErrorResponse(state.pairingError, method as "GET" | "POST");
      if (errRes) return errRes;
      const pairingId = decodeURIComponent(msgMatch[1]!);
      const pairing = state.pairings.get(pairingId);
      if (!pairing) {
        return hubErrorResponse(404, {
          error: "not_found",
          message: "no such pairing (or it expired)",
        });
      }
      if (method === "POST" && pairing.messages.length >= 8) {
        return hubErrorResponse(429, {
          error: "pairing_full",
          message: "pairing reached its message limit",
        });
      }
    }

    // Encode multi-segment `/v1/keys/<name>` (e.g. `mk/m-1/0/0`) so TypedRouter matches `{name}`.
    let dispatchUrl = url.toString();
    if (url.pathname.startsWith("/v1/keys/")) {
      const rawName = url.pathname.slice("/v1/keys/".length);
      if (rawName.includes("/")) {
        const rewritten = new URL(url.toString());
        rewritten.pathname = `/v1/keys/${encodeURIComponent(rawName)}`;
        dispatchUrl = rewritten.toString();
      }
    }

    const req = new Request(dispatchUrl, init);
    const bearer = req.headers.get("authorization")?.replace(/^Bearer /i, "");
    if (bearer !== undefined && (endedLogins.has(bearer) || signedOut(callerOf(req)))) return hubErrorResponse(401, { error: "unauthorized", message: "sign in first" });
    return joinCodes.around(req, callerOf(req), () => router.handle(req));
  };

  const makeSocket = (_url: string): SocketLike => {
    const sock = new MockHubLinkSocket(
      state,
      (closed) => sockets.delete(closed),
      (device) => (handle.onClientSignIn ?? handle.clientSignedIn)(device),
    );
    sockets.add(sock);
    return sock;
  };

  const broadcastText = (text: string) => {
    for (const sock of [...sockets]) sock.deliverText(text);
  };

  const handle: MockHubHandle = {
    state,
    router,
    joinCodes,
    origin: PREVIEW_HUB_ORIGIN,
    httpOrigin: PREVIEW_HUB_HTTP_ORIGIN,
    fetch: fetchImpl,
    makeSocket,
    onClientSignIn: null,
    clientSignedIn(device) {
      const row = state.devices.find((d) => d.id === device);
      if (row) Object.assign(row, { online: true, last_seen_ms: Date.now() });
    },
    setHubOnline(online) {
      if (state.hubOnline === online) return;
      state.hubOnline = online;
      if (!online) {
        for (const sock of [...sockets]) sock.close(1006, "hub offline");
      }
    },
    isHubOnline: () => state.hubOnline,
    setPairingError(preset) {
      state.pairingError = preset;
    },
    getPairingError: () => state.pairingError,
    setHostPresence(hostId, next) {
      const found = state.machines.find((m) => m.id === hostId);
      if (!found) return;
      const nextPresence: hubComponents["schemas"]["MachinePresence"] = {
        id: found.presence.id,
        state: next,
        since_ms: Date.now(),
        ...(typeof found.presence.relays === "boolean" ? { relays: found.presence.relays } : {}),
      };
      if (next === "online" && found.presence.relays !== false) {
        nextPresence.via = found.presence.via?.length ? found.presence.via : [{ relay: "nrt-1", rtt_ms: 18 }];
      }
      found.presence = nextPresence;
      if (next === "offline") found.last_seen_ms = Date.now();
      broadcastText(presenceFrameOf(state));
    },
    pushSignInChange(kind, label, device = state.devices[0]?.id ?? null) {
      tellSignInChange({ id: nextChangeId++, at_ms: Date.now(), kind, label, device });
    },
    pushControl(message) {
      broadcastText(JSON.stringify(message));
    },
    diagnostics: diag.list,
    onDiagnostics: diag.subscribe,
    clearDiagnostics: diag.clear,
    dispose() {
      if (disposed) return;
      disposed = true;
      diag.dispose();
      for (const sock of [...sockets]) sock.close(1000, "disposed");
      sockets.clear();
    },
  };
  return handle;
}

export function hexBytes(bytes: Uint8Array): string {
  return hex(bytes);
}
