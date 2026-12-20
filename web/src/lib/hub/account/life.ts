/*
 * The sign-in this browser is in (its "life"): one record of the key store,
 * `life/v1` = `{v: 1, id, account}`, the id random. The record is there
 * while the browser is signed in to `account`: a password sign-in makes it
 * (or joins the one already there for the account), and a sign-out or a wipe
 * deletes it, each in one transaction (`KeyStore.update`).
 *
 * A page's account takes the id as it opens and keeps it for good
 * (`AccountLife`). What it writes to the key store goes through a store bound
 * to that id (`AccountLife.store`): every write there reads `life/v1` in its
 * own transaction first, and writes nothing unless it is still that id. A
 * page that opened before a sign-out or a wipe — this tab or another — so
 * writes nothing for the account after it, however late its work lands; and
 * the id a later sign-in makes is one it never held.
 *
 * A browser signed in before there was such a record (an upgrade) holds a
 * kept device session and no record. The first page to open the account
 * makes the record then (`resumeLife`), in one transaction: pages opening at
 * once all take the one the first of them made. It is made only for a kept
 * session that names this browser's device, with device keys that opened
 * (`openAccount`), and only in a browser that never had a record
 * (`LIFE_IN_IDB`, set as one is made or ended): there, no record means
 * signed out or wiped since, and a kept session is one an open page wrote
 * back after that — it does not sign the browser in again.
 */
import { hex, type KeyStore } from "@/lib/e2e";
import { type AccountStorage, defaultStorage, LIFE_IN_IDB, readFrom, writeTo } from "../account-storage";

/** The key store's record of the sign-in this browser is in. */
export const LIFE = "life/v1";

interface LifeRecord {
  v: 1;
  id: string;
  account: string;
}

function lifeOf(value: unknown): LifeRecord | null {
  const v = value as Partial<LifeRecord> | null | undefined;
  return v?.v === 1 && typeof v.id === "string" && v.id !== "" && typeof v.account === "string" ? (v as LifeRecord) : null;
}

const newId = () => hex(crypto.getRandomValues(new Uint8Array(16)));

/** A write for a sign-in this browser is no longer in (signed out or wiped since): nothing of it was written. */
export class LifeEnded extends Error {
  constructor() {
    super("this browser's sign-in ended (signed out or wiped): nothing more is written for it");
    this.name = "LifeEnded";
  }
}

/**
 * `store` bound to sign-in `id`: every write — `update`, and `put` and
 * `delete` as updates — reads `life/v1` in its own transaction and, unless it
 * is still `id` (gone counts), writes nothing and rejects with
 * {@link LifeEnded}. Reads are the store's own.
 */
export function lifeBoundStore(store: KeyStore, id: string): KeyStore {
  const update: KeyStore["update"] = (read, change) =>
    store.update({ names: [...(read.names ?? []), LIFE], prefixes: read.prefixes }, (seen) => {
      if (lifeOf(seen.get(LIFE))?.id !== id) throw new LifeEnded();
      return change(seen);
    });
  return {
    get: (name) => store.get(name),
    put: async (name, value) => void (await update({}, () => ({ put: [[name, value]] }))),
    delete: async (name) => void (await update({}, () => ({ delete: [name] }))),
    update,
    reopen: () => store.reopen?.(),
    createdAfresh: () => store.createdAfresh?.() ?? false,
    list: store.list && ((prefix) => store.list!(prefix)),
  };
}

/**
 * End the sign-in `of` names, in one transaction: `life/v1` deleted if it is
 * that one — the id a page opened into, any sign-in of an account, or
 * whatever the browser is in (`"any"`). Whether it was. From here on no page
 * of the browser writes for it through a bound store, and no kept session
 * makes the record again.
 */
export async function endLife(store: KeyStore, of: { id: string } | { account: string } | "any", storage: AccountStorage = defaultStorage()): Promise<boolean> {
  writeTo(storage, LIFE_IN_IDB, "1");
  return store.update({ names: [LIFE] }, (seen) => {
    const value = seen.get(LIFE);
    const held = lifeOf(value);
    const ours = of === "any" ? value !== undefined : held !== null && ("id" in of ? held.id === of.id : held.account === of.account);
    return ours ? { delete: [LIFE] } : undefined;
  });
}

/** The sign-in a page's account opened into, for good, and the key store as it writes to it. */
export class AccountLife {
  /** {@link lifeBoundStore}: the key store bound to {@link id}. */
  readonly store: KeyStore;
  constructor(
    readonly id: string,
    private readonly raw: KeyStore,
    private readonly storage: AccountStorage,
  ) {
    this.store = lifeBoundStore(raw, id);
  }

  /** Sign the browser out of this sign-in (a sign-out, a wipe): {@link endLife} for {@link id}. */
  end(): Promise<boolean> {
    return endLife(this.raw, { id: this.id }, this.storage);
  }
}

/**
 * The sign-in a password sign-in to `account` opens into: the one the
 * browser is in, when that is `account`'s (another page signed in to it);
 * otherwise a new one, in place of any other account's.
 */
export async function startLife(store: KeyStore, account: string, storage: AccountStorage): Promise<string> {
  const made = newId();
  const into = { id: made };
  await store.update({ names: [LIFE] }, (seen) => {
    const held = lifeOf(seen.get(LIFE));
    into.id = held?.account === account ? held.id : made;
    return into.id === made ? { put: [[LIFE, { v: 1, id: made, account }]] } : undefined;
  });
  writeTo(storage, LIFE_IN_IDB, "1");
  return into.id;
}

/**
 * The sign-in a kept device session of `account` opens into: the one the
 * browser is in, when that is `account`'s. With none, and `mayMake` (the
 * session names this browser's device, whose keys opened), one is made —
 * unless this browser had one before ({@link LIFE_IN_IDB}): it was signed
 * out or wiped since. `null`: the browser is not signed in to `account`.
 */
export async function resumeLife(store: KeyStore, account: string, storage: AccountStorage, mayMake: boolean): Promise<string | null> {
  const made = newId();
  const into: { id: string | null } = { id: null };
  await store.update({ names: [LIFE] }, (seen) => {
    const value = seen.get(LIFE);
    if (value !== undefined) {
      const held = lifeOf(value);
      into.id = held?.account === account ? held.id : null;
      return undefined;
    }
    // Read in the transaction, as late as it can be: a sign-out or a wipe sets it before it deletes the record.
    if (!mayMake || readFrom(storage, LIFE_IN_IDB) !== null) return undefined;
    into.id = made;
    return { put: [[LIFE, { v: 1, id: made, account }]] };
  });
  if (into.id !== null) writeTo(storage, LIFE_IN_IDB, "1");
  return into.id;
}
