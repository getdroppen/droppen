/*
 * The sign-in this browser is in (its "life"): one record of the key store,
 * `life/v1` = `{v: 1, id, account}`, the id random. The record is there
 * while the browser is signed in to `account`: every password sign-in makes
 * a new one, in place of whatever was there, and a sign-out or a wipe deletes
 * it, each in one transaction (`KeyStore.update`).
 *
 * A page's account takes the id as it opens and keeps it for good
 * (`AccountLife`). What it writes to the key store goes through a store bound
 * to that id (`AccountLife.store`): every write there reads `life/v1` in its
 * own transaction first, and writes nothing unless it is still that id. A
 * page that opened before a sign-out, a wipe or another sign-in — this tab or
 * another, this account or another — so writes nothing for the account after
 * it, however late its work lands; and its wipe, however late, deletes none
 * of what a later sign-in holds (`forgetBrowser`).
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
import { type Gate, Halt } from "./gate";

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
 * What ending a sign-in found: `ended`, it was the one named and is deleted;
 * `none`, the browser was in no sign-in; `again`, it is in a later sign-in of
 * the same account; `other`, in another account's (or a record it cannot
 * read). The last two are left as they are.
 */
export type LifeEnd = "ended" | "none" | "again" | "other";

/**
 * End the sign-in `of` names, in one transaction: `life/v1` deleted if it is
 * that one — the id a page opened into (into a sign-in of `account`), any
 * sign-in of an account, or whatever the browser is in (`"any"`). From here
 * on no page of the browser
 * writes for it through a bound store, and no kept session makes the record
 * again.
 */
export async function endLife(
  store: KeyStore,
  of: { id: string; account: string } | { account: string } | "any",
  storage: AccountStorage = defaultStorage(),
): Promise<LifeEnd> {
  writeTo(storage, LIFE_IN_IDB, "1");
  const found: { end: LifeEnd } = { end: "none" };
  await store.update({ names: [LIFE] }, (seen) => {
    const value = seen.get(LIFE);
    const held = lifeOf(value);
    const ours = of === "any" ? value !== undefined : held !== null && ("id" in of ? held.id === of.id : held.account === of.account);
    found.end = ours ? "ended" : value === undefined ? "none" : of !== "any" && held?.account === of.account ? "again" : "other";
    return ours ? { delete: [LIFE] } : undefined;
  });
  return found.end;
}

/**
 * The sign-in a page's account opened into, for good, and the key store as it
 * writes to it; and whether the account stopped on this page ({@link stop}):
 * the gate everything it sends and writes goes through (`gate.ts`).
 */
export class AccountLife implements Gate {
  /** {@link lifeBoundStore}: the key store bound to {@link id}. */
  readonly store: KeyStore;
  private readonly halt = new Halt();
  /**
   * What the account takes from its mailbox — the chain follower, a read of
   * the mailbox, an acknowledgement — as a gate of its own: a sign-out stops
   * it first, while the account lets go of its push subscription, and
   * {@link stop} stops it with the rest.
   */
  readonly mail = new Halt();
  constructor(
    readonly id: string,
    /** Whose sign-in it is. */
    readonly account: string,
    private readonly raw: KeyStore,
    private readonly storage: AccountStorage,
  ) {
    this.store = lifeBoundStore(raw, id);
  }

  /** Whether the account stopped on this page ({@link stop}): for good. */
  get stopped(): boolean {
    return this.halt.stopped;
  }

  /** Aborted, with `AccountStopped`, as the account stops — just after {@link stopped} is set: what is under way for it is cut short. */
  get signal(): AbortSignal {
    return this.halt.signal;
  }

  /**
   * Stop the account on this page, at once and for good: its mail (if a
   * sign-out did not first), then the rest — each flag set before its signal.
   * From here on it sends nothing and writes nothing (`gate.ts`). The
   * browser's sign-in is left as it is: {@link end} ends it.
   */
  stop(): void {
    this.mail.stop();
    this.halt.stop();
  }

  /** Sign the browser out of this sign-in (a sign-out, a wipe), the account stopped first: {@link endLife} for {@link id}. */
  end(): Promise<LifeEnd> {
    this.stop();
    return endLife(this.raw, { id: this.id, account: this.account }, this.storage);
  }
}

/**
 * The sign-in a password sign-in to `account` opens into: always a new one,
 * in place of whatever the browser was in — this account's too. A page still
 * open under that one (one waiting to wipe this browser, frozen in the
 * background, or replaced by a new device of the account) never holds the
 * new id, so nothing it does later touches what the new sign-in keeps.
 */
export async function startLife(store: KeyStore, account: string, storage: AccountStorage): Promise<string> {
  const id = newId();
  await store.update({}, () => ({ put: [[LIFE, { v: 1, id, account }]] }));
  writeTo(storage, LIFE_IN_IDB, "1");
  return id;
}

/**
 * Whether a kept device session of `account` may go on opening, asked before
 * anything is read, made or noted for it: the browser is in a sign-in of
 * `account`, or — a browser from before the record — has never had one. Not
 * when it was signed out or wiped since, or is in another account's sign-in.
 * A store that does not answer is left to the reads after, which say so.
 * {@link resumeLife} decides for good, in one transaction.
 */
export async function mayResumeLife(store: KeyStore, account: string, storage: AccountStorage): Promise<boolean> {
  let value: unknown;
  try {
    value = await store.get(LIFE);
  } catch {
    return true;
  }
  return value === undefined ? readFrom(storage, LIFE_IN_IDB) === null : lifeOf(value)?.account === account;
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
