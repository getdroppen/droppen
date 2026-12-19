/*
 * The device-local wrap key (`keyring.ts`): one AES-GCM key per key store,
 * non-extractable, that every account's user keys, the hosts' machine keys
 * and the renewals under way are sealed under at rest in this browser — made
 * once, read back and checked, and replaced only when it provably never opens
 * again (what it sealed forgotten with it).
 *
 * Which key is kept is said by its id ({@link LOCAL_WRAP_ID}), a new one with
 * every key made, in the commit that keeps it. A write seals under a key and
 * the id read with it, and commits only while the id its commit reads is the
 * same and a key it can use is kept ({@link sealUnderLocalWrap}): a page that
 * holds on to a key another page replaced, or that a wipe or the browser
 * forgot, keeps nothing under it. Reads neither read nor write the id, but
 * for the one case where a read forgets a key (see {@link localWrapKey}).
 */
import { hex, type KeyStore, storeKeepsCryptoKeys, underKeyStoreLock, updateKeyStore } from "@/lib/e2e";
import { deviceKey, isAesKey } from "./device-key";

export const LOCAL_WRAP = "local-wrap/v1";
/** The id of the device-local wrap key kept: made with it, written and forgotten in the same commits. */
export const LOCAL_WRAP_ID = "local-wrap/v1#id";
/** What a write's commit reads, after its own records, to know it seals under the key kept ({@link sealUnderLocalWrap}). */
export const LOCAL_WRAP_RECORDS = [LOCAL_WRAP, LOCAL_WRAP_ID] as const;

/** The device-local wrap key a write seals under, with the id it was kept with. */
interface LocalWrap {
  key: CryptoKey;
  id: string;
}

/** One device-local wrap key per key store, however many vaults use it (two creating it at once would orphan one's keys). */
const localKeys = new WeakMap<KeyStore, Promise<LocalWrap>>();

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
/** What a write fails with whose commit finds the key it sealed under no longer kept: nothing of it is kept. */
const NO_LONGER_KEPT = "the key this browser's user keys are sealed under changed as a key was stored here: it was not kept";

const USAGES: KeyUsage[] = ["encrypt", "decrypt", "unwrapKey"];

/**
 * A new device-local wrap key and a new id, committed with the forgetting of
 * `lost` in one transaction that reads the record again: a key another page
 * committed meanwhile is the one taken, and nothing of this goes.
 */
async function made(store: KeyStore, lost: readonly string[]): Promise<CryptoKey> {
  // Made before the transaction, which waits on nothing.
  const key = (await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, USAGES)) as CryptoKey;
  const id = hex(crypto.getRandomValues(new Uint8Array(16)));
  return updateKeyStore(store, [LOCAL_WRAP], ([now]) =>
    isAesKey(now)
      ? { result: now }
      : {
          put: [
            [LOCAL_WRAP, key],
            [LOCAL_WRAP_ID, id],
          ],
          delete: lost,
          result: key,
        },
  );
}

/**
 * Forget a device-local wrap key that provably never opens again, kept with
 * id `id`, and what it sealed (`lost`), in one transaction — only while that
 * one is still kept, read as nothing, under that id: a key another page made
 * meanwhile, and what it sealed, stay. Nothing is made in its place: the
 * next write makes a key as a first install does.
 */
function forgetDead(store: KeyStore, id: unknown, lost: readonly string[]): Promise<void> {
  return updateKeyStore(store, LOCAL_WRAP_RECORDS, ([now, held]) =>
    now !== undefined && !isAesKey(now) && held === id ? { delete: [...LOCAL_WRAP_RECORDS, ...lost], result: undefined } : { result: undefined },
  );
}

/**
 * The device-local wrap key kept, made (`make`) where there is none or in
 * place of one that provably never opens again; for a read, one that never
 * opens again is forgotten.
 */
