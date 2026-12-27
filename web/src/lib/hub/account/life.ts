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
 * Such a page stops, too, and is told so (`AccountLife.onLeft`: the page goes
 * to the sign-in page): as soon as it hears that another page changed the
 * record — every change is told on a `BroadcastChannel`, and the kept session
 * changes with it (the `storage` event) — and else, at the latest, as it
 * renews its session, reads its mail or writes (`AccountLife.current`). What
 * it sent before that is not taken back: the stop is bounded, not at once.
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
import { onPageResume } from "@/lib/page-resume";
import { type AccountStorage, defaultStorage, LIFE_IN_IDB, readFrom, writeTo } from "../account-storage";
import { loadSession, SESSION_KEY } from "../api";
import { type Gate, Halt } from "./gate";

/** The key store's record of the sign-in this browser is in. */
export const LIFE = "life/v1";

/** Where a page tells the others that it changed `life/v1` (a hint: each reads the record itself). */
const LIFE_CHANNEL = "rh.hub.life";
let teller: BroadcastChannel | null | undefined;

/** Tell the browser's other pages that the sign-in changed, best effort: each reads `life/v1` again ({@link AccountLife.current}). */
export function tellOtherPages(): void {
  try {
    if (teller === undefined) {
      teller = typeof BroadcastChannel === "function" ? new BroadcastChannel(LIFE_CHANNEL) : null;
      (teller as { unref?: () => void } | null)?.unref?.();
    }
    teller?.postMessage("life");
  } catch {
    // they read it again at their next renewal, mail or write
  }
}

/** Where a page hears that another may have changed the sign-in: told whenever it is worth reading `life/v1` again. */
export interface LifeHints {
  subscribe(fn: () => void): () => void;
}

/**
 * What {@link tellOtherPages} posts, the kept session changing in another tab
 * (the `storage` event: a sign-out, a wipe and a sign-in all change it), and
 * the page coming back (a frozen tab): in a browser whose `localStorage` the
 * account keeps to. Else none: a page then reads the record at its next
 * renewal, mail or write.
 */
export function defaultLifeHints(storage: AccountStorage): LifeHints | null {
  let local: Storage | undefined;
  try {
    local = globalThis.localStorage;
  } catch {
    return null;
  }
  if (!local || storage !== local) return null;
  const target = globalThis as unknown as { addEventListener?: (type: string, fn: (e: unknown) => void) => void; removeEventListener?: (type: string, fn: (e: unknown) => void) => void };
  return {
    subscribe(fn) {
      const channel = typeof BroadcastChannel === "function" ? new BroadcastChannel(LIFE_CHANNEL) : null;
      const onStorage = (e: unknown) => {
        const key = (e as { key?: string | null }).key;
        if (key === null || key === SESSION_KEY) fn();
      };
      channel?.addEventListener("message", fn);
      target.addEventListener?.("storage", onStorage);
      const offResume = onPageResume(fn);
      return () => {
        channel?.close();
        target.removeEventListener?.("storage", onStorage);
        offResume();
      };
    },
  };
}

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
 * {@link LifeEnded}, `ended` told first. Reads are the store's own.
 */
