/**
 * Browser storage isolation for the standalone preview shell.
 *
 * Installed before any application module loads so preview state never reads
 * or overwrites a developer's real `localStorage`, `sessionStorage`, or
 * `rh-local-cache` IndexedDB entries.
 *
 * Scope boundaries:
 * - Isolated here: `localStorage`, `sessionStorage`, and `indexedDB` (shadowed
 *   with `undefined` so `lib/local-cache.ts` treats lookups as instant misses;
 *   or, for a page that asks whether the browser has one, with a factory that
 *   opens nothing: {@link PreviewStorageHandle.closedIndexedDb}).
 * - NOT isolated here: same-origin Service Workers, `CacheStorage`, and
 *   cookies. Keep preview on its own dedicated origin (default `vite` port
 *   `5181`, distinct from `5180` / `8700`) so an existing production Service
 *   Worker cannot intercept navigation or share cookies/caches.
 * - Fail-closed: if any storage property cannot be shadowed on `target`,
 *   {@link installPreviewStorage} throws {@link PreviewStorageIsolationError}
 *   rather than silently falling back to real browser storage.
 */

export class PreviewStorageIsolationError extends Error {
  readonly property: string;

  constructor(property: string, cause?: unknown) {
    super(
      `Preview refused to start: could not isolate "${property}" on this window. ` +
        "Open preview on its dedicated origin without a frozen storage object.",
      cause !== undefined ? { cause } : undefined,
    );
    this.name = "PreviewStorageIsolationError";
    this.property = property;
  }
}

export interface PreviewStorageHandle {
  readonly local: Storage;
  readonly session: Storage;
  /** Clear isolated storage while optionally keeping keys such as theme/lang. */
  reset(preserveLocalKeys?: readonly string[]): void;
  /** Whether `indexedDB` is there but opens nothing (as in a browser that keeps none), or is not there at all (as it starts). */
  closedIndexedDb(there: boolean): void;
}

/** An `indexedDB` every open of which fails, as a browser that keeps no storage answers. Nothing is read or written. */
function createClosedIndexedDb() {
  return {
    open() {
      const request = {
        error: new DOMException("the preview keeps no IndexedDB", "InvalidStateError"),
        onerror: null as ((event: Event) => void) | null,
      };
      queueMicrotask(() => request.onerror?.(new Event("error")));
      return request;
    },
  };
}

export function createMemoryStorage(): Storage {
  const store = new Map<string, string>();
  return {
    get length(): number {
      return store.size;
    },
    key(index: number): string | null {
      if (index < 0 || index >= store.size) return null;
      return [...store.keys()][index] ?? null;
    },
    getItem(key: string): string | null {
      return store.has(key) ? (store.get(key) ?? null) : null;
    },
    setItem(key: string, value: string): void {
      store.set(String(key), String(value));
    },
    removeItem(key: string): void {
      store.delete(key);
    },
    clear(): void {
      store.clear();
    },
  };
}

function shadowProperty(target: object, name: string, value: unknown): void {
  try {
    Object.defineProperty(target, name, {
      configurable: true,
      enumerable: true,
      writable: true,
      value,
    });
  } catch (err) {
    throw new PreviewStorageIsolationError(name, err);
  }
  const actual = (target as Record<string, unknown>)[name];
  if (actual !== value) {
    throw new PreviewStorageIsolationError(name);
  }
}

/**
 * Replace `localStorage`, `sessionStorage`, and `indexedDB` on `target` with
 * isolated in-memory equivalents (and `undefined` for IndexedDB). Throws
 * {@link PreviewStorageIsolationError} if any property cannot be replaced.
 */
export function installPreviewStorage(target: typeof globalThis = globalThis): PreviewStorageHandle {
  const local = createMemoryStorage();
  const session = createMemoryStorage();
  shadowProperty(target, "localStorage", local);
  shadowProperty(target, "sessionStorage", session);
  shadowProperty(target, "indexedDB", undefined);

  return {
    local,
    session,
    reset(preserveLocalKeys: readonly string[] = []) {
      const kept = new Map<string, string>();
      for (const key of preserveLocalKeys) {
        const val = local.getItem(key);
        if (val !== null) kept.set(key, val);
      }
      local.clear();
      session.clear();
      for (const [key, val] of kept) local.setItem(key, val);
    },
    closedIndexedDb(there) {
      shadowProperty(target, "indexedDB", there ? createClosedIndexedDb() : undefined);
    },
  };
}
