/**
 * Minimal in-memory `IDBFactory` shim for Playwright tests against `pnpm dev:preview`.
 *
 * Implements only the subset used by `web/src/lib/local-cache.ts` and
 * `web/src/features/sessions/feed-persist.ts` (`open`, `createObjectStore`,
 * `transaction`, `objectStore`, `get`, `put`, `delete`, `clear`, `getAllKeys`)
 * so tests can deterministically seed a device-cached `FeedState` without ever
 * touching real browser IndexedDB.
 */

interface MiniRequest<T = unknown> {
  result: T;
  error: DOMException | null;
  onsuccess: ((ev: Event) => void) | null;
  onerror: ((ev: Event) => void) | null;
  onupgradeneeded?: ((ev: Event) => void) | null;
  onblocked?: ((ev: Event) => void) | null;
}

function makeRequest<T>(value: T): MiniRequest<T> {
  return {
    result: value,
    error: null,
    onsuccess: null,
    onerror: null,
  };
}

export function createMemoryIndexedDB(initialStores: Record<string, Record<string, unknown>> = {}): IDBFactory {
  const databases = new Map<string, Map<string, Map<string, unknown>>>();

  const getDbStores = (name: string): Map<string, Map<string, unknown>> => {
    let db = databases.get(name);
    if (!db) {
      db = new Map();
      for (const [storeName, entries] of Object.entries(initialStores)) {
        db.set(storeName, new Map(Object.entries(entries)));
      }
      databases.set(name, db);
    }
    return db;
  };

  const factory = {
    open(name: string): IDBOpenDBRequest {
      const stores = getDbStores(name);
      const dbObj = {
        name,
        version: 1,
        objectStoreNames: {
          contains(storeName: string): boolean {
            return stores.has(storeName);
          },
        },
        createObjectStore(storeName: string) {
          if (!stores.has(storeName)) stores.set(storeName, new Map());
          return {};
        },
        transaction(storeName: string, _mode?: IDBTransactionMode) {
          const map = stores.get(storeName) ?? new Map<string, unknown>();
          stores.set(storeName, map);
          const tx = {
            error: null as DOMException | null,
            oncomplete: null as ((ev: Event) => void) | null,
            onerror: null as ((ev: Event) => void) | null,
            onabort: null as ((ev: Event) => void) | null,
            _pending: 0,
            _scheduledComplete: false,
            _scheduleComplete() {
              if (this._scheduledComplete) return;
              this._scheduledComplete = true;
              const check = () => {
                if (this._pending > 0) {
                  queueMicrotask(check);
                  return;
                }
                this.oncomplete?.(new Event("complete"));
              };
              queueMicrotask(check);
            },
            objectStore() {
              const finishReq = <T>(req: MiniRequest<T>) => {
                tx._pending++;
                tx._scheduleComplete();
                queueMicrotask(() => {
                  try {
                    req.onsuccess?.(new Event("success"));
                  } finally {
                    tx._pending--;
                  }
                });
                return req;
              };
              return {
                get(key: IDBValidKey) {
                  const req = makeRequest(map.get(String(key)));
                  return finishReq(req);
                },
                put(value: unknown, key?: IDBValidKey) {
                  map.set(String(key), value);
                  const req = makeRequest(key);
                  return finishReq(req);
                },
                delete(key: IDBValidKey) {
                  map.delete(String(key));
                  const req = makeRequest(undefined);
                  return finishReq(req);
                },
                clear() {
                  map.clear();
                  const req = makeRequest(undefined);
                  return finishReq(req);
                },
                getAllKeys() {
                  const req = makeRequest([...map.keys()]);
                  return finishReq(req);
                },
              };
            },
          };
          tx._scheduleComplete();
          return tx;
        },
      };

      const openReq = makeRequest(dbObj);
      queueMicrotask(() => {
        openReq.onupgradeneeded?.(new Event("upgradeneeded"));
        openReq.onsuccess?.(new Event("success"));
      });
      return openReq as unknown as IDBOpenDBRequest;
    },
  };

  return factory as unknown as IDBFactory;
}
