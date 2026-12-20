/*
 * The device-local key this browser seals the account's keys under at rest
 * (`keyring.ts`: the user keys, the hosts' machine keys, the renewals under
 * way): one non-extractable AES-GCM key per browser, `local-wrap/v1`, with
 * an id of its own beside it, `local-wrap/v1#id`. A page holds the two as one
 * transaction read them, and commits a record sealed under the key only in a
 * transaction that finds that very id beside a key that reads
 * ({@link commitSealed}): nothing is kept under a key another page deleted or
 * replaced meanwhile, and the caller hears of it before it acknowledges what
 * the record came in.
 *
 * Every change to the two is one `KeyStore.update`, read, compared and
 * written in one transaction — the same with Web Locks or without (none is
 * taken) — through the store the caller holds: an account's is bound to its
 * sign-in and gated by its stop (`account/life.ts`, `account/gate.ts`). There
 * are four:
 * - install, only as a record is sealed (never on a read), and only while no
 *   key is kept: a key made beforehand goes in with a new id, and whatever
 *   was sealed under a key gone before it goes with it (it opens under none,
 *   and a vault that still listed it would skip it when it is sent again);
 *   a key kept by then is taken instead;
 * - claim, as a record is sealed: a key kept from before ids is given one,
 *   the key itself unchanged, so everything it sealed opens as before;
 * - clear: a key kept but handed back as nothing while the store keeps new
 *   keys fine never opens again (WebKit, once the key it seals stored keys
 *   with changed). It goes, with its id and everything sealed under it —
 *   every account's — only while the transaction still finds the id read
 *   beside it and still cannot read it: a key another page put there
 *   meanwhile stays. A read clears it and makes none; a record sealed
 *   installs the new key in the same transaction, so a store that will not
 *   take one clears nothing;
 * - forget, a wipe's ({@link forgetLocalWrapKey}): the key and its id.
 */
import { hex, type KeyStore, type KeyStoreChange, type KeyStoreView, readKept, storeKeepsCryptoKeys } from "@/lib/e2e";
import { isAesKey } from "./device-key";

export const LOCAL_WRAP = "local-wrap/v1";
const LOCAL_WRAP_ID = "local-wrap/v1#id";
/** The records sealed under the local key, every account's: the user keys and the hosts' machine keys, with their lists, and the renewals under way. */
const SEALED_LOCALLY = ["uk/", "uk-epochs/", "hk/", "hk-index/", "rn/"];
const UNREADABLE = "this browser could not read the key its user keys are sealed under; reload the page";

/** The local key and its id, as one transaction of the key store read them. */
export interface LocalWrap {
  readonly id: string;
  readonly key: CryptoKey;
}

/** The local key this page holds for each store: `id` null when a read took it on its own, without its id. */
const held = new WeakMap<KeyStore, { readonly id: string | null; readonly key: CryptoKey }>();

/** A record sealed under a local key the store no longer keeps (another page deleted or replaced it): nothing of it was written. */
export class WrapChanged extends Error {
  constructor() {
    super("the key this browser seals its keys under changed since this page read it: nothing was kept, and the next try reads it afresh");
    this.name = "WrapChanged";
  }
}

const newId = () => hex(crypto.getRandomValues(new Uint8Array(16)));

const sealedLocally = (view: KeyStoreView) => SEALED_LOCALLY.flatMap((prefix) => view.list(prefix));

/** What the store keeps as the local key: one that reads; none; or one that never opens again (`dead`), with the id read beside it. */
type Kept = { kind: "key"; key: CryptoKey } | { kind: "none" } | { kind: "dead"; id: unknown };

/**
 * The local key as the store keeps it, read again on a fresh connection while
 * it is handed back as nothing. One that still is, while the store keeps a new
 * key fine and one more read gives nothing either, never opens again; while
 * the store keeps none, it may yet: this fails, and the next try reads again.
 */
async function inspect(store: KeyStore): Promise<Kept> {
  // The id first: a key cleared as dead is cleared only while the id beside it is still this one.
  const id = await store.get(LOCAL_WRAP_ID);
  const kept = await readKept(store, LOCAL_WRAP);
  if (isAesKey(kept)) return { kind: "key", key: kept };
  if (kept === undefined) return { kind: "none" };
  if (!(await storeKeepsCryptoKeys(store))) throw new Error(UNREADABLE);
  const last = await store.get(LOCAL_WRAP);
  if (isAesKey(last)) return { kind: "key", key: last };
  return last === undefined ? { kind: "none" } : { kind: "dead", id };
}

/**
 * The local key to open what it sealed: the one this page holds, else as it
 * reads now — never made or replaced here. One that never opens again is
 * cleared, with what it sealed; `null`: none is kept.
 */
