import { IconContext } from "@phosphor-icons/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode, useCallback, useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { provideCloudParts } from "@/app/cloud-parts";
import { router } from "@/app/router";
import { AppErrorBoundary } from "@/components/error-boundary";
import { AccountScreen } from "@/features/cloud/account-settings";
import { CloudApp } from "@/features/cloud/cloud-app";
import { CloudBar } from "@/features/cloud/cloud-bar";
import { ConnectionLogHost } from "@/features/cloud/connection-log";
import { ACCOUNT_PATH, DEVICES_PATH, isAccountPath } from "@/features/cloud/devices-route";
import { MyDevicesScreen, openAccount, openMyDevices } from "@/features/cloud/my-devices";
import { AddDeviceHint, SideBySideTip } from "@/features/cloud/onboarding-hints";
import { PairingScreen } from "@/features/cloud/pairing-screen";
import { usePhoneJoin } from "@/features/cloud/phone-join";
import { useNeedsPassword } from "@/features/cloud/phone-password";
import { CopyWindowNotice } from "@/features/cloud/plan";
import { goPublic, usePathname } from "@/features/landing/route";
import { isLinkPath, LinkDoneView } from "@/features/link/link-popup";
import { resetKnownFeedIndexes } from "@/features/sessions/feed-persist";
import { noteReloadCancel } from "@/features/voice-input/cancel-notice";
import i18n, {
  applyLanguage,
  loadLanguageBundle,
  resolveLanguage,
  rootInLanguage,
  storedLanguagePref,
} from "@/i18n";
import { forgetAuthStatus } from "@/lib/auth";
import { MemoryKeyStore } from "@/lib/e2e";
import { ICON_CONTEXT } from "@/lib/icon";
import { LOCAL, type MachineKey } from "@/lib/machines/key";
import { closeMachine, openMachine, openMachines, setShell, type MachineDriver } from "@/lib/machines/registry";
import type { MachineInfo } from "@/lib/machines/runtime";
import { constantStore, useStore } from "@/lib/machines/store";
import { PortalHost } from "@/lib/portal-host";
import { applyThemeMode, storedThemeMode, useDarkTheme } from "@/lib/theme";
import { hostBlobs } from "@/lib/transport/blob";
import {
  createMultiDeviceSettingsState,
  MULTI_DEVICE_TARGETS,
} from "../fixtures/datasets/settings-multi-device";
import { createMockCloud, type MockCloudHandle } from "../fixtures/mock-cloud";
import { installMockDesktopBridge, type MockDesktopHandle } from "../fixtures/mock-desktop";
import {
  type MockPairingErrorPreset,
  PREVIEW_HUB_HTTP_ORIGIN,
  PREVIEW_HUB_ORIGIN,
} from "../fixtures/mock-hub";
import {
  createMockServer,
  type MockConnectionMode,
  type MockDiagnostic,
  type MockServerHandle,
  type WriteErrorPreset,
} from "../fixtures/mock-transport";
import {
  getScenario,
  type PreviewDesktopUpdatePreset,
  type PreviewScenarioId,
  type PreviewVoicePreset,
} from "../fixtures/scenarios";
import type { VoiceAnswerPreset } from "../fixtures/voice";
import { installFakeMicrophone, type PreviewMicrophone } from "./fake-microphone";
import { ListShowcase } from "./list-showcase";
import { PreviewBar } from "./preview-bar";
import { installNetworkGuard } from "./network-guard";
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
let activeExtraServers: MockServerHandle[] = [];
let activeDesktop: MockDesktopHandle | null = null;
let activeCloud: MockCloudHandle | null = null;
let cloudPartsRegistered = false;
let fetchGuardInstalled = false;

/** The synthetic microphone the mounted scenario asked for (`PreviewVoicePreset.microphone`). */
let previewMicrophone: PreviewMicrophone = "granted";
installFakeMicrophone(() => previewMicrophone);
// For specs: how many recordings the mounted scenario's transcription route
// received, and how many of those were aborted before it answered.
Object.defineProperty(window, "__previewVoiceUploads", {
  configurable: true,
  get: () => activeServer?.state.voiceTranscribe.received ?? 0,
});
Object.defineProperty(window, "__previewVoiceAborted", {
  configurable: true,
  get: () => activeServer?.state.voiceTranscribe.aborted ?? 0,
});

