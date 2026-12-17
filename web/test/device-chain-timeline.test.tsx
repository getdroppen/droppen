// Unit tests for the `/devices` key state summary and verified device-chain
// timeline (`key-state-timeline.tsx`, `chain-timeline-format.ts`).
// Covers all 22 chain action kinds (all 23 discriminated union variants),
// anti-spoofing device naming (#776 / #943), reverse ordering & 10-row
// truncation/expansion, defensive handling of minimal mock chains, and
// visibility across admin, limited non-admin, rotationDue, and noHostYet views.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import {
  ASSURANCE_AUTO,
  ASSURANCE_ON_DEVICE,
  CHAIN_VERSION,
  CHAIN_VERSION_3,
  PAUSE_CANCELLED,
  PAUSE_COMPLETED,
  PAUSE_START,
  bytes,
  type Action,
  type Entry,
  type Signer,
} from "../src/lib/e2e/index.js";
import type { CloudAccount } from "../src/lib/hub/account.js";
import type { HubLink } from "../src/lib/hub/link.js";
import type { StatusState } from "../src/lib/hub/streams.js";
import {
  deriveKeyStateSummary,
  entryTimestampIso,
  formatChainEntry,
  formatTimelineSigner,
  type TimelineChain,
} from "../src/features/cloud/chain-timeline-format.js";
import {
  KeyStateAndTimeline,
  TIMELINE_DEFAULT_LIMIT,
} from "../src/features/cloud/key-state-timeline.js";
import { DevicesPanel } from "../src/features/cloud/devices.js";
import { cloudDevicesJa, cloudDevicesZhCN, cloudDevicesZhTW } from "../src/i18n/cloud-devices.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { driveWith, makeI18n, pageDraw } from "./render.js";

const i18n = makeI18n({
  lng: "en",
  resources: {
    en: { translation: {} },
    "zh-CN": { translation: { ...cloudDevicesZhCN, ...zhCN } },
    "zh-TW": { translation: { ...cloudDevicesZhTW, ...zhTW } },
    ja: { translation: { ...cloudDevicesJa, ...ja } },
  },
  keySeparator: false,
  nsSeparator: false,
});
const draw = pageDraw(i18n);
const drive = driveWith(draw);

function makeEntry(seq: number, signer: Signer, action: Action, createdMs = Date.UTC(2026, 10, 1, 12, 0) + seq * 60_000, version = CHAIN_VERSION_3): Entry {
  return {
    draft: {
      version,
      account: "a-test",
      seq,
      prev: bytes(32),
      createdMs,
      signer,
      action,
    },
    signature: bytes(64),
  };
}

const dummyKey = bytes(32);
const dummyProof = bytes(64);
const dummyOp = new Uint8Array(16).fill(7);
const dummyLink = new Proxy({ presence: new Map() } as Record<string, unknown>, {
  get: (target, prop) => (prop in target ? target[prop as string] : () => () => undefined),
}) as unknown as HubLink;

