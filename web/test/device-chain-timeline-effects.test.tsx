// Mounted DOM effect tests for `KeyStateAndTimeline` & `SecuritySettingsSection`
// (L2, L3, L4): lazy fingerprint loading gated by `<details>` open state,
// single-entry rejection resilience (`Promise.allSettled`), frame-0 account
// switch cache isolation, live `noteAgentKeyState` updates, and unmount cleanup.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, container } = installJsdom();
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { default: i18n } = await import("./i18n-all.js");
const { ASSURANCE_ON_DEVICE, CHAIN_VERSION_3, bytes } = await import("../src/lib/e2e/index.js");
const { noteAgentKeyState } = await import("../src/lib/hub/deliver.js");
const { KeyStateAndTimeline, SecuritySettingsSection } = await import("../src/features/cloud/key-state-timeline.js");
const { MoreSettings } = await import("../src/features/cloud/devices.js");

import type { Entry } from "../src/lib/e2e/index.js";
import type { CloudAccount } from "../src/lib/hub/account.js";
import type { HubLink } from "../src/lib/hub/link.js";

type Root = ReturnType<typeof createRoot>;
let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  await i18n.changeLanguage("en");
});

const dummyLink = new Proxy({ presence: new Map() } as Record<string, unknown>, {
  get: (target, prop) => (prop in target ? target[prop as string] : () => () => undefined),
}) as unknown as HubLink;

function rotateEntry(seq: number, host: string, signFill: number, dhFill: number): Entry {
  return {
    draft: {
      version: CHAIN_VERSION_3,
      account: "a-fx",
      seq,
      prev: bytes(32),
      createdMs: Date.UTC(2026, 10, 1, 12, seq),
      signer: { type: "device", id: "d-admin" },
      action: {
        type: "rotateHostKey",
        rotation: {
          host,
          signKey: new Uint8Array(32).fill(signFill),
          dhKey: new Uint8Array(32).fill(dhFill),
          stagedSeq: Math.max(0, seq - 1),
          stagedHead: bytes(32),
          nonce: new Uint8Array(16).fill(1),
          assurance: ASSURANCE_ON_DEVICE,
          oldSig: bytes(64),
          newSig: bytes(64),
        },
      },
    },
    signature: bytes(64),
  };
}

function makeAccount(accountId: string, entries: Entry[], hosts: { id: string }[] = []): CloudAccount {
  return {
    account: accountId,
    deviceId: "d-admin",
    isAdmin: true,
    chain: {
      isV3: true,
      v3From: 0,
      seq: entries.length - 1,
      head: new Uint8Array(32).fill(0x33),
      currentRecoveryKey: bytes(32),
      allEntries: () => entries,
      latestUserEpoch: () => 0,
      latestMachineEpoch: () => 1,
      hosts: () => hosts.map((h) => ({ info: { id: h.id }, host: true, admin: false, status: { type: "active" } })),
      allSlots: () => [],
      openPauses: () => [],
    },
    missingUserKey: null,
    rotationDue: false,
    userKeyStale: false,
    missingHostKeys: [],
    heldBack: null,
    onChange: () => () => undefined,
  } as unknown as CloudAccount;
}

async function mount(node: React.ReactNode): Promise<void> {
  if (!root) root = createRoot(container);
  await act(async () => root!.render(<I18nextProvider i18n={i18n}>{node}</I18nextProvider>));
}

function setDetailsOpen(details: HTMLDetailsElement, open: boolean): Promise<void> {
  return act(async () => {
    details.open = open;
    details.dispatchEvent(new window.Event("toggle"));
  });
}

test("L2: SecuritySettingsSection skips fingerprint hashing while collapsed, computes on open, and stops when closed", async () => {
  const calls: number[] = [];
  const compute = async (signKey: Uint8Array) => {
    calls.push(signKey[0]!);
    return `FP-${signKey[0]}`;
  };
  const account = makeAccount("a-lazy", [rotateEntry(1, "m-1", 11, 21)]);
  await mount(
    <SecuritySettingsSection
      account={account}
      link={dummyLink}
      names={new Map()}
      computeFingerprint={compute}
      alwaysConfirm={null}
      rotateKeys={null}
    />,
  );
  assert.deepEqual(calls, [], "collapsed <details> MUST NOT compute fingerprints");

  const details = container.querySelector<HTMLDetailsElement>('[data-testid="security-settings"]');
  assert.ok(details);
  await setDetailsOpen(details, true);
  assert.deepEqual(calls, [11], "opening <details> computes visible fingerprint");
  assert.ok(container.textContent?.includes("FP-11"));

  // Close <details> and add another rotateHostKey entry -> MUST NOT compute while closed
  await setDetailsOpen(details, false);
  const updated = makeAccount("a-lazy", [rotateEntry(1, "m-1", 11, 21), rotateEntry(2, "m-1", 12, 22)]);
  await mount(
    <SecuritySettingsSection
      account={updated}
      link={dummyLink}
      names={new Map()}
      computeFingerprint={compute}
      alwaysConfirm={null}
      rotateKeys={null}
    />,
  );
  assert.deepEqual(calls, [11], "closing <details> stops tracking new fingerprints");

  // Re-open -> computes only the newly visible entry #2 (already cached #1 is not re-hashed)
  await setDetailsOpen(details, true);
  assert.deepEqual(calls, [11, 12], "re-opening computes only uncached visible entry");
  assert.ok(container.textContent?.includes("FP-12"));

  // Also verify MoreSettings disclosure gates KeyStateAndTimeline fingerprint hashing
  const moreCalls: number[] = [];
  const moreCompute = async (signKey: Uint8Array) => {
    moreCalls.push(signKey[0]!);
    return `MORE-${signKey[0]}`;
  };
  await mount(
    <MoreSettings>
      <KeyStateAndTimeline account={makeAccount("a-more", [rotateEntry(1, "m-1", 31, 41)])} link={dummyLink} names={new Map()} computeFingerprint={moreCompute} />
    </MoreSettings>,
  );
  assert.deepEqual(moreCalls, [], "collapsed MoreSettings MUST NOT compute fingerprints");
  const moreDetails = container.querySelector<HTMLDetailsElement>('[data-testid="more-settings"]');
  assert.ok(moreDetails);
  await setDetailsOpen(moreDetails, true);
  assert.deepEqual(moreCalls, [31], "opening MoreSettings computes visible fingerprint");
  assert.ok(container.textContent?.includes("MORE-31"));
});