/** A request to a mock hub, or its answer, as plain data: what a spec can carry from one page to another. */
interface PreviewHubCall {
  readonly url: string;
  readonly method: string;
  readonly headers: readonly (readonly [string, string])[];
  readonly body: string | null;
}
interface PreviewHubAnswer {
  readonly status: number;
  readonly headers: readonly (readonly [string, string])[];
  readonly body: string | null;
}

/**
 * Two devices of one account are two pages, and a mock hub lives in its page.
 * For a spec that needs both: `__previewHub` answers for this page's hub, and
 * a page that has `__previewSharedHub` sends its hub requests there instead of
 * to its own — and fails, as with no network, where that one does. Its sockets
 * stay its own: they carry no more than the greeting, and that the page signed
 * in, which the other hub is told ({@link SIGNED_IN}).
 */
const SIGNED_IN = "SIGNED-IN";
declare global {
  interface Window {
    __previewSharedHub?: (call: PreviewHubCall) => Promise<PreviewHubAnswer>;
    /** Set before the page loads: its mock hub takes no join codes. */
    __previewJoinCodesOff?: boolean;
    /** Optional path overrides applied to `settings` and `serverInfo` before mounting (e2e specs). */
    __previewSettingsPaths?: Partial<{
      homeDir: string;
      claudeDir: string;
      claudeManagedDir: string;
      codexDir: string;
    }>;
  }
}
// For specs: this page's hub's join codes, to run out or answer otherwise (`fixtures/join-codes.ts`).
Object.defineProperty(window, "__previewJoinCodes", { configurable: true, get: () => activeCloud?.hub.joinCodes });
Object.defineProperty(window, "__previewHub", {
  configurable: true,
  value: async (call: PreviewHubCall): Promise<PreviewHubAnswer> => {
    if (!activeCloud) throw new Error("no mock hub in this scenario");
    if (call.method === SIGNED_IN) {
      activeCloud.hub.clientSignedIn(call.body ?? "");
      return { status: 204, headers: [], body: null };
    }
    const res = await activeCloud.hub.fetch(call.url, {
      method: call.method,
      headers: call.headers.map(([k, v]): [string, string] => [k, v]),
      ...(call.body === null ? {} : { body: call.body }),
    });
    return { status: res.status, headers: [...res.headers], body: res.status === 204 ? null : await res.text() };
  },
});

const extraDiagnostics: MockDiagnostic[] = [];
const extraDiagnosticListeners = new Set<() => void>();
let nextExtraDiagId = 10_000;

function recordGuardDiagnostic(
  kind: MockDiagnostic["kind"],
  detail: string,
  message: string,
): void {
  extraDiagnostics.push({
    id: nextExtraDiagId++,
    kind,
    detail,
    message,
    at: new Date().toISOString(),
  });
  if (extraDiagnostics.length > 12) extraDiagnostics.splice(0, extraDiagnostics.length - 12);
  syncDocumentDiagnostics();
  for (const listener of [...extraDiagnosticListeners]) listener();
}

function allActiveDiagnostics(): readonly MockDiagnostic[] {
  return [
    ...(activeServer?.diagnostics() ?? []),
    ...(activeCloud?.diagnostics() ?? []),
    ...extraDiagnostics,
  ];
}

function syncDocumentDiagnostics(): void {
  if (typeof document === "undefined") return;
  const items = allActiveDiagnostics();
  const root = document.documentElement;
  if (items.length === 0) {
    delete root.dataset.previewDiagnosticsCount;
    delete root.dataset.previewDiagnostics;
  } else {
    root.dataset.previewDiagnosticsCount = String(items.length);
    root.dataset.previewDiagnostics = JSON.stringify(
      items.map((item) => ({ kind: item.kind, detail: item.detail, message: item.message })),
    );
  }
}

