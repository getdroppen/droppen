/**
 * Test-only preview bootstrap for Playwright mobile-open scroll regression tests.
 *
 * Served directly by `pnpm dev:preview` at `/test/playwright/cached-acp-preview.html`
 * without altering any file in `web/fixtures/` or `web/preview/` and excluded
 * from both production (`web/dist`) and preview (`web/dist-preview`) builds.
 */
import "@/index.css";
import "../../preview/preview.css";
import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { router } from "@/app/router";
import { AppErrorBoundary } from "@/components/error-boundary";
import { COPY_SCHEMA, feedCopyKey } from "@/features/sessions/feed-copy";
import { resetKnownFeedIndexes } from "@/features/sessions/feed-persist";
import { applyLanguage, rootInLanguage } from "@/i18n";
import { forgetAuthStatus } from "@/lib/auth";
import { ICON_CONTEXT } from "@/lib/icon";
import { LOCAL } from "@/lib/machines/key";
import { closeMachine, openMachine, setShell } from "@/lib/machines/registry";
import { applyThemeMode } from "@/lib/theme";
import type { SocketLike } from "@/lib/transport/types";
import { createTranscriptItem } from "../../fixtures/datasets/sessions";
import { createMockServer, type MockTransport } from "../../fixtures/mock-transport";
import { installPreviewStorage } from "../../preview/storage-isolation";
import {
  CACHED_ACP_SESSION_ID,
  CACHED_ACP_SESSION_KEY,
  createCachedAcpScenario,
} from "./cached-acp-fixture";
import { createMemoryIndexedDB } from "./memory-idb";

interface TestMetrics {
  seenCalls: Array<{ at: number; phase: "cached" | "live" }>;
  firstUnreadCalls: Array<{ at: number; after: string | null; index: number | null; count: number }>;
  historyCalls: Array<{ at: number; before: number; from: number | null; phase: "cached" | "live" }>;
  liveDeliveredAt: number | null;
}

declare global {
  interface Window {
    __cachedScrollMetrics?: TestMetrics;
    __pushLiveMessages?: (count: number) => number;
  }
}

