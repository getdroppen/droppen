import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient } from "@tanstack/react-query";
import { decodeFrame, encodeFrame, generateDeviceKeys } from "../src/lib/e2e/index.js";
import { HubLink } from "../src/lib/hub/link.js";
import { PLAN_TABLE } from "../src/lib/hub/plan.js";
import {
  CLOUD_LEGACY_HOST_ID,
  CLOUD_LINUX_HOST_ID,
  CLOUD_MINI_HOST_ID,
  CLOUD_STUDIO_HOST_ID,
  createCloudAccountPreset,
  createCloudDevicesPreset,
  createCloudEmptyDevicesPreset,
  createCloudHubOfflinePreset,
  createCloudOutdatedPreset,
  createCloudPairingFailedPreset,
  createCloudPairingPreset,
  createCloudSecondComputerOfflinePreset,
  createCloudSecondComputerPreset,
  createCloudSecurityAlertsPreset,
} from "../fixtures/datasets/cloud-rich.js";
import { createMockCloud } from "../fixtures/mock-cloud.js";
import { createMockHub, PREVIEW_HUB_HTTP_ORIGIN, PREVIEW_HUB_ORIGIN } from "../fixtures/mock-hub.js";

function makeClient() {
  return new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
}

test("MockCloud builds all 8 cloud scenarios with real CloudAccount, HubShell, pre-seeded mirrors, and zero external network calls", async () => {
  const originalFetch = globalThis.fetch;
  const unexpectedNetworkCalls: string[] = [];
  globalThis.fetch = ((input: RequestInfo | URL) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    unexpectedNetworkCalls.push(url);
    return Promise.reject(new Error(`Unexpected external fetch in cloud preview test: ${url}`));
  }) as typeof fetch;

  try {
    // 1. Multi-device scenario: hostname, os, agentVersion, online/offline presence, and cached sessions
    {
      const cloud = await createMockCloud(createCloudDevicesPreset(), makeClient());
      try {
        assert.equal(cloud.view, "shell");
        assert.equal(cloud.account.standing, "active");
        assert.ok(cloud.shell);
        assert.equal(cloud.shell.focus.get(), null);

        const studio = cloud.shell.machine(CLOUD_STUDIO_HOST_ID);
        const linux = cloud.shell.machine(CLOUD_LINUX_HOST_ID);
        const mini = cloud.shell.machine(CLOUD_MINI_HOST_ID);
        assert.ok(studio && linux && mini, "all 3 hosts should be mounted in HubShell");

        const studioStatus = studio.mirror.status?.state;
        assert.equal(studioStatus?.displayName, "Studio Mac");
        assert.equal(studioStatus?.agentVersion, "0.2.153");
        assert.equal(studioStatus?.os?.name, "macos");
        assert.equal(studioStatus?.settings?.hostname, "studio-mac.local");
        assert.equal(studio.mirror.rows()?.length, 3);

        const linuxStatus = linux.mirror.status?.state;
        assert.equal(linuxStatus?.displayName, "Linux Workstation");
        assert.equal(linuxStatus?.os?.name, "linux");
        assert.equal(linuxStatus?.os?.distro, "Ubuntu");
        assert.equal(linuxStatus?.settings?.hostname, "workstation-linux.local");

        const miniStatus = mini.mirror.status?.state;
        assert.equal(miniStatus?.displayName, "Office Mini");
        assert.equal(miniStatus?.settings?.hostname, "mini-office.local");

        // Verify OpenAPI-backed Hub REST routes return valid responses & exact PLAN_TABLE values (M1)
        const meRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`);
        assert.equal(meRes.status, 200);
        const meJson = (await meRes.json()) as {
          chain_v3: { mode: string; in_use: boolean; waiting: string[]; writable: boolean };
          machines: Array<{ id: string; presence: { state: string; via?: unknown[] } }>;
          plan: {
            id: string;
            source: string;
            status: string;
            grace_plan: string | null;
            entitlements: Record<string, number | null>;
            usage: { devices: number; hosts: number; machines: number; transfer: { included: number | null } };
          };
        };
        assert.equal(meJson.plan.id, "pro");
        assert.equal(meJson.plan.source, "admin", "hub never writes source='stripe'; pro uses 'admin'");
        assert.notEqual(meJson.plan.source, "stripe");
        assert.equal(meJson.plan.status, "active");
        assert.equal(meJson.plan.grace_plan, null);
        assert.equal(meJson.plan.entitlements["storage.retention_days"], PLAN_TABLE.pro.retentionDays);
        assert.equal(meJson.plan.entitlements["storage.bytes"], PLAN_TABLE.pro.storageBytes);
        assert.equal(meJson.plan.entitlements["devices.max"], PLAN_TABLE.pro.devices);
        assert.equal(meJson.plan.entitlements["hosts.max"], PLAN_TABLE.pro.hosts);
        assert.equal(meJson.plan.entitlements["machines.max"], PLAN_TABLE.pro.machines);
        assert.equal(meJson.plan.entitlements["transfer.included_bytes"], PLAN_TABLE.pro.transferBytes);
        assert.equal(meJson.plan.usage.transfer.included, PLAN_TABLE.pro.transferBytes);
        assert.equal("copy.storage.bytes" in meJson.plan.entitlements, false);
        assert.equal("copy.window.days" in meJson.plan.entitlements, false);
        // Active devices in chain includes hosts (`usage.rs:chain_counts`): 2 browsers + 3 hosts = 5
        assert.equal(meJson.plan.usage.hosts, 3);
        assert.equal(meJson.plan.usage.devices, 5);
        assert.equal(
          meJson.chain_v3.writable,
          meJson.chain_v3.mode === "write" && (meJson.chain_v3.in_use || meJson.chain_v3.waiting.length === 0),
        );
        const studioMe = meJson.machines.find((m) => m.id === CLOUD_STUDIO_HOST_ID);
        const miniMe = meJson.machines.find((m) => m.id === CLOUD_MINI_HOST_ID);
        assert.equal(studioMe?.presence.state, "online");
        assert.ok(Array.isArray(studioMe?.presence.via) && studioMe.presence.via.length > 0);
        assert.equal(miniMe?.presence.state, "offline");
        assert.equal("via" in (miniMe?.presence ?? {}), false, "offline presence must omit empty via");

        const passkeysRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/passkeys`);
        assert.equal(passkeysRes.status, 200);
        const passkeysJson = (await passkeysRes.json()) as { passkeys: unknown[]; password: boolean };
        assert.equal(passkeysJson.password, true);
        assert.equal(passkeysJson.passkeys.length, 2);

        const latestRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/releases/latest`);
        assert.equal(latestRes.status, 200);
        const latestJson = (await latestRes.json()) as { releases_page: string; fetched_ms: number };
        assert.ok(latestJson.releases_page.startsWith("https://github.com/getdroppen/droppen/releases/tag/v"));
        assert.ok(latestJson.fetched_ms > 0);

        // Hub has no `/v1/ping` route (L6: `/v1/ping` exists only on relays);
        // L-r3-1: unregistered hub routes record `unhandled-route` diagnostic & emit console.error,
        // while intentional 404s (e.g. missing pairing) record 0 diagnostics.
        const hubDiagLogs: string[] = [];
        const origConsoleError = console.error;
        console.error = (...args: unknown[]) => {
          hubDiagLogs.push(args.map(String).join(" "));
        };
        try {
          const missingPairingRes = await cloud.hub.fetch(
            `${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings/no-such-pairing/messages?after=0`,
          );
          assert.equal(missingPairingRes.status, 404);
          assert.equal(cloud.diagnostics().length, 0, "intentional pairing 404 must not record a diagnostic");
          assert.equal(hubDiagLogs.length, 0);

          const hubPingRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/ping`);
          assert.equal(hubPingRes.status, 404);
          assert.equal(cloud.diagnostics().length, 1, "unregistered hub route must record 1 diagnostic");
          assert.equal(cloud.diagnostics()[0]?.kind, "unhandled-route");
          assert.equal(cloud.diagnostics()[0]?.detail, "GET /v1/ping");
          assert.equal(hubDiagLogs.length, 1);
          assert.ok(hubDiagLogs[0]?.includes("GET /v1/ping"));
          cloud.clearDiagnostics();
          assert.equal(cloud.diagnostics().length, 0);
        } finally {
          console.error = origConsoleError;
        }
      } finally {
        cloud.dispose();
      }
    }

    // 2. Empty devices scenario (free plan matches PLAN_TABLE.free)
    {
      const cloud = await createMockCloud(createCloudEmptyDevicesPreset(), makeClient());
      try {
        assert.equal(cloud.account.standing, "active");
        assert.ok(cloud.shell);
        assert.equal(cloud.shell.machines().get().length, 0);
        const meRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`);
        const meJson = (await meRes.json()) as {
          plan: {
            id: string;
            source: string;
            status: string;
            entitlements: Record<string, number | null>;
            usage: { devices: number; hosts: number };
          };
        };
        assert.equal(meJson.plan.id, "free");
        assert.equal(meJson.plan.source, "default");
        assert.equal(meJson.plan.status, "active");
        assert.equal(meJson.plan.entitlements["storage.retention_days"], PLAN_TABLE.free.retentionDays);
        assert.equal(meJson.plan.entitlements["storage.bytes"], PLAN_TABLE.free.storageBytes);
        assert.equal(meJson.plan.entitlements["devices.max"], PLAN_TABLE.free.devices);
        assert.equal(meJson.plan.entitlements["hosts.max"], PLAN_TABLE.free.hosts);
        assert.equal(meJson.plan.entitlements["transfer.included_bytes"], PLAN_TABLE.free.transferBytes);
        assert.equal(meJson.plan.usage.devices, 1);
        assert.equal(meJson.plan.usage.hosts, 0);
      } finally {
        cloud.dispose();
      }
    }

    // 3. Outdated agent scenario (M2: genuine chain v2 so in_use=false, mode="write", writable=false)
    {
      const cloud = await createMockCloud(createCloudOutdatedPreset(), makeClient());
      try {
        assert.ok(cloud.shell);
        assert.equal(cloud.account.chain?.isV3, false, "cloud-outdated must use a genuine chain v2");
        const legacy = cloud.shell.machine(CLOUD_LEGACY_HOST_ID);
        assert.ok(legacy);
        assert.equal(legacy.mirror.status?.state?.agentVersion, "0.1.94");
        assert.equal(legacy.mirror.status?.state?.settings?.hostname, "legacy-mini.local");
        const meRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`);
        const meJson = (await meRes.json()) as {
          chain_v3: { mode: string; in_use: boolean; waiting: string[]; writable: boolean };
          machines: Array<{ id: string; reads_v3?: boolean; presence: { relays?: boolean | null } }>;
        };
        assert.equal(meJson.chain_v3.mode, "write");
        assert.equal(meJson.chain_v3.in_use, false);
        assert.deepEqual(meJson.chain_v3.waiting, [CLOUD_LEGACY_HOST_ID]);
        assert.equal(meJson.chain_v3.writable, false);
        assert.equal(
          meJson.chain_v3.writable,
          meJson.chain_v3.mode === "write" && (meJson.chain_v3.in_use || meJson.chain_v3.waiting.length === 0),
        );
        const legacyMe = meJson.machines.find((m) => m.id === CLOUD_LEGACY_HOST_ID);
        assert.equal(legacyMe?.reads_v3, false);
        assert.equal(legacyMe?.presence.relays, false);
      } finally {
        cloud.dispose();
      }
    }

    // 4. Security alerts stack scenario (downgrade grace keeps status="active" and max(free, pro) entitlements)
    {
      const cloud = await createMockCloud(createCloudSecurityAlertsPreset(), makeClient());
      try {
        assert.equal(cloud.account.standing, "active");
        assert.ok(cloud.account.alerts().length >= 2, "expected unacknowledged peer device alerts");
        assert.equal(cloud.account.missingUserKey, 1, "expected missing UK epoch 1 alert");
        assert.equal(
          cloud.account.chain?.deviceRecord("d-recovery-pending")?.status.type,
          "pending",
          "expected pending recovery join device",
        );
        const meRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`);
        const meJson = (await meRes.json()) as {
          email: { verified: boolean };
          plan: {
            id: string;
            source: string;
            status: string;
            grace_plan?: string | null;
            grace_until_ms?: number | null;
            entitlements: Record<string, number | null>;
            usage: { devices: number; hosts: number; machines: number };
          };
          sign_in_changes: unknown[];
          devices: Array<{ id: string; in_chain: boolean }>;
        };
        assert.equal(meJson.email.verified, false);
        assert.equal(meJson.plan.id, "free");
        assert.equal(meJson.plan.source, "default");
        assert.equal(meJson.plan.status, "active");
        assert.equal(meJson.plan.grace_plan, "pro");
        assert.ok((meJson.plan.grace_until_ms ?? 0) > Date.now());
        assert.equal(meJson.plan.entitlements["storage.retention_days"], PLAN_TABLE.pro.retentionDays);
        assert.equal(meJson.plan.entitlements["storage.bytes"], PLAN_TABLE.pro.storageBytes);
        // L-r2-1: hub counts only Active chain members (3 active browsers + 2 active hosts = 5; pending recovery excluded).
        assert.equal(meJson.plan.usage.devices, 5, "pending recovery device must not count toward usage.devices");
        assert.equal(meJson.plan.usage.hosts, 2);
        assert.equal(meJson.plan.usage.machines, 2);
        assert.equal(meJson.sign_in_changes.length, 2);
        assert.equal(meJson.devices.find((d) => d.id === "d-unjoined-edge")?.in_chain, false);
      } finally {
        cloud.dispose();
      }
    }

    // 5. Account settings scenario
    {
      const cloud = await createMockCloud(createCloudAccountPreset(), makeClient());
      try {
        assert.equal(cloud.account.standing, "active");
        assert.ok(cloud.shell);
      } finally {
        cloud.dispose();
      }
    }

    // 6. Pairing in progress scenario
    {
      const cloud = await createMockCloud(createCloudPairingPreset(), makeClient());
      try {
        assert.equal(cloud.view, "pairing");
        assert.equal(cloud.shell, null);
        assert.equal(cloud.account.standing, "absent");
        const createRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({}),
        });
        assert.equal(createRes.status, 200);
        const created = (await createRes.json()) as { id: string };
        assert.ok(created.id.length > 0);
      } finally {
        cloud.dispose();
      }
    }

    // 7. Pairing failed (429 too_many_pairings) scenario
    {
      const cloud = await createMockCloud(createCloudPairingFailedPreset(), makeClient());
      try {
        assert.equal(cloud.view, "pairing");
        assert.equal(cloud.getPairingError(), "tooMany");
        const failedRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({}),
        });
        assert.equal(failedRes.status, 429);
        const failedBody = (await failedRes.json()) as { error: string };
        assert.equal(failedBody.error, "too_many_pairings");

        // Switching pairing error dynamically works, and L2 attaches `expired` & `full` to real message routes
        cloud.setPairingError("windowClosed");
        const closedRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({}),
        });
        assert.equal(closedRes.status, 403);

        cloud.setPairingError("expired");
        const expCreate = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({}),
        });
        assert.equal(expCreate.status, 200, "expired must not block POST /v1/pairings");
        const expId = ((await expCreate.json()) as { id: string }).id;
        const expGet = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings/${expId}/messages?after=0`);
        assert.equal(expGet.status, 404);
        const expPost = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings/${expId}/messages`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ from: "initiator", body: "aa" }),
        });
        assert.equal(expPost.status, 404);
        assert.equal(cloud.diagnostics().length, 0, "simulated expired pairing 404 must not record a diagnostic");

        cloud.setPairingError("full");
        const fullCreate = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({}),
        });
        assert.equal(fullCreate.status, 200, "full must not block POST /v1/pairings");
        const fullId = ((await fullCreate.json()) as { id: string }).id;
        const fullGet = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings/${fullId}/messages?after=0`);
        assert.equal(fullGet.status, 200);
        const fullPost = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings/${fullId}/messages`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ from: "initiator", body: "aa" }),
        });
        assert.equal(fullPost.status, 429);
        assert.equal(((await fullPost.json()) as { error: string }).error, "pairing_full");
      } finally {
        cloud.dispose();
      }
    }

    // 8. Hub offline scenario (cached copies survive while hub fetch fails with network error, incl. releases)
    {
      const cloud = await createMockCloud(createCloudHubOfflinePreset(), makeClient());
      try {
        assert.equal(cloud.isHubOnline(), false);
        assert.ok(cloud.shell);
        assert.equal(cloud.shell.focus.get(), CLOUD_STUDIO_HOST_ID);
        assert.equal(cloud.shell.machine(CLOUD_STUDIO_HOST_ID)?.mirror.rows()?.length, 3);
        await assert.rejects(
          () => cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`),
          /hub is offline/i,
        );
        // L6: offline hub rejects `/v1/releases/latest` with network error, not bogus 503
        await assert.rejects(
          () => cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/releases/latest`),
          /hub is offline/i,
        );

        cloud.setHubOnline(true);
        assert.equal(cloud.isHubOnline(), true);
        const recoveredRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`);
        assert.equal(recoveredRes.status, 200);
      } finally {
        cloud.dispose();
      }
    }

    assert.deepEqual(unexpectedNetworkCalls, [], "cloud preview must make zero external network requests");
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("contract (M3 + L3): real HubLink stays open >=90s via binary PING/PONG under fake timers and receives complete WS frames", async (t) => {
  // Build real preset states (online/offline hosts for `via` omission + empty devices for `main_device: null`)
  // then dispose their HubShells before enabling fake timers so no real timers leak.
  const seedCloud = await createMockCloud(createCloudDevicesPreset(), makeClient());
  const hubState = seedCloud.hub.state;
  const accountId = seedCloud.account.account;
  const deviceId = seedCloud.account.deviceId;
  seedCloud.dispose();

  const emptySeed = await createMockCloud(createCloudEmptyDevicesPreset(), makeClient());
  const emptyHubState = emptySeed.hub.state;
  emptySeed.dispose();

  const hub = createMockHub(hubState);
  const keys = await generateDeviceKeys();
  const states: string[] = [];
  const receivedText: Array<Record<string, unknown>> = [];
  const receivedPongs: number[] = [];
  const sentPings: number[] = [];
  let socketCreateCount = 0;
  let lastSocket: ReturnType<typeof hub.makeSocket> | null = null;

  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: Date.UTC(2026, 9, 15, 14, 30, 0) });

  const link = new HubLink({
    url: `${PREVIEW_HUB_ORIGIN}/v1/client`,
    origin: PREVIEW_HUB_ORIGIN,
    account: accountId,
    deviceId,
    token: "preview-token",
    signKey: keys.sign.privateKey,
    now: () => Date.now(),
    makeSocket: (url) => {
      socketCreateCount += 1;
      const sock = hub.makeSocket(url);
      lastSocket = sock;
      const origSend = sock.send.bind(sock);
      sock.send = (data) => {
        if (typeof data !== "string") {
          const bytes =
            data instanceof ArrayBuffer
              ? new Uint8Array(data)
              : ArrayBuffer.isView(data)
                ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
                : null;
          if (bytes) {
            const frame = decodeFrame(bytes);
            if (frame.type === "ping") sentPings.push(frame.nonce);
          }
        }
        origSend(data);
      };
      let userOnMessage: ((ev: { data: unknown }) => void) | null = null;
      Object.defineProperty(sock, "onmessage", {
        configurable: true,
        get: () => userOnMessage,
        set: (fn: ((ev: { data: unknown }) => void) | null) => {
          userOnMessage = fn
            ? (ev) => {
                if (typeof ev.data === "string") {
                  receivedText.push(JSON.parse(ev.data) as Record<string, unknown>);
                } else if (ev.data instanceof ArrayBuffer) {
                  const frame = decodeFrame(new Uint8Array(ev.data));
                  if (frame.type === "pong") receivedPongs.push(frame.nonce);
                }
                fn(ev);
              }
            : null;
        },
      });
      return sock;
    },
  });

  t.after(() => {
    link.stop();
    hub.dispose();
    t.mock.timers.reset();
  });

  const opened = new Promise<void>((resolve) => {
    link.onState((s) => {
      states.push(s);
      if (s === "open") resolve();
    });
  });
  link.start();
  await opened;
  // Let post-welcome frames (presence, plan, main_device) flush in microtasks
  await new Promise((r) => queueMicrotask(() => r(undefined)));
  assert.equal(link.state, "open", "HubLink must sign in cleanly against MockHub");

  // L3: verify full fields on challenge, welcome, plan, and main_device frames
  const challenge = receivedText.find((m) => m.t === "challenge");
  assert.equal(challenge?.hub, PREVIEW_HUB_ORIGIN);
  assert.equal(challenge?.version, 1);
  assert.equal(typeof challenge?.nonce, "string");

  const welcome = receivedText.find((m) => m.t === "welcome");
  assert.equal(welcome?.account, "a-preview");
  assert.equal(welcome?.id, "d-browser-mac");
  assert.equal(typeof welcome?.chain_seq, "number");
  assert.deepEqual(welcome?.features, ["rotate/1"]);

  const planMsg = receivedText.find((m) => m.t === "plan");
  assert.equal(planMsg?.plan, "pro");
  assert.equal(planMsg?.retention_days, PLAN_TABLE.pro.retentionDays);
  assert.equal(planMsg?.storage_bytes, PLAN_TABLE.pro.storageBytes);
  assert.ok(planMsg?.detail && typeof planMsg.detail === "object");

  const presenceMsg = receivedText.find((m) => m.t === "presence") as
    | { machines?: Array<{ id: string; state: string; via?: unknown[] }> }
    | undefined;
  assert.ok(presenceMsg?.machines && presenceMsg.machines.length === 3);
  const onlinePresence = presenceMsg.machines.find((m) => m.id === CLOUD_STUDIO_HOST_ID);
  const offlinePresence = presenceMsg.machines.find((m) => m.id === CLOUD_MINI_HOST_ID);
  assert.equal(onlinePresence?.state, "online");
  assert.ok(Array.isArray(onlinePresence?.via) && onlinePresence.via.length > 0);
  assert.equal(offlinePresence?.state, "offline");
  assert.equal("via" in (offlinePresence ?? {}), false, "WS presence frame must omit empty via (control.rs skip_serializing_if)");

  const mainDev = receivedText.find((m) => m.t === "main_device");
  assert.ok(mainDev, "main_device must always be sent");
  assert.equal(mainDev.machine, CLOUD_STUDIO_HOST_ID);
  assert.equal(typeof mainDev.set_ms, "number");

  // Also confirm main_device is still emitted with explicit null when no main host exists
  const emptyHub = createMockHub(emptyHubState);
  const emptyText: Array<Record<string, unknown>> = [];
  const emptySock = emptyHub.makeSocket(`${PREVIEW_HUB_ORIGIN}/v1/client`);
  emptySock.onmessage = (ev) => {
    if (typeof ev.data === "string") emptyText.push(JSON.parse(ev.data) as Record<string, unknown>);
  };
  await new Promise((r) => queueMicrotask(() => r(undefined)));
  emptySock.send(JSON.stringify({ t: "login", id: "d-browser-mac" }));
  await new Promise((r) => queueMicrotask(() => r(undefined)));
  const emptyMainDev = emptyText.find((m) => m.t === "main_device");
  assert.ok(emptyMainDev, "main_device must be sent even when machine is null");
  assert.equal(emptyMainDev.machine, null);
  assert.equal(emptyMainDev.set_ms, null);
  emptySock.close();
  emptyHub.dispose();

  // L3: binary `sub` yields `stream_synced` with `stream` and `next_seq`
  const fakeStream = new Uint8Array(32).fill(0xab);
  lastSocket!.send(encodeFrame({ type: "sub", ch: 7, stream: fakeStream, fromSeq: 12 }));
  await new Promise((r) => queueMicrotask(() => r(undefined)));
  const synced = receivedText.find((m) => m.t === "stream_synced" && m.ch === 7);
  assert.equal(synced?.stream, "ab".repeat(32));
  assert.equal(synced?.next_seq, 12);
  assert.equal(synced?.exists, true);

  // M3: nonexistent JSON `ping` must NOT produce any JSON `pong`
  const textCountBeforeJsonPing = receivedText.length;
  lastSocket!.send(JSON.stringify({ t: "ping", n: 99 }));
  await new Promise((r) => queueMicrotask(() => r(undefined)));
  assert.equal(receivedText.length, textCountBeforeJsonPing, "real hub has no JSON ping/pong");

  // M3: run >= 90s (100s in 5s ticks) under fake timers -> 0 disconnects, 0 reconnects
  for (let step = 0; step < 20; step += 1) {
    t.mock.timers.tick(5_000);
    await new Promise((r) => queueMicrotask(() => r(undefined)));
    assert.equal(link.state, "open", `HubLink dropped at ${(step + 1) * 5}s`);
  }

  assert.equal(socketCreateCount, 1, "HubLink must never reconnect over 100s of heartbeat traffic");
  assert.deepEqual(states, ["connecting", "open"]);
  assert.ok(sentPings.length >= 9, `expected >= 9 binary PING frames over 100s, got ${sentPings.length}`);
  assert.deepEqual(receivedPongs, sentPings, "every binary PING must receive a matching binary PONG");
});

