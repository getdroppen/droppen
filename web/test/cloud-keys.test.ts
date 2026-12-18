// User and machine keys at rest (`lib/hub/keyring.ts`) and machine-key
// delivery (`lib/hub/deliver.ts`), against a fake hub.
//
// What these pin: a UK epoch is never written to the key store as bytes (only
// encrypted under the device-local key) and an MK never at all (only its
// keyring blob, wrapped under a UK); the keyring names are exactly
// `mk/<machine>/<mkEpoch>/<ukEpoch>` and `rk/<ukEpoch>/<device>/<rsk tag>`,
// parsed with bounded numbers, and the blobs open with the right contexts;
// M1's raw `mk/<machine>/<epoch>` entries are deleted only once the hub holds
// a blob that unwraps to them; every machine key epoch is committed in the
// chain before it is used; an MK goes inside the channel when the machine is
// online, by sealed mailbox when it is not (or the channel fails), and not at
// all when the agent refuses it.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import {
  context,
  fromHex,
  hex,
  importMachineKey,
  machineKeyCommit,
  indexStream,
  MemoryKeyStore,
  openFrom,
  openFromRecovery,
  RECOVERY_RECIPIENT,
  recoveryKeys,
  unwrapUnder,
} from "../src/lib/e2e/index.js";
import { recoverySecret } from "../src/lib/hub/recovery-words.js";
import {
  AgentKeyCheck,
  type AgentKeyCheckOptions,
  type AgentKeyState,
  agentKeyState,
  ChannelUnavailable,
  clearPendingReencrypt,
  deliverMachineKey,
  flushPendingReencrypts,
  forgetPendingReencrypts,
  mailMachineKey,
  notePendingReencrypt,
  pendingReencrypts,
  ReencryptFlush,
} from "../src/lib/hub/deliver.js";
import type { PipeKind, PipeMeta } from "../src/lib/transport/tunnel.js";
import { keyName, parseKeyName, UserKeyVault, validKeyName } from "../src/lib/hub/keyring.js";
import { CloudAccount } from "../src/lib/hub/account.js";
import { browserStorage, containsBytes, createV2Genesis, FakeCourier, FakeKeysHub, RecordingKeyStore } from "./fake-keys-hub.js";
import { fakeMachine, json } from "./fake-machine.js";

async function ukFromRecovery(hub: FakeKeysHub, words: string[], epoch: number, sender: string) {
  const a = await hub.device();
  const rk = await recoverySecret(words.join(" "));
  const keys = await recoveryKeys(rk);
  const blob = fromHex(hub.keyAt(keyName.recovery(epoch, sender, a.chain!.currentRecoveryKey!))!.blob);
  return openFromRecovery(keys.seal, a.chain!, { purpose: "userKey", account: hub.account, sender, recipient: RECOVERY_RECIPIENT, epoch }, blob);
}

test("keyring names are the hub's, and parse back", () => {
  assert.equal(keyName.machine("m-abc", 2, 1), "mk/m-abc/2/1");
  const rsk = new Uint8Array(32).fill(0xab);
  assert.equal(keyName.recovery(3, "d-xyz", rsk), "rk/3/d-xyz/abababababababab");
  // Today's names end with their writer (M2 re-review); older ones parse with none.
  assert.equal(keyName.written("mk/m-abc/2/1", "d-1"), "mk/m-abc/2/1/d-1");
  assert.equal(keyName.written("mk/m-abc/2/1", "d-1", "0a0b"), "mk/m-abc/2/1/d-1.0a0b");
  assert.deepEqual(parseKeyName("mk/m-abc/2/1/d-1"), { kind: "machine", machine: "m-abc", mkEpoch: 2, ukEpoch: 1, base: "mk/m-abc/2/1", writer: "d-1" });
  assert.deepEqual(parseKeyName("mk/m-abc/2/1/d-1.0a0b"), { kind: "machine", machine: "m-abc", mkEpoch: 2, ukEpoch: 1, base: "mk/m-abc/2/1", writer: "d-1" });
  assert.deepEqual(parseKeyName("rk/3/d-xyz/abababababababab/d-xyz"), {
    kind: "recovery",
    ukEpoch: 3,
    sender: "d-xyz",
    tag: "abababababababab",
    base: "rk/3/d-xyz/abababababababab",
    writer: "d-xyz",
  });
  assert.equal(parseKeyName("rk/3/d-xyz/abababababababab/d-other"), null, "a package's sender is its writer");
  assert.deepEqual(parseKeyName("mk/m-abc/2/1"), { kind: "machine", machine: "m-abc", mkEpoch: 2, ukEpoch: 1, base: "mk/m-abc/2/1", writer: null });
  assert.deepEqual(parseKeyName("rk/3/d-xyz/abababababababab"), { kind: "recovery", ukEpoch: 3, sender: "d-xyz", tag: "abababababababab", base: "rk/3/d-xyz/abababababababab", writer: null });
  assert.deepEqual(parseKeyName("rk/3/d-xyz"), { kind: "recovery", ukEpoch: 3, sender: "d-xyz", tag: null, base: "rk/3/d-xyz", writer: null });
  assert.deepEqual(parseKeyName("rk/4294967295/x"), { kind: "recovery", ukEpoch: 4294967295, sender: "x", tag: null, base: "rk/4294967295/x", writer: null });
  for (const bad of ["mk/m/1", "mk/m/x/1", "rk/1", "uk/1", "mk//1/1", "rk/-1/d", "rk/4294967296/x", "mk/m/99999999999/0", "mk/m/0/1e3", "rk/1/d/xyz", "rk/1/d/ab/cd", "mk/m/0/0/", "mk/m/0/0/.x"]) {
    assert.equal(parseKeyName(bad), null, bad);
  }
  assert.ok(validKeyName("mk/m-abc/0/0"));
  assert.ok(!validKeyName("mk/M-ABC/0/0"));
  assert.ok(!validKeyName("mk/../0/0"));
  assert.ok(!validKeyName("x".repeat(129)));
});

