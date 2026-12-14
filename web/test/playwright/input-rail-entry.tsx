/**
 * Test-only preview bootstrap for the rail of a session's inputs
 * (`e2e/preview-tests/input-rail.spec.ts`): the whole app over the preview's
 * mock server, the synthetic sessions of `input-rail-fixture.ts`, and every
 * request that matters recorded.
 *
 * `?inputs=404|403|503` makes `GET …/inputs` fail as an older server, an
 * agent that does not offer it, or an offline copy would. `?earlier=N` makes
 * it say N more inputs of the origin it answers come before the ones it
 * lists, so the rail's `▲ +N` counts them (`input-rail-count.spec.ts`).
 * `?theme`, `?lang` and `?route` as in `cached-acp-entry.tsx`.
 *
 * Served by `pnpm dev:preview` at `/test/playwright/input-rail-preview.html`;
 * in neither the production nor the preview build.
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
import { resetKnownFeedIndexes } from "@/features/sessions/feed-persist";
import type { SessionInputs } from "@/features/sessions/input-index";
import { applyLanguage, rootInLanguage } from "@/i18n";
import { forgetAuthStatus } from "@/lib/auth";
import { ICON_CONTEXT } from "@/lib/icon";
import { LOCAL } from "@/lib/machines/key";
import { closeMachine, openMachine, setShell } from "@/lib/machines/registry";
import { applyThemeMode } from "@/lib/theme";
import { createMockServer, type MockTransport } from "../../fixtures/mock-transport";
import { installPreviewStorage } from "../../preview/storage-isolation";
import { createInputRailScenario } from "./input-rail-fixture";

interface RailMetrics {
  /** Every request that is not a GET, and every `/seen`. */
  writes: string[];
  inputs: string[];
  history: string[];
}

declare global {
  interface Window {
    __railMetrics?: RailMetrics;
  }
}

const FAILURES: Record<string, { status: number; body: unknown }> = {
  "404": { status: 404, body: { error: "not found" } },
  "403": { status: 403, body: { error: "not_offered", message: "the device you reach does not offer that to other devices" } },
  "503": { status: 503, body: { error: "machine_offline", message: "offline", hint: "offline" } },
};

async function boot(): Promise<void> {
  const params = new URLSearchParams(window.location.search);
  const theme = params.get("theme") === "dark" ? "dark" : "light";
  const lang = params.get("lang") ?? "zh-CN";
  const route = params.get("route") ?? "/sessions";
  const failure = FAILURES[params.get("inputs") ?? ""];
  const earlier = Number(params.get("earlier") ?? 0);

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

  const server = createMockServer(createInputRailScenario(), { replyDelayMs: 0 });
  const metrics: RailMetrics = { writes: [], inputs: [], history: [] };
  window.__railMetrics = metrics;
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
      const method = request.method.toUpperCase();
      if (method !== "GET" || url.pathname.endsWith("/seen")) metrics.writes.push(`${method} ${url.pathname}`);
      if (url.pathname.endsWith("/inputs")) {
        metrics.inputs.push(url.search);
        if (failure) return Response.json(failure.body, { status: failure.status });
        if (earlier > 0) {
          const answer = (await (await server.transport.fetch(request)).json()) as SessionInputs;
          answer.counts[answer.origin] += earlier;
          answer.truncated = true;
          return Response.json(answer);
        }
      }
      if (url.pathname.endsWith("/history")) metrics.history.push(url.search);
      return server.transport.fetch(request);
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
        </QueryClientProvider>
      </AppErrorBoundary>
    </StrictMode>,
  );
}

void boot();
