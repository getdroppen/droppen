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
import { hostBlobs } from "@/lib/transport/blob";
import { installMockDesktopBridge, type MockDesktopHandle } from "../fixtures/mock-desktop";
import {
  createMockServer,
  type MockConnectionMode,
  type MockServerHandle,
  type WriteErrorPreset,
} from "../fixtures/mock-transport";
import {
  getScenario,
  type PreviewDesktopUpdatePreset,
  type PreviewScenarioId,
} from "../fixtures/scenarios";
import { PreviewBar } from "./preview-bar";
import type { PreviewStorageHandle } from "./storage-isolation";
import {
  buildPreviewUrl,
  type PreviewLang,
  type PreviewTheme,
  type PreviewUrlConfig,
  type PreviewViewport,
} from "./url-state";
import { installViewportEmulation, setEmulatedViewport } from "./viewport-emulation";

function makeQueryClient(): QueryClient {
  return new QueryClient({
    defaultOptions: {
      queries: { staleTime: 5_000, retry: false },
    },
  });
}

let activeServer: MockServerHandle | null = null;
let activeDesktop: MockDesktopHandle | null = null;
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
  activeDesktop?.dispose();
  activeDesktop = null;
  hostBlobs.clear();
  storage.reset(["rh.theme", "rh.lang"]);
  resetKnownFeedIndexes();
  forgetAuthStatus();
  closeMachine(LOCAL, { evenTheHome: true });

  const scenario = getScenario(scenarioId);
  if (scenario.desktop) {
    activeDesktop = installMockDesktopBridge({
      updatePreset: scenario.desktopUpdatePreset ?? "ready",
    });
  }
  const server = createMockServer(scenario.createState());
  activeServer = server;
  openMachine(LOCAL, server.transport, server.driver);
  setShell("local", LOCAL);
  return server;
}

function PreviewErrorTrigger({ message }: { message: string }): never {
  throw new Error(message);
}

function parseSessionFromRoute(route: string): { source: string; id: string } | null {
  const path = route.split("?", 1)[0] ?? "";
  const match = /^\/sessions\/(claude|codex|acp)\/([^/]+)$/.exec(path);
  if (!match) return null;
  return { source: match[1]!, id: decodeURIComponent(match[2]!) };
}

interface PreviewAppProps {
  initialConfig: PreviewUrlConfig;
  storage: PreviewStorageHandle;
}