async function boot(): Promise<void> {
  const params = new URLSearchParams(window.location.search);
  const mode = params.get("mode") === "snapshot" ? "snapshot" : "delta";
  const delayMs = Number(params.get("delay") ?? "2500");
  const historyDelayMs = Number(params.get("historyDelay") ?? "250");
  const closeOnce = params.get("closeOnce") === "1";
  const theme = params.get("theme") === "light" ? "light" : "dark";
  const lang = params.get("lang") ?? "zh-CN";
  const initialRoute = params.get("route") ?? "/sessions";

  const storage = installPreviewStorage();
  storage.local.setItem("rh.theme", theme);
  storage.local.setItem("rh.lang", lang);
  document.documentElement.classList.toggle("dark", theme === "dark");

  const bundle = createCachedAcpScenario(mode);
  const idb = createMemoryIndexedDB({
    kv: {
      feeds: [CACHED_ACP_SESSION_KEY],
      [feedCopyKey(CACHED_ACP_SESSION_KEY)]: {
        v: COPY_SCHEMA,
        owner: bundle.state.authStatus.user ?? null,
        value: bundle.cachedFeedState,
      },
    },
  });
  Object.defineProperty(globalThis, "indexedDB", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: idb,
  });

  window.history.replaceState(null, "", initialRoute);
  applyThemeMode(theme);
  await applyLanguage(lang as "en" | "zh-CN" | "zh-TW" | "ja");

  resetKnownFeedIndexes();
  forgetAuthStatus();
  closeMachine(LOCAL, { evenTheHome: true });

  const server = createMockServer(bundle.state, { replyDelayMs: 0 });
  const metrics: TestMetrics = {
    seenCalls: [],
    firstUnreadCalls: [],
    historyCalls: [],
    liveDeliveredAt: null,
  };
  let lastReadAt: string | null = bundle.lastReadAt;
  let delayedFirstDeliver = false;
  let sentCloseOnce = false;
  let targetSubId: number | null = null;

  const isLive = () => metrics.liveDeliveredAt !== null;

  const wrappedTransport: MockTransport = {
    tunneled: server.transport.tunneled,
    get current() {
      return server.transport.current;
    },
    onMode: (fn) => server.transport.onMode(fn),
    socketUrl: (path) => server.transport.socketUrl(path),
    fetch: async (request: Request): Promise<Response> => {
      const url = new URL(request.url, window.location.origin);
      const method = request.method.toUpperCase();

      if (method === "POST" && url.pathname === `/api/sessions/${CACHED_ACP_SESSION_KEY}/seen`) {
        const previousReadAt = lastReadAt;
        metrics.seenCalls.push({ at: performance.now(), phase: isLive() ? "live" : "cached" });
        lastReadAt = bundle.record.summary.updatedAt;
        if (bundle.record.summary.unread || bundle.record.summary.unreadCount > 0) {
          bundle.record.summary = { ...bundle.record.summary, unread: false, unreadCount: 0 };
          server.pushSessionsDelta([bundle.record.summary]);
          server.pushSessionState("acp", CACHED_ACP_SESSION_ID);
        }
        return Response.json({ accepted: true, previousReadAt });
      }

      if (method === "GET" && url.pathname === `/api/sessions/${CACHED_ACP_SESSION_KEY}/first-unread`) {
        const after = url.searchParams.get("after");
        let firstIdx: number | null = null;
        let count = 0;
        const fallbackAt = bundle.record.summary.updatedAt;
        for (let i = 0; i < bundle.record.items.length; i++) {
          const item = bundle.record.items[i]!;
          if (item.role !== "assistant" || item.kind !== "text") continue;
          const at = item.timestamp ?? fallbackAt;
          if (after === null || at > after) {
            if (firstIdx === null) firstIdx = i;
            count++;
          }
        }
        metrics.firstUnreadCalls.push({ at: performance.now(), after, index: firstIdx, count });
        return Response.json({ index: firstIdx, count });
      }

      if (method === "GET" && url.pathname === `/api/sessions/${CACHED_ACP_SESSION_KEY}/history`) {
        const before = Number(url.searchParams.get("before") ?? bundle.record.items.length);
        const fromRaw = url.searchParams.get("from");
        metrics.historyCalls.push({
          at: performance.now(),
          before,
          from: fromRaw !== null ? Number(fromRaw) : null,
          phase: isLive() ? "live" : "cached",
        });
        if (historyDelayMs > 0) {
          await new Promise((r) => setTimeout(r, historyDelayMs));
        }
      }

      return server.transport.fetch(request);
    },
    openSocket: (url: string): SocketLike => {
      const inner = server.transport.openSocket(url);
      let userOnMessage: ((ev: { data: unknown }) => void) | null = null;
      const heldFrames: Array<{ data: unknown }> = [];
      let releaseTimer: ReturnType<typeof setTimeout> | null = null;

      const releaseHeld = () => {
        releaseTimer = null;
        if (metrics.liveDeliveredAt === null) {
          metrics.liveDeliveredAt = performance.now();
        }
        const batch = heldFrames.splice(0, heldFrames.length);
        for (const ev of batch) {
          userOnMessage?.(ev);
        }
      };

      const proxy: SocketLike = {
        get readyState() {
          return inner.readyState;
        },
        get binaryType() {
          return inner.binaryType;
        },
        set binaryType(v) {
          inner.binaryType = v;
        },
        get onopen() {
          return inner.onopen;
        },
        set onopen(fn) {
          inner.onopen = fn;
        },
        get onclose() {
          return inner.onclose;
        },
        set onclose(fn) {
          inner.onclose = fn;
        },
        get onmessage() {
          return userOnMessage;
        },
        set onmessage(fn) {
          userOnMessage = fn;
        },
        send(data: string) {
          try {
            const parsed = JSON.parse(data) as {
              type?: string;
              feeds?: Array<{ sub: number; source: string; id: string }>;
            };
            if (parsed.type === "sub" && Array.isArray(parsed.feeds)) {
              for (const f of parsed.feeds) {
                if (f.source === "acp" && f.id === CACHED_ACP_SESSION_ID) {
                  targetSubId = f.sub;
                }
              }
            }
          } catch {
            // ignore non-JSON frames
          }
          inner.send(data);
        },
        close() {
          if (releaseTimer !== null) {
            clearTimeout(releaseTimer);
            releaseTimer = null;
          }
          inner.close();
        },
      };

      inner.onmessage = (ev: { data: unknown }) => {
        let parsed: { sub?: number; type?: string } | null = null;
        try {
          parsed = JSON.parse(String(ev.data)) as { sub?: number; type?: string };
        } catch {
          parsed = null;
        }
        if (
          parsed &&
          targetSubId !== null &&
          parsed.sub === targetSubId &&
          (parsed.type === "delta" || parsed.type === "snapshot" || parsed.type === "state") &&
          closeOnce &&
          !sentCloseOnce
        ) {
          if (releaseTimer === null) {
            const subToClose = targetSubId;
            const scheduleClose = () => {
              if (!document.querySelector(".transcript-scroll")) {
                releaseTimer = setTimeout(scheduleClose, 50);
                return;
              }
              releaseTimer = setTimeout(() => {
                releaseTimer = null;
                sentCloseOnce = true;
                heldFrames.length = 0;
                userOnMessage?.({ data: JSON.stringify({ sub: subToClose, type: "closed" }) });
              }, 250);
            };
            scheduleClose();
          }
          return;
        }
        if (
          parsed &&
          targetSubId !== null &&
          parsed.sub === targetSubId &&
          (parsed.type === "delta" || parsed.type === "snapshot" || parsed.type === "state") &&
          !delayedFirstDeliver &&
          delayMs > 0
        ) {
          heldFrames.push(ev);
          if (releaseTimer === null) {
            releaseTimer = setTimeout(() => {
              delayedFirstDeliver = true;
              releaseHeld();
            }, delayMs);
          }
          return;
        }
        if (
          parsed &&
          targetSubId !== null &&
          parsed.sub === targetSubId &&
          (parsed.type === "delta" || parsed.type === "snapshot") &&
          metrics.liveDeliveredAt === null
        ) {
          metrics.liveDeliveredAt = performance.now();
        }
        userOnMessage?.(ev);
      };

      return proxy;
    },
  };

  window.__cachedScrollMetrics = metrics;
  window.__pushLiveMessages = (count: number) => {
    const fromIndex = bundle.record.items.length;
    const baseMs = Date.parse(bundle.record.summary.updatedAt) + 60_000;
    for (let i = 0; i < count; i++) {
      const idx = fromIndex + i;
      const ts = new Date(baseMs + i * 10_000).toISOString();
      bundle.record.items.push(
        createTranscriptItem({
          role: "assistant",
          kind: "text",
          text: `[New live arrival #${i + 1} / idx ${idx}] Post-navigation update delivered while away from session.`,
          timestamp: ts,
        }),
      );
    }
    const latestTs = bundle.record.items[bundle.record.items.length - 1]!.timestamp!;
    bundle.record.summary = {
      ...bundle.record.summary,
      updatedAt: latestTs,
      unread: true,
      unreadCount: bundle.record.summary.unreadCount + count,
    };
    server.pushSessionDelta("acp", CACHED_ACP_SESSION_ID, fromIndex);
    server.pushSessionState("acp", CACHED_ACP_SESSION_ID);
    server.pushSessionsDelta([bundle.record.summary]);
    return bundle.record.items.length;
  };

  openMachine(LOCAL, wrappedTransport, server.driver);
  setShell("local", LOCAL);

  const queryClient = new QueryClient({
    defaultOptions: { queries: { staleTime: 5_000, retry: false } },
  });
  const root = rootInLanguage(createRoot(document.getElementById("root")!), (children) => (
    <IconContext.Provider value={ICON_CONTEXT}>{children}</IconContext.Provider>
  ));
  root.render(
    <StrictMode>
      <AppErrorBoundary>
        <QueryClientProvider client={queryClient}>
          <RouterProvider router={router} />
        </QueryClientProvider>
      </AppErrorBoundary>
    </StrictMode>,
  );
}

void boot();