test("formatChainEntry covers every single chain Action variant (all 22 kinds / 23 union members)", () => {
  const t = i18n.getFixedT("en");
  const names = new Map<string, string>([
    ["d-admin", "Mac · Chrome"],
    ["d-peer", "iPhone · Safari"],
    ["m-host", "Studio Mac"],
    ["d-limited", "iPad · Safari"],
  ]);
  const pauseChain: Pick<TimelineChain, "v3From" | "pause"> = {
    v3From: 5,
    pause: () => ({
      removals: [{ host: "m-host", ids: ["d-limited"] }],
      startSeq: 20,
      signer: "d-admin",
      end: null,
    }),
  };

  const cases: { label: string; entry: Entry; expect: RegExp; fp?: string; chain?: Pick<TimelineChain, "v3From" | "pause"> }[] = [
    {
      label: "genesis (v2 with recovery)",
      entry: makeEntry(0, { type: "account" }, { type: "genesis", accountKey: dummyKey, device: { id: "d-admin", signKey: dummyKey, dhKey: dummyKey, full: true }, recoveryKey: { key: dummyKey, proof: dummyProof } }, 1_700_000_000_000, CHAIN_VERSION),
      expect: /Account created \(v2\) by genesis with Mac · Chrome \(d-admin\) and recovery words/,
    },
    {
      label: "genesis3 (v3 without recovery)",
      entry: makeEntry(0, { type: "account" }, { type: "genesis3", accountKey: dummyKey, device: { id: "d-admin", signKey: dummyKey, dhKey: dummyKey, flags: { host: false, admin: true } }, recoveryKey: null }),
      expect: /Account created \(v3\) by genesis with Mac · Chrome \(d-admin\) \(no recovery words\)/,
    },
    {
      label: "addDevice (v2 full)",
      entry: makeEntry(1, { type: "device", id: "d-admin" }, { type: "addDevice", device: { id: "d-peer", signKey: dummyKey, dhKey: dummyKey, full: true } }, 1_700_000_000_000, CHAIN_VERSION),
      expect: /Mac · Chrome \(d-admin\) added iPhone · Safari \(d-peer\) to this account$/,
    },
    {
      label: "addDevice (v2 limited)",
      entry: makeEntry(1, { type: "device", id: "d-admin" }, { type: "addDevice", device: { id: "d-limited", signKey: dummyKey, dhKey: dummyKey, full: false } }, 1_700_000_000_000, CHAIN_VERSION),
      expect: /added iPad · Safari \(d-limited\) to this account as a limited device/,
    },
    {
      label: "addMachine (v2)",
      entry: makeEntry(2, { type: "device", id: "d-admin" }, { type: "addMachine", machine: { id: "m-host", signKey: dummyKey, dhKey: dummyKey } }, 1_700_000_000_000, CHAIN_VERSION),
      expect: /added Studio Mac \(m-host\) to this account: it can run AI/,
    },
    {
      label: "removeDevice (v2)",
      entry: makeEntry(3, { type: "device", id: "d-admin" }, { type: "removeDevice", id: "d-peer" }, 1_700_000_000_000, CHAIN_VERSION),
      expect: /removed iPhone · Safari \(d-peer\) from this account/,
    },
    {
      label: "removeMachine (v2)",
      entry: makeEntry(4, { type: "device", id: "d-admin" }, { type: "removeMachine", id: "m-host" }, 1_700_000_000_000, CHAIN_VERSION),
      expect: /removed Studio Mac \(m-host\) \(can run AI\)/,
    },
    {
      label: "keyEpochs (v3 upgrade at v3From)",
      entry: makeEntry(5, { type: "device", id: "d-admin" }, { type: "keyEpochs", user: { epoch: 1, hash: dummyKey }, machines: [{ machine: "m-host", epoch: 2, hash: dummyKey }] }),
      chain: pauseChain,
      expect: /upgraded this account to chain v3 \(account key gen 1 · Studio Mac \(m-host\) content key gen 2\)/,
    },
    {
      label: "keyEpochs (ordinary batch)",
      entry: makeEntry(6, { type: "device", id: "d-admin" }, { type: "keyEpochs", user: { epoch: 2, hash: dummyKey }, machines: [{ machine: "m-host", epoch: 3, hash: dummyKey }] }),
      chain: pauseChain,
      expect: /committed new keys: account key gen 2 · Studio Mac \(m-host\) content key gen 3/,
    },
    {
      label: "addDevice3 (host)",
      entry: makeEntry(7, { type: "device", id: "d-admin" }, { type: "addDevice3", device: { id: "m-host", signKey: dummyKey, dhKey: dummyKey, flags: { host: true, admin: false } } }),
      expect: /added Studio Mac \(m-host\) to this account: it can run AI/,
    },
    {
      label: "addDevice3 (passkey signer)",
      entry: makeEntry(8, { type: "passkey", slot: "p-slot1234" }, { type: "addDevice3", device: { id: "d-pk-new", signKey: dummyKey, dhKey: dummyKey, flags: { host: false, admin: false } } }),
      expect: /passkey p-slot1234 added d-pk-new to this account \(waiting for approval\)/,
    },
    {
      label: "removeDevice3",
      entry: makeEntry(9, { type: "device", id: "d-admin" }, { type: "removeDevice3", id: "d-limited" }),
      expect: /removed iPad · Safari \(d-limited\) from this account/,
    },
    {
      label: "setAdmin true",
      entry: makeEntry(10, { type: "device", id: "d-admin" }, { type: "setAdmin", id: "d-limited", admin: true }),
      expect: /made iPad · Safari \(d-limited\) a full device/,
    },
    {
      label: "setAdmin false",
      entry: makeEntry(11, { type: "device", id: "d-admin" }, { type: "setAdmin", id: "d-peer", admin: false }),
      expect: /made iPhone · Safari \(d-peer\) a limited device/,
    },
    {
      label: "setHost true",
      entry: makeEntry(12, { type: "device", id: "d-admin" }, { type: "setHost", id: "m-host", host: true }),
      expect: /Studio Mac \(m-host\) runs AI again \(Mac · Chrome \(d-admin\) restarted it\)/,
    },
    {
      label: "setHost false",
      entry: makeEntry(13, { type: "device", id: "d-admin" }, { type: "setHost", id: "m-host", host: false }),
      expect: /Studio Mac \(m-host\) no longer runs AI \(Mac · Chrome \(d-admin\) stopped it\)/,
    },
    {
      label: "setAccept admins",
      entry: makeEntry(14, { type: "device", id: "d-admin" }, { type: "setAccept", host: "m-host", from: { type: "admins" } }),
      expect: /set Studio Mac \(m-host\) to take control only from your full devices/,
    },
    {
      label: "setAccept all",
      entry: makeEntry(14, { type: "device", id: "d-admin" }, { type: "setAccept", host: "m-host", from: { type: "all" } }),
      expect: /let every device of this account control Studio Mac \(m-host\)/,
    },
    {
      label: "setAccept devices",
      entry: makeEntry(14, { type: "device", id: "d-admin" }, { type: "setAccept", host: "m-host", from: { type: "devices", ids: ["d-limited"] } }),
      expect: /let iPad · Safari \(d-limited\) control Studio Mac \(m-host\)/,
    },
    {
      label: "recoveryJoin (v2)",
      entry: makeEntry(15, { type: "recovery" }, { type: "recoveryJoin", device: { id: "d-rec2", signKey: dummyKey, dhKey: dummyKey, full: true } }, 1_700_000_000_000, CHAIN_VERSION),
      expect: /^d-rec2 came back into this account with the recovery words$/,
    },
    {
      label: "recoveryJoin3 (v3)",
      entry: makeEntry(16, { type: "recovery" }, { type: "recoveryJoin3", device: { id: "d-rec3", signKey: dummyKey, dhKey: dummyKey, flags: { host: false, admin: true } } }),
      expect: /^d-rec3 came back into this account with the recovery words$/,
    },
    {
      label: "approveDevice",
      entry: makeEntry(17, { type: "device", id: "d-admin" }, { type: "approveDevice", id: "d-peer" }),
      expect: /Mac · Chrome \(d-admin\) approved iPhone · Safari \(d-peer\)/,
    },
    {
      label: "activateRecovered",
      entry: makeEntry(18, { type: "recovery" }, { type: "activateRecovered", id: "d-rec3" }),
      expect: /^d-rec3 activated itself with the recovery words$/,
    },
    {
      label: "setRecoveryKey set",
      entry: makeEntry(19, { type: "device", id: "d-admin" }, { type: "setRecoveryKey", key: { key: dummyKey, proof: dummyProof } }),
      expect: /Mac · Chrome \(d-admin\) made new recovery words for this account/,
    },
    {
      label: "setRecoveryKey cleared (null)",
      entry: makeEntry(19, { type: "device", id: "d-admin" }, { type: "setRecoveryKey", key: null }),
      expect: /Mac · Chrome \(d-admin\) cleared the account's recovery words/,
    },
    {
      label: "passkeySlotSet",
      entry: makeEntry(20, { type: "device", id: "d-admin" }, { type: "passkeySlotSet", slot: { slot: "p-abcdef123456", key: dummyKey, proof: dummyProof, credHash: dummyKey, saltNonce: dummyKey, grants: 0, selfActivate: false } }),
      expect: /added passkey unlock slot p-abcdef123456/,
    },
    {
      label: "passkeySlotRemove",
      entry: makeEntry(21, { type: "device", id: "d-admin" }, { type: "passkeySlotRemove", slot: "p-abcdef123456" }),
      expect: /removed passkey unlock slot p-abcdef123456/,
    },
    {
      label: "passkeyActivate",
      entry: makeEntry(22, { type: "passkey", slot: "p-abcdef123456" }, { type: "passkeyActivate", id: "d-pk-new" }),
      expect: /^d-pk-new activated itself with passkey p-abcdef123456$/,
    },
    {
      label: "rotateHostKey on-device with fingerprint",
      entry: makeEntry(23, { type: "device", id: "d-admin" }, {
        type: "rotateHostKey",
        rotation: { host: "m-host", signKey: dummyKey, dhKey: dummyKey, stagedSeq: 22, stagedHead: dummyKey, nonce: dummyOp, assurance: ASSURANCE_ON_DEVICE, oldSig: dummyProof, newSig: dummyProof },
      }),
      fp: "AAAA-BBBB-CCCC-DDDD",
      expect: /Studio Mac \(m-host\) renewed its identity key, confirmed on the device · new fingerprint AAAA-BBBB-CCCC-DDDD \(by Mac · Chrome \(d-admin\)\)/,
    },
    {
      label: "rotateHostKey automatic without fingerprint",
      entry: makeEntry(24, { type: "device", id: "d-admin" }, {
        type: "rotateHostKey",
        rotation: { host: "m-host", signKey: dummyKey, dhKey: dummyKey, stagedSeq: 23, stagedHead: dummyKey, nonce: dummyOp, assurance: ASSURANCE_AUTO, oldSig: dummyProof, newSig: dummyProof },
      }),
      expect: /Studio Mac \(m-host\) renewed its identity key \(by Mac · Chrome \(d-admin\)\)/,
    },
    {
      label: "setRenewalPolicy on",
      entry: makeEntry(25, { type: "device", id: "d-admin" }, { type: "setRenewalPolicy", alwaysAssured: true }),
      expect: /identity key renewals must now be confirmed on the device \(set by Mac · Chrome \(d-admin\)\)/,
    },
    {
      label: "setRenewalPolicy off",
      entry: makeEntry(26, { type: "device", id: "d-admin" }, { type: "setRenewalPolicy", alwaysAssured: false }),
      expect: /identity key renewals may now be automatic \(set by Mac · Chrome \(d-admin\)\)/,
    },
    {
      label: "renewalPause start",
      entry: makeEntry(27, { type: "device", id: "d-admin" }, { type: "renewalPause", op: dummyOp, phase: PAUSE_START, removals: [{ host: "m-host", ids: ["d-limited"] }] }),
      expect: /control by iPad · Safari \(d-limited\) over Studio Mac \(m-host\) is paused while identity keys are renewed/,
    },
    {
      label: "renewalPause completed",
      entry: makeEntry(28, { type: "device", id: "d-admin" }, { type: "renewalPause", op: dummyOp, phase: PAUSE_COMPLETED, removals: [] }),
      chain: pauseChain,
      expect: /control by iPad · Safari \(d-limited\) over Studio Mac \(m-host\) resumes/,
    },
    {
      label: "renewalPause cancelled",
      entry: makeEntry(29, { type: "device", id: "d-admin" }, { type: "renewalPause", op: dummyOp, phase: PAUSE_CANCELLED, removals: [] }),
      chain: pauseChain,
      expect: /the pause of control by iPad · Safari \(d-limited\) over Studio Mac \(m-host\) was ended/,
    },
  ];

  for (const c of cases) {
    const out = formatChainEntry(c.entry, { chain: c.chain ?? null, names, fingerprint: c.fp, t });
    assert.match(out, c.expect, `${c.label}: got "${out}"`);
  }
});

