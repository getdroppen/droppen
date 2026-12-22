// Key delivery bookkeeping when auxiliary steps fail or race:
// - mailbox receive refreshes the keyring and notifies listeners even if
//   acknowledging the mail fails or a previously stored key is redelivered
//   (never once the account or mailbox has stopped, and never if storing fails);
// - pending re-encryption notes read from the in-memory copy after a storage
//   write failure, including empty clears, until disk persistence succeeds again;
// - agent key checks started before a newer machine key epoch arrives discard
//   their stale result and re-run for the latest epoch once the in-flight check
//   settles (never after the machine is disposed or the account stopped).
import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient } from "@tanstack/react-query";
import { hex, machineKeyCommit, MemoryKeyStore } from "../src/lib/e2e/index.js";
import type { CloudAccount } from "../src/lib/hub/account.js";
import { AccountStopped } from "../src/lib/hub/account/gate.js";
import {
  agentKeyState,
  clearPendingReencrypt,
  flushPendingReencrypts,
  forgetPendingReencrypts,
  notePendingReencrypt,
  onAgentKeyState,
  type PendingReencrypt,
  pendingReencrypts,
} from "../src/lib/hub/deliver.js";
import type { Pipe, PipeKind, PipeMessage, PipeMeta } from "../src/lib/transport/tunnel.js";
import { HubMachine } from "../src/features/cloud/hub-shell.js";
import { createV2Genesis, FakeCourier, FakeKeysHub, pairBrowser } from "./fake-keys-hub.js";
import { until } from "./stream-fixtures.js";

/** A v3 account with admin `a`, host `m-1`, and non-admin browser `b`. */
async function setupV3() {
  const hub = new FakeKeysHub();
  hub.chainV3Mode = "write";
  const a = await hub.device("tok");
  await createV2Genesis(a, true);
  await hub.enroll(a, "m-1");
  await a.upgradeToV3({ writable: true });
  const b = await pairBrowser(hub, a, { admin: false });
  await a.sync();
  return { hub, a, b };
}

/** `a` lets `ids` control host `m-1` (mails them its machine key). */
async function admit(a: CloudAccount, ...ids: string[]): Promise<void> {
  const now = a.chain!.acceptPolicy("m-1");
  await a.setAccept("m-1", { type: "devices", ids: [...(now.type === "devices" ? now.ids : []), ...ids] });
}

test("receiveMail refreshes keyring and emits even when ackMail throws after storing a user key", async () => {
  const { hub, a } = await setupV3();
  const d = await pairBrowser(hub, a, { admin: true });
  await d.receiveMail();
  const x = await pairBrowser(hub, a, { admin: true });
  await a.sync();
  const report = await a.removeDevice(x.deviceId, new FakeCourier());
  const ukEpoch = report.ukEpoch!;
  const mkEpoch = report.machines[0]!.mkEpoch;
  const blobBase = `mk/m-1/${mkEpoch}/${ukEpoch}`;
  assert.ok(hub.mail.some((m) => m.recipient === d.deviceId), "new user key is in d's mailbox");

  // Sync d's chain ahead of receiving mail so d knows the new epoch exists, while its keyring cache is still stale.
  await d.sync();
  assert.equal(d.keyring.byBase(blobBase).length, 0, "keyring cache does not have the new blob yet");

  let emits = 0;
  const off = d.onChange(() => emits++);
  hub.gate = async (request) => {
    if (request.startsWith("DELETE /v1/mailbox/")) throw new Error("transient ack failure");
  };

  await assert.rejects(d.receiveMail(), /transient ack failure/);
  off();

  assert.ok((await d.vault.epochs()).includes(ukEpoch), "the user key was committed before ackMail");
  assert.ok(d.keyring.byBase(blobBase).length > 0, "keyring was refreshed despite ackMail failing");
  assert.ok(emits > 0, "account listeners were notified despite ackMail failing");
});

