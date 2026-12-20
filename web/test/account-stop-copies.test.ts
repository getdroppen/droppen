// The offline copies an account's pages write (`lib/hub/mirror.ts`,
// `lib/hub/machine-status.ts`) stop with the account (`gatedTransact`): a copy
// being written as the account stops is not written — not when a refusal or a
// fork stops it and nothing is wiped, nor across a sign-out, between its stop
// and the clearing of the device's copies. Against an IndexedDB in memory, the
// device cache's, with a machine's status read as the machine list reads it.
import assert from "node:assert/strict";
import test from "node:test";
import { FMT_STATUS_V1, hex, MemoryKeyStore, statusStream } from "../src/lib/e2e/index.js";
import { openStatusReader, type StatusAccount } from "../src/features/cloud/machine-name.js";
import { signOut } from "../src/features/cloud/sign-out.js";
import { setHubShell } from "../src/features/machines/shells.js";
import type { CloudAccount } from "../src/lib/hub/account.js";
import { streamRecordKey } from "../src/lib/hub/mirror.js";
import { cacheUnseal } from "../src/lib/local-cache.js";
import { FakeKeysHub } from "./fake-keys-hub.js";
import { MemoryStorage } from "./storage.js";
import { FakeStreamLink, makeMachine, StreamWriter, until } from "./stream-fixtures.js";

/** Just enough of IndexedDB for the device cache (`local-cache.ts`): one store, each transaction run a task after it was made, in order. */
class FakeCacheIdb {
  readonly data = new Map<string, unknown>();
  open() {
    const req: { result: unknown; onsuccess: (() => void) | null; onerror: null; onblocked: null; onupgradeneeded: null } = { result: null, onsuccess: null, onerror: null, onblocked: null, onupgradeneeded: null };
    const data = this.data;
    const database = {
      objectStoreNames: { contains: () => true },
      createObjectStore() {},
      transaction() {
        const tx: { oncomplete: (() => void) | null; onerror: (() => void) | null; onabort: (() => void) | null; objectStore(): unknown } = { oncomplete: null, onerror: null, onabort: null, objectStore: () => store };
        const work: (() => void)[] = [];
        const request = <T,>(read: () => T) => {
          const r: { result: T | undefined; onsuccess: (() => void) | null } = { result: undefined, onsuccess: null };
          work.push(() => {
            r.result = read();
            r.onsuccess?.();
          });
          return r;
        };
        const store = {
          get: (key: string) => request(() => data.get(key)),
          getAllKeys: () => request(() => [...data.keys()]),
          put: (value: unknown, key: string) => request(() => void data.set(key, value)),
          delete: (key: string) => request(() => void data.delete(key)),
          clear: () => request(() => data.clear()),
        };
        setTimeout(() => {
          while (work.length) work.shift()!();
          tx.oncomplete?.();
        }, 0);
        return tx;
      },
    };
    queueMicrotask(() => {
      req.result = database;
      req.onsuccess?.();
    });
    return req;
  }
}

const idb = new FakeCacheIdb();
Object.assign(globalThis, { indexedDB: idb, sessionStorage: new MemoryStorage(), location: { replace: () => undefined } });

/** A key store whose next update waits until it is let go (`hold`): where a sign-out ends the browser's sign-in. */
class HeldStore extends MemoryKeyStore {
  private next: { reached: boolean; go: Promise<void> } | null = null;
  hold(): { readonly reached: boolean; release(): void } {
    let release!: () => void;
    const go = new Promise<void>((resolve) => (release = resolve));
    const next = { reached: false, go };
    this.next = next;
    return {
      get reached() {
        return next.reached;
      },
      release,
    };
  }
  override async update(...args: Parameters<MemoryKeyStore["update"]>): Promise<boolean> {
    const held = this.next;
    if (held) {
      this.next = null;
      held.reached = true;
      await held.go;
    }
    return super.update(...args);
  }
}

/** `a`'s machine `m-1` as the machine list reads its status: a reader with a status to save, and where its copy is kept. */
async function statusToSave(a: CloudAccount) {
  const machine = await makeMachine();
  const writer = await StreamWriter.open(machine, await statusStream(machine.mk), FMT_STATUS_V1);
  await writer.append({ asOf: 1, settings: { hostname: "studio" }, displayName: "studio", mkEpoch: 0 });
  const link = new FakeStreamLink();
  const of: StatusAccount = {
    account: a.account,
    api: a.api,
    session: a.session,
    machine: () => ({ signKey: machine.signPublic }) as never,
    machineKeys: async () => machine.epochs,
    onChange: () => () => undefined,
    life: a.life,
  };
  const { reader, client } = await openStatusReader(of, link, new MemoryKeyStore(), "m-1");
  await reader.start();
  await until(() => link.subs().length > 0, "the status stream is followed");
  const sub = link.lastSub();
  link.deliver({ type: "recs", ch: sub.ch, stream: writer.stream, records: writer.records });
  link.deliver({ type: "head", ch: sub.ch, head: await writer.head() });
  link.control({ t: "stream_synced", ch: sub.ch, stream: hex(writer.stream), next_seq: writer.seq, exists: true });
  await until(() => reader.state?.displayName === "studio", "the status is read");
  const copy = streamRecordKey(a.account, "m-1", hex(writer.stream));
  // While the account is live, its copy is written; taken away again, a newer status is left to save.
  await reader.flush();
  assert.ok(idb.data.has(copy), "a live account's copy is written");
  idb.data.delete(copy);
  await writer.append({ asOf: 2, settings: { hostname: "studio" }, displayName: "studio 2", mkEpoch: 0 });
  link.deliver({ type: "recs", ch: sub.ch, stream: writer.stream, records: writer.records.slice(1) });
  link.deliver({ type: "head", ch: sub.ch, head: await writer.head() });
  await until(() => reader.state?.displayName === "studio 2", "the newer status is read");
  return { reader, client, copy };
}

test("a copy being written as the account stops (a refusal, a fork: nothing wiped) is not written", async () => {
  cacheUnseal();
  const hub = new FakeKeysHub();
  const a = await hub.device("tok");
  const { reader, client, copy } = await statusToSave(a);
  // The save is under way (its seal is), and the account stops before it lands.
  const saving = reader.flush();
  a.stopSession();
  await saving;
  assert.equal(idb.data.has(copy), false, "nothing written for the stopped account");
  reader.close();
  client?.close();
});

test("a copy being written across a sign-out is not written between the stop and the clearing of the copies, and none is left", async () => {
  cacheUnseal();
  const hub = new FakeKeysHub();
  const store = new HeldStore();
  const a = await hub.device("tok", store);
  const { reader, client, copy } = await statusToSave(a);
  // The sign-out stops the account, then ends the browser's sign-in (held here) before it clears the copies.
  const ending = store.hold();
  setHubShell(null);
  const out = signOut(a, undefined, { dropPush: async () => undefined, hubWithinMs: 5_000, finish: () => undefined });
  await until(() => ending.reached, "the sign-out ends the browser's sign-in");
  await reader.flush();
  assert.equal(idb.data.has(copy), false, "nothing written once the account stopped");
  ending.release();
  await out;
  assert.equal(idb.data.has(copy), false, "and none left on the device");
  reader.close();
  client?.close();
});