function PreviewApp({ initialConfig, storage }: PreviewAppProps) {
  const [scenarioId, setScenarioId] = useState<PreviewScenarioId>(initialConfig.scenario);
  const [mountKey, setMountKey] = useState(0);
  const [queryClient, setQueryClient] = useState<QueryClient>(makeQueryClient);
  const [viewport, setViewport] = useState<PreviewViewport>(initialConfig.viewport);
  const [connectionMode, setConnectionMode] = useState<MockConnectionMode>(
    () => activeServer?.getConnectionMode() ?? "online",
  );
  const [armedWriteError, setArmedWriteError] = useState<WriteErrorPreset | null>(null);
  const [desktopUpdatePreset, setDesktopUpdatePreset] = useState<PreviewDesktopUpdatePreset | null>(
    () => activeDesktop?.preset() ?? null,
  );
  const dark = useDarkTheme();
  const [lang, setLang] = useState<PreviewLang>(() => initialConfig.lang ?? resolveLanguage(storedLanguagePref()));
  const [currentRoute, setCurrentRoute] = useState<string>(
    () => `${window.location.pathname}${window.location.search}`,
  );

  const activeScenarioMeta = getScenario(scenarioId);

  useEffect(() => {
    setEmulatedViewport(viewport);
    return () => {
      setEmulatedViewport("full");
    };
  }, [viewport]);

  useEffect(() => {
    const server = activeServer;
    if (!server) return;
    return server.driver.info.subscribe(() => {
      setConnectionMode(server.getConnectionMode());
    });
  }, [mountKey]);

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
      const server = mountMockMachine(nextId, storage);
      const nextScenario = getScenario(nextId);
      setArmedWriteError(null);
      setConnectionMode(server.getConnectionMode());
      setDesktopUpdatePreset(activeDesktop?.preset() ?? null);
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

  const resolveTargetSession = useCallback(async (): Promise<{ source: string; id: string } | null> => {
    const server = activeServer;
    if (!server) return null;
    const fromRoute = parseSessionFromRoute(currentRoute);
    if (fromRoute && server.state.sessions.has(`${fromRoute.source}/${fromRoute.id}`)) {
      return fromRoute;
    }
    const first = server.state.sessions.values().next().value;
    if (!first) return null;
    const targetRoute = `/sessions/${first.summary.source}/${first.summary.id}`;
    await router.navigate({ href: targetRoute });
    setCurrentRoute(targetRoute);
    return { source: first.summary.source, id: first.summary.id };
  }, [currentRoute]);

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

  const handleChangeConnection = useCallback((mode: MockConnectionMode) => {
    setConnectionMode(mode);
    activeServer?.setConnectionMode(mode);
  }, []);

  const handleChangeWriteError = useCallback((preset: WriteErrorPreset | null) => {
    setArmedWriteError(preset);
    activeServer?.injectNextWriteError(preset, () => setArmedWriteError(null));
  }, []);

  const handleChangeDesktopUpdatePreset = useCallback((preset: PreviewDesktopUpdatePreset) => {
    setDesktopUpdatePreset(preset);
    activeDesktop?.setUpdatePreset(preset);
  }, []);

  const handleTriggerStream = useCallback(() => {
    void resolveTargetSession().then((target) => {
      if (target) activeServer?.triggerStreamingReply(target.source, target.id);
    });
  }, [resolveTargetSession]);

  const handleTriggerPermission = useCallback(
    (kind: "claude" | "acp") => {
      void resolveTargetSession().then((target) => {
        if (target) activeServer?.triggerPermissionPrompt(target.source, target.id, kind);
      });
    },
    [resolveTargetSession],
  );

  const handleTriggerQuestion = useCallback(() => {
    void resolveTargetSession().then((target) => {
      if (target) activeServer?.triggerQuestionPrompt(target.source, target.id);
    });
  }, [resolveTargetSession]);

  const handleTriggerQueue = useCallback(() => {
    void resolveTargetSession().then((target) => {
      if (target) activeServer?.triggerQueuedMessage(target.source, target.id);
    });
  }, [resolveTargetSession]);

  const handleTriggerRotation = useCallback(() => {
    void resolveTargetSession().then((target) => {
      if (target) activeServer?.triggerQuotaRotation(target.source, target.id);
    });
  }, [resolveTargetSession]);

  const handleCopyLink = useCallback(async (): Promise<boolean> => {
    const shareUrl = buildPreviewUrl({
      origin: window.location.origin,
      scenario: scenarioId,
      route: currentRoute,
      theme: dark ? "dark" : "light",
      lang,
      viewport,
      chrome: initialConfig.chrome,
    });
    try {
      await navigator.clipboard.writeText(shareUrl);
      return true;
    } catch {
      return false;
    }
  }, [scenarioId, currentRoute, dark, lang, viewport, initialConfig.chrome]);

  const appTree = (
    <AppErrorBoundary key={mountKey}>
      {activeScenarioMeta.crashMessage ? (
        <PreviewErrorTrigger message={activeScenarioMeta.crashMessage} />
      ) : (
        <QueryClientProvider key={mountKey} client={queryClient}>
          <RouterProvider key={mountKey} router={router} />
        </QueryClientProvider>
      )}
    </AppErrorBoundary>
  );

  return (
    <>
      {viewport === "full" ? (
        appTree
      ) : (
        <div className="dp-preview-stage" data-viewport={viewport}>
          <div className="dp-preview-frame">{appTree}</div>
        </div>
      )}
      {initialConfig.chrome && (
        <PreviewBar
          scenarioId={scenarioId}
          theme={dark ? "dark" : "light"}
          lang={lang}
          viewport={viewport}
          connectionMode={connectionMode}
          armedWriteError={armedWriteError}
          desktopUpdatePreset={desktopUpdatePreset}
          currentRoute={currentRoute}
          onSelectScenario={handleSelectScenario}
          onResetScenario={handleResetScenario}
          onChangeTheme={handleChangeTheme}
          onChangeLang={handleChangeLang}
          onChangeViewport={setViewport}
          onChangeConnection={handleChangeConnection}
          onChangeWriteError={handleChangeWriteError}
          onChangeDesktopUpdatePreset={handleChangeDesktopUpdatePreset}
          onTriggerStream={handleTriggerStream}
          onTriggerPermission={handleTriggerPermission}
          onTriggerQuestion={handleTriggerQuestion}
          onTriggerQueue={handleTriggerQueue}
          onTriggerRotation={handleTriggerRotation}
          onCopyLink={handleCopyLink}
        />
      )}
    </>
  );
}

export async function bootPreview(
  initialConfig: PreviewUrlConfig,
  storage: PreviewStorageHandle,
): Promise<void> {
  installFetchGuard();
  installViewportEmulation();
  if (initialConfig.viewport !== "full") {
    setEmulatedViewport(initialConfig.viewport);
  }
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