test("receiveMail refreshes keyring and emits when a previously stored user key is redelivered", async () => {
  const { hub, a } = await setupV3();
  const d = await pairBrowser(hub, a, { admin: true });
  await d.receiveMail();
  const x = await pairBrowser(hub, a, { admin: true });
  await a.sync();
  const report = await a.removeDevice(x.deviceId, new FakeCourier());
  const ukEpoch = report.ukEpoch!;
  const mkEpoch = report.machines[0]!.mkEpoch;
  const blobBase = `mk/m-1/${mkEpoch}/${ukEpoch}`;
  await d.sync();

  // First try: ackMail and keyring refresh both fail (network drop right after local commit).
  let networkDown = true;
  hub.gate = async (request) => {
    if (networkDown && (request.startsWith("DELETE /v1/mailbox/") || request === "GET /v1/keys")) {
      throw new Error("network down");
    }
  };
  await assert.rejects(d.receiveMail(), /network down/);
  assert.ok((await d.vault.epochs()).includes(ukEpoch), "user key committed locally");
  assert.equal(d.keyring.byBase(blobBase).length, 0, "keyring refresh could not complete while network was down");

  // Network recovers: mail is still unacknowledged and gets redelivered, so vault.put returns false.
  networkDown = false;
  let emits = 0;
  const off = d.onChange(() => emits++);
  const fresh = await d.receiveMail();
  off();

  assert.equal(fresh, 0, "already-stored key is not counted as newly added");
  assert.ok(d.keyring.byBase(blobBase).length > 0, "keyring refreshed on redelivery");
  assert.ok(emits > 0, "listeners notified on redelivery");
  assert.equal(
    hub.mail.filter((m) => m.recipient === d.deviceId).length,
    0,
    "mail was acknowledged on redelivery",
  );
});

test("receiveMail emits when ackMail throws after storing a host key", async () => {
  const { hub, a, b } = await setupV3();
  await admit(a, b.deviceId);
  await b.sync();
  assert.ok(hub.mail.some((m) => m.recipient === b.deviceId), "host key is in b's mailbox");

  let emits = 0;
  const off = b.onChange(() => emits++);
  hub.gate = async (request) => {
    if (request.startsWith("DELETE /v1/mailbox/")) throw new Error("transient ack failure");
  };

  await assert.rejects(b.receiveMail(), /transient ack failure/);
  off();

  assert.ok(await b.hostKeys.has("m-1", 0), "host key was stored before ackMail");
  assert.ok(emits > 0, "listeners notified despite ackMail failure");
});

test("receiveMail does not refresh keyring or emit when the mailbox stops during ackMail", async () => {
  const { hub, a } = await setupV3();
  const d = await pairBrowser(hub, a, { admin: true });
  await d.receiveMail();
  const x = await pairBrowser(hub, a, { admin: true });
  await a.sync();
  await a.removeDevice(x.deviceId, new FakeCourier());
  await d.sync();

  let releaseAck!: () => void;
  let ackHeld = false;
  const afterStop: string[] = [];
  let stopped = false;
  hub.gate = async (request) => {
    if (stopped) afterStop.push(request);
    if (request.startsWith("DELETE /v1/mailbox/") && !ackHeld) {
      ackHeld = true;
      await new Promise<void>((resolve) => (releaseAck = resolve));
    }
  };

  let emits = 0;
  const off = d.onChange(() => emits++);
  const receiving = d.receiveMail().then(
    (n) => n,
    (error: unknown) => error,
  );
  await until(() => ackHeld, "ackMail reached the hub");
  stopped = true;
  d.life.mail.stop();
  releaseAck();
  const outcome = await receiving;
  off();

  assert.ok(outcome instanceof AccountStopped, String(outcome));
  assert.deepEqual(afterStop, [], "no outbound keyring refresh after mailbox stopped");
  assert.equal(emits, 0, "no emit after mailbox stopped");
});

test("receiveMail does not emit when the account stops while the finally keyring refresh is in flight", async () => {
  const { hub, a } = await setupV3();
  const d = await pairBrowser(hub, a, { admin: true });
  await d.receiveMail();
  const x = await pairBrowser(hub, a, { admin: true });
  await a.sync();
  await a.removeDevice(x.deviceId, new FakeCourier());
  await d.sync();

  let releaseKeys!: () => void;
  let keysHeld = false;
  let stopped = false;
  const afterStop: string[] = [];
  hub.gate = async (request) => {
    if (stopped) afterStop.push(request);
    if (request.startsWith("DELETE /v1/mailbox/")) throw new Error("transient ack failure");
    if (request === "GET /v1/keys" && !keysHeld) {
      keysHeld = true;
      await new Promise<void>((resolve) => (releaseKeys = resolve));
    }
  };

  let emits = 0;
  const off = d.onChange(() => emits++);
  const receiving = d.receiveMail().then(
    (n) => n,
    (error: unknown) => error,
  );
  await until(() => keysHeld, "keyring refresh reached the hub");
  stopped = true;
  d.life.stop();
  releaseKeys();
  const outcome = await receiving;
  off();

  assert.ok(outcome instanceof Error && /transient ack failure/.test(outcome.message), String(outcome));
  assert.deepEqual(afterStop, [], "no outbound request after account stopped");
  assert.equal(emits, 0, "no emit after account stopped during refresh");
});