test("anti-spoofing (#776/#943): recoveryJoin, recoveryJoin3, passkey addDevice3, passkeyActivate, and activateRecovered ALWAYS render bare ids", () => {
  const t = i18n.getFixedT("en");
  // Even if a hostile/spoofed label somehow appeared in `names`, these actions MUST ignore it.
  const hostileNames = new Map<string, string>([
    ["d-evil-rec2", "Mac · Safari (spoofed)"],
    ["d-evil-rec3", "Mac · Chrome (spoofed)"],
    ["d-evil-pk", "iPhone · Safari (spoofed)"],
  ]);

  const entries: { name: string; entry: Entry; bareId: string }[] = [
    {
      name: "recoveryJoin",
      entry: makeEntry(1, { type: "recovery" }, { type: "recoveryJoin", device: { id: "d-evil-rec2", signKey: dummyKey, dhKey: dummyKey, full: true } }, 1_700_000_000_000, CHAIN_VERSION),
      bareId: "d-evil-rec2",
    },
    {
      name: "recoveryJoin3",
      entry: makeEntry(2, { type: "recovery" }, { type: "recoveryJoin3", device: { id: "d-evil-rec3", signKey: dummyKey, dhKey: dummyKey, flags: { host: false, admin: true } } }),
      bareId: "d-evil-rec3",
    },
    {
      name: "passkey-signed addDevice3",
      entry: makeEntry(3, { type: "passkey", slot: "p-slot99" }, { type: "addDevice3", device: { id: "d-evil-pk", signKey: dummyKey, dhKey: dummyKey, flags: { host: false, admin: false } } }),
      bareId: "d-evil-pk",
    },
    {
      name: "passkeyActivate",
      entry: makeEntry(4, { type: "passkey", slot: "p-slot99" }, { type: "passkeyActivate", id: "d-evil-pk" }),
      bareId: "d-evil-pk",
    },
    {
      name: "activateRecovered",
      entry: makeEntry(5, { type: "recovery" }, { type: "activateRecovered", id: "d-evil-rec3" }),
      bareId: "d-evil-rec3",
    },
  ];

  for (const item of entries) {
    const out = formatChainEntry(item.entry, { names: hostileNames, t });
    assert.ok(out.includes(item.bareId), `${item.name} keeps full bare id`);
    assert.ok(!out.includes("spoofed"), `${item.name} MUST NOT render spoofed name: got "${out}"`);
  }

  // Signers: device / passkey / recovery / account
  assert.equal(formatTimelineSigner({ type: "device", id: "d-unknown-long-id-123456" }, new Map(), t), "d-unknown-long-id-123456");
  assert.equal(formatTimelineSigner({ type: "passkey", slot: "p-slot1" }, new Map(), t), "passkey p-slot1");
  assert.equal(formatTimelineSigner({ type: "recovery" }, new Map(), t), "the recovery words");
  assert.equal(formatTimelineSigner({ type: "account" }, new Map(), t), "genesis");

  // CJK full-width parentheses for trusted names
  const zhT = i18n.getFixedT("zh-CN");
  const trusted = new Map([["d-1", "Mac · Chrome"], ["d-2", "iPhone · Safari"]]);
  const zhText = formatChainEntry(
    makeEntry(1, { type: "device", id: "d-1" }, { type: "addDevice3", device: { id: "d-2", signKey: dummyKey, dhKey: dummyKey, flags: { host: false, admin: true } } }),
    { names: trusted, t: zhT },
  );
  assert.ok(zhText.includes("Mac · Chrome（d-1）") && zhText.includes("iPhone · Safari（d-2）"), zhText);
});

