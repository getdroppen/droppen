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

function CommitRecorder({
  onCommit,
  children,
}: {
  onCommit: (text: string) => void;
  children: React.ReactNode;
}) {
  React.useLayoutEffect(() => {
    onCommit(container.textContent ?? "");
  });
  return <>{children}</>;
}

function withRotatedBytes(entry: Entry, opts: { signLast?: number; dhLast?: number }): Entry {
  const action = entry.draft.action;
  if (action.type !== "rotateHostKey") throw new Error("expected rotateHostKey");
  if (opts.signLast !== undefined) action.rotation.signKey[31] = opts.signLast;
  if (opts.dhLast !== undefined) action.rotation.dhKey[31] = opts.dhLast;
  return entry;
}

test("L3: frame-0 layout commits isolate fingerprints when changing only accountId, only signKey tail byte, or only dhKey", async () => {
  const resolvers: ((value: string) => void)[] = [];
  const compute = () =>
    new Promise<string>((resolve) => {
      resolvers.push(resolve);
    });
  const commits: string[] = [];
  const renderWith = (account: CloudAccount) =>
    mount(
      <CommitRecorder onCommit={(text) => commits.push(text)}>
        <KeyStateAndTimeline account={account} link={dummyLink} names={new Map()} active computeFingerprint={compute} />
      </CommitRecorder>,
    );

  // Baseline: account "a-one", seq 1, signKey tail=10, dhKey tail=1
  const entryBase = withRotatedBytes(rotateEntry(1, "m-1", 1, 1), { signLast: 10, dhLast: 1 });
  await renderWith(makeAccount("a-one", [entryBase]));
  assert.equal(resolvers.length, 1);
  await act(async () => {
    resolvers.shift()?.("FP-BASE");
  });
  assert.ok(container.textContent?.includes("FP-BASE"), "baseline fingerprint rendered");

  // 1. Change ONLY accountId ("a-one" -> "a-two"); seq, signKey, and dhKey are byte-for-byte identical.
  commits.length = 0;
  const entrySameKeys = withRotatedBytes(rotateEntry(1, "m-1", 1, 1), { signLast: 10, dhLast: 1 });
  await renderWith(makeAccount("a-two", [entrySameKeys]));
  assert.ok(commits.length >= 1, "layout effect captured first commit");
  assert.ok(!commits[0]!.includes("FP-BASE"), `frame 0 after accountId-only switch leaked old fingerprint: ${commits[0]}`);
  assert.equal(resolvers.length, 1, "accountId-only switch schedules fresh fingerprint");
  await act(async () => {
    resolvers.shift()?.("FP-ACCT-TWO");
  });
  assert.ok(container.textContent?.includes("FP-ACCT-TWO"), "new account fingerprint resolved");

  // 2. Change ONLY signKey last byte (10 -> 20); accountId, seq, signKey[0..30], and dhKey are identical.
  commits.length = 0;
  const entrySignTail = withRotatedBytes(rotateEntry(1, "m-1", 1, 1), { signLast: 20, dhLast: 1 });
  await renderWith(makeAccount("a-two", [entrySignTail]));
  assert.ok(commits.length >= 1, "layout effect captured first commit");
  assert.ok(!commits[0]!.includes("FP-ACCT-TWO"), `frame 0 after signKey tail-byte change leaked old fingerprint: ${commits[0]}`);
  assert.equal(resolvers.length, 1, "signKey tail-byte change schedules fresh fingerprint");
  await act(async () => {
    resolvers.shift()?.("FP-SIGN-TAIL");
  });
  assert.ok(container.textContent?.includes("FP-SIGN-TAIL"), "updated signKey fingerprint resolved");

  // 3. Change ONLY dhKey last byte (1 -> 99); accountId, seq, signKey, and dhKey[0..30] are identical.
  commits.length = 0;
  const entryDhTail = withRotatedBytes(rotateEntry(1, "m-1", 1, 1), { signLast: 20, dhLast: 99 });
  await renderWith(makeAccount("a-two", [entryDhTail]));
  assert.ok(commits.length >= 1, "layout effect captured first commit");
  assert.ok(!commits[0]!.includes("FP-SIGN-TAIL"), `frame 0 after dhKey-only change leaked old fingerprint: ${commits[0]}`);
  assert.equal(resolvers.length, 1, "dhKey-only change schedules fresh fingerprint");
  await act(async () => {
    resolvers.shift()?.("FP-DH-TAIL");
  });
  assert.ok(container.textContent?.includes("FP-DH-TAIL"), "updated dhKey fingerprint resolved");
});