test("receiveMail neither acks nor emits when storing a user key fails", async () => {
  const { hub, a } = await setupV3();
  const d = await pairBrowser(hub, a, { admin: true });
  await d.receiveMail();
  const x = await pairBrowser(hub, a, { admin: true });
  await a.sync();
  await a.removeDevice(x.deviceId, new FakeCourier());
  await d.sync();

  const seen: string[] = [];
  hub.gate = async (request) => {
    seen.push(request);
  };
  let emits = 0;
  const off = d.onChange(() => emits++);
  const origPut = d.vault.put.bind(d.vault);
  d.vault.put = async () => {
    throw new Error("simulated commit failure");
  };
  try {
    await assert.rejects(d.receiveMail(), /simulated commit failure/);
  } finally {
    d.vault.put = origPut;
    off();
  }

  assert.deepEqual(
    seen.filter((r) => r.startsWith("DELETE /v1/mailbox/") || r === "GET /v1/keys"),
    [],
    "commit failure never acks mail or refreshes keyring",
  );
  assert.equal(emits, 0, "commit failure never emits");
});

/** Install a controllable `globalThis.localStorage` for the duration of a test. */
function withMockLocalStorage(
  t: test.TestContext,
  opts: { failSet?: () => boolean; failRemove?: () => boolean } = {},
) {
  const prev = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const disk = new Map<string, string>();
  const mock: Storage = {
    get length() {
      return disk.size;
    },
    clear() {
      disk.clear();
    },
    key(i: number) {
      return [...disk.keys()][i] ?? null;
    },
    getItem(k: string) {
      return disk.get(k) ?? null;
    },
    setItem(k: string, v: string) {
      if (opts.failSet?.()) throw new DOMException("quota exceeded", "QuotaExceededError");
      disk.set(k, v);
    },
    removeItem(k: string) {
      if (opts.failRemove?.()) throw new DOMException("read only", "SecurityError");
      disk.delete(k);
    },
  };
  Object.defineProperty(globalThis, "localStorage", { value: mock, configurable: true, writable: true });
  t.after(() => {
    if (prev) Object.defineProperty(globalThis, "localStorage", prev);
    else delete (globalThis as { localStorage?: unknown }).localStorage;
  });
  return { disk };
}

test("pendingReencrypts reads and flushes the in-memory copy when localStorage writes throw", async (t) => {
  let failSet = true;
  let failRemove = false;
  const { disk } = withMockLocalStorage(t, { failSet: () => failSet, failRemove: () => failRemove });
  const acct = `acct-quota-${Date.now()}`;
  const mk = new Uint8Array(32).fill(0x42);
  const mkHash = hex(await machineKeyCommit(acct, "m-1", 1, mk));
  const item: PendingReencrypt = { machine: "m-1", mkEpoch: 1, ukEpoch: 1, mkHash };
  t.after(() => {
    failSet = false;
    failRemove = false;
    forgetPendingReencrypts(acct);
  });

  // Disk is readable (empty), but setItem throws QuotaExceededError.
  notePendingReencrypt(acct, item);
  assert.equal(disk.size, 0, "nothing landed on disk");
  assert.deepEqual(pendingReencrypts(acct), [item], "reads see the in-memory fallback");

  // Flushing on reconnect finds the pending item and posts reencrypt: true.
  const posted: { epoch: number; key: string; reencrypt: boolean }[] = [];
  const asked = await flushPendingReencrypts(
    acct,
    "m-1",
    async () => mk.slice(),
    async (body) => {
      posted.push(body);
      return { status: 200, body: { changed: true } };
    },
  );
  assert.equal(asked, 1);
  assert.deepEqual(posted, [{ epoch: 1, key: hex(mk), reencrypt: true }]);
  assert.deepEqual(pendingReencrypts(acct), [], "cleared after agent accepted re-encryption");
});

