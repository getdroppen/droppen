/*
 * The slice of IndexedDB the offline copies (`mirror.ts`) are read and
 * written through: the part of an object store the mirror uses, in the one
 * transaction per call `cacheTransact` hands out (`deviceTransact`, in
 * `mirror.ts`: the device copy's records are keyed by machine there).
 */
/** The slice of an `IDBObjectStore` the mirror uses (what `cacheTransact` hands out). */
export interface KvRequest<T> {
  readonly result: T;
  onsuccess: (() => void) | null;
}
export interface KvStore {
  get(key: string): KvRequest<unknown>;
  put(value: unknown, key: string): unknown;
  delete(key: string): unknown;
  /** Every key, or (`prefix`) only those that start with it — read as a key range, not filtered after. */
  getAllKeys(prefix?: string): KvRequest<unknown[]>;
}
/** One transaction: everything `act` starts happens in it. Resolves with what it hands `done`, or `undefined` on any failure. */
export type Transact = <T>(mode: "readonly" | "readwrite", act: (store: KvStore, done: (value: T) => void) => void, ms?: number) => Promise<T | undefined>;

/** `store` as the slice the mirror uses; a prefix is a key range. */
export function kvOf(store: IDBObjectStore): KvStore {
  return {
    get: (key) => store.get(key) as unknown as KvRequest<unknown>,
    put: (value, key) => store.put(value, key),
    delete: (key) => store.delete(key),
    // Callers still check each key's prefix: a store without key ranges (a test's) hands back every key.
    getAllKeys: (prefix) =>
      (prefix === undefined || typeof IDBKeyRange === "undefined"
        ? store.getAllKeys()
        : store.getAllKeys(IDBKeyRange.bound(prefix, `${prefix}\uffff`))) as unknown as KvRequest<unknown[]>,
  };
}