test("L4: late-resolving stale fingerprint requests after switching on the same instance never overwrite current state", async () => {
  const resolvers: ((value: string) => void)[] = [];
  const compute = () =>
    new Promise<string>((resolve) => {
      resolvers.push(resolve);
    });

  // Case A: switch accountId while the previous account's fingerprint request is still pending.
  const oldAcct = makeAccount("a-stale-old", [withRotatedBytes(rotateEntry(1, "m-1", 1, 1), { signLast: 1 })]);
  await mount(<KeyStateAndTimeline account={oldAcct} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
  const resolveOldAcct = resolvers.shift();
  assert.ok(resolveOldAcct, "old account started a fingerprint request");

  const newAcct = makeAccount("a-stale-new", [withRotatedBytes(rotateEntry(1, "m-1", 1, 1), { signLast: 1 })]);
  await mount(<KeyStateAndTimeline account={newAcct} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
  const resolveNewAcct = resolvers.shift();
  assert.ok(resolveNewAcct, "new account started a fingerprint request");

  await act(async () => {
    resolveNewAcct("FP-CURRENT-ACCT");
  });
  assert.ok(container.textContent?.includes("FP-CURRENT-ACCT"));

  // Now the superseded old-account request resolves late -> MUST NOT overwrite or leak.
  await act(async () => {
    resolveOldAcct("FP-LATE-OLD-ACCT");
    await new Promise((r) => setTimeout(r, 10));
  });
  assert.ok(container.textContent?.includes("FP-CURRENT-ACCT"), "current account fingerprint remains intact");
  assert.ok(!container.textContent?.includes("FP-LATE-OLD-ACCT"), "late old-account resolution did not leak");

  // Case B: same accountId, switch key while key-1's request is pending; after late resolve,
  // switching back to key-1 proves cleanup (`live = false`) discarded the late write instead of caching it.
  const sameKey1 = makeAccount("a-same-inst", [withRotatedBytes(rotateEntry(1, "m-1", 2, 2), { signLast: 11 })]);
  await mount(<KeyStateAndTimeline account={sameKey1} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
  const resolveKey1 = resolvers.shift();
  assert.ok(resolveKey1);

  const sameKey2 = makeAccount("a-same-inst", [withRotatedBytes(rotateEntry(1, "m-1", 2, 2), { signLast: 22 })]);
  await mount(<KeyStateAndTimeline account={sameKey2} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
  const resolveKey2 = resolvers.shift();
  assert.ok(resolveKey2);

  await act(async () => {
    resolveKey2("FP-KEY-2");
  });
  assert.ok(container.textContent?.includes("FP-KEY-2"));

  // Late resolve of key-1 while key-2 is displayed
  await act(async () => {
    resolveKey1("FP-LATE-KEY-1");
    await new Promise((r) => setTimeout(r, 10));
  });
  assert.ok(container.textContent?.includes("FP-KEY-2"), "key-2 remains displayed");
  assert.ok(!container.textContent?.includes("FP-LATE-KEY-1"), "late key-1 resolution did not overwrite key-2");

  // Switch back to key-1: because cleanup cancelled the stale request, FP-LATE-KEY-1 MUST NOT be cached in prints!
  await mount(<KeyStateAndTimeline account={sameKey1} link={dummyLink} names={new Map()} active computeFingerprint={compute} />);
  assert.ok(!container.textContent?.includes("FP-LATE-KEY-1"), "stale late resolution was discarded rather than written into state");
  const resolveKey1Fresh = resolvers.shift();
  assert.ok(resolveKey1Fresh, "key-1 triggers a fresh request since stale late write was ignored");
  await act(async () => {
    resolveKey1Fresh("FP-KEY-1-FRESH");
  });
  assert.ok(container.textContent?.includes("FP-KEY-1-FRESH"));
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