function clearGuardDiagnostics(): void {
  if (extraDiagnostics.length === 0) {
    syncDocumentDiagnostics();
    return;
  }
  extraDiagnostics.length = 0;
  syncDocumentDiagnostics();
  for (const listener of [...extraDiagnosticListeners]) listener();
}

function syncPreviewHubMeta(enabled: boolean): void {
  if (typeof document === "undefined") return;
  const existing = document.head.querySelector('meta[data-preview-hub="1"]');
  if (enabled) {
    if (existing) {
      existing.setAttribute("content", PREVIEW_HUB_ORIGIN);
      return;
    }
    const meta = document.createElement("meta");
    meta.setAttribute("name", "droppen-hub");
    meta.setAttribute("content", PREVIEW_HUB_ORIGIN);
    meta.setAttribute("data-preview-hub", "1");
    document.head.appendChild(meta);
  } else {
    existing?.remove();
  }
}

function isPreviewRelayHost(hostname: string): boolean {
  return hostname.endsWith(".relay.example.test");
}

/**
 * Intercept `fetch`, `WebSocket`, `EventSource`, `XMLHttpRequest`, and
 * `navigator.sendBeacon` fail-closed so preview can never contact a production
 * backend or third-party endpoint.
 */
function installPreviewNetworkGuard(): void {
  if (fetchGuardInstalled || typeof window === "undefined") return;
  installNetworkGuard(window, {
    baseOrigin: window.location.origin,
    syntheticHubHttpOrigin: PREVIEW_HUB_HTTP_ORIGIN,
    syntheticHubWsOrigin: PREVIEW_HUB_ORIGIN,
    isSyntheticRelayHost: isPreviewRelayHost,
    allowSameOriginNonApiWs: Boolean(import.meta.env?.DEV),
    handleLocalFetch: (req) => (activeServer ? activeServer.transport.fetch(req) : null),
    handleSyntheticHubFetch: (_url, req) => {
      if (!activeCloud) return null;
      return (async () => {
        const body =
          req.method !== "GET" && req.method !== "HEAD" ? await req.clone().text() : undefined;
        if (window.__previewSharedHub) {
          const answer = await window.__previewSharedHub({ url: req.url, method: req.method, headers: [...req.headers], body: body ?? null }).catch(() => {
            throw new TypeError("Failed to fetch");
          });
          return new Response(answer.body, { status: answer.status, headers: answer.headers.map(([k, v]): [string, string] => [k, v]) });
        }
        return activeCloud.hub.fetch(req.url, {
          method: req.method,
          headers: req.headers,
          ...(body !== undefined ? { body } : {}),
        });
      })();
    },
    handleSyntheticRelayFetch: (url, req) => {
      if (!activeCloud) return null;
      if (url.pathname === "/v1/ping" && req.method.toUpperCase() === "GET") {
        if (!activeCloud.isHubOnline()) {
          return Promise.reject(new TypeError("Failed to fetch: preview relay is offline"));
        }
        return Promise.resolve(new Response("ok", { status: 200 }));
      }
      return null;
    },
    openLocalSocket: (pathname, url) =>
      activeServer ? activeServer.transport.openSocket(`${pathname}${url.search}`) : null,
    openSyntheticHubSocket: (url) => {
      if (!activeCloud) return null;
      const { hub } = activeCloud;
      const shared = window.__previewSharedHub;
      if (shared) hub.onClientSignIn = (device) => void shared({ url, method: SIGNED_IN, headers: [], body: device }).catch(() => undefined);
      return hub.makeSocket(url);
    },
    onBlocked: (evt) => {
      recordGuardDiagnostic("blocked-network", evt.detail, evt.message);
    },
  });
  fetchGuardInstalled = true;
}

