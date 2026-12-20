/*
 * A page's account stopping (`AccountLife.stop`, from `CloudAccount.stopSession`:
 * a sign-out, a wipe, a refusal, a fork, the page moving on to another): from
 * then on it sends nothing and writes nothing, however late its work comes
 * back. The account holds a stopped flag and an abort signal for it — the
 * flag set first, then the signal aborted — and every way out of the page and
 * every local write of the account goes through a gate here, or asks the
 * flag itself:
 *
 * - its hub requests (`HubApi.gated`, over {@link gatedFetch}): none goes once
 *   stopped, one under way is aborted, and an answer that comes after is
 *   dropped — its caller gets {@link AccountStopped}; a session renewal, and
 *   the request a 401 sends again, among them;
 * - its key store writes ({@link gatedStore}: the vaults', the keyring
 *   copy's, the mirror key's), refused as they are asked for, an update
 *   inside its own transaction;
 * - its notes in `localStorage` ({@link gatedStorage}: `CloudAccount.write`,
 *   and the records kept for it elsewhere), neither written nor removed;
 * - its offline copies ({@link gatedTransact}: the mirror's, the status
 *   readers'), not written once stopped;
 * - the hub connection, the relays, the channels to its machines and the
 *   chain follower stop with the signal (`link.ts`, `relays.ts`, `machine.ts`,
 *   `follow.ts`); the seen record, the re-encryptions asked for again and the
 *   host names ask the flag (`chain-trust.ts`, `deliver.ts`, `host-names.ts`).
 *
 * What it takes from its mailbox has a gate of its own (`AccountLife.mail`):
 * a sign-out stops it first — the chain follower, a read of the mailbox, an
 * acknowledgement ({@link takesMail}) — while the account still lets go of
 * its push subscription, and stops the rest after.
 *
 * The signal cuts short what is under way; what has already come back and is
 * about to write is held by the gates, which read the flag as late as they
 * can (inside the key store's transaction, at the write itself). What ends
 * the account goes around them on purpose, as it only ever forgets: a wipe's
 * deletions (`wipe.ts`), a sign-out's logout (`HubApi.logout`), and the
 * clearing of the device's copies (`cacheWipe`, which seals them).
 */
import type { KeyStore } from "@/lib/e2e";
import type { AccountStorage, CrossTab } from "../account-storage";
import type { Transact } from "../mirror-store";

/** A page's account as the gates read it: whether it stopped (for good), and the signal aborted just after. */
export interface Gate {
  readonly stopped: boolean;
  readonly signal: AbortSignal;
}

/** What a gate answers once the account stopped: nothing was sent or written for it. */
export class AccountStopped extends Error {
  constructor() {
    super("this page's account stopped (signed out, wiped or let go of): nothing more is sent or written for it");
    this.name = "AccountStopped";
  }
}

/** A gate that stops once and for good ({@link stop}): its flag set first, then its signal aborted. */
export class Halt implements Gate {
  private readonly aborting = new AbortController();
  private halted = false;

  get stopped(): boolean {
    return this.halted;
  }

  get signal(): AbortSignal {
    return this.aborting.signal;
  }

  stop(): void {
    if (this.halted) return;
    this.halted = true;
    this.aborting.abort(new AccountStopped());
  }
}

/** Throws {@link AccountStopped} once `gate` stopped. */
export function assertLive(gate: Gate): void {
  if (gate.stopped) throw new AccountStopped();
}

type Fetch = (input: string, init?: RequestInit) => Promise<Response>;

/** `own` and `gate` as one signal: aborted with either. */
function eitherSignal(own: AbortSignal | null | undefined, gate: AbortSignal): AbortSignal {
  if (!own || own === gate) return gate;
  if (typeof AbortSignal.any === "function") return AbortSignal.any([own, gate]);
  const both = new AbortController();
  for (const s of [own, gate]) {
    if (s.aborted) both.abort(s.reason);
    else s.addEventListener("abort", () => both.abort(s.reason), { once: true });
  }
  return both.signal;
}

/**
 * `fetch` as an account sends (`HubApi.gated`): nothing once `gate` stopped;
 * a request under way is aborted with it (its own signal kept), and what it
 * answers is dropped when the account stopped before the answer came — a
 * `fetch` that does not heed the signal included. Either way the caller gets
 * {@link AccountStopped}.
 */
