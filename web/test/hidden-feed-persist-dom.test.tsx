// Hidden keep-alive panes must not periodically write offline copies to
// IndexedDB or evict an idle visible session from the 5-slot cache; once a
// hidden pane becomes visible again, it flushes one catch-up copy.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { FakeSocket } from "./fake-socket.js";
import { bootLiveTest } from "./live-harness.js";

/* ── minimal in-memory IndexedDB supporting `rh-local-cache` ───────────── */

interface RecordedPut {
  key: string;
  value: unknown;
}

const idbStore = new Map<string, unknown>();
const idbPuts: RecordedPut[] = [];

function installFakeIndexedDb() {
  const storeNames = {
    contains: (name: string) => name === "kv",
  };
  const fakeDb = {
    objectStoreNames: storeNames,
    createObjectStore: () => ({}),
    transaction: (_storeName: string, _mode: IDBTransactionMode) => {
      const tx: {
        oncomplete: (() => void) | null;
        onerror: (() => void) | null;
        onabort: (() => void) | null;
        objectStore: () => unknown;
      } = {
        oncomplete: null,
        onerror: null,
        onabort: null,
        objectStore: () => ({
          get(key: string) {
            const req: { result: unknown; onsuccess: (() => void) | null } = {
              result: idbStore.get(key),
              onsuccess: null,
            };
            queueMicrotask(() => req.onsuccess?.());
            return req;
          },
          put(value: unknown, key: string) {
            idbStore.set(key, value);
            idbPuts.push({ key, value });
            return {};
          },
          delete(key: string) {
            idbStore.delete(key);
            return {};
          },
          getAllKeys() {
            const req: { result: string[]; onsuccess: (() => void) | null } = {
              result: [...idbStore.keys()],
              onsuccess: null,
            };
            queueMicrotask(() => req.onsuccess?.());
            return req;
          },
        }),
      };
      // Complete the transaction after chained onsuccess microtasks finish.
      setImmediate(() => tx.oncomplete?.());
      return tx;
    },
  };
  const fakeIdb = {
    open: () => {
      const req: {
        result: unknown;
        onupgradeneeded: (() => void) | null;
        onsuccess: (() => void) | null;
        onerror: (() => void) | null;
        onblocked: (() => void) | null;
      } = {
        result: fakeDb,
        onupgradeneeded: null,
        onsuccess: null,
        onerror: null,
        onblocked: null,
      };
      queueMicrotask(() => {
        req.onupgradeneeded?.();
        req.onsuccess?.();
      });
      return req;
    },
  };
  Object.defineProperty(globalThis, "indexedDB", {
    value: fakeIdb,
    configurable: true,
    writable: true,
  });
}

installFakeIndexedDb();

const { container, createRoot, QueryClient, QueryClientProvider, MachineProvider, LOCAL, openLocalMachine } = await bootLiveTest({
  act: true,
  visible: true,
});

const { authStatus, forgetAuthStatus } = await import("../src/lib/auth.js");
const { feedHubFor } = await import("../src/app/global-feed.js");
const { PaneVisibilityProvider } = await import("../src/lib/pane-visibility.js");
const { feedCopyKey, KEPT_FEEDS } = await import("../src/features/sessions/feed-copy.js");
const { resetKnownFeedIndexes } = await import("../src/features/sessions/feed-persist.js");
const { useSessionFeed } = await import("../src/features/sessions/use-session-feed.js");

let muxSocket: FakeSocket | null = null;

openLocalMachine({
  fetch: async (request: Request) => {
    const url = new URL(request.url);
    if (url.pathname === "/api/auth/status") {
      return Response.json({ authRequired: false, user: "reader", desktopApp: false });
    }
    return Response.json({ error: "not found" }, { status: 404 });
  },
  socketUrl: async (path: string) => path,
  openSocket: (url: string) => {
    const socket = new FakeSocket(url);
    if (url.startsWith("/api/events")) muxSocket = socket;
    return socket;
  },
} as never);

function makeSnapshot(id: string, endIndex = 3) {
  const items = Array.from({ length: endIndex }, (_, i) => ({
    role: i % 2 === 0 ? "user" : "assistant",
    kind: "text",
    text: `${id}-item-${i}`,
    timestamp: "2026-11-08T09:00:00.000Z",
  }));
  return {
    type: "snapshot",
    sig: `${id}:sig0`,
    summary: { id, source: "claude", title: `Session ${id}`, status: "idle", updatedAt: "2026-11-08T09:00:00.000Z" },
    canSend: true,
    items,
    startIndex: 0,
    endIndex,
    totalItems: endIndex,
    hasMoreBefore: false,
    prefixFp: `${id}-fp0`,
    startFp: null,
  };
}