test("no raw user or machine key is ever written to the key store", async () => {
  const hub = new FakeKeysHub();
  const store = new RecordingKeyStore();
  const a = await hub.device("tok", store);
  const words = await createV2Genesis(a, true);
  assert.equal(words?.length, 12);
  const machine = await hub.enroll(a);
  const courier = new FakeCourier();
  // Enrolling committed MK epoch 0 and put its blob; it goes to the agent from there.
  const handed = await a.handOverMachineKey(machine.id, courier);
  assert.deepEqual(handed, { mkEpoch: 0, result: { via: "channel", changed: true } });

  const uk = await ukFromRecovery(hub, words!, 0, a.deviceId);
  const mk = fromHex(courier.posted[0]!.key);
  assert.equal(uk.length, 32);
  assert.equal(mk.length, 32);
  assert.ok(store.puts.length > 0);
  for (const { name, value } of store.puts) {
    assert.ok(!containsBytes(value, uk), `UK bytes at rest under ${name}`);
    assert.ok(!containsBytes(value, mk), `MK bytes at rest under ${name}`);
  }
  // What is there: the local wrap key (a CryptoKey), the encrypted UK, its
  // index, the device keys, and the keyring cache (wrapped blobs only).
  const names = new Set(store.puts.map((p) => p.name));
  assert.ok(names.has("local-wrap/v1"));
  assert.ok(names.has(`uk/${hub.account}/0`));
  assert.ok(names.has(`keyring/${hub.account}`));
  assert.ok(![...names].some((n) => /^mk\//.test(n)), "no machine key entries at all");
  const local = await store.get("local-wrap/v1");
  assert.equal((local as CryptoKey).extractable, false);

  // The keyring blob is the MK under UK epoch 0, in exactly its context.
  const blob = fromHex(hub.keyAt("mk/m-1/0/0")!.blob);
  assert.equal(hex(await unwrapUnder(uk, context.machineKeyUnderUserKey(hub.account, "m-1", 0, 0), blob)), hex(mk));
  await assert.rejects(unwrapUnder(uk, context.machineKeyUnderUserKey(hub.account, "m-1", 0, 1), blob), { name: "WrapError" });

  // And the page reads the machine's streams with it (non-extractable).
  const keys = await a.machineKeys("m-1", store);
  assert.deepEqual([...keys.keys()], [0]);
  assert.equal(keys.get(0)!.hkdf.extractable, false);
  assert.equal(hex(await indexStream(keys.get(0)!)), hex(await indexStream(await importMachineKey(mk))));
});

test("a UK epoch at rest opens only for its own account and epoch", async () => {
  const store = new MemoryKeyStore();
  const vault = new UserKeyVault(store, "a-1");
  const raw = crypto.getRandomValues(new Uint8Array(32));
  assert.ok(await vault.put(0, raw));
  assert.equal(await vault.put(0, crypto.getRandomValues(new Uint8Array(32))), false, "an epoch held is kept");
  assert.equal(hex(await vault.withRaw(0, async (b) => b.slice())), hex(raw));
  const key = await vault.key(0);
  assert.equal(key.extractable, false);
  assert.equal(key.algorithm.name, "HKDF");
  // Moved under another account's or epoch's name, it does not open.
  await store.put("uk/a-2/0", await store.get("uk/a-1/0"));
  await store.put("uk-epochs/a-2", [0]);
  await assert.rejects(new UserKeyVault(store, "a-2").key(0));
  await vault.wipe();
  assert.deepEqual(await vault.epochs(), []);
  assert.equal(await store.get("uk/a-1/0"), undefined);
});

test("an MK goes in the channel when the machine is online, else by sealed mailbox", async () => {
  const mk = crypto.getRandomValues(new Uint8Array(32));
  const online = new FakeCourier();
  assert.deepEqual(await deliverMachineKey(online, "m-1", 3, mk, true), { via: "channel", changed: true });
  assert.deepEqual(online.posted, [{ machine: "m-1", epoch: 3, key: hex(mk), reencrypt: true }]);
  assert.equal(online.mailed.length, 0);
  assert.deepEqual(online.waited, [10_000], "waits about ten seconds for the machine");

  const offline = new FakeCourier();
  offline.online = false;
  assert.deepEqual(await deliverMachineKey(offline, "m-1", 3, mk, false), { via: "mailbox", reason: "offline" });
  assert.equal(offline.posted.length, 0);
  assert.deepEqual(offline.mailed, [{ machine: "m-1", epoch: 3, key: hex(mk) }]);

  const broken = new FakeCourier();
  broken.channelThrows = true;
  assert.deepEqual(await deliverMachineKey(broken, "m-1", 3, mk, false), { via: "mailbox", reason: "failed" });
  assert.equal(broken.mailed.length, 1);

  // Why the channel would not open is said as it is: the hub says offline (4404), or the agent wants a fresh attestation.
  const gone = new FakeCourier();
  gone.channelError = new ChannelUnavailable("offline", "the machine is offline");
  assert.deepEqual(await deliverMachineKey(gone, "m-1", 3, mk, false), { via: "mailbox", reason: "offline" });
  const stale = new FakeCourier();
  stale.channelError = new ChannelUnavailable("unconfirmed", "the machine refused the channel");
  assert.deepEqual(await deliverMachineKey(stale, "m-1", 3, mk, false), { via: "mailbox", reason: "unconfirmed" });

  const refused = new FakeCourier();
  refused.channelStatus = 409;
  const r = await deliverMachineKey(refused, "m-1", 3, mk, false);
  assert.equal(r.via, "refused");
  assert.equal(refused.mailed.length, 0, "an agent that refused it in the channel would refuse it by mail too");
});

test("the mailbox fallback is sealed from this device to the agent, which opens it", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device();
  await createV2Genesis(a, false);
  const machine = await hub.enroll(a);
  const mk = crypto.getRandomValues(new Uint8Array(32));
  await mailMachineKey(a.api, a.session.token, a.account, a.deviceId, a.noiseKeys, machine.id, machine.dh.publicKey, 2, mk);
  const mail = hub.mail.find((m) => m.recipient === "m-1")!;
  assert.equal(mail.purpose, 2);
  assert.equal(mail.epoch, 2);
  const opened = await openFrom(machine.dh, a.keys.dhPublic, { purpose: "machineKey", account: a.account, sender: a.deviceId, recipient: "m-1", epoch: 2 }, fromHex(mail.sealed));
  assert.equal(hex(opened), hex(mk));
});

test("issuing a machine key commits it, puts its blob before delivering it, and numbers epochs from the chain", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device();
  await createV2Genesis(a, false);
  await hub.enroll(a);
  assert.equal(a.chain!.latestMachineEpoch("m-1"), 0, "enrolling committed epoch 0");
  // A name for a far epoch in the keyring numbers nothing.
  hub.keys.set("mk/m-1/4000000000/0", { blob: hex(new Uint8Array(60)), updated_ms: 0 });
  await a.keyring.refresh();
  const courier = new FakeCourier();
  courier.online = false;
  const first = await a.issueMachineKey("m-1", courier);
  const second = await a.issueMachineKey("m-1", courier, true);
  assert.equal(first.mkEpoch, 1);
  assert.equal(second.mkEpoch, 2);
  assert.equal(a.chain!.latestMachineEpoch("m-1"), 2);
  assert.deepEqual(
    [...hub.keys.keys()].filter((k) => k.startsWith("mk/") && !k.includes("4000000000")).sort(),
    ["mk/m-1/0/0", "mk/m-1/1/0", "mk/m-1/2/0"].map((base) => `${base}/${a.deviceId}`),
  );
  // The commitment landed before the blob, the blob before the delivery.
  assert.deepEqual(courier.mailed.map((m) => m.epoch), [1, 2]);
  for (const m of courier.mailed) await a.chain!.checkMachineKey("m-1", m.epoch, fromHex(m.key));
  const keys = await a.machineKeys("m-1");
  assert.deepEqual([...keys.keys()].sort(), [0, 1, 2]);
  // The re-encryption the second noted is this test's: every fake hub's account has the same id.
  forgetPendingReencrypts(a.account);
});