test("pendingReencrypts honors an in-memory clear when removeItem throws, and returns to disk once writes recover", async (t) => {
  let failSet = false;
  let failRemove = false;
  const { disk } = withMockLocalStorage(t, { failSet: () => failSet, failRemove: () => failRemove });
  const acct = `acct-clear-${Date.now()}`;
  const item1: PendingReencrypt = { machine: "m-1", mkEpoch: 1, ukEpoch: 0, mkHash: "a".repeat(64) };
  const item2: PendingReencrypt = { machine: "m-2", mkEpoch: 2, ukEpoch: 0, mkHash: "b".repeat(64) };
  t.after(() => {
    failSet = false;
    failRemove = false;
    forgetPendingReencrypts(acct);
  });

  // Seed disk with item1 while writes succeed.
  notePendingReencrypt(acct, item1);
  assert.deepEqual(pendingReencrypts(acct), [item1]);
  assert.equal(disk.size, 1);

  // Now removeItem throws: clearing item1 must shadow stale disk data with an empty list.
  failRemove = true;
  clearPendingReencrypt(acct, item1);
  assert.equal(disk.size, 1, "stale entry still sits on disk");
  assert.deepEqual(pendingReencrypts(acct), [], "in-memory empty list overrides stale disk");

  // Once writes succeed again, persisting item2 clears the memory override so disk is authoritative again.
  failRemove = false;
  notePendingReencrypt(acct, item2);
  assert.deepEqual(pendingReencrypts(acct), [item2]);
  disk.clear();
  assert.deepEqual(pendingReencrypts(acct), [], "disk is authoritative again after a successful write");
});

test("notePendingReencrypt writes neither disk nor memory once the account stopped", (t) => {
  withMockLocalStorage(t, { failSet: () => true });
  const acct = `acct-stopped-${Date.now()}`;
  const item: PendingReencrypt = { machine: "m-1", mkEpoch: 1, ukEpoch: 0, mkHash: "c".repeat(64) };
  t.after(() => forgetPendingReencrypts(acct));

  notePendingReencrypt(acct, item, { stopped: true });
  assert.deepEqual(pendingReencrypts(acct), [], "stopped account writes nothing to memory fallback");
});

/** Build a `Pipe` that answers an RPC request with JSON once `respond` resolves. */
function rpcPipe(
  onRequest: (bodyText: string) => Promise<{ status: number; body: unknown }>,
): Pipe {
  const chunks: Uint8Array[] = [];
  let closed = false;
  const pipe: Pipe = {
    onmessage: null,
    onclose: null,
    send(msg: PipeMessage) {
      if (closed) return;
      if (msg.kind === "binary") chunks.push(msg.data);
      if (msg.kind === "end") {
        const total = chunks.reduce((n, c) => n + c.length, 0);
        const buf = new Uint8Array(total);
        let offset = 0;
        for (const c of chunks) {
          buf.set(c, offset);
          offset += c.length;
        }
        const text = new TextDecoder().decode(buf);
        void onRequest(text).then(
          (res) => {
            if (closed) return;
            pipe.onmessage?.({ kind: "head", status: res.status, headers: [["content-type", "application/json"]] });
            pipe.onmessage?.({ kind: "binary", data: new TextEncoder().encode(JSON.stringify(res.body)) });
            closed = true;
            pipe.onclose?.(0);
          },
          () => {
            if (closed) return;
            closed = true;
            pipe.onclose?.(1011);
          },
        );
      }
    },
    close() {
      closed = true;
    },
  };
  return pipe;
}

/** A real `HubMachine` wired to stubbed account/link/relays and a controllable open channel RPC handler. */
function makeRecheckMachine(
  t: test.TestContext,
  machineKey: string,
  opts: {
    initialEpoch: number | null;
    keyBytes: (epoch: number) => Promise<Uint8Array | null>;
    handleRpc: (meta: PipeMeta, bodyText: string) => Promise<{ status: number; body: unknown }>;
  },
) {
  let latestEpoch = opts.initialEpoch;
  const accountListeners = new Set<() => void>();
  const life = { stopped: false, signal: new AbortController().signal };
  const account = {
    account: `a-recheck-${machineKey}`,
    deviceId: "d-admin",
    isAdmin: true,
    session: { token: "tok" },
    life,
    chain: {
      latestMachineEpoch: (id: string) => (id === machineKey ? latestEpoch : null),
      hosts: () => [{ info: { id: machineKey }, status: { type: "active" } }],
    },
    machine: () => undefined,
    machineKeys: async () => new Map(),
    machineKeyBytes: async (id: string, epoch: number) => (id === machineKey ? opts.keyBytes(epoch) : null),
    pinnedMachineKey: async () => null,
    refreshKeys: async () => undefined,
    assertNotForked: () => undefined,
    onChange: (fn: () => void) => {
      accountListeners.add(fn);
      return () => void accountListeners.delete(fn);
    },
  };
  const link = {
    state: "open",
    presence: new Map<string, { state: string }>([[machineKey, { state: "online" }]]),
    presenceFresh: true,
    carriesChannels: true,
    onPresence: () => () => undefined,
    onState: () => () => undefined,
    onControl: () => () => undefined,
    onStream: () => () => undefined,
    sendControl: () => true,
  };
  const relays = {
    online: () => false,
    onChange: () => () => undefined,
  };
  const machine = new HubMachine(machineKey, {
    api: {} as never,
    account: account as never,
    link: link as never,
    relays: relays as never,
    store: new MemoryKeyStore(),
    queryClient: new QueryClient(),
  });
  t.after(() => machine.dispose());

  // Make the channel look open and route its RPC pipes to our test handler.
  machine.channel.status = "open";
  machine.channel.open = (_kind: PipeKind, meta: PipeMeta) => rpcPipe((bodyText) => opts.handleRpc(meta, bodyText));

  return {
    machine,
    life,
    setLatestEpoch(epoch: number | null) {
      latestEpoch = epoch;
      for (const fn of [...accountListeners]) fn();
    },
  };
}