async function mountScenario(
  scenarioId: PreviewScenarioId,
  storage: PreviewStorageHandle,
  queryClient: QueryClient,
  opts: { routeForCloud?: string; reconnectHoldMs?: number | null } = {},
): Promise<{ server: MockServerHandle | null; cloud: MockCloudHandle | null }> {
  activeCloud?.dispose();
  activeCloud = null;
  activeServer?.dispose();
  activeServer = null;
  for (const extra of activeExtraServers) extra.dispose();
  activeExtraServers = [];
  activeDesktop?.dispose();
  activeDesktop = null;
  clearGuardDiagnostics();
  hostBlobs.clear();
  storage.reset(["rh.theme", "rh.lang"]);
  resetKnownFeedIndexes();
  forgetAuthStatus();
  for (const key of openMachines()) {
    closeMachine(key, { evenTheHome: true });
  }

  const scenario = getScenario(scenarioId);
  previewMicrophone = scenario.voice?.microphone ?? "granted";
  // As a page after a reload that lost a transcription would have it: the line up.
  if (scenario.voice?.reloaded) noteReloadCancel();
  // Busy from the start, so a screenshot cannot be taken before `driveVoice` begins.
  if (scenario.voice?.drive) document.documentElement.setAttribute("data-preview-busy", "voice");
  // The sign-in page checks what the browser can do before it asks for anything, IndexedDB included.
  storage.closedIndexedDb(scenarioId === "cloud-sign-in" || scenarioId === "cloud-email-sign-in");
  if (scenario.cloud && scenario.createCloudPreset) {
    syncPreviewHubMeta(true);
    if (!cloudPartsRegistered) {
      provideCloudParts({ CloudBar, SideBySideTip, AddDeviceHint, CopyWindowNotice });
      cloudPartsRegistered = true;
    }
    await loadLanguageBundle("cloud");
    if (opts.routeForCloud) {
      window.history.replaceState(null, "", opts.routeForCloud);
    }
    const at = window.location.pathname;
    const cloud = await createMockCloud(scenario.createCloudPreset(), queryClient);
    // The shell goes to a page of its own as it starts; production starts none in the sign-in window (`cloud-app.tsx`).
    if (isLinkPath(at)) window.history.replaceState(null, "", at);
    if (window.__previewJoinCodesOff) cloud.hub.joinCodes.mode = "off";
    activeCloud = cloud;
    return { server: null, cloud };
  }

  syncPreviewHubMeta(false);
  if (scenario.desktop) {
    activeDesktop = installMockDesktopBridge({
      updatePreset: scenario.desktopUpdatePreset ?? "ready",
    });
  }
  const state = scenario.createState();
  if (typeof window !== "undefined" && window.__previewSettingsPaths) {
    Object.assign(state.settings, window.__previewSettingsPaths);
    Object.assign(state.serverInfo, window.__previewSettingsPaths);
  }
  const server = createMockServer(state, {
    ...(opts.reconnectHoldMs !== null && opts.reconnectHoldMs !== undefined
      ? { reconnectHoldMs: opts.reconnectHoldMs }
      : {}),
  });
  activeServer = server;
  if (scenario.multiDevice) {
    const secondary = createMockServer(
      createMultiDeviceSettingsState(undefined, MULTI_DEVICE_TARGETS.secondary.name),
      {
        ...(opts.reconnectHoldMs !== null && opts.reconnectHoldMs !== undefined
          ? { reconnectHoldMs: opts.reconnectHoldMs }
          : {}),
      },
    );
    activeExtraServers = [secondary];
    const makeDriver = (key: MachineKey, name: string): MachineDriver => ({
      info: constantStore<MachineInfo>({
        key,
        name,
        state: "online",
        since: 0,
        canManage: true,
        live: "live",
      }),
      ensureLive: () => undefined,
      dispose: () => undefined,
    });
    openMachine(LOCAL, server.transport, {
      info: constantStore<MachineInfo>({
        key: LOCAL,
        name: "local-gateway",
        state: "online",
        since: 0,
        canManage: false,
        live: "live",
        readOnly: true,
      }),
      ensureLive: () => undefined,
      dispose: () => undefined,
    });
    openMachine(
      MULTI_DEVICE_TARGETS.primary.key,
      server.transport,
      makeDriver(MULTI_DEVICE_TARGETS.primary.key, MULTI_DEVICE_TARGETS.primary.name),
    );
    openMachine(
      MULTI_DEVICE_TARGETS.secondary.key,
      secondary.transport,
      makeDriver(MULTI_DEVICE_TARGETS.secondary.key, MULTI_DEVICE_TARGETS.secondary.name),
    );
    setShell("gateway", MULTI_DEVICE_TARGETS.primary.key);
    return { server, cloud: null };
  }
  openMachine(LOCAL, server.transport, server.driver);
  setShell("local", LOCAL);
  return { server, cloud: null };
}