test("a re-encryption that could only go by mailbox is noted, and asked again in the next channel", async () => {
  const hub = new FakeKeysHub();
  const a = await hub.device();
  await createV2Genesis(a, false);
  await hub.enroll(a);
  const courier = new FakeCourier();
  courier.channelError = new ChannelUnavailable("unconfirmed", "stale");
  const { mkEpoch, result } = await a.issueMachineKey("m-1", courier, true);
  assert.deepEqual(result, { via: "mailbox", reason: "unconfirmed", pending: true });
  const mailed = courier.mailed[0]!.key;
  // Each noting is told apart from a later one of the same epoch (`noted`).
  assert.deepEqual(
    pendingReencrypts(a.account).map(({ noted, ...p }) => (assert.match(noted ?? "", /^[0-9a-f]{16}$/), p)),
    [{ machine: "m-1", mkEpoch, ukEpoch: 0, mkHash: hex(await machineKeyCommit(a.account, "m-1", mkEpoch, fromHex(mailed))) }],
  );
  assert.equal(hex((await a.machineKeyBytes("m-1", mkEpoch))!), mailed, "the key is read back from the keyring");
  assert.equal(await a.machineKeyBytes("m-1", 9), null);

  // The next channel fails too: kept.
  const asked: unknown[] = [];
  assert.equal(await flushPendingReencrypts(a.account, "m-1", (item) => a.pinnedMachineKey(item), async (body) => (asked.push(body), { status: 503, body: null })), 1);
  assert.equal(pendingReencrypts(a.account).length, 1);
  // Then one answers: asked once with the same key, and cleared.
  await flushPendingReencrypts(a.account, "m-1", (item) => a.pinnedMachineKey(item), async (body) => (asked.push(body), { status: 200, body: { changed: false, reencrypt: true } }));
  assert.deepEqual(asked.at(-1), { epoch: mkEpoch, key: mailed, reencrypt: true });
  assert.deepEqual(pendingReencrypts(a.account), []);
  assert.equal(await flushPendingReencrypts(a.account, "m-1", (item) => a.pinnedMachineKey(item), async () => ({ status: 200, body: null })), 0);

  // Without a re-encryption asked for, nothing is noted.
  courier.channelError = new ChannelUnavailable("offline", "offline");
  const plain = await a.issueMachineKey("m-1", courier, false);
  assert.deepEqual(plain.result, { via: "mailbox", reason: "offline" });
  assert.deepEqual(pendingReencrypts(a.account), []);
});

/** Web Locks as a browser has them, for a runtime without: one queue per name, in this process (until the test ends). */
function withWebLocks(t: TestContext): void {
  const nav = globalThis.navigator as { locks?: unknown } | undefined;
  if (!nav || nav.locks) return;
  const queues = new Map<string, Promise<unknown>>();
  const request = (name: string, work: () => Promise<unknown>) => {
    const run = (queues.get(name) ?? Promise.resolve()).then(() => work());
    queues.set(name, run.catch(() => undefined));
    return run;
  };
  Object.defineProperty(nav, "locks", { value: { request }, configurable: true });
  t.after(() => void delete nav.locks);
}

test("two pages of a browser keeping different user key epochs at once both keep theirs listed", async (t) => {
  withWebLocks(t);
  const store = new MemoryKeyStore();
  // Each page has its own vault over the browser's one store.
  const one = new UserKeyVault(store, "a-1");
  const two = new UserKeyVault(store, "a-1");
  assert.ok(await one.put(0, crypto.getRandomValues(new Uint8Array(32))));
  const [mailed, rotated] = await Promise.all([one.put(1, crypto.getRandomValues(new Uint8Array(32))), two.put(2, crypto.getRandomValues(new Uint8Array(32)))]);
  assert.deepEqual([mailed, rotated], [true, true]);
  assert.deepEqual(await new UserKeyVault(store, "a-1").epochs(), [0, 1, 2], "neither page's epoch is dropped from the list");
});