function keptKey(store: KeyStore, make: boolean): Promise<CryptoKey> {
  // Kept, but handed back as nothing (WebKit, for a stored `CryptoKey` it
  // cannot unseal) is read again: a new one orphans every key sealed
  // under it. Only when that one will never open again (the store keeps
  // new keys fine) is it replaced — and what it sealed forgotten, so that
  // another device sending those keys again restores them. Otherwise fail
  // this time: the next use reads it again.
  return deviceKey(store, LOCAL_WRAP, {
    usages: USAGES,
    unreadable: UNREADABLE,
    // Decided under the lock, on one more read: another page may have made it, or this read may work now.
    make: () =>
      underKeyStoreLock("rh-local-wrap", async () => {
        const again = await store.get(LOCAL_WRAP);
        if (isAesKey(again)) return again;
        // None kept: a read has nothing it could open.
        if (again === undefined && !make) throw new Error(NONE_KEPT);
        // Kept but handed back as nothing here (whatever the first read said): replaced only if it provably never opens again.
        let id: unknown;
        if (again !== undefined) {
          if (!(await storeKeepsCryptoKeys(store))) throw new Error(UNREADABLE);
          // The store keeps new keys: one more read before deciding this one never opens again — it may now.
          id = await store.get(LOCAL_WRAP_ID);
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
          await forgetDead(store, id, lost);
          throw new Error(NONE_KEPT);
        }
        // The new key and the forgetting of what the old one sealed in one commit: a store that will not take it changes
        // nothing (the old key and what it sealed stay), and none of it goes if another page's new key is taken instead.
        return made(store, lost);
      }),
  });
}

/**
 * The device-local wrap key, to read with. Only a write
 * ({@link sealUnderLocalWrap}) makes one where there is none, or in place of
 * one that provably never opens again. A read never does: with none kept
 * there is nothing it could open, and a read that lands after a wipe must
 * not make again the key that wipe forgot. A read that finds one that never
 * opens forgets it, and what it sealed, so that this device says it lacks
 * those keys and is sent them again, and fails. What a read finds is not
 * kept for the next.
 */
export function localWrapKey(store: KeyStore): Promise<CryptoKey> {
  const held = localKeys.get(store);
  return held ? held.then((wrap) => wrap.key) : keptKey(store, false);
}

/**
 * The device-local wrap key a write seals under, and its id, read in one
 * transaction: kept for this page's next writes and reads, until a commit
 * finds another kept. A key kept from before ids is given one in that
 * transaction.
 */
function localWrapToSeal(store: KeyStore): Promise<LocalWrap> {
  let wrap = localKeys.get(store);
  if (!wrap) {
    const loading = (async () => {
      await keptKey(store, true);
      const id = hex(crypto.getRandomValues(new Uint8Array(16)));
      const read = await updateKeyStore<LocalWrap | null>(store, LOCAL_WRAP_RECORDS, ([key, held]) => {
        if (!isAesKey(key)) return { result: null };
        return typeof held === "string" ? { result: { key, id: held } } : { put: [[LOCAL_WRAP_ID, id]], result: { key, id } };
      });
      if (!read) throw new Error(NO_LONGER_KEPT);
      return read;
    })();
    wrap = loading;
    loading.catch(() => {
      if (localKeys.get(store) === loading) localKeys.delete(store);
    });
    localKeys.set(store, loading);
  }
  return wrap;
}

/** What `check` throws in a write's commit that finds the key it sealed under no longer kept: the commit writes nothing. */
class LocalWrapChanged extends Error {
  constructor(readonly gone: boolean) {
    super(NO_LONGER_KEPT);
  }
}

/**
 * `seal` something under the device-local wrap key kept, committed only
 * while that key still is. `seal` is handed the key and a `check`, to call
 * in the transaction that commits over what it read of
 * {@link LOCAL_WRAP_RECORDS}. A key replaced meanwhile (another id) seals it
 * again, once, under the new key. One gone, or read as nothing, fails it: no
 * key is made for it, nothing is kept, and what it stores is sent again.
 * Either way this page lets go of the key it held. A writer `retired`
 * meanwhile (a wipe) is not handed a key again: none is made for it.
 */
export async function sealUnderLocalWrap<T>(
  store: KeyStore,
  retired: () => boolean,
  seal: (key: CryptoKey, check: (kept: readonly unknown[]) => void) => Promise<T>,
): Promise<T> {
  for (let again = false; ; again = true) {
    if (retired()) throw new Error(NO_LONGER_KEPT);
    const wrap = await localWrapToSeal(store);
    const check = ([key, id]: readonly unknown[]) => {
      if (!isAesKey(key) || id !== wrap.id) throw new LocalWrapChanged(!isAesKey(key));
    };
    try {
      return await seal(wrap.key, check);
    } catch (error) {
      if (!(error instanceof LocalWrapChanged)) throw error;
      localKeys.delete(store);
      if (error.gone || again) throw error;
    }
  }
}

/** Forget the device-local wrap key and its id (a removed device's wipe): in one commit, under the lock keys are made under. */
export async function forgetLocalWrapKey(store: KeyStore): Promise<void> {
  localKeys.delete(store);
  await underKeyStoreLock("rh-local-wrap", () => updateKeyStore(store, [], () => ({ delete: [...LOCAL_WRAP_RECORDS], result: undefined })));
}