function makeDelta(id: string, index: number) {
  return {
    type: "delta",
    sig: `${id}:sig${index}`,
    fromIndex: index,
    items: [
      {
        role: "assistant",
        kind: "text",
        text: `${id}-delta-${index}`,
        timestamp: "2026-11-08T09:01:00.000Z",
      },
    ],
    endIndex: index + 1,
    totalItems: index + 1,
    prefixFp: `${id}-fp${index}`,
  };
}

function FeedPane({ id, visible }: { id: string; visible: boolean }) {
  const pinnedRef = React.useRef(true);
  return (
    <PaneVisibilityProvider visible={visible}>
      <FeedReader id={id} pinnedRef={pinnedRef} />
    </PaneVisibilityProvider>
  );
}

function FeedReader({ id, pinnedRef }: { id: string; pinnedRef: React.RefObject<boolean> }) {
  const { data } = useSessionFeed("claude", id, pinnedRef);
  return <div data-feed={id}>{data?.endIndex ?? 0}</div>;
}

const flush = () => new Promise<void>((resolve) => setImmediate(resolve));

let mounted: { unmount: () => void } | null = null;

afterEach(async () => {
  await React.act(async () => mounted?.unmount());
  mounted = null;
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
  document.dispatchEvent(new window.Event("visibilitychange"));
  idbStore.clear();
  idbPuts.length = 0;
  resetKnownFeedIndexes();
  forgetAuthStatus();
});

after(() => {
  feedHubFor(LOCAL).shutdown();
});

test("hidden panes perform 0 timed writes, do not evict an idle visible session, and flush once when shown again", async (t) => {
  await authStatus();
  t.mock.timers.enable({ apis: ["setTimeout"] });

  const hiddenIds = Array.from({ length: KEPT_FEEDS }, (_, i) => `hidden-${i + 1}`);
  const root = createRoot(container as never);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  let setVisibility: (next: Record<string, boolean>) => void = () => undefined;

  function App() {
    const [vis, setVis] = React.useState<Record<string, boolean>>(() => ({
      active: true,
      ...Object.fromEntries(hiddenIds.map((id) => [id, false])),
    }));
    setVisibility = (next) => setVis((prev) => ({ ...prev, ...next }));
    return (
      <QueryClientProvider client={client}>
        <MachineProvider machine={LOCAL}>
          <FeedPane id="active" visible={vis.active!} />
          {hiddenIds.map((id) => (
            <FeedPane key={id} id={id} visible={vis[id]!} />
          ))}
        </MachineProvider>
      </QueryClientProvider>
    );
  }

  await React.act(async () => root.render(<App />));
  mounted = root;
  // Let initial hydration checks settle and the shared mux socket open.
  for (let i = 0; i < 4; i++) {
    await flush();
    t.mock.timers.tick(350);
  }
  await flush();

  assert.ok(muxSocket, "shared feed hub socket opened");
  await React.act(async () => {
    muxSocket!.open();
    muxSocket!.frame({ type: "hello" });
    await flush();
  });

  const subsById = new Map<string, number>();
  for (const raw of muxSocket.sent) {
    const msg = JSON.parse(raw) as { type?: string; feeds?: Array<{ sub?: number; id?: string }> };
    if (msg.type === "sub" && Array.isArray(msg.feeds)) {
      for (const feed of msg.feeds) {
        if (typeof feed.sub === "number" && typeof feed.id === "string") {
          subsById.set(feed.id, feed.sub);
        }
      }
    }
  }
  assert.ok(subsById.has("active"), "active feed subscribed");
  for (const id of hiddenIds) assert.ok(subsById.has(id), `hidden feed ${id} subscribed`);

  // First persist the visible `active` session and confirm it is cached on disk.
  await React.act(async () => {
    muxSocket!.frame({ sub: subsById.get("active"), ...makeSnapshot("active", 3) });
    t.mock.timers.tick(2500);
    await flush();
    await flush();
  });
  assert.ok(idbStore.has(feedCopyKey("claude/active")), "visible active session is persisted to IndexedDB");

  // Now deliver snapshots to all 5 hidden panes while `active` sits idle.
  await React.act(async () => {
    for (const id of hiddenIds) {
      muxSocket!.frame({ sub: subsById.get(id), ...makeSnapshot(id, 3) });
    }
    t.mock.timers.tick(2500);
    await flush();
    await flush();
  });

  const hiddenPutsBefore = idbPuts.filter((p) => hiddenIds.some((id) => p.key === feedCopyKey(`claude/${id}`)));
  assert.equal(hiddenPutsBefore.length, 0, "hidden panes perform 0 timed writes on initial snapshot");
  assert.ok(
    idbStore.has(feedCopyKey("claude/active")),
    "the idle visibly-read session's offline copy is not evicted by 5 hidden sessions",
  );

  // Stream live deltas across all 5 hidden sessions over multiple 2s intervals while `active` sits idle.
  for (let step = 3; step < 8; step++) {
    await React.act(async () => {
      for (const id of hiddenIds) {
        muxSocket!.frame({ sub: subsById.get(id), ...makeDelta(id, step) });
      }
      t.mock.timers.tick(2500);
      await flush();
      await flush();
    });
  }

  const hiddenPutsDuring = idbPuts.filter((p) => hiddenIds.some((id) => p.key === feedCopyKey(`claude/${id}`)));
  assert.equal(hiddenPutsDuring.length, 0, "0 timed writes while hidden across multiple 2s intervals");
  assert.ok(
    idbStore.has(feedCopyKey("claude/active")),
    "the idle visibly-read session's offline copy is not evicted by 5 hidden streaming sessions",
  );

  // Restore visibility of hidden-1: it should flush exactly 1 catch-up copy with its latest endIndex (8).
  const putsBeforeRestore = idbPuts.filter((p) => p.key === feedCopyKey("claude/hidden-1")).length;
  await React.act(async () => setVisibility({ "hidden-1": true }));
  await flush();
  await flush();

  const putsAfterRestore = idbPuts.filter((p) => p.key === feedCopyKey("claude/hidden-1"));
  assert.equal(putsAfterRestore.length, putsBeforeRestore + 1, "restoring visibility flushes 1 catch-up copy");
  const savedRecord = idbStore.get(feedCopyKey("claude/hidden-1")) as { value?: { endIndex?: number } };
  assert.equal(savedRecord?.value?.endIndex, 8, "catch-up copy holds the latest window accumulated while hidden");

  // No further deltas -> no extra timed writes after the catch-up save.
  await React.act(async () => {
    t.mock.timers.tick(5000);
    await flush();
    await flush();
  });
  assert.equal(
    idbPuts.filter((p) => p.key === feedCopyKey("claude/hidden-1")).length,
    putsBeforeRestore + 1,
    "no duplicate timed write after catch-up save",
  );
});