test("cloud-second-computer presets model viewing a second computer with main disconnected or offline", async () => {
  // Main online & disconnected -> holding brings it live so screen writes succeed.
  {
    const cloud = await createMockCloud(createCloudSecondComputerPreset(), makeClient());
    try {
      assert.ok(cloud.shell);
      assert.equal(cloud.shell.focus.get(), CLOUD_LINUX_HOST_ID);
      const mainRuntime = cloud.shell.runtime(CLOUD_STUDIO_HOST_ID);
      assert.equal(mainRuntime.info().get().state, "online");
      assert.equal(mainRuntime.info().get().live, "copy");

      const offlinePost = await mainRuntime.transport.fetch(
        new Request("http://preview.invalid/api/screens", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: "{}",
        }),
      );
      assert.equal(offlinePost.status, 503, "before holding, main device rejects writes with 503");

      const release = mainRuntime.hold();
      assert.equal(mainRuntime.info().get().live, "connecting");
      await new Promise((resolve) => setTimeout(resolve, 350));
      assert.equal(mainRuntime.info().get().live, "live");

      const livePost = await mainRuntime.transport.fetch(
        new Request("http://preview.invalid/api/screens", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: "{}",
        }),
      );
      assert.equal(livePost.status, 200);
      const made = (await livePost.json()) as { id?: string };
      assert.ok(made.id);
      release();
    } finally {
      cloud.dispose();
    }
  }

  // Main offline -> stays offline even when held.
  {
    const cloud = await createMockCloud(createCloudSecondComputerOfflinePreset(), makeClient());
    try {
      assert.ok(cloud.shell);
      assert.equal(cloud.shell.focus.get(), CLOUD_LINUX_HOST_ID);
      const mainRuntime = cloud.shell.runtime(CLOUD_STUDIO_HOST_ID);
      assert.equal(mainRuntime.info().get().state, "offline");
      assert.equal(mainRuntime.info().get().live, "copy");
    } finally {
      cloud.dispose();
    }
  }
});

