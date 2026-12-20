// The key the offline copies are sealed with (`mirror-wrap/v1`, `lib/hub/mirror.ts`)
// is kept in the browser's key store, as the sign-in's: a page of a sign-in
// another page ended since (signed out, wiped) makes none again there —
// neither for its device pages (`accountMirrorStore`) nor for its machines'
// copies (`HubShell`, `features/cloud/hub-shell.ts`). Its write is refused
// inside the transaction (`AccountLife.bind`), and the page stops.
//
// Over one IndexedDB browser: the page's key store and the mirror key's
// (`deviceMirrorStore`, the browser's `indexedDB`) are two connections to
// the same database.
import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient } from "@tanstack/react-query";
import { indexedDbKeyStore, type KeyStore } from "../src/lib/e2e/index.js";
import { fakeIndexedDb } from "./fake-indexeddb.js";

const { MemoryStorage } = await import("./storage.js");
const { factory, data } = fakeIndexedDb();
Object.assign(globalThis, { indexedDB: factory, localStorage: new MemoryStorage(), location: { reload: () => undefined, replace: () => undefined, pathname: "/sessions", search: "" } });
const { MemorySeenStore } = await import("../src/lib/hub/seen-store.js");
const { CloudAccount, LIFE } = await import("../src/lib/hub/account.js");
const { gatedStore } = await import("../src/lib/hub/account/gate.js");
const { accountMirrorStore, mirrorSeal } = await import("../src/lib/hub/mirror.js");
const { endHubShell, HubShell } = await import("../src/features/cloud/hub-shell.js");
const { createV2Genesis, FakeKeysHub, HUB_ORIGIN } = await import("./fake-keys-hub.js");

const MIRROR_KEY = "mirror-wrap/v1";
const at = { account: "x", machine: "m", key: "index" } as never;

/** The browser signed in on page `a` (with the account's chain), and page `b` of that sign-in, which hears nothing of other pages. */
async function twoPages() {
  data.clear();
  const hub = new FakeKeysHub();
  const opts = { origin: HUB_ORIGIN, storage: new MemoryStorage(), seen: new MemorySeenStore(), keyReadRetryMs: [0], crossTab: null, lifeHints: null };
  const api = hub.api();
  const a = await CloudAccount.open(api, await api.login("someone@example.test", "a password"), indexedDbKeyStore(), opts);
  await createV2Genesis(a, false);
  const store: KeyStore = indexedDbKeyStore();
  const b = await CloudAccount.open(hub.api(), { ...a.session }, store, opts);
  assert.equal(data.has(MIRROR_KEY), false, "no mirror key yet");
  return { a, b, store };
}

test("a page whose sign-in another page wiped makes no mirror key for its device pages", async () => {
  const { a, b } = await twoPages();
  await a.wipe();
  assert.equal(data.has(LIFE), false);
  await assert.rejects(mirrorSeal(accountMirrorStore(b)).seal(at, { copy: 1 }));
  assert.equal(data.has(MIRROR_KEY), false, "none made in the store the wipe emptied");
  assert.equal(b.life.stopped, true, "and the page stopped");
  b.stopSession();
});

test("a page whose sign-in another page wiped makes no mirror key for its machines' copies", async () => {
  const { a, b, store } = await twoPages();
  // The shell as the page builds it (`cloud-app.tsx`), with one machine: what it is handed of the account is all it reads here.
  const link = { state: "open", presence: new Map(), carriesChannels: true, onPresence: () => () => undefined, onState: () => () => undefined, onControl: () => () => undefined };
  const account = {
    account: b.account,
    deviceId: b.deviceId,
    isAdmin: true,
    session: b.session,
    life: b.life,
    chain: { hosts: () => [{ info: { id: "m-1" }, status: { type: "active" } }], latestMachineEpoch: () => null },
    machine: () => undefined,
    machineKeys: async () => new Map(),
    refreshKeys: async () => undefined,
    onChange: () => () => undefined,
  };
  const relays = { online: () => false, onChange: () => () => undefined, notice: null };
  const shell = new HubShell({ api: {} as never, account: account as never, link: link as never, relays: relays as never, store: gatedStore(store, b.life), queryClient: new QueryClient() });
  shell.start();
  try {
    const machine = shell.machine("m-1" as never);
    assert.ok(machine, "the machine is on the page");
    await a.wipe();
    const seal = (machine.mirror as unknown as { seal: ReturnType<typeof mirrorSeal> }).seal;
    await assert.rejects(seal.seal(at, { copy: 1 }));
    assert.equal(data.has(MIRROR_KEY), false, "none made in the store the wipe emptied");
    assert.equal(b.life.stopped, true, "and the page stopped");
  } finally {
    shell.stop();
    endHubShell();
    b.stopSession();
  }
});