test("backgrounding the browser tab keeps 2s timed writes running for a pane visible in the pane tree", async (t) => {
  await authStatus();
  t.mock.timers.enable({ apis: ["setTimeout"] });

  const root = createRoot(container as never);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });

  await React.act(async () =>
    root.render(
      <QueryClientProvider client={client}>
        <MachineProvider machine={LOCAL}>
          <FeedPane id="bg-tab-visible" visible={true} />
        </MachineProvider>
      </QueryClientProvider>,
    ),
  );
  mounted = root;
  await React.act(async () => {
    for (let i = 0; i < 4; i++) {
      await flush();
      t.mock.timers.tick(350);
    }
    await flush();
  });

  assert.ok(muxSocket, "shared feed hub socket opened");
  if (muxSocket.readyState === 0) {
    await React.act(async () => {
      muxSocket!.open();
      muxSocket!.frame({ type: "hello" });
      await flush();
    });
  }

  let sub: number | undefined;
  for (const raw of muxSocket.sent) {
    const msg = JSON.parse(raw) as { type?: string; feeds?: Array<{ sub?: number; id?: string }> };
    if (msg.type === "sub" && Array.isArray(msg.feeds)) {
      const found = msg.feeds.find((f) => f.id === "bg-tab-visible");
      if (typeof found?.sub === "number") sub = found.sub;
    }
  }
  assert.ok(sub !== undefined, "visible pane feed subscribed");

  await React.act(async () => {
    muxSocket!.frame({ sub, ...makeSnapshot("bg-tab-visible", 3) });
    t.mock.timers.tick(2500);
    await flush();
    await flush();
  });
  assert.equal(
    (idbStore.get(feedCopyKey("claude/bg-tab-visible")) as { value?: { endIndex?: number } })?.value?.endIndex,
    3,
    "initial snapshot persisted while tab is visible",
  );

  // Switch browser tab to background while the pane remains visible in the pane tree.
  await React.act(async () => {
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
    document.dispatchEvent(new window.Event("visibilitychange"));
  });

  // Stream deltas while the tab is hidden; 2s timed writes must continue.
  const putsBeforeBg = idbPuts.filter((p) => p.key === feedCopyKey("claude/bg-tab-visible")).length;
  await React.act(async () => {
    muxSocket!.frame({ sub, ...makeDelta("bg-tab-visible", 3) });
    t.mock.timers.tick(2500);
    await flush();
    await flush();
  });

  const putsAfterBg = idbPuts.filter((p) => p.key === feedCopyKey("claude/bg-tab-visible"));
  assert.equal(putsAfterBg.length, putsBeforeBg + 1, "pane visible in tree still persists on 2s timer when tab is backgrounded");
  assert.equal(
    (idbStore.get(feedCopyKey("claude/bg-tab-visible")) as { value?: { endIndex?: number } })?.value?.endIndex,
    4,
    "backgrounded tab persists the latest delta for the pane visible in the tree",
  );
});