/** `localStorage` as `storage` until the test ends. */
function withStorage(t: TestContext, storage: Pick<Storage, "getItem" | "setItem" | "removeItem">): void {
  const before = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", { value: storage, configurable: true, writable: true });
  t.after(() => {
    if (before) Object.defineProperty(globalThis, "localStorage", before);
    else delete (globalThis as { localStorage?: unknown }).localStorage;
  });
}

test("a re-encryption noted while the browser's storage will not take it is still the list this page reads, an emptied one too, until storage takes one again", (t) => {
  const kept = new Map<string, string>();
  let full = false;
  const refuse = () => {
    if (full) throw new DOMException("the quota has been exceeded", "QuotaExceededError");
  };
  withStorage(t, {
    getItem: (k) => kept.get(k) ?? null,
    setItem: (k, v) => {
      refuse();
      kept.set(k, v);
    },
    removeItem: (k) => {
      refuse();
      kept.delete(k);
    },
  });
  const account = "a-storage-full";
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  notePendingReencrypt(account, item("m-1", 1));
  // Storage still reads, but takes nothing more.
  full = true;
  notePendingReencrypt(account, item("m-2", 1));
  assert.deepEqual(pendingReencrypts(account).map((p) => p.machine).sort(), ["m-1", "m-2"], "what was noted last, not what storage still holds");
  clearPendingReencrypt(account, item("m-1", 1));
  clearPendingReencrypt(account, item("m-2", 1));
  assert.deepEqual(pendingReencrypts(account), [], "emptied, though storage still holds the older list");
  // Room again: the next one is written, and storage is the list again.
  full = false;
  notePendingReencrypt(account, item("m-3", 2));
  assert.deepEqual(pendingReencrypts(account).map((p) => p.machine), ["m-3"]);
  assert.equal(kept.size, 1);
});

test("two pages of a browser, one whose writes storage refused: what it settles once storage takes writes again leaves the other page's entries", async (t) => {
  const kept = new Map<string, string>();
  let full = false;
  const refuse = () => {
    if (full) throw new DOMException("the quota has been exceeded", "QuotaExceededError");
  };
  withStorage(t, {
    getItem: (k) => kept.get(k) ?? null,
    setItem: (k, v) => {
      refuse();
      kept.set(k, v);
    },
    removeItem: (k) => {
      refuse();
      kept.delete(k);
    },
  });
  // Each page its own copy of the module (its own memory), over the browser's one storage.
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=one");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=two");
  const account = "a-two-pages";
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  // Storage full: the first page's entry is noted in its memory only.
  full = true;
  one.notePendingReencrypt(account, item("m-1", 1));
  assert.deepEqual(machines(one), ["m-1@1"]);
  // Room again: the other page notes its own, and a newer epoch for m-1.
  full = false;
  two.notePendingReencrypt(account, item("m-2", 1));
  assert.deepEqual(machines(one), ["m-1@1", "m-2@1"], "the first page reads the other's entry too");
  // The first page's re-encryption went through: it clears its own, and the other's stays.
  one.clearPendingReencrypt(account, item("m-1", 1));
  assert.deepEqual(machines(two), ["m-2@1"], "the other page's entry is not wiped");
  assert.deepEqual(machines(one), ["m-2@1"]);
  // Full again: the first page clears m-1 at epoch 1 while the other noted epoch 2 for it — only the exact epoch goes.
  two.notePendingReencrypt(account, item("m-1", 2));
  full = true;
  one.notePendingReencrypt(account, item("m-3", 1));
  one.clearPendingReencrypt(account, item("m-1", 1));
  assert.deepEqual(machines(one), ["m-1@2", "m-2@1", "m-3@1"]);
  full = false;
  one.clearPendingReencrypt(account, item("m-3", 1));
  assert.deepEqual(machines(two), ["m-1@2", "m-2@1"], "written at last: nothing of the other page's lost");
  // Cleared everywhere: then storage holds nothing.
  two.clearPendingReencrypt(account, item("m-1", 2));
  two.clearPendingReencrypt(account, item("m-2", 1));
  assert.deepEqual([machines(one), machines(two)], [[], []]);
  assert.equal(kept.size, 0);
});

test("two pages of a browser: an entry one noted while storage refused writes never takes the place of a newer epoch the other wrote since, and both pages' entries stay", async (t) => {
  const kept = new Map<string, string>();
  let full = false;
  const refuse = () => {
    if (full) throw new DOMException("the quota has been exceeded", "QuotaExceededError");
  };
  withStorage(t, {
    getItem: (k) => kept.get(k) ?? null,
    setItem: (k, v) => {
      refuse();
      kept.set(k, v);
    },
    removeItem: (k) => {
      refuse();
      kept.delete(k);
    },
  });
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=three");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=four");
  const account = "a-newer-epoch";
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  // Storage full: the first page notes m-1 at epoch 1 in its memory only. Room again: the other page writes epoch 2.
  full = true;
  one.notePendingReencrypt(account, item("m-1", 1));
  full = false;
  two.notePendingReencrypt(account, item("m-1", 2));
  assert.deepEqual(machines(one), ["m-1@2"], "the newer epoch, whichever page noted it");
  // The first page writes again (another machine's): the newer epoch stays, beside its own.
  one.notePendingReencrypt(account, item("m-2", 1));
  assert.deepEqual(machines(two), ["m-1@2", "m-2@1"]);
});