/**
 * Click `selector` once it appears, for a scenario that opens a dialog on load
 * (`PreviewScenarioMeta.openOnLoad`); gives up after ten seconds. Returns the
 * cancel.
 */
function clickWhenShown(selector: string): () => void {
  const started = Date.now();
  const timer = setInterval(() => {
    const target = document.querySelector<HTMLElement>(selector);
    if (target) target.click();
    if (target || Date.now() - started > 10_000) clearInterval(timer);
  }, 50);
  return () => clearInterval(timer);
}

/**
 * Put the composer's microphone button in a voice scenario's state
 * (`PreviewVoicePreset.drive`) the way a reader would: press it once the
 * device's provider list is in, and for a recording let the synthetic
 * microphone speak, then press the recording modal's stop. The page is marked busy meanwhile
 * (`data-preview-busy`), so `pnpm preview:shots` waits for the state.
 * Returns the cancel.
 */
function driveVoice(drive: NonNullable<PreviewVoicePreset["drive"]>): () => void {
  let cancelled = false;
  const root = document.documentElement;
  const pause = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
  const shown = async (selector: string): Promise<HTMLElement | null> => {
    for (let waited = 0; waited < 10_000 && !cancelled; waited += 50) {
      const found = document.querySelector<HTMLElement>(selector);
      if (found) return found;
      await pause(50);
    }
    return null;
  };
  root.setAttribute("data-preview-busy", "voice");
  void (async () => {
    try {
      const button = await shown("[data-voice-ready] [data-voice-button]");
      if (!button || cancelled) return;
      button.click();
      if (drive === "press") {
        await pause(300);
        return;
      }
      if (!(await shown('[data-voice-dialog][data-voice-state="recording"]')) || cancelled) return;
      await pause(drive === "listen" ? 3_500 : drive === "record" ? 1_500 : 200);
      if (cancelled || drive === "listen") return;
      document.querySelector<HTMLElement>('[data-voice-dialog] [data-voice-stop]')?.click();
      await pause(900);
    } finally {
      if (!cancelled) root.removeAttribute("data-preview-busy");
    }
  })();
  return () => {
    cancelled = true;
    root.removeAttribute("data-preview-busy");
  };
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

const NULL_FOCUS_STORE = constantStore<MachineKey | null>(null);

/** The sign-in window after it added this device (`features/link`). What it opens in a tab of its own opens here: the mock hub is this page's. */
function PreviewLinkDone({ cloud }: { cloud: MockCloudHandle }) {
  const needsPassword = useNeedsPassword(cloud.account, cloud.link);
  const byPhone = usePhoneJoin(cloud.account);
  const machine = cloud.preset.hosts[0]?.id ?? "";
  return <LinkDoneView machine={machine} already={false} needsPassword={needsPassword} phone={byPhone !== undefined && byPhone !== false ? { account: cloud.account, link: cloud.link } : undefined} onClose={() => undefined} onGo={(href) => goPublic(href)} />;
}

/** The whole of cloud mode from its sign-in page on, as a device that is new to the account opens it (keys in memory, gone with the page). */
function PreviewSignIn({ queryClient }: { queryClient: QueryClient }) {
  const [store] = useState(() => new MemoryKeyStore());
  return (
    <QueryClientProvider client={queryClient}>
      <CloudApp store={store}>
        <RouterProvider router={router} />
      </CloudApp>
    </QueryClientProvider>
  );
}

function PreviewCloudApp({
  cloud,
  queryClient,
  mountKey,
  onRouteChange,
}: {
  cloud: MockCloudHandle;
  queryClient: QueryClient;
  mountKey: string | number;
  onRouteChange: (route: string) => void;
}) {
  const pathname = usePathname();
  const focus = useStore(cloud.shell?.focus ?? NULL_FOCUS_STORE);

  useEffect(() => {
    onRouteChange(`${window.location.pathname}${window.location.search}`);
  }, [pathname, focus, onRouteChange]);

  if (cloud.view === "signIn") return <PreviewSignIn key={mountKey} queryClient={queryClient} />;

  if (cloud.view === "pairing" || !cloud.shell) {
    return (
      <>
        <PairingScreen
          account={cloud.account}
          onPaired={() => undefined}
          onPending={() => undefined}
          onSignOut={() => undefined}
        />
        <ConnectionLogHost />
      </>
    );
  }

  return (
    <>
      {focus !== null ? (
        <QueryClientProvider key={mountKey} client={queryClient}>
          <RouterProvider key={mountKey} router={router} />
        </QueryClientProvider>
      ) : isLinkPath(pathname) ? (
        <PreviewLinkDone cloud={cloud} />
      ) : isAccountPath(pathname) ? (
        <AccountScreen account={cloud.account} link={cloud.link} />
      ) : (
        <MyDevicesScreen account={cloud.account} link={cloud.link} />
      )}
      <ConnectionLogHost />
    </>
  );
}

interface PreviewAppProps {
  initialConfig: PreviewUrlConfig;
  initialQueryClient: QueryClient;
  storage: PreviewStorageHandle;
}

function PreviewApp({ initialConfig, initialQueryClient, storage }: PreviewAppProps) {
  const [scenarioId, setScenarioId] = useState<PreviewScenarioId>(initialConfig.scenario);
  const [mountKey, setMountKey] = useState(0);
  const [themeSyncKey, setThemeSyncKey] = useState(0);
  const [queryClient, setQueryClient] = useState<QueryClient>(initialQueryClient);
  const [cloudHandle, setCloudHandle] = useState<MockCloudHandle | null>(() => activeCloud);
  const [viewport, setViewport] = useState<PreviewViewport>(initialConfig.viewport);
  const [connectionMode, setConnectionMode] = useState<MockConnectionMode>(
    () => activeServer?.getConnectionMode() ?? "online",
  );
  const [cloudHubOnline, setCloudHubOnline] = useState<boolean>(
    () => activeCloud?.isHubOnline() ?? true,
  );
  const [cloudPairingError, setCloudPairingError] = useState<MockPairingErrorPreset>(
    () => activeCloud?.getPairingError() ?? "none",
  );
  const [armedWriteError, setArmedWriteError] = useState<WriteErrorPreset | null>(null);
  const [voiceAnswer, setVoiceAnswer] = useState<VoiceAnswerPreset>(
    () => activeServer?.state.voiceTranscribe.answer ?? "text",
  );
  const [desktopUpdatePreset, setDesktopUpdatePreset] = useState<PreviewDesktopUpdatePreset | null>(
    () => activeDesktop?.preset() ?? null,
  );
  const [diagnostics, setDiagnostics] = useState<readonly MockDiagnostic[]>(() =>
    allActiveDiagnostics(),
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
    const cloud = activeCloud;
    const syncDiagnostics = () => {
      syncDocumentDiagnostics();
      setDiagnostics(allActiveDiagnostics());
    };
    syncDiagnostics();
    const unsubServer = server?.onDiagnostics(syncDiagnostics);
    const unsubCloud = cloud?.onDiagnostics(syncDiagnostics);
    extraDiagnosticListeners.add(syncDiagnostics);
    const unsubInfo = server?.driver.info.subscribe(() => {
      setConnectionMode(server.getConnectionMode());
    });
    return () => {
      unsubServer?.();
      unsubCloud?.();
      unsubInfo?.();
      extraDiagnosticListeners.delete(syncDiagnostics);
    };
  }, [mountKey]);

  // A scenario that shows a dialog opens it once per mount (`mountKey`).
  const openOnLoad = activeScenarioMeta.openOnLoad;
  useEffect(() => (openOnLoad ? clickWhenShown(openOnLoad) : undefined), [openOnLoad, mountKey]);
  // A voice scenario puts the microphone button in its state once per mount.
  const voiceDrive = activeScenarioMeta.voice?.drive;
  useEffect(() => (voiceDrive ? driveVoice(voiceDrive) : undefined), [voiceDrive, mountKey]);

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
      const nextScenario = getScenario(nextId);
      const nextQueryClient = makeQueryClient();
      const targetRoute = navigateToDefault ? nextScenario.defaultRoute : currentRoute;
      const { server, cloud } = await mountScenario(
        nextId,
        storage,
        nextQueryClient,
        {
          routeForCloud: nextScenario.cloud ? targetRoute : undefined,
          reconnectHoldMs: initialConfig.reconnectHoldMs,
        },
      );

      setArmedWriteError(null);
      setVoiceAnswer(server?.state.voiceTranscribe.answer ?? "text");
      setConnectionMode(server?.getConnectionMode() ?? "online");
      setDesktopUpdatePreset(activeDesktop?.preset() ?? null);
      setCloudHandle(cloud);
      setCloudHubOnline(cloud?.isHubOnline() ?? true);
      setCloudPairingError(cloud?.getPairingError() ?? "none");

      if (cloud) {
        const effectiveRoute = `${window.location.pathname}${window.location.search}`;
        if (cloud.shell && cloud.shell.focus.get() !== null) {
          await router.navigate({ href: effectiveRoute, replace: true });
        }
        setCurrentRoute(effectiveRoute);
      } else if (navigateToDefault) {
        await router.navigate({ href: nextScenario.defaultRoute, replace: true });
        setCurrentRoute(nextScenario.defaultRoute);
      } else {
        await router.invalidate();
        await router.load();
      }
      setScenarioId(nextId);
      setQueryClient(nextQueryClient);
      setMountKey((k) => k + 1);
    },
    [storage, currentRoute, initialConfig.reconnectHoldMs],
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
    let stored: string | null = null;
    try {
      stored = storedThemeMode();
    } catch {
      stored = null;
    }
    const currentlyDark = document.documentElement.classList.contains("dark");
    if (stored === next && currentlyDark === (next === "dark")) {
      return;
    }
    applyThemeMode(next);
    // Remount the previewed app subtree (leaving PreviewBar, route, query
    // cache, and mock backend intact) so the app's local theme toggle state
    // re-reads `storedThemeMode()` without altering production code.
    setThemeSyncKey((k) => k + 1);
  }, []);

  const handleChangeLang = useCallback((next: PreviewLang) => {
    setLang(next);
    void applyLanguage(next);
  }, []);

  const handleChangeConnection = useCallback((mode: MockConnectionMode) => {
    setConnectionMode(mode);
    activeServer?.setConnectionMode(mode);
  }, []);

  const handleChangeCloudHubOnline = useCallback((online: boolean) => {
    setCloudHubOnline(online);
    activeCloud?.setHubOnline(online);
  }, []);

  const handleChangeCloudPairingError = useCallback((preset: MockPairingErrorPreset) => {
    setCloudPairingError(preset);
    activeCloud?.setPairingError(preset);
  }, []);

  const handleNavigateCloudPage = useCallback((page: "devices" | "account") => {
    if (page === "account") {
      openAccount();
      setCurrentRoute(ACCOUNT_PATH);
    } else {
      openMyDevices();
      if (window.location.pathname !== DEVICES_PATH) {
        goPublic(DEVICES_PATH);
      }
      setCurrentRoute(DEVICES_PATH);
    }
  }, []);

  const handleClearDiagnostics = useCallback(() => {
    activeServer?.clearDiagnostics();
    activeCloud?.clearDiagnostics();
    clearGuardDiagnostics();
  }, []);

  const handleChangeWriteError = useCallback((preset: WriteErrorPreset | null) => {
    setArmedWriteError(preset);
    activeServer?.injectNextWriteError(preset, () => setArmedWriteError(null));
  }, []);

  const handleChangeVoiceAnswer = useCallback((preset: VoiceAnswerPreset) => {
    setVoiceAnswer(preset);
    if (activeServer) activeServer.state.voiceTranscribe.answer = preset;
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
      reconnectHoldMs: initialConfig.reconnectHoldMs,
    });
    try {
      await navigator.clipboard.writeText(shareUrl);
      return true;
    } catch {
      return false;
    }
  }, [scenarioId, currentRoute, dark, lang, viewport, initialConfig.chrome, initialConfig.reconnectHoldMs]);

  const appMountKey = `${mountKey}:${themeSyncKey}`;
  // A framed viewport's dialogs open in the frame, not over the whole window.
  const frame = useRef<HTMLDivElement>(null);

  const appTree = (
    <AppErrorBoundary key={appMountKey}>
      {activeScenarioMeta.crashMessage ? (
        <PreviewErrorTrigger message={activeScenarioMeta.crashMessage} />
      ) : scenarioId === "list-showcase" ? (
        <ListShowcase lang={lang} />
      ) : cloudHandle ? (
        <PreviewCloudApp
          cloud={cloudHandle}
          queryClient={queryClient}
          mountKey={appMountKey}
          onRouteChange={setCurrentRoute}
        />
      ) : (
        <QueryClientProvider key={appMountKey} client={queryClient}>
          <RouterProvider key={appMountKey} router={router} />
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
          <div ref={frame} className="dp-preview-frame">
            <PortalHost.Provider value={frame}>{appTree}</PortalHost.Provider>
          </div>
        </div>
      )}
      {diagnostics.length > 0 && (
        <div
          className="dp-preview-diag-banner"
          role="alert"
          data-testid="preview-diagnostics-banner"
          data-preview-diagnostics-count={diagnostics.length}
        >
          <strong>
            Preview diagnostic ({diagnostics.length}):
          </strong>{" "}
          <span>
            [{diagnostics[diagnostics.length - 1]!.kind}] {diagnostics[diagnostics.length - 1]!.detail}
          </span>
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
          voiceAnswer={voiceAnswer}
          desktopUpdatePreset={desktopUpdatePreset}
          cloudHubOnline={cloudHubOnline}
          cloudView={cloudHandle?.view ?? null}
          cloudPairingError={cloudPairingError}
          diagnostics={diagnostics}
          currentRoute={currentRoute}
          onSelectScenario={handleSelectScenario}
          onResetScenario={handleResetScenario}
          onChangeTheme={handleChangeTheme}
          onChangeLang={handleChangeLang}
          onChangeViewport={setViewport}
          onChangeConnection={handleChangeConnection}
          onChangeWriteError={handleChangeWriteError}
          onChangeVoiceAnswer={handleChangeVoiceAnswer}
          onChangeDesktopUpdatePreset={handleChangeDesktopUpdatePreset}
          onChangeCloudHubOnline={handleChangeCloudHubOnline}
          onChangeCloudPairingError={handleChangeCloudPairingError}
          onNavigateCloudPage={handleNavigateCloudPage}
          onClearDiagnostics={handleClearDiagnostics}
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
): Promise<() => void> {
  installPreviewNetworkGuard();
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
  const initialQueryClient = makeQueryClient();
  await mountScenario(initialConfig.scenario, storage, initialQueryClient, {
    reconnectHoldMs: initialConfig.reconnectHoldMs,
  });

  const reactRoot = createRoot(document.getElementById("root")!);
  const root = rootInLanguage(reactRoot, (children) => (
    <IconContext.Provider value={ICON_CONTEXT}>{children}</IconContext.Provider>
  ));

  root.render(
    <StrictMode>
      <PreviewApp
        initialConfig={initialConfig}
        initialQueryClient={initialQueryClient}
        storage={storage}
      />
    </StrictMode>,
  );

  return () => {
    root.unmount();
    activeCloud?.dispose();
    activeCloud = null;
    activeServer?.dispose();
    activeServer = null;
    for (const extra of activeExtraServers) extra.dispose();
    activeExtraServers = [];
    activeDesktop?.dispose();
    activeDesktop = null;
    clearGuardDiagnostics();
    for (const key of openMachines()) {
      closeMachine(key, { evenTheHome: true });
    }
  };
}
