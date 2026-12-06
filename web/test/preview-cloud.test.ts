import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient } from "@tanstack/react-query";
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
  createCloudSecurityAlertsPreset,
} from "../fixtures/datasets/cloud-rich.js";
import { createMockCloud } from "../fixtures/mock-cloud.js";
import { PREVIEW_HUB_HTTP_ORIGIN } from "../fixtures/mock-hub.js";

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

        // Verify OpenAPI-backed Hub REST routes return valid responses
        const meRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`);
        assert.equal(meRes.status, 200);
        const meJson = (await meRes.json()) as {
          machines: Array<{ id: string; presence: { state: string } }>;
          plan: { id: string };
        };
        assert.equal(meJson.plan.id, "pro");
        assert.equal(meJson.machines.find((m) => m.id === CLOUD_STUDIO_HOST_ID)?.presence.state, "online");
        assert.equal(meJson.machines.find((m) => m.id === CLOUD_MINI_HOST_ID)?.presence.state, "offline");

        const passkeysRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/passkeys`);
        assert.equal(passkeysRes.status, 200);
        const passkeysJson = (await passkeysRes.json()) as { passkeys: unknown[]; password: boolean };
        assert.equal(passkeysJson.password, true);
        assert.equal(passkeysJson.passkeys.length, 2);

        const latestRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/releases/latest`);
        assert.equal(latestRes.status, 200);
      } finally {
        cloud.dispose();
      }
    }

    // 2. Empty devices scenario
    {
      const cloud = await createMockCloud(createCloudEmptyDevicesPreset(), makeClient());
      try {
        assert.equal(cloud.account.standing, "active");
        assert.ok(cloud.shell);
        assert.equal(cloud.shell.machines().get().length, 0);
      } finally {
        cloud.dispose();
      }
    }

    // 3. Outdated agent scenario
    {
      const cloud = await createMockCloud(createCloudOutdatedPreset(), makeClient());
      try {
        assert.ok(cloud.shell);
        const legacy = cloud.shell.machine(CLOUD_LEGACY_HOST_ID);
        assert.ok(legacy);
        assert.equal(legacy.mirror.status?.state?.agentVersion, "0.1.94");
        assert.equal(legacy.mirror.status?.state?.settings?.hostname, "legacy-mini.local");
        const meRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`);
        const meJson = (await meRes.json()) as {
          chain_v3: { waiting: string[]; writable: boolean };
          machines: Array<{ id: string; reads_v3?: boolean; presence: { relays?: boolean | null } }>;
        };
        assert.deepEqual(meJson.chain_v3.waiting, [CLOUD_LEGACY_HOST_ID]);
        assert.equal(meJson.chain_v3.writable, false);
        const legacyMe = meJson.machines.find((m) => m.id === CLOUD_LEGACY_HOST_ID);
        assert.equal(legacyMe?.reads_v3, false);
        assert.equal(legacyMe?.presence.relays, false);
      } finally {
        cloud.dispose();
      }
    }

    // 4. Security alerts stack scenario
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
          plan: { status: string; grace_plan?: string | null };
          sign_in_changes: unknown[];
          devices: Array<{ id: string; in_chain: boolean }>;
        };
        assert.equal(meJson.email.verified, false);
        assert.equal(meJson.plan.status, "grace");
        assert.equal(meJson.plan.grace_plan, "pro");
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

        // Switching pairing error dynamically works
        cloud.setPairingError("windowClosed");
        const closedRes = await cloud.hub.fetch(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/pairings`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({}),
        });
        assert.equal(closedRes.status, 403);
      } finally {
        cloud.dispose();
      }
    }

    // 8. Hub offline scenario (cached copies survive while hub fetch fails)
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