test("two pages of a browser: a forget while storage refused writes hides what was noted before it, not what the other page notes after", async (t) => {
  const kept = new Map<string, string>();
  let full = false;
  const refuse = () => {
    if (full) throw new DOMException("the quota has been exceeded", "QuotaExceededError");
  };
  withStorage(t, {
    getItem: (k) => kept.get(k) ?? null,
    setItem: (k, v) => {
      refuse();
      kept.set(k, v);
    },
    removeItem: (k) => {
      refuse();
      kept.delete(k);
    },
  });
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=five");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=six");
  const account = "a-forget";
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  two.notePendingReencrypt(account, item("m-1", 1));
  // Full: the first page forgets them all (a wipe), in its memory only.
  full = true;
  one.forgetPendingReencrypts(account);
  assert.deepEqual(machines(one), []);
  // Room again: what the other page notes after the forget is not hidden by it.
  full = false;
  two.notePendingReencrypt(account, item("m-2", 1));
  assert.deepEqual(machines(one), ["m-2@1"], "a forget hides only what was noted before it");
});

/** A browser's storage for a test, refusing writes while `full` is set. */
function fullableStorage(t: TestContext) {
  const kept = new Map<string, string>();
  const state = { kept, full: false };
  const refuse = () => {
    if (state.full) throw new DOMException("the quota has been exceeded", "QuotaExceededError");
  };
  withStorage(t, {
    getItem: (k) => kept.get(k) ?? null,
    setItem: (k, v) => {
      refuse();
      kept.set(k, v);
    },
    removeItem: (k) => {
      refuse();
      kept.delete(k);
    },
  });
  return state;
}

test("two pages of a browser: a clear of the newer epoch takes the older one this page noted while storage refused writes with it — it never comes back", async (t) => {
  const storage = fullableStorage(t);
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=seven");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=eight");
  const account = "a-superseded";
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  // Storage full: the first page notes m-1 at epoch 1 in its memory only. Room again: the other page writes epoch 2.
  storage.full = true;
  one.notePendingReencrypt(account, item("m-1", 1));
  storage.full = false;
  two.notePendingReencrypt(account, item("m-1", 2));
  // Full again: the agent took epoch 2, asked by the first page — the older epoch it noted goes with it.
  storage.full = true;
  one.clearPendingReencrypt(account, item("m-1", 2));
  assert.deepEqual(machines(one), [], "not the older epoch back");
  storage.full = false;
  one.notePendingReencrypt(account, item("m-2", 1));
  assert.deepEqual(machines(two), ["m-2@1"], "nor written back once storage takes writes");
});

/** No Web Locks until the test ends: a page writes its noted list at once. */
function withoutWebLocks(t: TestContext): void {
  const nav = globalThis.navigator as { locks?: unknown } | undefined;
  if (!nav?.locks) return;
  Object.defineProperty(nav, "locks", { value: undefined, configurable: true });
  t.after(() => void delete nav.locks);
}

test("a page whose storage refused the newer epoch it noted, over an older one storage holds: a clear of the newer takes the older too — it never comes back, nor in another page", async (t) => {
  withoutWebLocks(t);
  const storage = fullableStorage(t);
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=older-one");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=older-two");
  const account = "a-older-stored";
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  one.notePendingReencrypt(account, item("m-1", 1));
  assert.deepEqual(machines(two), ["m-1@1"], "epoch 1 stored");
  // Storage full: epoch 2 is noted in this page's memory only, over epoch 1 in storage.
  storage.full = true;
  one.notePendingReencrypt(account, item("m-1", 2));
  assert.deepEqual(machines(one), ["m-1@2"]);
  // The agent took epoch 2: what is noted of epoch 1 goes with it.
  one.clearPendingReencrypt(account, item("m-1", 2));
  assert.deepEqual(machines(one), [], "not epoch 1 back");
  // Room again: the next write takes the clear with it.
  storage.full = false;
  one.notePendingReencrypt(account, item("m-2", 1));
  assert.deepEqual(machines(one), ["m-2@1"]);
  assert.deepEqual(machines(two), ["m-2@1"], "nor in the other page");
});

test("two pages of a browser: a forget or a clear while storage refused writes hides what was there then, not the same epoch the other page notes again after it", async (t) => {
  const storage = fullableStorage(t);
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=nine");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=ten");
  const account = "a-noted-again";
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  two.notePendingReencrypt(account, item("m-1", 1));
  storage.full = true;
  await one.forgetPendingReencrypts(account);
  assert.deepEqual(machines(one), []);
  // Room again: the other page notes the same epoch again (by mailbox, once more).
  storage.full = false;
  two.notePendingReencrypt(account, item("m-1", 1));
  assert.deepEqual(machines(one), ["m-1@1"], "not hidden by the forget");
  storage.full = true;
  one.clearPendingReencrypt(account, item("m-1", 1));
  assert.deepEqual(machines(one), []);
  storage.full = false;
  two.notePendingReencrypt(account, item("m-1", 1));
  assert.deepEqual(machines(one), ["m-1@1"], "nor by the clear");
});

test("two pages of a browser: a page writes the noted list holding the browser's lock, read again in it — another page's read and write of the list never falls between, and both pages' entries stay", async (t) => {
  const storage = fullableStorage(t);
  // Web Locks as the browser's: one holder at a time, the others waiting in turn.
  let tail: Promise<unknown> = Promise.resolve();
  const locks = {
    request<T>(_name: string, _options: unknown, callback: () => T | Promise<T>): Promise<T> {
      const run = tail.then(() => callback());
      tail = run.catch(() => undefined);
      return run;
    },
  };
  Object.defineProperty(globalThis.navigator, "locks", { value: locks, configurable: true });
  t.after(() => delete (globalThis.navigator as { locks?: unknown }).locks);
  const settle = async () => {
    for (let i = 0; i < 5; i++) await new Promise((resolve) => setImmediate(resolve));
  };
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=eleven");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=twelve");
  const account = "a-locked";
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  two.notePendingReencrypt(account, item("m-2", 1));
  await settle();
  const [key] = [...storage.kept.keys()];
  assert.ok(key, "written");
  // Another page reads the list holding the lock, and writes it with its own entry a moment later.
  let release = () => {};
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const other = locks.request("", { mode: "exclusive" }, async () => {
    const list = JSON.parse(storage.kept.get(key)!) as unknown[];
    await gate;
    storage.kept.set(key, JSON.stringify([...list, item("m-3", 1)]));
  });
  await settle();
  // This page notes its own meanwhile: after the other page's read.
  one.notePendingReencrypt(account, item("m-1", 1));
  assert.deepEqual(machines(one), ["m-1@1", "m-2@1"], "this page reads its own at once");
  release();
  await other;
  await settle();
  assert.deepEqual(machines(two), ["m-1@1", "m-2@1", "m-3@1"], "neither page's write lost");
  assert.deepEqual(machines(one), ["m-1@1", "m-2@1", "m-3@1"]);
});