test("the preview's hub answers join codes as the real one: only a device that manages the account makes them, a sign-in ends with its code, and one that ran out can still be turned down", async () => {
  const cloud = await createMockCloud(createCloudDevicesPreset(), makeClient());
  try {
    const { hub } = cloud;
    const call = async (method: string, path: string, token: string, body?: object) => {
      const res = await hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}${path}`, { method, headers: { authorization: `Bearer ${token}`, "content-type": "application/json" }, ...(body ? { body: JSON.stringify(body) } : {}) });
      return { status: res.status, body: res.status === 204 ? null : ((await res.json()) as Record<string, unknown>) };
    };
    const device = cloud.account.deviceId;
    const token = (i: number) => String(i).repeat(32);
    const made = await call("POST", "/v1/join-codes", `preview-dev-${device}`, { token: token(1) });
    assert.equal(made.status, 200, JSON.stringify(made.body));
    // One in the chain that does not manage the account.
    await cloud.account.append({ type: "addDevice3", device: { id: "d-limited", ...(await generateDeviceKeys().then((k) => ({ signKey: k.signPublic, dhKey: k.dhPublic }))), flags: { host: false, admin: false } } });
    hub.state.devices.push({ ...hub.state.devices.find((d) => d.id === device)!, id: "d-limited" });
    const limited = await call("POST", "/v1/join-codes", "preview-dev-d-limited", { token: token(2) });
    assert.deepEqual([limited.status, limited.body!.error], [403, "not_a_full_device"]);
    // The sign-in a code gave ends as the code is turned down.
    const login = await call("POST", "/v1/join-codes/redeem", "none", { token: token(1) });
    assert.equal(login.status, 200);
    const session = login.body!.token as string;
    assert.equal((await call("GET", "/v1/me", session)).status, 200);
    const id = made.body!.id as string;
    assert.equal((await call("DELETE", `/v1/join-codes/${id}`, `preview-dev-${device}`)).status, 204);
    assert.equal((await call("GET", "/v1/me", session)).status, 401);
    const second = await call("POST", "/v1/join-codes", `preview-dev-${device}`, { token: token(3) });
    hub.joinCodes.expire();
    const stands = async () => (await call("GET", `/v1/join-codes/${second.body!.id as string}`, `preview-dev-${device}`)).body!.state;
    assert.equal(await stands(), "expired");
    assert.equal((await call("DELETE", `/v1/join-codes/${second.body!.id as string}`, `preview-dev-${device}`)).status, 204);
    assert.equal(await stands(), "rejected");
  } finally {
    cloud.dispose();
  }
});