test("deriveKeyStateSummary handles healthy, warning, limited, v2, heldBack, and minimal mock chains safely", () => {
  // Minimal mock chain (missing optional methods) never throws
  const minimalSummary = deriveKeyStateSummary({ isAdmin: true }, { hosts: () => [] });
  assert.equal(minimalSummary.chain.version, null);
  assert.equal(minimalSummary.chain.entryCount, 0);
  assert.equal(minimalSummary.accountKey.epoch, null);
  assert.equal(minimalSummary.contentKeys.activeHosts, 0);
  assert.equal(minimalSummary.recovery.hasRecoveryKey, false);
  assert.equal(minimalSummary.recovery.activePasskeySlots, 0);
  assert.equal(minimalSummary.recovery.openPauses, 0);

  // Rich warning state: v3, heldBack, missingUserKey, rotationDue, lagging host, missingHostKey, no recovery, 1 active slot + 1 removed slot, 1 open pause
  const head = new Uint8Array(32);
  head[0] = 0xab;
  head[1] = 0xcd;
  head[2] = 0xef;
  head[3] = 0x12;
  const hostA = { info: { id: "m-a" }, host: true, admin: false, status: { type: "active" as const } };
  const hostB = { info: { id: "m-b" }, host: true, admin: false, status: { type: "active" as const } };
  const removedHost = { info: { id: "m-old" }, host: true, admin: false, status: { type: "removed" as const } };
  const richChain: TimelineChain = {
    isV3: true,
    seq: 9,
    head,
    currentRecoveryKey: null,
    allEntries: () => Array.from({ length: 10 }, (_, i) => makeEntry(i, { type: "device", id: "d-1" }, { type: "setRecoveryKey", key: null })),
    latestUserEpoch: () => 2,
    latestMachineEpoch: (id) => (id === "m-a" ? 3 : 1),
    hosts: () => [hostA, hostB, removedHost] as never,
    allSlots: () => [{ removed: false } as never, { removed: true } as never],
    openPauses: () => [{ op: dummyOp, startSeq: 8, signer: "d-1", removals: [] }],
  };
  const statuses = new Map<string, StatusState | null>([
    ["m-a", { mkEpoch: 2 } as StatusState], // lagging behind committed 3
    ["m-b", { mkEpoch: 1 } as StatusState], // current
  ]);
  const warnSummary = deriveKeyStateSummary(
    {
      isAdmin: true,
      missingUserKey: 2,
      rotationDue: true,
      missingHostKeys: ["m-b"],
      heldBack: { seq: 10, device: "d-held", readyMs: Date.now() + 3600_000, entries: [] },
    },
    richChain,
    statuses,
  );
  assert.equal(warnSummary.chain.version, "v3");
  assert.equal(warnSummary.chain.entryCount, 10);
  assert.equal(warnSummary.chain.headShort, "abcdef12");
  assert.equal(warnSummary.chain.heldBackSeq, 10);
  assert.equal(warnSummary.accountKey.epoch, 2);
  assert.equal(warnSummary.accountKey.missing, true);
  assert.equal(warnSummary.accountKey.rotationDue, true);
  assert.equal(warnSummary.contentKeys.activeHosts, 2);
  assert.equal(warnSummary.contentKeys.lagging, 1);
  assert.equal(warnSummary.contentKeys.missing, 1);
  assert.equal(warnSummary.recovery.hasRecoveryKey, false);
  assert.equal(warnSummary.recovery.activePasskeySlots, 1);
  assert.equal(warnSummary.recovery.openPauses, 1);

  // entryTimestampIso omits <= 0 and invalid timestamps (never shows 1970)
  assert.equal(entryTimestampIso(0), null);
  assert.equal(entryTimestampIso(-1000), null);
  assert.equal(entryTimestampIso(Number.NaN), null);
  assert.ok(entryTimestampIso(Date.UTC(2026, 5, 1))?.startsWith("2026-06-01"));
});