/** Web Locks as the browser's, one holder at a time and the others waiting in turn; `hold` takes the lock (another page holding it) until the function it returns is called. */
function queuedWebLocks(t: TestContext) {
  let tail: Promise<unknown> = Promise.resolve();
  const request = <T>(_name: string, _options: unknown, callback: () => T | Promise<T>): Promise<T> => {
    const run = tail.then(() => callback());
    tail = run.catch(() => undefined);
    return run;
  };
  Object.defineProperty(globalThis.navigator, "locks", { value: { request }, configurable: true });
  t.after(() => delete (globalThis.navigator as { locks?: unknown }).locks);
  return {
    hold(): () => void {
      let release!: () => void;
      const held = new Promise<void>((resolve) => (release = resolve));
      void request("", {}, () => held);
      return release;
    },
  };
}

test("two pages of a browser waiting on the noted list's lock: a forget asked for after the other page noted an entry takes it, not yet written as it was; one asked for before leaves it; an epoch noted again after a clear of it stays", async (t) => {
  fullableStorage(t);
  const locks = queuedWebLocks(t);
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=queued-one");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=queued-two");
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one, account: string) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  // Noted, then forgotten by the other page: in that order in the lock.
  let release = locks.hold();
  one.notePendingReencrypt("a-note-forget", item("m-1", 1));
  const forgetting = two.forgetPendingReencrypts("a-note-forget");
  release();
  await forgetting;
  await settled();
  assert.deepEqual([machines(one, "a-note-forget"), machines(two, "a-note-forget")], [[], []], "the forget took what was noted before it");
  // Forgotten, then noted by the other page.
  release = locks.hold();
  const forgettingFirst = two.forgetPendingReencrypts("a-forget-note");
  one.notePendingReencrypt("a-forget-note", item("m-1", 1));
  release();
  await forgettingFirst;
  await settled();
  assert.deepEqual(machines(two, "a-forget-note"), ["m-1@1"], "what was noted after the forget stays");
  // Cleared, then the same epoch noted again by the other page (by mailbox, once more).
  one.notePendingReencrypt("a-clear-renote", item("m-1", 1));
  await settled();
  release = locks.hold();
  two.clearPendingReencrypt("a-clear-renote", item("m-1", 1));
  one.notePendingReencrypt("a-clear-renote", item("m-1", 1));
  release();
  await settled();
  assert.deepEqual(machines(two, "a-clear-renote"), ["m-1@1"], "noted again after the clear: stays");
});

