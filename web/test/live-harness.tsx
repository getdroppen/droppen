// Shared live-DOM test harness: boots jsdom, sets the undici origin, optionally
// installs MemoryStorage, initializes i18next, and provides `openLocalMachine`,
// `noopSocket`, and `mountTree` so render tests don't repeat 50+ lines of setup.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import { domTree, type FakeNode, installLiveDom } from "./live-dom.js";
import { MemoryStorage } from "./storage.js";

type Transport = import("../src/lib/transport/index.js").Transport;
type TransportSocket = ReturnType<Transport["openSocket"]>;

export interface LiveHarnessOptions {
  /** Enable `IS_REACT_ACT_ENVIRONMENT` for tests wrapping renders in `React.act`. */
  act?: boolean;
  /** Origin for Node's undici `Request` resolver (default `"http://device.test"`). */
  origin?: string;
  /** Install an in-memory `localStorage` shim. */
  localStorage?: boolean;
  /** Mark `document.visibilityState = "visible"` and `document.hasFocus = () => true`. */
  visible?: boolean;
  /** Install a no-op `ResizeObserver` stub if not already defined. */
  resizeObserver?: boolean;
  /** Query `document.body` instead of just `container` (needed when testing portaled dialogs). */
  queryBody?: boolean;
  /** i18next translation resources (default `{}` so keys render verbatim in English). */
  resources?: Record<string, { translation: Record<string, string> }>;
  /** Skip i18next initialization (for hook tests that never touch `useTranslation`). */
  skipI18n?: boolean;
}

export interface MountTreeOptions {
  /** Initial memory-router paths (when `withRouter` is true, default `["/"]`). */
  initialEntries?: string[];
  /** Wrap the mounted tree in a TanStack memory router (default `true`). */
  withRouter?: boolean;
  /** QueryClient default query options (default `{ retry: false }`). */
  queryOptions?: Record<string, unknown>;
  /** QueryClient default mutation options (default `{}`). */
  mutationOptions?: Record<string, unknown>;
  /** Seed QueryClient cache entries before rendering. */
  seed?: (client: import("@tanstack/react-query").QueryClient) => void;
  /** Milliseconds to flush after mounting (default `30`; pass `0` to skip). */
  flushMs?: number;
}

/** A no-op WebSocket stub matching `Transport["openSocket"]`. */
export function noopSocket(): TransportSocket {
  return {
    readyState: 0,
    binaryType: "blob",
    send() {},
    close() {},
    onopen: null,
    onmessage: null,
    onclose: null,
  };
}

/** A tiny async tick helper for letting React effects and queries settle. */
export const flush = (ms = 30) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/**
 * Boot a live-DOM test environment once at the top of a test file.
 *
 * Installs jsdom before dynamically importing React, TanStack Query/Router, and
 * Droppen's machine registry so all modules see the live DOM globals on load.
 */
export async function bootLiveTest(options: LiveHarnessOptions = {}) {
  const container = installLiveDom({ act: options.act ?? false });
  if (options.localStorage) {
    Object.defineProperty(globalThis, "localStorage", { value: new MemoryStorage(), configurable: true });
  }
  if (options.visible) {
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
    document.hasFocus = () => true;
  }
  if (options.resizeObserver) {
    (globalThis as Record<string, unknown>).ResizeObserver ??= class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  }
  (globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL(
    options.origin ?? "http://device.test",
  );

  const treeRoot = options.queryBody ? container.ownerDocument.body : container;
  const { all, first } = domTree(treeRoot);

  const i18next = (await import("i18next")).default;
  if (!options.skipI18n) {
    const { initReactI18next } = await import("react-i18next");
    await i18next.use(initReactI18next).init({
      lng: "en",
      resources: options.resources ?? {},
      keySeparator: false,
      nsSeparator: false,
      interpolation: { escapeValue: false },
    });
  }

  const { act } = await import("react");
  const { createRoot } = await import("react-dom/client");
  const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
  const router = await import("@tanstack/react-router");
  const { MachineProvider } = await import("../src/lib/machines/context.js");
  const { LOCAL } = await import("../src/lib/machines/key.js");
  const registry = await import("../src/lib/machines/registry.js");
  const { constantStore } = await import("../src/lib/machines/store.js");

  function openLocalMachine(transport: Transport, name = "studio") {
    registry.setShell("local", LOCAL);
    registry.openMachine(LOCAL, transport, {
      info: constantStore({
        key: LOCAL,
        name,
        state: "online" as const,
        since: 0,
        canManage: true,
        live: "live" as const,
      }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    });
  }

  function makeTestQueryClient(
    queryOptions: Record<string, unknown> = {},
    mutationOptions: Record<string, unknown> = {},
  ) {
    return new QueryClient({
      defaultOptions: {
        queries: { retry: false, ...queryOptions },
        mutations: mutationOptions,
      },
    });
  }

  async function mountTree(node: React.ReactNode, mountOpts: MountTreeOptions = {}) {
    const errors: unknown[] = [];
    const root = createRoot(container as never, {
      onUncaughtError: (error) => void errors.push(error),
      onCaughtError: (error) => void errors.push(error),
    });
    const queryClient = makeTestQueryClient(mountOpts.queryOptions, mountOpts.mutationOptions);
    mountOpts.seed?.(queryClient);

    const useAct = options.act ?? false;
    const withRouter = mountOpts.withRouter ?? true;
    const renderNode = async (next: React.ReactNode) => {
      let tree: React.ReactNode;
      if (withRouter) {
        const routes = router.createRouter({
          routeTree: router.createRootRoute({ component: () => <>{next}</> }),
          history: router.createMemoryHistory({ initialEntries: mountOpts.initialEntries ?? ["/"] }),
        });
        await routes.load();
        tree = (
          <QueryClientProvider client={queryClient}>
            <MachineProvider machine={LOCAL}>
              <router.RouterProvider router={routes} />
            </MachineProvider>
          </QueryClientProvider>
        );
      } else {
        tree = (
          <QueryClientProvider client={queryClient}>
            <MachineProvider machine={LOCAL}>{next}</MachineProvider>
          </QueryClientProvider>
        );
      }
      if (useAct) {
        await act(async () => {
          root.render(tree);
        });
      } else {
        root.render(tree);
      }
    };

    await renderNode(node);
    const waitMs = mountOpts.flushMs ?? 30;
    if (waitMs > 0) {
      if (useAct) {
        await act(async () => {
          await flush(waitMs);
        });
      } else {
        await flush(waitMs);
      }
    }

    return {
      root,
      errors,
      queryClient,
      rerender: renderNode,
      unmount: () => {
        if (useAct) {
          act(() => {
            root.unmount();
          });
        } else {
          root.unmount();
        }
        queryClient.clear();
      },
    };
  }

  return {
    container: container as FakeNode,
    all,
    first,
    flush,
    i18next,
    LOCAL,
    registry,
    router,
    createRoot,
    QueryClient,
    QueryClientProvider,
    MachineProvider,
    noopSocket,
    openLocalMachine,
    makeTestQueryClient,
    mountTree,
  };
}