test("KeyStateAndTimeline renders newest first, keeps keyEpochs unmerged, omits time when createdMs <= 0, and toggles >10 entries", () => {
  const allEntries: Entry[] = [
    makeEntry(0, { type: "account" }, { type: "genesis3", accountKey: dummyKey, device: { id: "d-1", signKey: dummyKey, dhKey: dummyKey, flags: { host: false, admin: true } }, recoveryKey: { key: dummyKey, proof: dummyProof } }, 0),
    ...Array.from({ length: 11 }, (_, idx) =>
      makeEntry(
        idx + 1,
        { type: "device", id: "d-1" },
        { type: "keyEpochs", user: { epoch: idx, hash: dummyKey }, machines: [] },
        idx === 0 ? 0 : Date.UTC(2026, 10, 1, 12, idx),
      ),
    ),
  ];
  const chain: TimelineChain = {
    isV3: true,
    v3From: 0,
    seq: 11,
    head: new Uint8Array(32).fill(0x1a),
    currentRecoveryKey: dummyKey,
    allEntries: () => allEntries,
    latestUserEpoch: () => 10,
    latestMachineEpoch: () => null,
    hosts: () => [],
    allSlots: () => [],
    openPauses: () => [],
  };
  const account = {
    account: "a-1",
    deviceId: "d-1",
    isAdmin: true,
    chain,
    missingUserKey: null,
    rotationDue: false,
    userKeyStale: false,
    missingHostKeys: [],
    heldBack: null,
    onChange: () => () => undefined,
  } as unknown as CloudAccount;

  // Initial render: newest first (#11..#2 = 10 items), #1 and #0 hidden, toggle button present
  const initial = draw(<KeyStateAndTimeline account={account} link={dummyLink} names={new Map()} />);
  assert.ok(initial.includes('data-testid="chain-entry-11"'));
  assert.ok(initial.includes('data-testid="chain-entry-2"'));
  assert.ok(!initial.includes('data-testid="chain-entry-1"'), "truncated to newest 10");
  assert.ok(!initial.includes('data-testid="chain-entry-0"'), "truncated to newest 10");
  assert.ok(initial.indexOf('data-testid="chain-entry-11"') < initial.indexOf('data-testid="chain-entry-10"'), "reverse chronological order");
  assert.ok(initial.includes(`show all (${allEntries.length} entries)`));
  assert.equal(TIMELINE_DEFAULT_LIMIT, 10);

  // Click "show all (12 entries)" -> all 12 rows including #1 and #0 render; #0 and #1 have createdMs=0 so no 1970 <time>
  const expanded = drive(
    KeyStateAndTimeline,
    { account, link: dummyLink, names: new Map() },
    [
      (tree) => {
        const btn = tree.find((e) => e.props["data-testid"] === "chain-timeline-toggle");
        assert.ok(btn, "toggle button exists");
        (btn.props.onClick as () => void)();
      },
    ],
  );
  assert.ok(expanded.html.includes('data-testid="chain-entry-0"'), "oldest entry visible after expand");
  assert.ok(expanded.html.includes('data-testid="chain-entry-1"'), "continuous #seq visible after expand");
  assert.ok(expanded.html.includes(">show less<"), "button flips to show less");
  // Entry #0 has createdMs=0 -> must NOT emit 1970 or a <time> element inside chain-entry-0
  const entry0Slice = expanded.html.slice(expanded.html.indexOf('data-testid="chain-entry-0"'));
  assert.ok(!entry0Slice.includes("1970"), "createdMs <= 0 must not render 1970");
  assert.ok(!entry0Slice.includes("<time"), "createdMs <= 0 omits <time>");

  // Translations render cleanly in zh-CN, zh-TW, ja
  const zhHtml = draw(<KeyStateAndTimeline account={account} link={dummyLink} names={new Map()} />, "zh-CN");
  assert.ok(zhHtml.includes("设备链时间线") && zhHtml.includes("显示全部（共 12 条）"), zhHtml);
  const twHtml = draw(<KeyStateAndTimeline account={account} link={dummyLink} names={new Map()} />, "zh-TW");
  assert.ok(twHtml.includes("裝置鏈時間線") && twHtml.includes("顯示全部（共 12 筆）"), twHtml);
  const jaHtml = draw(<KeyStateAndTimeline account={account} link={dummyLink} names={new Map()} />, "ja");
  assert.ok(jaHtml.includes("デバイスチェーンの履歴") && jaHtml.includes("すべて表示（全 12 件）"), jaHtml);
});