test("a forget or a clear whose first write storage refused takes, once written, only what it took then: what another page notes meanwhile stays", async (t) => {
  withoutWebLocks(t);
  const storage = fullableStorage(t);
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=retried-one");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=retried-two");
  const item = (machine: string, mkEpoch: number) => ({ machine, mkEpoch, ukEpoch: 0, mkHash: "ab".repeat(32) });
  const machines = (page: typeof one, account: string) => page.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch}`).sort();
  for (const settle of ["a forget", "a clear"] as const) {
    const account = `a-retried-${settle === "a forget" ? "forget" : "clear"}`;
    two.notePendingReencrypt(account, item("m-1", 1));
    storage.full = true;
    if (settle === "a forget") await one.forgetPendingReencrypts(account);
    else one.clearPendingReencrypt(account, item("m-1", 1));
    // Room again: the other page notes another machine's, and the same epoch of m-1 again; then this page's write goes through.
    storage.full = false;
    two.notePendingReencrypt(account, item("m-2", 1));
    two.notePendingReencrypt(account, item("m-1", 1));
    one.notePendingReencrypt(account, item("m-3", 1));
    assert.deepEqual(machines(two, account), ["m-1@1", "m-2@1", "m-3@1"], `${settle}: what was noted after it stays`);
  }
});

test("a re-encryption a page asked for in a channel, the same epoch noted again by another page while the agent answers: once the agent took it, the other page's noting stays", async (t) => {
  withoutWebLocks(t);
  fullableStorage(t);
  const one: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=flushing-one");
  const two: typeof import("../src/lib/hub/deliver.js") = await import("../src/lib/hub/deliver.js?page=flushing-two");
  const account = "a-flush-noted-again";
  const key = crypto.getRandomValues(new Uint8Array(32));
  const noted = { machine: "m-1", mkEpoch: 1, ukEpoch: 0, mkHash: hex(await machineKeyCommit(account, "m-1", 1, key)) };
  one.notePendingReencrypt(account, noted);
  let answer!: (res: { status: number; body: unknown }) => void;
  let posted = false;
  const flushing = one.flushPendingReencrypts(
    account,
    "m-1",
    async () => key.slice(),
    () => {
      posted = true;
      return new Promise((resolve) => (answer = resolve));
    },
  );
  while (!posted) await new Promise((resolve) => setImmediate(resolve));
  // Another page sends the key by mailbox once more, and notes the same epoch again (under a newer user key epoch).
  two.notePendingReencrypt(account, { ...noted, ukEpoch: 1 });
  answer({ status: 200, body: {} });
  assert.equal(await flushing, 1);
  assert.deepEqual(
    two.pendingReencrypts(account).map((p) => `${p.machine}@${p.mkEpoch} under ${p.ukEpoch}`),
    ["m-1@1 under 1"],
    "the other page's noting stays",
  );
});

test("a re-encryption asked for again on another channel while a run is under way on one let go of since is asked on it once that run ends — once", async (t) => {
  fullableStorage(t);
  const account = "a-flush-switch";
  const machine = "m-flush";
  const key = new Uint8Array(32).fill(5);
  notePendingReencrypt(account, { machine, mkEpoch: 1, ukEpoch: 0, mkHash: hex(await machineKeyCommit(account, machine, 1, key)) });
  // The first run's key read is held: the channel switches meanwhile.
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  let reads = 0;
  const page = {
    account,
    assertNotForked: () => {},
    pinnedMachineKey: async () => {
      if (reads++ === 0) await held;
      return key.slice();
    },
  };
  // Channel A, let go of (as a bound opener is) once B goes in; then B.
  const a = fakeMachine(() => json(200, {}));
  const b = fakeMachine(() => json(200, {}));
  let up: "a" | "b" = "a";
  const channel = (name: "a" | "b", far: ReturnType<typeof fakeMachine>) => ({
    current: () => up === name,
    open: (kind: PipeKind, meta: PipeMeta) => {
      if (up !== name) throw new Error("the device is no longer open on this page");
      return far.opener.open(kind, meta);
    },
  });
  const flush = new ReencryptFlush(page, machine, () => (up === "a" ? channel("a", a) : channel("b", b)));
  flush.run();
  up = "b";
  // B up (opened, moved): asked for on it, twice, while A's run waits.
  flush.run();
  flush.run();
  release();
  for (let i = 0; i < 100 && pendingReencrypts(account).length; i++) await new Promise((resolve) => setTimeout(resolve, 1));
  assert.equal(a.exchanges.length, 0, "nothing went on A, let go of");
  assert.deepEqual(
    b.exchanges.map((e) => e.meta.path),
    ["/rh/machine-key"],
    "asked on B once A's run ended, once",
  );
  assert.deepEqual(pendingReencrypts(account), [], "and settled");
});

test("an agent key check asked for again while one runs: that one's answer is not told, and the check runs again on what is newest once it ends", async () => {
  const machine = "m-key-check";
  // Each check asks the agent its epoch: answered here, at or past `latest` (current) or before it (behind: no key here to hand over).
  const checks: { latest: number | null; agent: (epoch: number) => void }[] = [];
  let latest: number | null = 1;
  const opts = (at: number | null): AgentKeyCheckOptions => ({
    agentEpoch: () => new Promise((resolve) => checks.push({ latest: at, agent: resolve })),
    keyBytes: async () => null,
    post: async () => ({ status: 200, body: null }),
    live: () => true,
  });
  const ask = (force = false) => keyCheck.run(latest, force, opts(latest));
  // Asked again (as the page does it): on what is newest then.
  const keyCheck = new AgentKeyCheck(machine, () => ask(true));
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  ask(true);
  ask();
  assert.equal(checks.length, 1, "the same epoch, not forced: no second check");
  // A newer epoch while it runs: noted, not checked at once.
  latest = 2;
  ask();
  assert.equal(checks.length, 1);
  checks[0]!.agent(1);
  await settle();
  assert.equal(agentKeyState(machine), undefined, "what the agent said of the older epoch is not told");
  assert.equal(checks.length, 2);
  assert.equal(checks[1]!.latest, 2, "checked again on the newest");
  checks[1]!.agent(0);
  await settle();
  assert.equal(agentKeyState(machine), "behind");
  // The channel opening again while one runs (forced): the same.
  ask(true);
  ask(true);
  checks[2]!.agent(2);
  await settle();
  assert.equal(agentKeyState(machine), "behind", "the answer from before the channel opened again is not told");
  assert.equal(checks.length, 4);
  checks[3]!.agent(2);
  await settle();
  assert.equal(agentKeyState(machine), "current");
  assert.equal(checks.length, 4, "and nothing more is asked");
});

test("an agent key check hands a key over and is told only on the channel it began on, and while it is live", async () => {
  const machine = "m-key-channel";
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  const posts: number[] = [];
  let key!: (bytes: Uint8Array | null) => void;
  let live = true;
  const opts: AgentKeyCheckOptions = {
    agentEpoch: async () => 0,
    keyBytes: () => new Promise((resolve) => (key = resolve)),
    post: async (body) => {
      posts.push(body.epoch);
      return { status: 200, body: null };
    },
    live: () => live,
  };
  const keyCheck = new AgentKeyCheck(machine, () => undefined);
  // The key is slow to read; the channel goes meanwhile (let go of, moved).
  keyCheck.run(1, true, opts);
  await settle();
  keyCheck.newChannel();
  key(new Uint8Array(32));
  await settle();
  assert.deepEqual(posts, [], "nothing posted on a channel since let go of");
  assert.equal(agentKeyState(machine), undefined, "and nothing told");
  // On the same channel, but no longer live (the page let the machine go): the same.
  keyCheck.run(1, true, opts);
  await settle();
  live = false;
  key(new Uint8Array(32));
  await settle();
  assert.deepEqual(posts, []);
  assert.equal(agentKeyState(machine), undefined);
  // Live, on its channel: handed over, and told.
  live = true;
  keyCheck.run(1, true, opts);
  await settle();
  key(new Uint8Array(32));
  await settle();
  assert.deepEqual(posts, [1]);
  assert.equal(agentKeyState(machine), "updated");
});

test("an agent key check that found no key here to hand over checks again once the key is held — once", async () => {
  const machine = "m-key-later";
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  let held = false;
  let asked = 0;
  const posts: number[] = [];
  const opts: AgentKeyCheckOptions = {
    agentEpoch: async () => {
      asked++;
      return posts.length ? 1 : 0;
    },
    keyBytes: async () => (held ? new Uint8Array(32) : null),
    post: async (body) => {
      posts.push(body.epoch);
      return { status: 200, body: null };
    },
    live: () => true,
  };
  const keyCheck = new AgentKeyCheck(machine, () => undefined);
  // The chain names epoch 1 before this device holds its key.
  keyCheck.run(1, true, opts);
  await settle();
  assert.equal(agentKeyState(machine), "behind");
  // Asked again on the same epoch with the key still missing: no new check of the agent.
  keyCheck.run(1, false, opts);
  await settle();
  assert.equal(asked, 1);
  // The key comes: the next ask checks again, and hands it over.
  held = true;
  keyCheck.run(1, false, opts);
  await settle();
  await settle();
  assert.deepEqual(posts, [1]);
  assert.equal(agentKeyState(machine), "updated");
  // Checked: asked again on the same epoch, nothing more.
  keyCheck.run(1, false, opts);
  await settle();
  assert.equal(asked, 2);
});

/** An agent behind on epoch 1, and its key here read by hand (`reads`): each read answered with `answer`. */
function keyLater(machine: string) {
  const reads: ((key: Uint8Array | null | Error) => void)[] = [];
  const posts: number[] = [];
  const opts: AgentKeyCheckOptions = {
    agentEpoch: async () => (posts.length ? 1 : 0),
    keyBytes: () =>
      new Promise<Uint8Array | null>((resolve, reject) => reads.push((key) => (key instanceof Error ? reject(key) : resolve(key)))),
    post: async (body) => {
      posts.push(body.epoch);
      return { status: 200, body: null };
    },
    live: () => true,
  };
  return { keyCheck: new AgentKeyCheck(machine, () => undefined), opts, reads, posts };
}
const settled = async () => {
  for (let i = 0; i < 5; i++) await new Promise((resolve) => setImmediate(resolve));
};

test("an agent key check: the key coming while the check still reads it (its read finds none) is looked for once more, and handed over", async () => {
  const { keyCheck, opts, reads, posts } = keyLater("m-key-meanwhile");
  keyCheck.run(1, true, opts);
  await settled();
  assert.equal(reads.length, 1, "the check reads the key");
  // The key is stored now, and the page asks again — before that read, made earlier, says there was none.
  keyCheck.run(1, false, opts);
  reads[0]!(null);
  await settled();
  assert.equal(reads.length, 2, "looked for once more");
  reads[1]!(new Uint8Array(32));
  await settled();
  assert.equal(reads.length, 3, "found: the agent checked again, the key read to hand over");
  reads[2]!(new Uint8Array(32));
  await settled();
  assert.deepEqual(posts, [1]);
  assert.equal(agentKeyState("m-key-meanwhile"), "updated");
});

test("an agent key check: asks while a look for the missing key runs make one more look once it ends, however many", async () => {
  const { keyCheck, opts, reads, posts } = keyLater("m-key-probes");
  keyCheck.run(1, true, opts);
  await settled();
  reads[0]!(null);
  await settled();
  assert.equal(agentKeyState("m-key-probes"), "behind");
  // A look for it (the account changed), and two more asks while it runs.
  keyCheck.run(1, false, opts);
  await settled();
  assert.equal(reads.length, 2);
  keyCheck.run(1, false, opts);
  keyCheck.run(1, false, opts);
  reads[1]!(null);
  await settled();
  assert.equal(reads.length, 3, "one more look, not two");
  reads[2]!(new Uint8Array(32));
  await settled();
  reads[3]!(new Uint8Array(32));
  await settled();
  assert.deepEqual(posts, [1]);
});

/** An agent behind on every epoch until handed one, and the keys here read by hand (`reads`, each with the epoch read). */
function keysLater(machine: string) {
  const reads: { epoch: number; answer: (key: Uint8Array | null) => void }[] = [];
  const posts: number[] = [];
  const opts: AgentKeyCheckOptions = {
    agentEpoch: async () => posts.at(-1) ?? 0,
    keyBytes: (epoch) => new Promise<Uint8Array | null>((resolve) => reads.push({ epoch, answer: resolve })),
    post: async (body) => {
      posts.push(body.epoch);
      return { status: 200, body: null };
    },
    live: () => true,
  };
  return { keyCheck: new AgentKeyCheck(machine, () => undefined), opts, reads, posts };
}

test("an agent key check: a look for an older epoch's missing key still under way neither holds up nor takes the look asked for the newer check's, whichever ends first", async () => {
  for (const first of ["newer", "older"] as const) {
    const machine = `m-key-overlap-${first}`;
    const { keyCheck, opts, reads, posts } = keysLater(machine);
    keyCheck.run(1, true, opts);
    await settled();
    reads[0]!.answer(null);
    await settled();
    // A look for epoch 1's key (the account changed), slow; meanwhile the chain names epoch 2.
    keyCheck.run(1, false, opts);
    await settled();
    keyCheck.run(2, false, opts);
    await settled();
    assert.deepEqual(
      reads.map((r) => r.epoch),
      [1, 1, 2],
      "epoch 2 checked beside the look for epoch 1's key",
    );
    // Asked again while epoch 2's key is read: it may come meanwhile.
    keyCheck.run(2, false, opts);
    const [, older, newer] = reads;
    if (first === "newer") {
      newer!.answer(null);
      await settled();
      older!.answer(null);
    } else {
      older!.answer(null);
      await settled();
      newer!.answer(null);
    }
    await settled();
    assert.deepEqual(
      reads.slice(3).map((r) => r.epoch),
      [2],
      `the ${first} read ending first: epoch 2's key looked for once more`,
    );
    reads[3]!.answer(new Uint8Array(32));
    await settled();
    reads[4]!.answer(new Uint8Array(32));
    await settled();
    assert.deepEqual(posts, [2]);
    assert.equal(agentKeyState(machine), "updated");
  }
});

test("an agent key check: a key that could not be read is looked for again when the page next asks", async () => {
  const { keyCheck, opts, reads, posts } = keyLater("m-key-unread");
  keyCheck.run(1, true, opts);
  await settled();
  reads[0]!(new Error("the key store did not answer"));
  await settled();
  assert.equal(agentKeyState("m-key-unread"), "behind");
  keyCheck.run(1, false, opts);
  await settled();
  assert.equal(reads.length, 2, "looked for again");
  reads[1]!(new Uint8Array(32));
  await settled();
  reads[2]!(new Uint8Array(32));
  await settled();
  assert.deepEqual(posts, [1]);
});