test("HubMachine.recheckKey discards a stale result and rechecks when a new epoch arrives during checking", async (t) => {
  const machineKey = `m-recheck-epoch-${Date.now()}`;
  const mk1 = new Uint8Array(32).fill(0x77);
  let infoCalls = 0;
  let releaseFirstInfo!: () => void;
  let markFirstInfo!: () => void;
  const firstInfoReady = new Promise<void>((resolve) => (markFirstInfo = resolve));

  const posted: { epoch: number; key: string; reencrypt: boolean }[] = [];
  const { machine, setLatestEpoch } = makeRecheckMachine(t, machineKey, {
    initialEpoch: 0,
    keyBytes: async (epoch) => (epoch === 1 ? mk1.slice() : null),
    handleRpc: async (meta, bodyText) => {
      if (meta.method === "GET" && meta.path === "/rh/info") {
        infoCalls++;
        if (infoCalls === 1) {
          markFirstInfo();
          await new Promise<void>((resolve) => (releaseFirstInfo = resolve));
        }
        return { status: 200, body: { mkEpoch: 0 } };
      }
      if (meta.method === "POST" && meta.path === "/rh/machine-key") {
        posted.push(JSON.parse(bodyText) as { epoch: number; key: string; reencrypt: boolean });
        return { status: 200, body: { changed: true } };
      }
      throw new Error(`unexpected RPC: ${meta.method} ${meta.path}`);
    },
  });

  const states: string[] = [];
  const off = onAgentKeyState(() => {
    const s = agentKeyState(machineKey);
    if (s) states.push(s);
  });
  t.after(off);

  // Start check at epoch 0.
  machine.recheckKey(true);
  await firstInfoReady;

  // Epoch 1 lands on the chain while GET /rh/info for epoch 0 is still in flight.
  setLatestEpoch(1);

  // First GET /rh/info returns { mkEpoch: 0 }.
  releaseFirstInfo();

  await until(() => posted.length === 1 && agentKeyState(machineKey) === "updated", "follow-up check delivered epoch 1", 3_000);
  assert.equal(infoCalls, 2, "a follow-up GET /rh/info ran for the new epoch");
  assert.deepEqual(posted, [{ epoch: 1, key: hex(mk1), reencrypt: false }]);
  assert.deepEqual(states, ["updated"], "stale 'current' for epoch 0 was never published");
});