test("L2: a single failing fingerprint promise does not drop other visible fingerprints or cause an unhandled rejection", async () => {
  let unhandled = 0;
  const onUnhandled = () => {
    unhandled += 1;
  };
  process.on("unhandledRejection", onUnhandled);
  try {
    const compute = async (signKey: Uint8Array) => {
      if (signKey[0] === 99) throw new Error("synthetic hash failure");
      return "OK-FINGERPRINT";
    };
    const account = makeAccount("a-fail", [rotateEntry(1, "m-1", 99, 1), rotateEntry(2, "m-2", 42, 2)]);
    await mount(<KeyStateAndTimeline account={account} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
    // Flush microtasks so any unhandledRejection would surface
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
    assert.equal(unhandled, 0, "no unhandled promise rejection");
    assert.ok(container.textContent?.includes("OK-FINGERPRINT"), "healthy sibling still renders its fingerprint");
  } finally {
    process.off("unhandledRejection", onUnhandled);
  }
});

test("L3: switching accounts isolates cached fingerprints on frame 0 and distinguishes keys beyond the first 4 bytes", async () => {
  const resolvers: (() => void)[] = [];
  const compute = async (signKey: Uint8Array, dhKey: Uint8Array) =>
    new Promise<string>((resolve) => {
      resolvers.push(() => resolve(`FP-${signKey[31]}-${dhKey[31]}`));
    });

  // Account A with seq 1
  const entryA = rotateEntry(1, "m-1", 1, 1);
  (entryA.draft.action as Extract<Entry["draft"]["action"], { type: "rotateHostKey" }>).rotation.signKey[31] = 10;
  const acctA = makeAccount("a-one", [entryA]);
  await mount(<KeyStateAndTimeline account={acctA} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
  await act(async () => {
    resolvers.shift()?.();
  });
  assert.ok(container.textContent?.includes("FP-10-1"), "account A fingerprint rendered");

  // Switch to Account B with same seq 1 and identical first 4 signKey bytes (only byte 31 differs).
  // Before B's promise resolves (frame 0!), A's fingerprint MUST NOT appear!
  const entryB = rotateEntry(1, "m-1", 1, 1);
  (entryB.draft.action as Extract<Entry["draft"]["action"], { type: "rotateHostKey" }>).rotation.signKey[31] = 20;
  const acctB = makeAccount("a-two", [entryB]);
  await mount(<KeyStateAndTimeline account={acctB} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
  assert.ok(!container.textContent?.includes("FP-10-1"), "frame 0 after account switch MUST NOT leak old account's fingerprint");

  await act(async () => {
    resolvers.shift()?.();
  });
  assert.ok(container.textContent?.includes("FP-20-1"), "new account's full-key fingerprint resolves");
});

test("L4: unmounting while a fingerprint promise is pending cleans up safely, and live agentKeyState updates content keys cell", async () => {
  let resolveLate: ((v: string) => void) | null = null;
  const compute = () =>
    new Promise<string>((resolve) => {
      resolveLate = resolve;
    });

  const acct = makeAccount("a-unmount", [rotateEntry(1, "m-live", 5, 5)], [{ id: "m-live" }]);
  await mount(<KeyStateAndTimeline account={acct} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
  // Unreported initially
  assert.ok(container.textContent?.includes("1 not reported yet"), container.textContent ?? "");

  // Live agentKeyState update -> summary flips to behind warning without needing status stream
  await act(async () => {
    noteAgentKeyState("m-live", "behind");
  });
  assert.ok(container.textContent?.includes("1 behind on content key"), container.textContent ?? "");

  // Unmount while fingerprint promise is still pending, then resolve it -> no crash/error
  await act(async () => root?.unmount());
  root = null;
  await act(async () => {
    resolveLate?.("LATE-FP");
    await new Promise((r) => setTimeout(r, 10));
  });
  assert.equal(container.textContent, "", "unmounted cleanly without writing after unmount");
});