export function gatedFetch(fetch: Fetch, gate: Gate): Fetch {
  return (input, init) =>
    new Promise<Response>((resolve, reject) => {
      if (gate.stopped) return reject(new AccountStopped());
      const stop = () => reject(new AccountStopped());
      gate.signal.addEventListener("abort", stop, { once: true });
      const settled = () => gate.signal.removeEventListener("abort", stop);
      fetch(input, { ...init, signal: eitherSignal(init?.signal, gate.signal) }).then(
        (res) => {
          settled();
          if (gate.stopped) reject(new AccountStopped());
          else resolve(res);
        },
        (error: unknown) => {
          settled();
          reject(gate.stopped ? new AccountStopped() : error);
        },
      );
    });
}

/** Each store as each gate lets it be written ({@link gatedStore}): one per store, as caches are kept per store (the wrap key's, the mirror key's). */
const gatedStores = new WeakMap<Gate, WeakMap<KeyStore, KeyStore>>();

/**
 * `store` as an account writes to it: nothing once the account stopped
 * ({@link AccountStopped}). An `update` asks `gate` inside its own
 * transaction, as its change is decided — as late as it can be asked; a
 * `put` or a `delete` as it is asked for, the store's own one-write
 * transaction then taken in the order asked (before a wipe's, which is asked
 * after the stop). Reads are the store's own. The same one for the same store
 * and gate.
 */
export function gatedStore(store: KeyStore, gate: Gate): KeyStore {
  let ofGate = gatedStores.get(gate);
  if (!ofGate) gatedStores.set(gate, (ofGate = new WeakMap()));
  let gated = ofGate.get(store);
  if (!gated) ofGate.set(store, (gated = gateWrites(store, gate)));
  return gated;
}

function gateWrites(store: KeyStore, gate: Gate): KeyStore {
  const update: KeyStore["update"] = (read, change) => {
    if (gate.stopped) return Promise.reject(new AccountStopped());
    return store.update(read, (seen) => {
      assertLive(gate);
      return change(seen);
    });
  };
  return {
    get: (name) => store.get(name),
    put: (name, value) => (gate.stopped ? Promise.reject(new AccountStopped()) : store.put(name, value)),
    delete: (name) => (gate.stopped ? Promise.reject(new AccountStopped()) : store.delete(name)),
    update,
    reopen: () => store.reopen?.(),
    createdAfresh: () => store.createdAfresh?.() ?? false,
    list: store.list && ((prefix) => store.list!(prefix)),
  };
}

/**
 * Whether `method` `url` takes from the account's mailbox — reads it
 * (`GET /v1/mailbox`) or acknowledges a mail (`DELETE /v1/mailbox/{id}`) —
 * rather than sends to one: what the account's mail gate holds
 * (`AccountLife.mail`, `HubApi.gated`).
 */
export function takesMail(url: string, method = "GET"): boolean {
  const path = new URL(url, "http://hub.invalid").pathname;
  const verb = method.toUpperCase();
  return (verb === "GET" && path === "/v1/mailbox") || (verb === "DELETE" && path.startsWith("/v1/mailbox/"));
}

/**
 * `transact` as an account writes its offline copies (the mirror's, the
 * status readers'): no write once `gate` stopped — asked as the transaction is
 * asked for, and again at each write inside it — and reads as they were. A
 * write refused resolves `undefined`, as any write that did not land.
 */
export function gatedTransact(transact: Transact, gate: Gate): Transact {
  return (mode, act, ms) => {
    if (mode === "readonly") return transact(mode, act, ms);
    if (gate.stopped) return Promise.resolve(undefined);
    return transact(
      mode,
      (store, done) => {
        if (gate.stopped) return;
        act(
          {
            get: (key) => store.get(key),
            getAllKeys: (prefix) => store.getAllKeys(prefix),
            put: (value, key) => (gate.stopped ? undefined : store.put(value, key)),
            delete: (key) => (gate.stopped ? undefined : store.delete(key)),
          },
          done,
        );
      },
      ms,
    );
  };
}

/** `storage` as an account keeps its notes there: once it stopped, nothing is written or removed. Reads are the storage's own. */
export function gatedStorage(storage: AccountStorage, gate: Gate): AccountStorage {
  return {
    getItem: (key) => storage.getItem(key),
    setItem: (key, value) => {
      if (!gate.stopped) storage.setItem(key, value);
    },
    removeItem: (key) => {
      if (!gate.stopped) storage.removeItem(key);
    },
  };
}

/** `crossTab` as an account tells the other tabs: nothing once it stopped. What they tell is heard until it stops hearing. */
export function gatedCrossTab(crossTab: CrossTab | null, gate: Gate): CrossTab | null {
  return crossTab && { post: (message) => void (gate.stopped || crossTab.post(message)), subscribe: (fn) => crossTab.subscribe(fn) };
}