test("HubMachine.recheckKey honors a forced recheck requested while checking the same epoch", async (t) => {
  const machineKey = `m-recheck-force-${Date.now()}`;
  const mk1 = new Uint8Array(32).fill(0x88);
  let infoCalls = 0;
  let keyCalls = 0;
  let releaseFirstInfo!: () => void;
  let markFirstInfo!: () => void;
  const firstInfoReady = new Promise<void>((resolve) => (markFirstInfo = resolve));

  const posted: { epoch: number; key: string; reencrypt: boolean }[] = [];
  const { machine } = makeRecheckMachine(t, machineKey, {
    initialEpoch: 1,
    keyBytes: async (epoch) => {
      keyCalls++;
      return keyCalls >= 2 && epoch === 1 ? mk1.slice() : null;
    },
    handleRpc: async (meta, bodyText) => {
      if (meta.method === "GET" && meta.path === "/rh/info") {
        infoCalls++;
        if (infoCalls === 1) {
          markFirstInfo();
          await new Promise<void>((resolve) => (releaseFirstInfo = resolve));
        }
        return { status: 200, body: { mkEpoch: 0 } };
      }
      if (meta.method === "POST" && meta.path === "/rh/machine-key") {
        posted.push(JSON.parse(bodyText) as { epoch: number; key: string; reencrypt: boolean });
        return { status: 200, body: { changed: true } };
      }
      throw new Error(`unexpected RPC: ${meta.method} ${meta.path}`);
    },
  });

  const states: string[] = [];
  const off = onAgentKeyState(() => {
    const s = agentKeyState(machineKey);
    if (s) states.push(s);
  });
  t.after(off);

  // Check 1 starts while key bytes are not yet available.
  machine.recheckKey(true);
  await firstInfoReady;

  // A forced recheck (retry or channel reopen) arrives mid-check.
  machine.recheckKey(true);

  releaseFirstInfo();
  await until(() => posted.length === 1 && agentKeyState(machineKey) === "updated", "forced follow-up check delivered epoch 1", 3_000);
  assert.equal(infoCalls, 2);
  assert.deepEqual(states, ["updated"], "stale 'behind' from first check was discarded");
});

test("HubMachine.recheckKey sends no follow-up check and publishes nothing after the account stops", async (t) => {
  const machineKey = `m-recheck-stopped-${Date.now()}`;
  let infoCalls = 0;
  let releaseFirstInfo!: () => void;
  let markFirstInfo!: () => void;
  const firstInfoReady = new Promise<void>((resolve) => (markFirstInfo = resolve));

  const { machine, life, setLatestEpoch } = makeRecheckMachine(t, machineKey, {
    initialEpoch: 0,
    keyBytes: async () => new Uint8Array(32).fill(0x99),
    handleRpc: async (meta) => {
      if (meta.method === "GET" && meta.path === "/rh/info") {
        infoCalls++;
        if (infoCalls === 1) {
          markFirstInfo();
          await new Promise<void>((resolve) => (releaseFirstInfo = resolve));
        }
        return { status: 200, body: { mkEpoch: 0 } };
      }
      throw new Error(`unexpected RPC: ${meta.method} ${meta.path}`);
    },
  });

  const states: string[] = [];
  const off = onAgentKeyState(() => {
    const s = agentKeyState(machineKey);
    if (s) states.push(s);
  });
  t.after(off);

  machine.recheckKey(true);
  await firstInfoReady;

  // New epoch arrives, then the account stops before the in-flight RPC returns.
  setLatestEpoch(1);
  life.stopped = true;
  releaseFirstInfo();

  await new Promise((resolve) => setTimeout(resolve, 40));
  assert.equal(infoCalls, 1, "no follow-up RPC after account stopped");
  assert.deepEqual(states, [], "no state published after account stopped");
});

test("HubMachine.recheckKey publishes nothing when the account stops mid-check with no epoch change", async (t) => {
  const machineKey = `m-recheck-stop-only-${Date.now()}`;
  let infoCalls = 0;
  let releaseFirstInfo!: () => void;
  let markFirstInfo!: () => void;
  const firstInfoReady = new Promise<void>((resolve) => (markFirstInfo = resolve));

  const { machine, life } = makeRecheckMachine(t, machineKey, {
    initialEpoch: 0,
    keyBytes: async () => null,
    handleRpc: async (meta) => {
      if (meta.method === "GET" && meta.path === "/rh/info") {
        infoCalls++;
        if (infoCalls === 1) {
          markFirstInfo();
          await new Promise<void>((resolve) => (releaseFirstInfo = resolve));
        }
        return { status: 200, body: { mkEpoch: 0 } };
      }
      throw new Error(`unexpected RPC: ${meta.method} ${meta.path}`);
    },
  });

  const states: string[] = [];
  const off = onAgentKeyState(() => {
    const s = agentKeyState(machineKey);
    if (s) states.push(s);
  });
  t.after(off);

  machine.recheckKey(true);
  await firstInfoReady;

  // Only the account stops mid-check; epoch stays unchanged and nothing else is pending.
  life.stopped = true;
  releaseFirstInfo();

  await new Promise((resolve) => setTimeout(resolve, 40));
  assert.equal(infoCalls, 1, "no follow-up RPC after account stopped");
  assert.deepEqual(states, [], "no state published after account stopped");
});
