// An IndexedDB in memory, with the transaction rules the stores that keep
// what they must not lose rely on (`lib/hub/seen-store.ts`,
// `lib/e2e/keystore.ts`). Every connection a factory opens is a page of one
// browser: they share the database.
import { indexedDbKeyStore, type KeyStore, MemoryKeyStore } from "../src/lib/e2e/keystore.js";

const task = (fn: () => void) => void setTimeout(fn, 0);

/**
 * An `IDBFactory` holding one database in memory, with IndexedDB's
 * transaction rules as far as the stores meet them:
 * - transactions run one after another, in the order they were made, across
 *   every connection (every page);
 * - each request is answered a task later; a transaction takes requests only
 *   while it is being made (until the first microtask after) and inside its
 *   requests' callbacks — one asked for after an `await` throws
 *   `TransactionInactiveError`, stricter than browsers are, as WebKit was;
 * - it commits once no request of it is pending after a callback ran (one
 *   that never asked for anything, once it is no longer being made), or is
 *   aborted (`abort()`), and then nothing it wrote is kept;
 * - a commit can fail (`state.failCommits`: the names of the errors the next
 *   commits fail with, as a full disk does): the transaction aborts instead,
 *   its requests having succeeded, and nothing it wrote is kept.
 * `failOpens`: the names of the errors the first opens fail with.
 * `activeUntil: "task"`: a transaction being made takes requests until the
 * task that made it ends, its microtasks included, as the specification and
 * today's browsers have it, rather than only until the first microtask.
 * `abort`: how `abort()` goes — its `abort` event a task later, as the
 * specification has it (`"task"`, the default); the event at once, inside
 * the call (`"at once"`); or refused with `InvalidStateError`, the
 * transaction going on to commit (`"refused"`). The last two are no
 * browser's, kept for code that must not depend on the first.
 */
export function fakeIndexedDb(failOpens: string[] = [], opts: { activeUntil?: "microtask" | "task"; abort?: "task" | "at once" | "refused" } = {}) {
  const data = new Map<string, unknown>();
  let exists = false;
  let last: Promise<void> = Promise.resolve();
  const state = {
    opened: 0,
    transactions: 0,
    last: null as null | { onclose: (() => void) | null; closed: boolean },
    failCommits: [] as string[],
  };

  const transaction = (mode: IDBTransactionMode) => {
    state.transactions++;
    const staged = new Map<string, { value: unknown } | null>();
    let cleared = false;
    let active = true;
    let asked = 0;
    let pending = 0;
    let finished = false;
    const before = last;
    let finish!: () => void;
    last = new Promise<void>((r) => (finish = r));
    const tx = {
      oncomplete: null as null | (() => void),
      onabort: null as null | (() => void),
      onerror: null as null | (() => void),
      error: null as unknown,
      objectStore: () => store,
      abort() {
        if (finished) throw new DOMException("the transaction is over", "InvalidStateError");
        if (opts.abort === "refused") throw new DOMException("the transaction is committing", "InvalidStateError");
        finished = true;
        const aborted = () => {
          tx.onabort?.();
          finish();
        };
        if (opts.abort === "at once") aborted();
        else task(aborted);
      },
    };
    const commit = () => {
      finished = true;
      const failure = state.failCommits.shift();
      if (failure) {
        tx.error = new DOMException(`the transaction could not commit (${failure})`, failure);
        task(() => {
          tx.onabort?.();
          finish();
        });
        return;
      }
      if (cleared) data.clear();
      for (const [k, v] of staged) {
        if (v === null) data.delete(k);
        else data.set(k, v.value);
      }
      task(() => {
        tx.oncomplete?.();
        finish();
      });
    };
    (opts.activeUntil === "task" ? task : queueMicrotask)(() => {
      active = false;
      // Never asked for anything: it commits all the same, in its turn.
      if (asked === 0) void before.then(() => task(() => void (finished || commit())));
    });
    const request = (run: () => unknown) => {
      if (!active || finished) throw new DOMException("the transaction is not active", "TransactionInactiveError");
      asked++;
      pending++;
      const req = { result: undefined as unknown, error: null, onsuccess: null as null | (() => void), onerror: null as null | (() => void) };
      void before.then(() =>
        task(() => {
          if (finished) return;
          req.result = run();
          pending--;
          active = true;
          try {
            req.onsuccess?.();
          } finally {
            active = false;
          }
          if (pending === 0 && !finished) commit();
        }),
      );
      return req;
    };
    const writable = () => {
      if (mode === "readonly") throw new DOMException("read only", "ReadOnlyError");
    };
    /** The names stored as this transaction sees them: what it staged over what was committed. */
    const names = () => {
      const seen = new Set(cleared ? [] : data.keys());
      for (const [k, v] of staged) {
        if (v === null) seen.delete(k);
        else seen.add(k);
      }
      return [...seen].sort();
    };
    const store = {
      get: (key: string) => request(() => (staged.has(key) ? staged.get(key)?.value : cleared ? undefined : structuredClone(data.get(key)))),
      getAllKeys: (range?: { lower: string; upper: string }) => request(() => names().filter((k) => !range || (k >= range.lower && k <= range.upper))),
      put: (value: unknown, key: string) => {
        writable();
        const copy = structuredClone(value);
        return request(() => void staged.set(key, { value: copy }));
      },
      delete: (key: string) => {
        writable();
        return request(() => void staged.set(key, null));
      },
      clear: () => {
        writable();
        return request(() => {
          cleared = true;
          staged.clear();
        });
      },
    };
    return tx;
  };

  const factory = {
    open() {
      state.opened++;
      const req = {
        result: null as unknown,
        error: null as unknown,
        onupgradeneeded: null as null | ((e: { oldVersion: number }) => void),
        onsuccess: null as null | (() => void),
        onerror: null as null | (() => void),
      };
      task(() => {
        const failure = failOpens.shift();
        if (failure) {
          req.error = new DOMException(`open failed (${failure})`, failure);
          return req.onerror?.();
        }
        const conn = {
          onclose: null as (() => void) | null,
          onversionchange: null as (() => void) | null,
          closed: false,
          createObjectStore() {},
          close() {
            conn.closed = true;
          },
          transaction: (_store: string, mode: IDBTransactionMode) => {
            if (conn.closed) throw new DOMException("the connection is closing", "InvalidStateError");
            return transaction(mode);
          },
        };
        req.result = conn;
        if (!exists) req.onupgradeneeded?.({ oldVersion: 0 });
        exists = true;
        state.last = conn;
        req.onsuccess?.();
      });
      return req;
    },
  };
  return { factory: factory as unknown as IDBFactory, data, state };
}

/** A browser's key store: `page()` is a new page of it (its own store over the browser's records, kept in `disk`). */
export interface KeyStoreBrowser {
  page(): KeyStore;
  disk: Map<string, unknown>;
}

/** The two kinds of key store, each a browser of its own: memory (tests, no IndexedDB) and IndexedDB, held to the same tests. */
export const keyStoreBrowsers: { name: string; make(): KeyStoreBrowser }[] = [
  {
    name: "memory",
    make() {
      const disk = new Map<string, unknown>();
      return { disk, page: () => new MemoryKeyStore(disk) };
    },
  },
  {
    name: "IndexedDB",
    make() {
      const { factory, data } = fakeIndexedDb();
      return { disk: data, page: () => indexedDbKeyStore(factory, "rh-e2e-test") };
    },
  },
];