export async function localWrapToOpen(store: KeyStore): Promise<CryptoKey | null> {
  const mine = held.get(store);
  if (mine) return mine.key;
  const kept = await inspect(store);
  if (kept.kind === "dead") {
    const deadId = kept.id;
    await store.update({ names: [LOCAL_WRAP, LOCAL_WRAP_ID], prefixes: SEALED_LOCALLY }, (view) => {
      const key = view.get(LOCAL_WRAP);
      if (key === undefined || isAesKey(key) || view.get(LOCAL_WRAP_ID) !== deadId) return undefined;
      console.warn("keyring: the device-local key will never open again: what it sealed is forgotten, and other devices send it again");
      return { delete: [LOCAL_WRAP, LOCAL_WRAP_ID, ...sealedLocally(view)] };
    });
    return null;
  }
  if (kept.kind === "none") return null;
  if (!held.has(store)) held.set(store, { id: null, key: kept.key });
  return kept.key;
}

/**
 * `open` with `key`, the local key a read found ({@link localWrapToOpen}):
 * rejects when none is kept. A failure lets go of the page's copy — another
 * page may have replaced it — so the next read takes the key as kept.
 */
export async function openUnder<T>(store: KeyStore, key: CryptoKey | null, open: (key: CryptoKey) => Promise<T>): Promise<T> {
  if (!key) throw new Error("this browser keeps no key its keys are sealed under");
  try {
    return await open(key);
  } catch (error) {
    if (held.get(store)?.key === key) held.delete(store);
    throw error;
  }
}

/**
 * The local key to seal a record under, with its id: the one this page holds
 * from a transaction, else the one kept — claimed, installed, or replaced
 * when it never opens again, in one transaction, as the top of this file
 * says.
 */
export async function localWrapToSeal(store: KeyStore): Promise<LocalWrap> {
  const mine = held.get(store);
  if (mine?.id) return { id: mine.id, key: mine.key };
  const kept = await inspect(store);
  const deadId = kept.kind === "dead" ? kept.id : null;
  // Made before the transaction (nothing is awaited inside it), and only when none reads.
  const fresh = kept.kind === "key" ? null : ((await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt", "unwrapKey"])) as CryptoKey);
  const took: { wrap?: LocalWrap } = {};
  await store.update({ names: [LOCAL_WRAP, LOCAL_WRAP_ID], prefixes: fresh ? SEALED_LOCALLY : [] }, (view): KeyStoreChange | undefined => {
    const key = view.get(LOCAL_WRAP);
    const id = view.get(LOCAL_WRAP_ID);
    if (isAesKey(key)) {
      if (typeof id === "string" && id !== "") {
        took.wrap = { id, key };
        return undefined;
      }
      took.wrap = { id: newId(), key };
      return { put: [[LOCAL_WRAP_ID, took.wrap.id]] };
    }
    // Kept but unreadable: replaced only when it is the very key found never to open again.
    if (key !== undefined && !(fresh && kept.kind === "dead" && id === deadId)) throw new Error(UNREADABLE);
    // Gone since it was read: the next try reads again.
    if (!fresh) throw new WrapChanged();
    if (key !== undefined) console.warn("keyring: the device-local key will never open again: what it sealed is forgotten, and other devices send it again");
    took.wrap = { id: newId(), key: fresh };
    return { delete: sealedLocally(view), put: [[LOCAL_WRAP, fresh], [LOCAL_WRAP_ID, took.wrap.id]] };
  });
  const wrap = took.wrap!;
  held.set(store, wrap);
  return wrap;
}

/**
 * Commit a record sealed under `wrap`: one update of `store`, over `names`
 * and the local key with its id, that writes what `decide` returns only while
 * the store still keeps that very key — an AES key beside `wrap`'s id — and
 * otherwise writes nothing and rejects with {@link WrapChanged}. Resolved once
 * the transaction commits (`true`: something was written). Any failure lets
 * go of the page's copy of the key, and nothing is tried again here: the next
 * try reads the key afresh.
 */
export async function commitSealed(store: KeyStore, wrap: LocalWrap, names: readonly string[], decide: (view: KeyStoreView) => KeyStoreChange | undefined): Promise<boolean> {
  try {
    return await store.update({ names: [...names, LOCAL_WRAP, LOCAL_WRAP_ID] }, (view) => {
      if (!isAesKey(view.get(LOCAL_WRAP)) || view.get(LOCAL_WRAP_ID) !== wrap.id) throw new WrapChanged();
      return decide(view);
    });
  } catch (error) {
    if (held.get(store)?.id === wrap.id) held.delete(store);
    throw error;
  }
}

/**
 * Forget the local key and its id, in one transaction (a removed device's
 * wipe). `store` is the key store itself: a wipe forgets after its sign-in
 * ended, which a store bound to that sign-in would refuse.
 */
export async function forgetLocalWrapKey(store: KeyStore): Promise<void> {
  held.delete(store);
  await store.update({}, () => ({ delete: [LOCAL_WRAP, LOCAL_WRAP_ID] }));
}
