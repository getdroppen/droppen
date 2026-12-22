/**
 * Test-only preview harness for floating jump-to-newest & first-unread checks
 * (`e2e/preview-tests/floating-jump-button.spec.ts`) and before/after captures.
 *
 * Served by `pnpm dev:preview` at `/test/playwright/floating-jump-preview.html`.
 */
import "@/index.css";
import "../../preview/preview.css";
import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { router } from "@/app/router";
import { BlobTransfers, endTransfer, progressTransfer, startTransfer } from "@/components/blob-transfers";
import { AppErrorBoundary } from "@/components/error-boundary";
import { resetKnownFeedIndexes } from "@/features/sessions/feed-persist";
import { dismissSetupToast, showSetupToast } from "@/features/setup/toast";
import { applyLanguage, rootInLanguage } from "@/i18n";
import { forgetAuthStatus } from "@/lib/auth";
import { ICON_CONTEXT } from "@/lib/icon";
import { LOCAL } from "@/lib/machines/key";
import { closeMachine, openMachine, setShell } from "@/lib/machines/registry";
import { applyThemeMode } from "@/lib/theme";
import { createTranscriptItem } from "../../fixtures/datasets/sessions";
import { createMockServer, sessionRecordKey, type MockTransport } from "../../fixtures/mock-transport";
import { installPreviewStorage } from "../../preview/storage-isolation";
import { createFloatingJumpScenario } from "./floating-jump-fixture";

interface FloatingJumpHarness {
  pushUnread: (source: string, id: string, count: number) => void;
  showToast: (text?: string) => void;
  dismissToast: () => void;
  startDownload: (name?: string, received?: number, total?: number) => number;
  clearDownloads: () => void;
}

declare global {
  interface Window {
    __floatingJump?: FloatingJumpHarness;
  }
}

async function boot(): Promise<void> {
  const params = new URLSearchParams(window.location.search);
  const theme = params.get("theme") === "dark" ? "dark" : "light";
  const lang = params.get("lang") ?? "en";
  const route = params.get("route") ?? "/sessions/acp/sess-jump-main";
  const bg = params.get("bg") === "1";

  const storage = installPreviewStorage();
  storage.local.setItem("rh.theme", theme);
  storage.local.setItem("rh.lang", lang);
  document.documentElement.classList.toggle("dark", theme === "dark");
  window.history.replaceState(null, "", route);
  applyThemeMode(theme);
  await applyLanguage(lang as "en" | "zh-CN" | "zh-TW" | "ja");
  resetKnownFeedIndexes();
  forgetAuthStatus();
  closeMachine(LOCAL, { evenTheHome: true });

  const server = createMockServer(createFloatingJumpScenario({ bg }), { replyDelayMs: 0 });
  const transport: MockTransport = {
    tunneled: server.transport.tunneled,
    get current() {
      return server.transport.current;
    },
    onMode: (fn) => server.transport.onMode(fn),
    socketUrl: (path) => server.transport.socketUrl(path),
    openSocket: (url) => server.transport.openSocket(url),
    fetch: async (request: Request): Promise<Response> => {
      const url = new URL(request.url, window.location.origin);
      if (request.method.toUpperCase() === "POST" && url.pathname === "/api/sessions/acp/sess-jump-unread/seen") {
        // Return an earlier previousReadAt so `useFirstUnread` queries `/first-unread` as on a real arrival.
        const res = await server.transport.fetch(request);
        const body = (await res.json()) as { accepted: boolean; previousReadAt: string | null };
        return Response.json({ ...body, previousReadAt: "2026-01-01T00:00:00.000Z" });
      }
      if (request.method.toUpperCase() === "GET" && url.pathname === "/api/sessions/acp/sess-jump-unread/first-unread") {
        return Response.json({ index: 10, count: 16 });
      }
      return server.transport.fetch(request);
    },
  };
  const activeTransfers: number[] = [];

  window.__floatingJump = {
    pushUnread(source, id, count) {
      const record = server.state.sessions.get(sessionRecordKey(source, id));
      if (!record) return;
      const fromIndex = record.items.length;
      for (let i = 0; i < count; i++) {
        record.items.push(
          createTranscriptItem({
            role: "assistant",
            kind: "text",
            model: "Model A",
            text: `Live update ${fromIndex + i + 1}: verified downstream checks with zero regressions.`,
            timestamp: new Date(Date.now() + i * 1000).toISOString(),
          }),
        );
      }
      record.sigSeq += 1;
      server.pushSessionDelta(source, id, fromIndex);
    },
    showToast(text = "Workspace verification completed without issues.") {
      showSetupToast(text, undefined, 60_000);
    },
    dismissToast() {
      dismissSetupToast();
    },
    startDownload(name = "verification-bundle.tar.gz", received = 1_400_000, total = 3_200_000) {
      const id = startTransfer(name);
      progressTransfer(id, received, total);
      activeTransfers.push(id);
      return id;
    },
    clearDownloads() {
      while (activeTransfers.length > 0) {
        const id = activeTransfers.pop()!;
        endTransfer(id);
      }
    },
  };

  openMachine(LOCAL, transport, server.driver);
  setShell("local", LOCAL);

  const queryClient = new QueryClient({ defaultOptions: { queries: { staleTime: 5_000, retry: false } } });
  const root = rootInLanguage(createRoot(document.getElementById("root")!), (children) => (
    <IconContext.Provider value={ICON_CONTEXT}>{children}</IconContext.Provider>
  ));
  root.render(
    <StrictMode>
      <AppErrorBoundary>
        <QueryClientProvider client={queryClient}>
          <RouterProvider router={router} />
          <BlobTransfers />
        </QueryClientProvider>
      </AppErrorBoundary>
    </StrictMode>,
  );
}

void boot();
