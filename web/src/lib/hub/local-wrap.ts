/*
 * The device-local wrap key (`keyring.ts`): one AES-GCM key per key store,
 * non-extractable, that every account's user keys, the hosts' machine keys
 * and the renewals under way are sealed under at rest in this browser — made
 * once, read back and checked, and replaced only when it provably never opens
 * again (what it sealed forgotten with it).
 */
import { type KeyStore, storeKeepsCryptoKeys, underKeyStoreLock, updateKeyStore } from "@/lib/e2e";
import { deviceKey, forgetDeviceKey, isAesKey } from "./device-key";

export const LOCAL_WRAP = "local-wrap/v1";

/** One device-local wrap key per key store, however many vaults use it (two creating it at once would orphan one's keys). */
const localKeys = new WeakMap<KeyStore, Promise<CryptoKey>>();

/** The records sealed under the device-local wrap key, every account's: the user keys and the hosts' machine keys, with their lists, and the renewals under way. */
const SEALED_LOCALLY = ["uk/", "uk-epochs/", "hk/", "hk-index/", "rn/"];

/**
 * Every record sealed under a device-local wrap key that is gone, with the
 * lists that name them — to forget: a vault that still listed an epoch would
 * skip it when another device sends it again (`put`), and would not say it
 * lacks keys.
 */
async function sealedLocally(store: KeyStore): Promise<string[]> {
  if (!store.list) {
    console.warn("keyring: this key store cannot list its records: what the old local key sealed stays listed");
    return [];
  }
  const names: string[] = [];
  for (const prefix of SEALED_LOCALLY) names.push(...(await store.list(prefix)));
  return names;
}

/** What a key kept but unreadable here fails with, and what a read finding none kept fails with. */
const UNREADABLE = "this browser could not read the key its user keys are sealed under; reload the page";
const NONE_KEPT = "this browser holds no key its user keys are sealed under";

/**
 * Forget a device-local wrap key that provably never opens again, and what
 * it sealed (`lost`), in one transaction — only while that one is still
 * kept, read as nothing: a key another page made meanwhile, and what it
 * sealed, stay. Nothing is made in its place: the next write makes a key as
 * a first install does.
 */
function forgetDead(store: KeyStore, lost: readonly string[]): Promise<void> {
  return updateKeyStore(store, [LOCAL_WRAP], ([now]) => (now !== undefined && !isAesKey(now) ? { delete: [LOCAL_WRAP, ...lost], result: undefined } : { result: undefined }));
}

/**
 * The device-local wrap key. Only a write (`make`: a vault's `put`) makes
 * one where there is none, or in place of one that provably never opens
 * again. A read never does: with none kept there is nothing it could open,
 * and a read that lands after a wipe must not make again the key that wipe
 * forgot. A read that finds one that never opens forgets it, and what it
 * sealed, so that this device says it lacks those keys and is sent them
 * again, and fails. What a read finds is not kept for the next.
 */
export function localWrapKey(store: KeyStore, make = false): Promise<CryptoKey> {
  let key = localKeys.get(store);
  if (!key) {
    // Kept, but handed back as nothing (WebKit, for a stored `CryptoKey` it
    // cannot unseal) is read again: a new one orphans every key sealed
    // under it. Only when that one will never open again (the store keeps
    // new keys fine) is it replaced — and what it sealed forgotten, so that
    // another device sending those keys again restores them. Otherwise fail
    // this time: the next use reads it again.
    const found = deviceKey(store, LOCAL_WRAP, {
      usages: ["encrypt", "decrypt", "unwrapKey"],
      unreadable: UNREADABLE,
      // Decided under the lock, on one more read: another page may have made it, or this read may work now.
      make: (_existing, fresh) =>
        underKeyStoreLock("rh-local-wrap", async () => {
          const again = await store.get(LOCAL_WRAP);
          if (isAesKey(again)) return again;
          // None kept: a read has nothing it could open.
          if (again === undefined && !make) throw new Error(NONE_KEPT);
          // Kept but handed back as nothing here (whatever the first read said): replaced only if it provably never opens again.
          if (again !== undefined) {
            if (!(await storeKeepsCryptoKeys(store))) throw new Error(UNREADABLE);
            // The store keeps new keys: one more read before deciding this one never opens again — it may now.
            const last = await store.get(LOCAL_WRAP);
            if (isAesKey(last)) return last;
            console.warn("keyring: the device-local key will never open again: what it sealed is forgotten, and other devices send it again");
          }
          // None kept at all, yet records sealed under one (a browser that lost the key alone): that key is gone as surely —
          // what it sealed, and the lists naming it, would be taken for held. A store that cannot list them has nothing to say.
          const lost = again !== undefined || store.list ? await sealedLocally(store) : [];
          if (again === undefined && lost.length) console.warn("keyring: the device-local key is gone: what it sealed is forgotten, and other devices send it again");
          // A read only forgets the key that never opens, and what it sealed; it makes none in its place.
          if (!make) {
            await forgetDead(store, lost);
            throw new Error(NONE_KEPT);
          }
          // The new key and the forgetting of what the old one sealed in one commit: a store that will not take it changes
          // nothing (the old key and what it sealed stay), and none of it goes if another page's new key is taken instead.
          return fresh(lost);
        }),
    });
    if (!make) return found;
    key = found;
    key.catch(() => localKeys.delete(store));
    localKeys.set(store, key);
  }
  return key;
}

/** Forget the device-local wrap key (a removed device's wipe). */
export async function forgetLocalWrapKey(store: KeyStore): Promise<void> {
  localKeys.delete(store);
  await forgetDeviceKey(store, LOCAL_WRAP);
}