export function lifeBoundStore(store: KeyStore, id: string, ended?: () => void): KeyStore {
  const update: KeyStore["update"] = (read, change) =>
    store
      .update({ names: [...(read.names ?? []), LIFE], prefixes: read.prefixes }, (seen) => {
        if (lifeOf(seen.get(LIFE))?.id !== id) throw new LifeEnded();
        return change(seen);
      })
      .catch((error: unknown) => {
        if (error instanceof LifeEnded) ended?.();
        throw error;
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

/** Which sign-in ending names: the id a page opened into (into a sign-in of `account`), any sign-in of an account, or whatever the browser is in (`"any"`). */
export type LifeOf = { id: string; account: string } | { account: string } | "any";

/** What ending the sign-in `of` names finds, `life/v1` holding `value` ({@link LifeEnd}). */
export function lifeEnd(value: unknown, of: LifeOf): LifeEnd {
  const held = lifeOf(value);
  const ours = of === "any" ? value !== undefined : held !== null && ("id" in of ? held.id === of.id : held.account === of.account);
  return ours ? "ended" : value === undefined ? "none" : of !== "any" && held?.account === of.account ? "again" : "other";
}

/**
 * End the sign-in `of` names, in one transaction: `life/v1` deleted if it is
 * that one. From here on no page of the browser writes for it through a
 * bound store, and no kept session makes the record again; the pages still
 * open under it are told ({@link tellOtherPages}).
 */
export async function endLife(store: KeyStore, of: LifeOf, storage: AccountStorage = defaultStorage()): Promise<LifeEnd> {
  writeTo(storage, LIFE_IN_IDB, "1");
  const found: { end: LifeEnd } = { end: "none" };
  await store.update({ names: [LIFE] }, (seen) => {
    found.end = lifeEnd(seen.get(LIFE), of);
    return found.end === "ended" ? { delete: [LIFE] } : undefined;
  });
  if (found.end === "ended") tellOtherPages();
  return found.end;
}

/** What the browser is in once a sign-in made on trial was undone ({@link undoLife}): what it was in before, none (another page signed it out meanwhile), or a sign-in made since. */
export type LifeUndone = "before" | "none" | "since";

/**
 * Undo the sign-ins `made` (their ids) — a join's, which got nowhere
 * (`join-before.ts`) — in one transaction: `life/v1` holds `before` again,
 * what it held as they began (`undefined`: nothing). Only while it is one of
 * them: what another page did to it since stands.
 */
export async function undoLife(store: KeyStore, made: ReadonlySet<string>, before: unknown): Promise<LifeUndone> {
  const found: { now: LifeUndone; undone: boolean } = { now: "since", undone: false };
  await store.update({ names: [LIFE] }, (seen) => {
    const value = seen.get(LIFE);
    const held = lifeOf(value);
    if (held && made.has(held.id)) {
      Object.assign(found, { now: "before", undone: true });
      return before === undefined ? { delete: [LIFE] } : { put: [[LIFE, before]] };
    }
    const same = before === undefined ? value === undefined : held !== null && held.id === lifeOf(before)?.id;
    found.now = same ? "before" : value === undefined ? "none" : "since";
    return undefined;
  });
  if (found.undone) tellOtherPages();
  return found.now;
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
  private readonly left = new Set<() => void>();
  private readonly bound = new WeakMap<KeyStore, KeyStore>();
  constructor(
    readonly id: string,
    /** Whose sign-in it is. */
    readonly account: string,
    private readonly raw: KeyStore,
    private readonly storage: AccountStorage,
    /** Where it hears that another page may have ended or replaced the sign-in ({@link current} then reads it). */
    hints: LifeHints | null = null,
  ) {
    this.store = this.bind(raw);
    const off = hints?.subscribe(() => void this.current());
    if (off) this.halt.signal.addEventListener("abort", off, { once: true });
  }

  /** `store` — the key store itself, or another connection to it (the mirror key's) — bound to this sign-in as {@link store} is: the same one for the same store. */
  bind(store: KeyStore): KeyStore {
    let bound = this.bound.get(store);
    if (!bound) this.bound.set(store, (bound = lifeBoundStore(store, this.id, () => this.leave())));
    return bound;
  }

  /**
   * Whether the account goes on: the browser is still in this sign-in, read
   * now (`life/v1`), and the account did not stop. A page that finds the
   * browser signed out, wiped or signed in again since — another page did it
   * — stops, and is told so ({@link onLeft}). A store that does not answer is
   * no end: the writes after it say whether it is.
   */
  async current(): Promise<boolean> {
    if (this.stopped) return false;
    let value: unknown;
    try {
      value = await this.raw.get(LIFE);
    } catch {
      return !this.stopped;
    }
    if (lifeOf(value)?.id === this.id) return !this.stopped;
    this.leave();
    return false;
  }

  /** Told once, when this page finds the browser no longer in its sign-in, its account still going ({@link current}): it stopped just before. */
  onLeft(fn: () => void): () => void {
    this.left.add(fn);
    return () => this.left.delete(fn);
  }

  /** Another page ended the sign-in: stop, and tell — not when the account stopped already (its sign-out, its wipe, a refusal), which goes its own way. */
  private leave(): void {
    if (this.stopped) return;
    console.info("cloud account: this browser is no longer in the sign-in this page opened into: the page stops");
    this.stop();
    for (const fn of [...this.left]) {
      try {
        fn();
      } catch {
        // a listener's problem
      }
    }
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

/** Another page of the browser signed in since the person chose the sign-in that would have taken its place ({@link SignInPlace}): nothing was written over it. */
export class SignedInElsewhere extends Error {
  constructor() {
    super("this browser was signed in from another page meanwhile: that sign-in stays");
    this.name = "SignedInElsewhere";
  }
}

/** The id of the sign-in `life/v1` names, holding `value`: `null`, none; `""`, one it cannot read. */
const lifeId = (value: unknown): string | null => (value === undefined ? null : (lifeOf(value)?.id ?? ""));

/**
 * What the browser was signed in as when the person chose to sign in on this
 * page: nothing, or a sign-in that is over. That is all the new one may take
 * the place of. It may come long after the choice (offline at first, a screen
 * in between that asks for something), and another page may have signed in by
 * then: nobody chose to end that one.
 *
 * It goes by both things a sign-in keeps: `life/v1`, made first, and the
 * kept session, which follows once the hub gave it one.
 */
export class SignInPlace {
  /** The sign-in this one made itself, in an earlier try. */
  private own: string | null = null;

  private constructor(
    private readonly life: string | null,
    private readonly token: string | null,
  ) {}

  /** The browser as it is now. A store that does not answer names no sign-in: whatever it names later is taken for another's. */
  static async read(store: KeyStore): Promise<SignInPlace> {
    const token = loadSession()?.token ?? null;
    return new SignInPlace(
      await store.get(LIFE).then(lifeId, () => null),
      token,
    );
  }

  /** Whether somebody else is signed in here by now, `life/v1` holding `value`. */
  takenBy(value: unknown): boolean {
    const life = lifeId(value);
    if (life !== null && life === this.own) return false;
    const token = loadSession()?.token ?? null;
    return (life !== null && life !== this.life) || (token !== null && token !== this.token);
  }

  async taken(store: KeyStore): Promise<boolean> {
    return this.takenBy(await store.get(LIFE));
  }

  /** The sign-in made in this place. */
  made(id: string): void {
    this.own = id;
  }
}

/**
 * The sign-in a password sign-in to `account` opens into: always a new one,
 * in place of whatever the browser was in — this account's too — unless
 * `place` says what it may take the place of: else {@link SignedInElsewhere},
 * decided in the transaction that writes it. A page still
 * open under that one (one waiting to wipe this browser, frozen in the
 * background, or replaced by a new device of the account) never holds the
 * new id, so nothing it does later touches what the new sign-in keeps.
 */
export async function startLife(store: KeyStore, account: string, storage: AccountStorage, place?: SignInPlace): Promise<string> {
  const id = newId();
  await store.update({ names: [LIFE] }, (seen) => {
    if (place?.takenBy(seen.get(LIFE))) throw new SignedInElsewhere();
    return { put: [[LIFE, { v: 1, id, account }]] };
  });
  place?.made(id);
  writeTo(storage, LIFE_IN_IDB, "1");
  tellOtherPages();
  return id;
}

/**
 * Whether a kept device session of `account` may go on opening, asked before
 * anything is read, made or noted for it: the browser is in a sign-in of
 * `account` (its `id`), or — a browser from before the record — has never had
 * one (`id` `null`). Not (`null`) when it was signed out or wiped since, or is
 * in another account's sign-in. A store that does not answer is left to the
 * reads after, which say so. {@link resumeLife} decides for good, in one
 * transaction.
 */
export async function mayResumeLife(store: KeyStore, account: string, storage: AccountStorage): Promise<{ id: string | null } | null> {
  let value: unknown;
  try {
    value = await store.get(LIFE);
  } catch {
    return { id: null };
  }
  if (value === undefined) return readFrom(storage, LIFE_IN_IDB) === null ? { id: null } : null;
  const held = lifeOf(value);
  return held?.account === account ? { id: held.id } : null;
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
