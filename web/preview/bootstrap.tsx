import "@/index.css";
import "./preview.css";
import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode, useCallback, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { router } from "@/app/router";
import { AppErrorBoundary } from "@/components/error-boundary";
import { resetKnownFeedIndexes } from "@/features/sessions/feed-persist";
import i18n, { applyLanguage, resolveLanguage, rootInLanguage, storedLanguagePref } from "@/i18n";
import { forgetAuthStatus } from "@/lib/auth";
import { ICON_CONTEXT } from "@/lib/icon";
import { LOCAL } from "@/lib/machines/key";
import { closeMachine, openMachine, setShell } from "@/lib/machines/registry";
import { applyThemeMode, useDarkTheme } from "@/lib/theme";
import { createMockServer, type MockServerHandle } from "../fixtures/mock-transport";
import { getScenario, type PreviewScenarioId } from "../fixtures/scenarios";
import { PreviewBar } from "./preview-bar";
import type { PreviewStorageHandle } from "./storage-isolation";
import { buildPreviewUrl, type PreviewLang, type PreviewTheme, type PreviewUrlConfig } from "./url-state";

function makeQueryClient(): QueryClient {
  return new QueryClient({
    defaultOptions: {
      queries: { staleTime: 5_000, retry: false },
    },
  });
}

let activeServer: MockServerHandle | null = null;
let fetchGuardInstalled = false;

/**
 * Intercept any accidental direct `/api/*` `fetch` call that bypassed
 * `Transport`, routing it through the active in-memory `MockTransport` instead
 * of hitting the real network. Vite dev modules and static assets pass through.
 */
function installFetchGuard(): void {
  if (fetchGuardInstalled || typeof window === "undefined" || typeof window.fetch !== "function") return;
  fetchGuardInstalled = true;
  const nativeFetch = window.fetch.bind(window);
  window.fetch = (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const req = input instanceof Request ? input : new Request(input, init);
    const url = new URL(req.url, window.location.origin);
    if (url.origin === window.location.origin && url.pathname.startsWith("/api/") && activeServer) {
      return activeServer.transport.fetch(req);
    }
    return nativeFetch(input, init);
  };
}

function mountMockMachine(scenarioId: PreviewScenarioId, storage: PreviewStorageHandle): MockServerHandle {
  activeServer?.dispose();
  storage.reset(["rh.theme", "rh.lang"]);
  resetKnownFeedIndexes();
  forgetAuthStatus();
  closeMachine(LOCAL, { evenTheHome: true });

  const scenario = getScenario(scenarioId);
  const server = createMockServer(scenario.createState());
  activeServer = server;
  openMachine(LOCAL, server.transport, server.driver);
  setShell("local", LOCAL);
  return server;
}

interface PreviewAppProps {
  initialConfig: PreviewUrlConfig;
  storage: PreviewStorageHandle;
}

function PreviewApp({ initialConfig, storage }: PreviewAppProps) {
  const [scenarioId, setScenarioId] = useState<PreviewScenarioId>(initialConfig.scenario);
  const [mountKey, setMountKey] = useState(0);
  const [queryClient, setQueryClient] = useState<QueryClient>(makeQueryClient);
  const dark = useDarkTheme();
  const [lang, setLang] = useState<PreviewLang>(() => initialConfig.lang ?? resolveLanguage(storedLanguagePref()));
  const [currentRoute, setCurrentRoute] = useState<string>(
    () => `${window.location.pathname}${window.location.search}`,
  );

  useEffect(() => {
    return router.subscribe("onResolved", () => {
      setCurrentRoute(`${window.location.pathname}${window.location.search}`);
    });
  }, []);

  useEffect(() => {
    const onLanguageChanged = (next: string) => {
      if (next === "en" || next === "zh-CN" || next === "zh-TW" || next === "ja") {
        setLang(next);
      }
    };
    i18n.on("languageChanged", onLanguageChanged);
    return () => {
      i18n.off("languageChanged", onLanguageChanged);
    };
  }, []);

  const activateScenario = useCallback(
    async (nextId: PreviewScenarioId, navigateToDefault: boolean) => {
      mountMockMachine(nextId, storage);
      const nextScenario = getScenario(nextId);
      if (navigateToDefault) {
        await router.navigate({ href: nextScenario.defaultRoute, replace: true });
        setCurrentRoute(nextScenario.defaultRoute);
      } else {
        await router.invalidate();
        await router.load();
      }
      setScenarioId(nextId);
      setQueryClient(makeQueryClient());
      setMountKey((k) => k + 1);
    },
    [storage],
  );

  const handleSelectScenario = useCallback(
    (nextId: PreviewScenarioId) => {
      void activateScenario(nextId, true);
    },
    [activateScenario],
  );

  const handleResetScenario = useCallback(() => {
    void activateScenario(scenarioId, false);
  }, [activateScenario, scenarioId]);

  const handleChangeTheme = useCallback((next: PreviewTheme) => {
    applyThemeMode(next);
  }, []);

  const handleChangeLang = useCallback((next: PreviewLang) => {
    setLang(next);
    void applyLanguage(next);
  }, []);

  const handleCopyLink = useCallback(async (): Promise<boolean> => {
    const shareUrl = buildPreviewUrl({
      origin: window.location.origin,
      scenario: scenarioId,
      route: currentRoute,
      theme: dark ? "dark" : "light",
      lang,
      chrome: initialConfig.chrome,
      mode: initialConfig.mode,
      viewport: initialConfig.viewport,
    });
    try {
      await navigator.clipboard.writeText(shareUrl);
      return true;
    } catch {
      return false;
    }
  }, [scenarioId, currentRoute, dark, lang, initialConfig.chrome, initialConfig.mode, initialConfig.viewport]);

  return (
    <AppErrorBoundary>
      <QueryClientProvider key={mountKey} client={queryClient}>
        <RouterProvider key={mountKey} router={router} />
      </QueryClientProvider>
      {initialConfig.chrome && (
        <PreviewBar
          scenarioId={scenarioId}
          theme={dark ? "dark" : "light"}
          lang={lang}
          currentRoute={currentRoute}
          onSelectScenario={handleSelectScenario}
          onResetScenario={handleResetScenario}
          onChangeTheme={handleChangeTheme}
          onChangeLang={handleChangeLang}
          onCopyLink={handleCopyLink}
        />
      )}
    </AppErrorBoundary>
  );
}

export async function bootPreview(
  initialConfig: PreviewUrlConfig,
  storage: PreviewStorageHandle,
): Promise<void> {
  installFetchGuard();
  if (initialConfig.theme) {
    applyThemeMode(initialConfig.theme);
  }
  if (initialConfig.lang) {
    await applyLanguage(initialConfig.lang);
  }
  mountMockMachine(initialConfig.scenario, storage);

  const root = rootInLanguage(createRoot(document.getElementById("root")!), (children) => (
    <IconContext.Provider value={ICON_CONTEXT}>{children}</IconContext.Provider>
  ));

  root.render(
    <StrictMode>
      <PreviewApp initialConfig={initialConfig} storage={storage} />
    </StrictMode>,
  );
}