test("DevicesPanel shows read-only security-settings for non-admin and rotationDue accounts, and puts key state inside MoreSettings when noHostYet", () => {
  const makeAccount = (opts: { isAdmin: boolean; rotationDue?: boolean; withHost: boolean }) => {
    const devices = [
      { info: { id: "d-self", signKey: dummyKey, dhKey: dummyKey }, host: false, admin: opts.isAdmin, ranAi: false, status: { type: "active" as const } },
      ...(opts.withHost
        ? [{ info: { id: "m-1", signKey: dummyKey, dhKey: dummyKey }, host: true, admin: false, ranAi: true, status: { type: "active" as const } }]
        : []),
    ];
    const entries = [
      makeEntry(0, { type: "account" }, { type: "genesis3", accountKey: dummyKey, device: { id: "d-self", signKey: dummyKey, dhKey: dummyKey, flags: { host: false, admin: true } }, recoveryKey: { key: dummyKey, proof: dummyProof } }),
    ];
    const chain = {
      isV3: true,
      v3From: 0,
      seq: 0,
      head: new Uint8Array(32).fill(0x22),
      currentRecoveryKey: dummyKey,
      allDevices: () => devices,
      hosts: () => devices.filter((d) => d.host),
      admins: () => devices.filter((d) => d.admin),
      device: (id: string) => devices.find((d) => d.info.id === id),
      deviceRecord: (id: string) => devices.find((d) => d.info.id === id),
      entryAt: (seq: number) => entries[seq],
      allEntries: () => entries,
      latestUserEpoch: () => 0,
      latestMachineEpoch: () => 0,
      machineKeyEpochs: () => 1,
      acceptPolicy: () => ({ type: "admins" as const }),
      allSlots: () => [],
      openPauses: () => [],
    };
    return {
      account: "a-vis",
      deviceId: "d-self",
      isAdmin: opts.isAdmin,
      standing: "active",
      chain,
      missingUserKey: null,
      missingHostKeys: [],
      rotationDue: Boolean(opts.rotationDue),
      userKeyStale: Boolean(opts.rotationDue),
      heldBack: null,
      reEnrollWarnings: () => new Map(),
      onChange: () => () => undefined,
      api: {},
      session: { token: "t" },
    } as unknown as CloudAccount;
  };

  // 1. Non-admin limited device: sees security-settings with key state + timeline, NO write controls (RotateKeys)
  const limitedHtml = draw(<DevicesPanel account={makeAccount({ isAdmin: false, withHost: true })} link={dummyLink} />);
  assert.ok(limitedHtml.includes('data-testid="security-settings"'), "limited device sees security-settings");
  assert.ok(limitedHtml.includes('data-testid="key-state-timeline"'), "limited device sees key state & timeline");
  assert.ok(limitedHtml.includes("limited device (not held)"), "shows limited account key status");
  assert.ok(!limitedHtml.includes('data-testid="rotate-keys"'), "limited device gets no write RotateKeys control");

  // 2. Admin with rotationDue=true: still sees security-settings with key state + timeline (warn), no duplicate RotateKeys inside disclosure
  const dueHtml = draw(<DevicesPanel account={makeAccount({ isAdmin: true, rotationDue: true, withHost: true })} link={dummyLink} />);
  assert.ok(dueHtml.includes('data-testid="security-settings"'), "rotationDue still renders security-settings");
  assert.ok(dueHtml.includes('data-testid="key-state-timeline"'));
  assert.ok(dueHtml.includes("rotation due"));
  assert.ok(!dueHtml.includes('data-testid="rotate-keys"'), "due rotation stays in top notice, not duplicated inside disclosure");

  // 3. First-run admin with no AI host yet (noHostYet): key state & timeline folded inside MoreSettings
  const noHostHtml = draw(<DevicesPanel account={makeAccount({ isAdmin: true, withHost: false })} link={dummyLink} />);
  assert.ok(noHostHtml.includes('data-testid="more-settings"'), "noHostYet uses MoreSettings");
  assert.ok(noHostHtml.includes('data-testid="key-state-timeline"'), "MoreSettings contains key state & timeline");
  assert.ok(!noHostHtml.includes('data-testid="security-settings"'), "no separate security-settings when noHostYet");
});
