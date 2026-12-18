/*
 * The offline copies' records at rest (`mirror.ts`): their shapes, as sealed
 * for the device, whether a record read back is in this schema's shape, and
 * the deleting of those that are not.
 */
import { equal } from "@/lib/e2e";
import { foreignMirrorKey, seg } from "./mirror-keys";
import type { Transact } from "./mirror-store";

/** Bumped whenever a record changes shape; a record of another version is deleted. 2: sealed at rest. */
export const MIRROR_SCHEMA = 2;

/** A stream's copy at rest: whose it is (as its store key says anyway), and the `MirrorRecord` (`mirror.ts`) sealed. */
export interface StoredCopy {
  v: number;
  owner: string;
  machine: string;
  iv: Uint8Array;
  ct: Uint8Array;
}

/** An opened-list entry at rest: the stream id in the clear (it is the store key's), which session it is sealed. */
export interface StoredOpened {
  hex: string;
  iv: Uint8Array;
  ct: Uint8Array;
}

export interface StoredMeta {
  v: number;
  owner: string;
  machine: string;
  opened: StoredOpened[];
}

const isIv = (v: unknown): v is Uint8Array => v instanceof Uint8Array && v.length === 12;
const isCt = (v: unknown): v is Uint8Array => v instanceof Uint8Array && v.length >= 16;

/** Whether `value` is a stream copy in this schema's shape (whether it opens is another matter). */
export function isStoredCopy(value: unknown): value is StoredCopy {
  const v = value as Partial<StoredCopy> | undefined;
  return !!v && typeof v === "object" && v.v === MIRROR_SCHEMA && typeof v.owner === "string" && typeof v.machine === "string" && isIv(v.iv) && isCt(v.ct);
}

function isStoredOpened(value: unknown): value is StoredOpened {
  const v = value as Partial<StoredOpened> | undefined;
  return !!v && typeof v === "object" && typeof v.hex === "string" && isIv(v.iv) && isCt(v.ct);
}

export function isStoredMeta(value: unknown): value is StoredMeta {
  const v = value as Partial<StoredMeta> | undefined;
  return !!v && typeof v === "object" && v.v === MIRROR_SCHEMA && typeof v.owner === "string" && typeof v.machine === "string" && Array.isArray(v.opened) && v.opened.every(isStoredOpened);
}

/** Delete the copy at `key` if it is still the one that would not do (another tab may have saved a good one since). */
export function dropCopy(transact: Transact, key: string, seen: unknown): Promise<void> {
  const ivOf = (v: unknown) => ((v as { iv?: unknown } | null | undefined)?.iv instanceof Uint8Array ? (v as { iv: Uint8Array }).iv : null);
  return transact<void>(
    "readwrite",
    (store) => {
      const req = store.get(key);
      req.onsuccess = () => {
        const now = req.result;
        if (now === undefined) return;
        const a = ivOf(now);
        const b = ivOf(seen);
        if (!isStoredCopy(now) || (a && b && equal(a, b))) store.delete(key);
      };
    },
    2000,
  ).then(() => undefined);
}

const sweeping = new WeakMap<Transact, Map<string, Promise<void>>>();

/**
 * Sweep the device: every copy that is not `account`'s (the device changed
 * hands without a sign-out), and every copy of `account`'s that is not in
 * this schema's sealed shape (plaintext from before it). Copies that are in
 * shape but do not open are deleted as they are read. One sweep at a time per
 * store and account.
 */
export function sweepCopies(transact: Transact, account: string): Promise<void> {
  let byAccount = sweeping.get(transact);
  if (!byAccount) sweeping.set(transact, (byAccount = new Map()));
  const running = byAccount.get(account);
  if (running) return running;
  const copies = `stream/${seg(account)}/`;
  const metas = `streammeta/${seg(account)}/`;
  const work = transact<void>(
    "readwrite",
    (store) => {
      // Only the mirror's own keys: the rest of the device copy (the feed
      // windows, the session lists) is not read at all.
      const seen = new Set<string>();
      for (const range of ["stream/", "streammeta/"]) {
        const keysReq = store.getAllKeys(range);
        keysReq.onsuccess = () => {
          for (const key of keysReq.result) {
            if (typeof key !== "string" || seen.has(key)) continue;
            seen.add(key);
            if (foreignMirrorKey(key, account)) {
              store.delete(key);
              continue;
            }
            const meta = key.startsWith(metas);
            if (!meta && !key.startsWith(copies)) continue;
            const req = store.get(key);
            req.onsuccess = () => {
              if (!(meta ? isStoredMeta(req.result) : isStoredCopy(req.result))) store.delete(key);
            };
          }
        };
      }
    },
    2000,
  )
    .then(() => undefined)
    .finally(() => byAccount.delete(account));
  byAccount.set(account, work);
  return work;
}
