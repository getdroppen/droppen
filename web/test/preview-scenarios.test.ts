import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient } from "@tanstack/react-query";
import { createClock, FIXED_NOW_MS } from "../fixtures/datasets/common.js";
import { createMockCloud } from "../fixtures/mock-cloud.js";
import { createDesktopUpdateStatus, installMockDesktopBridge } from "../fixtures/mock-desktop.js";
import { PREVIEW_HUB_HTTP_ORIGIN, PREVIEW_HUB_ORIGIN } from "../fixtures/mock-hub.js";
import { createMockServer, type MockDiagnostic } from "../fixtures/mock-transport.js";
import {
  DEFAULT_SCENARIO_ID,
  getScenario,
  isScenarioId,
  PREVIEW_SCENARIOS,
} from "../fixtures/scenarios/index.js";
import {
  type BlockedNetworkEvent,
  installNetworkGuard,
  type NetworkGuardTarget,
} from "../preview/network-guard.js";
import { isPreviewToggleShortcut } from "../preview/preview-bar.js";
import { installPreviewStorage, PreviewStorageIsolationError } from "../preview/storage-isolation.js";
import {
  buildPreviewUrl,
  parsePreviewUrl,
  resolveInitialRoute,
  sanitizePreviewRoute,
} from "../preview/url-state.js";

test("every registered preview scenario builds a working mock server", async () => {
  const clock = createClock(FIXED_NOW_MS);
  assert.equal(PREVIEW_SCENARIOS.length, 79);
  assert.ok(isScenarioId(DEFAULT_SCENARIO_ID));
  assert.equal(isScenarioId("nonexistent-scenario"), false);

  const cloudScenarios = PREVIEW_SCENARIOS.filter((s) => s.cloud === true);
  assert.equal(cloudScenarios.length, 16);
  for (const cs of cloudScenarios) {
    assert.equal(typeof cs.createCloudPreset, "function", `${cs.id} must provide createCloudPreset`);
    const preset = cs.createCloudPreset!();
    // The product tour's pictures show an address people know as a placeholder.
    const tour = cs.group === "tour";
    assert.equal(preset.account, tour ? "a-tour" : "a-preview");
    assert.match(preset.email, tour ? /^dev@example\.com$/ : /[@.]example\.test$/);
  }

  for (const scenario of PREVIEW_SCENARIOS) {
    const mock = createMockServer(scenario.createState(clock), { replyDelayMs: 0 });
    try {
      for (const path of ["/api/auth/status", "/api/settings", "/api/prefs", "/api/sessions", "/api/accounts"]) {
        const res = await mock.transport.fetch(new Request(`http://preview.invalid${path}`));
        assert.equal(res.status, 200, `${scenario.id} failed ${path}`);
      }
      assert.ok(scenario.defaultRoute.startsWith("/"), `${scenario.id} defaultRoute must be relative`);
      if (scenario.id === "empty-fresh") {
        assert.equal(mock.state.sessions.size, 0);
      } else {
        assert.ok(mock.state.sessions.size > 0, `${scenario.id} should have synthetic sessions`);
      }
    } finally {
      mock.dispose();
    }
  }

  // Spot-check key PR 2 scenario invariants
  const longHistory = getScenario("session-long-history").createState(clock);
  const longRec = longHistory.sessions.get("claude/sess-long-history")!;
  assert.ok(longRec.items.length >= 840, "long-history must exceed 800 items");
  assert.ok(longRec.items.some((i) => i.kind === "compact"));
  assert.ok(longRec.items.some((i) => i.kind === "command"));
  assert.ok(longRec.items.some((i) => i.text.includes("needle-canary-42")));

  const manyInputs = getScenario("session-many-inputs").createState(clock);
  const manyRec = manyInputs.sessions.get("claude/sess-many-inputs")!;
  assert.ok(manyRec.items.filter((i) => i.role === "user").length > 1000, "many-inputs must pass a thousand prompts");
  assert.ok(
    manyInputs.screens.screens.some((s) => s.id === "scr-shard-sweep-split" && JSON.stringify(s.layout).includes("sess-many-inputs")),
    "many-inputs also shows the session in a split screen",
  );

  const approvals = getScenario("session-approvals").createState(clock);
  const appRec = approvals.sessions.get("claude/sess-approvals-live")!;
  assert.equal(appRec.permissions.length, 2);
  assert.equal(appRec.questions[0]?.questions.length, 2);
  assert.equal(appRec.summary.resident?.queuedMessages.length, 2);
  assert.ok(appRec.rotation);

  const accountsFull = getScenario("settings-accounts").createState(clock);
  assert.ok(accountsFull.accounts.accounts.length >= 7);
  assert.ok(
    accountsFull.accounts.accounts.some((a) => a.id === "acct-claude-team" && a.label === "Team Gateway"),
    "Full accounts list must include rotation target acct-claude-team",
  );
  assert.equal(accountsFull.acpAgents.agents.length, 3);
  assert.ok(accountsFull.accountLimitEvents.events.length >= 3);

  const voice = getScenario("settings-voice").createState(clock);
  assert.equal(voice.voiceProviders.providers.length, 4);
  assert.equal(voice.voiceProviders.defaultId, "openai");
  assert.ok(voice.voiceProviders.providers.some((p) => !p.hasKey), "one provider is missing its key");
  assert.ok(
    voice.voiceProviders.providers.some((p) => p.baseUrl === "https://stt.example.com/v1"),
    "one provider has a custom base URL",
  );
  assert.ok(getScenario("settings-voice-edit").openOnLoad?.includes("data-voice-edit"));
  const voiceFull = getScenario("settings-voice-full").createState(clock).voiceProviders;
  assert.equal(voiceFull.providers.length, 16, "as many providers as an instance keeps");
  assert.equal(new Set(voiceFull.providers.map((p) => p.id)).size, 16);

  const voiceEmpty = getScenario("settings-voice-empty").createState(clock);
  assert.equal(voiceEmpty.voiceProviders.providers.length, 0);

  const schedulesEmpty = getScenario("settings-schedules-empty").createState(clock);
  assert.equal(schedulesEmpty.schedules.schedules.length, 0);

  const multiDeviceScenario = getScenario("settings-multi-device");
  assert.equal(multiDeviceScenario.multiDevice, true);
  const multiDevice = multiDeviceScenario.createState(clock);
  assert.equal(multiDevice.settings.hostname, "build-runner-eu-west-02.local");
  assert.deepEqual(
    multiDevice.accounts.accounts.map((a) => a.label),
    ["work", "personal", "team-shared", "spare"],
  );
  assert.deepEqual(
    multiDevice.mcpServers.servers.map((s) => s.name),
    ["files", "search", "tracker"],
  );
  assert.equal(multiDevice.chatProvider.model, "Model A");

  // Voice input in the composer: a provider to transcribe with, and each scenario's answer and microphone.
  const voiceIdle = getScenario("voice-idle").createState(clock);
  assert.ok(voiceIdle.voiceProviders.providers.length > 0, "the composer has a provider to transcribe with");
  assert.equal(voiceIdle.voiceTranscribe.answer, "text");
  assert.equal(getScenario("voice-transcribing").createState(clock).voiceTranscribe.holdMs, Number.POSITIVE_INFINITY);
  assert.equal(getScenario("voice-error").createState(clock).voiceTranscribe.answer, "invalid_key");
  assert.equal(getScenario("voice-error-no-key").createState(clock).voiceTranscribe.answer, "missing_key");
  assert.equal(getScenario("voice-error-credit").createState(clock).voiceTranscribe.answer, "out_of_credit");
  assert.equal(getScenario("voice-error-network").createState(clock).voiceTranscribe.answer, "network");
  assert.equal(getScenario("voice-no-provider").createState(clock).voiceProviders.providers.length, 0);
  assert.equal(getScenario("voice-mic-denied").voice?.microphone, "denied");
  assert.equal(getScenario("voice-recorder-unloaded").voice?.microphone, "unloaded");
  assert.equal(getScenario("voice-recorder-unloaded").voice?.drive, "press");
  assert.equal(getScenario("voice-reloaded").voice?.reloaded, true);
  assert.equal(getScenario("voice-reloaded").voice?.drive, undefined, "the line is up as the page loads: nothing to drive");
  assert.equal(getScenario("voice-insecure").voice?.microphone, "insecure");
  assert.equal(getScenario("voice-too-short").voice?.drive, "record-briefly");
  assert.equal(getScenario("voice-recording").voice?.drive, "listen", "recording long enough to fill the modal's waveform");
  assert.equal(getScenario("voice-unreachable").createState(clock).voiceProvidersDown, true);
  assert.equal(getScenario("voice-unreachable").voice?.drive, undefined);
  const split = getScenario("voice-split").createState(clock);
  const panes = JSON.stringify(split.screens.screens.find((s) => s.id === "scr-voice-split")?.layout ?? null);
  for (const id of ["sess-checkout-retry", "sess-search-index"]) {
    assert.ok(panes.includes(`"id":"${id}"`), `the split screen shows ${id}`);
    assert.ok([...split.sessions.keys()].some((key) => key.endsWith(`/${id}`)), `and ${id} is a session the mock serves`);
  }

  const quotaAlerts = getScenario("accounts-quota-alerts").createState(clock);
  assert.equal(quotaAlerts.accounts.local?.claude.state, "signed_out");
  assert.ok(quotaAlerts.quota.accounts.some((a) => a.error === "not_logged_in"));

  const splitState = getScenario("workspace-split").createState(clock);
  assert.equal(splitState.screens.screens.length, 1);
  assert.equal(splitState.terminals.terminals.length, 2);

  // Unknown id falls back to default scenario
  assert.equal(getScenario("unknown").id, DEFAULT_SCENARIO_ID);
});

test("MCP previews use the settings route, separate diagnostics and real row actions", () => {
  const clock = createClock(FIXED_NOW_MS);
  const scenarios = PREVIEW_SCENARIOS.filter((s) => s.id.startsWith("settings-mcp"));
  assert.equal(scenarios.length, 5);
  for (const scenario of scenarios) {
    assert.equal(scenario.defaultRoute, "/settings?section=mcp");
    const state = scenario.createState(clock);
    const rows = state.mcpServers.servers;
    assert.equal(rows.length, scenario.id === "settings-mcp-empty" ? 0 : 3);
    assert.ok(rows.every((row) => !row.lastCheck?.error));
    if (scenario.id === "settings-mcp-error") {
      assert.match(state.mcpCheckDetails.get(rows[0].id)?.error ?? "", /401/);
      assert.equal(rows[2].enabled, false);
      assert.equal(rows[2].lastCheck?.state, "unreachable");
    }
    if (scenario.id === "settings-mcp-checking") {
      assert.equal(state.mcpCheckDelay?.id, rows[0].id);
      assert.ok(scenario.openOnLoad?.includes("data-mcp-check"));
    } else {
      assert.equal(state.mcpCheckDelay, undefined);
    }
    if (scenario.id === "settings-mcp-long") {
      assert.ok(scenario.openOnLoad?.includes("aria-controls"));
      assert.ok((rows[0].url?.length ?? 0) > 2000);
      assert.equal(rows[0].lastCheck?.toolNames?.length, 24);
    }
  }
});

test("MockDesktopBridge builds distinct UpdateStatus presets, mutates settings, and dispatches lifecycle events", () => {
  const nowIso = new Date(FIXED_NOW_MS).toISOString();

  const ready = createDesktopUpdateStatus("ready", nowIso);
  assert.equal(ready.state, "ready");
  assert.equal(ready.release?.version, "0.2.154");
  assert.equal(ready.percent, 100);
  assert.equal(ready.place, "updatable");
  assert.ok(ready.notes?.english.includes("0.2.154"));
  assert.ok(ready.notes?.chinese.includes("0.2.154"));

  const downloading = createDesktopUpdateStatus("downloading", nowIso);
  assert.equal(downloading.state, "downloading");
  assert.equal(downloading.percent, 64);

  const idle = createDesktopUpdateStatus("idle", nowIso);
  assert.equal(idle.state, "idle");
  assert.equal(idle.release, null);
  assert.equal(idle.percent, null);

  const translocated = createDesktopUpdateStatus("translocated", nowIso);
  assert.equal(translocated.place, "translocated");
  assert.equal(translocated.lastChecked, null);

  const pkg = createDesktopUpdateStatus("package", nowIso);
  assert.equal(pkg.place, "package");
  assert.equal(pkg.lastChecked, null);

  const problem = createDesktopUpdateStatus("problem-signature", nowIso);
  assert.equal(problem.problem, "signature");
  assert.equal(problem.state, "idle");

  // Install onto an isolated EventTarget and verify live DOM bridge + events
  const host = new EventTarget();
  const events: string[] = [];
  host.addEventListener("droppen:settings", () => events.push("settings"));
  host.addEventListener("droppen:update", () => events.push("update"));

  const handle = installMockDesktopBridge({
    target: host,
    updatePreset: "ready",
    settingsState: { checked: true, enabled: true, note: "needsApproval" },
  });
  try {
    assert.deepEqual(events, ["settings", "update"]);
    const bridge = Reflect.get(host, "__droppenDesktop") as {
      startAtLogin?: boolean;
      trayHost?: boolean;
      settingsState: () => { checked: boolean; enabled: boolean; note: string | null };
      setStartAtLogin: (on: boolean) => void;
      openLoginItems: () => void;
      updateState: () => { state: string; percent: number | null; problem: string | null };
      restartToUpdate: () => void;
    };
    assert.equal(bridge.startAtLogin, true);
    assert.equal(bridge.trayHost, true);
    assert.equal(bridge.settingsState().note, "needsApproval");
    assert.equal(bridge.updateState().state, "ready");

    // Mutate login-item setting via bridge and via handle
    bridge.setStartAtLogin(false);
    assert.deepEqual(bridge.settingsState(), { checked: false, enabled: true, note: null });
    assert.equal(events.at(-1), "settings");

    handle.setSettingsState({ checked: true, enabled: false, note: "needsApproval" });
    assert.equal(bridge.settingsState().enabled, false);
    bridge.openLoginItems();
    assert.equal(bridge.settingsState().note, null);

    // Switch update preset and trigger restart
    handle.setUpdatePreset("downloading");
    assert.equal(handle.preset(), "downloading");
    assert.equal(bridge.updateState().state, "downloading");
    assert.equal(bridge.updateState().percent, 64);
    assert.equal(events.at(-1), "update");

    bridge.restartToUpdate();
    assert.equal(bridge.updateState().state, "restarting");
  } finally {
    handle.dispose();
  }

  // Dispose removes the bridge property and notifies listeners
  assert.equal(Reflect.get(host, "__droppenDesktop"), undefined);
  assert.deepEqual(events.slice(-2), ["settings", "update"]);
});

test("URL parsing, route resolution, sanitization, and share link round-trip", () => {
  const parsed = parsePreviewUrl(
    "http://127.0.0.1:5181/?scenario=settings-accounts&theme=dark&lang=zh-CN&viewport=mobile&chrome=0&reconnectHoldMs=5000",
  );
  assert.equal(parsed.scenario, "settings-accounts");
  assert.equal(parsed.theme, "dark");
  assert.equal(parsed.lang, "zh-CN");
  assert.equal(parsed.viewport, "mobile");
  assert.equal(parsed.chrome, false);
  assert.equal(parsed.reconnectHoldMs, 5000);

  // reconnectHoldMs edge cases: 0, infinity, clamped high value, invalid ignored
  assert.equal(parsePreviewUrl("http://127.0.0.1:5181/?reconnectHoldMs=0").reconnectHoldMs, 0);
  assert.equal(
    parsePreviewUrl("http://127.0.0.1:5181/?reconnectHoldMs=infinity").reconnectHoldMs,
    Number.POSITIVE_INFINITY,
  );
  assert.equal(parsePreviewUrl("http://127.0.0.1:5181/?reconnectHoldMs=9999999").reconnectHoldMs, 600_000);
  assert.equal(parsePreviewUrl("http://127.0.0.1:5181/?reconnectHoldMs=-5").reconnectHoldMs, null);
  assert.equal(parsePreviewUrl("http://127.0.0.1:5181/?reconnectHoldMs=invalid-ms").reconnectHoldMs, null);

  // Entry paths resolve to scenario defaultRoute
  assert.equal(
    resolveInitialRoute({ pathname: "/", search: "?scenario=settings-accounts&theme=dark" }, parsed),
    "/settings?section=accounts",
  );
  assert.equal(
    resolveInitialRoute(
      { pathname: "/preview/index.html", search: "?scenario=empty-fresh" },
      parsePreviewUrl("http://x/?scenario=empty-fresh"),
    ),
    "/sessions",
  );

  // Explicit route overrides scenario defaultRoute, while unsafe external routes are ignored
  const withRoute = parsePreviewUrl(
    "http://127.0.0.1:5181/?scenario=workspace-default&route=%2Ffiles%3Fpath%3D%2FUsers%2Falex",
  );
  assert.equal(resolveInitialRoute({ pathname: "/", search: "" }, withRoute), "/files?path=/Users/alex");
  assert.equal(resolveInitialRoute({ pathname: "/join", search: "?scenario=cloud-sign-in&lang=en", hash: "#J1-A-B" }, parsed), "/join#J1-A-B");

  assert.equal(sanitizePreviewRoute("//evil.example/phish"), null);
  assert.equal(sanitizePreviewRoute("/\\evil.example/phish"), null);
  assert.equal(sanitizePreviewRoute("https://evil.example"), null);
  assert.equal(sanitizePreviewRoute("/sessions/new"), "/sessions/new");

  // Non-entry path strips preview-only params (including reconnectHoldMs) while keeping real app search params
  const deep = parsePreviewUrl(
    "http://127.0.0.1:5181/settings?section=accounts&tab=claude&theme=dark&chrome=0&reconnectHoldMs=4500",
  );
  assert.equal(
    resolveInitialRoute(
      { pathname: "/settings", search: "?section=accounts&tab=claude&theme=dark&chrome=0&reconnectHoldMs=4500" },
      deep,
    ),
    "/settings?section=accounts&tab=claude",
  );

  // Share link round-trips cleanly (including viewport & reconnectHoldMs)
  const share = buildPreviewUrl({
    origin: "http://127.0.0.1:5181",
    scenario: "workspace-default",
    route: "/sessions/codex/sess-search-index",
    theme: "dark",
    lang: "ja",
    viewport: "mobile",
    chrome: false,
    reconnectHoldMs: 5000,
  });
  const reparsed = parsePreviewUrl(share);
  assert.equal(reparsed.scenario, "workspace-default");
  assert.equal(reparsed.route, "/sessions/codex/sess-search-index");
  assert.equal(reparsed.theme, "dark");
  assert.equal(reparsed.lang, "ja");
  assert.equal(reparsed.viewport, "mobile");
  assert.equal(reparsed.chrome, false);
  assert.equal(reparsed.reconnectHoldMs, 5000);

  const shareInf = buildPreviewUrl({
    origin: "http://127.0.0.1:5181",
    scenario: "workspace-default",
    route: "/sessions/claude/sess-checkout-retry",
    theme: "light",
    lang: "en",
    reconnectHoldMs: Number.POSITIVE_INFINITY,
  });
  assert.equal(parsePreviewUrl(shareInf).reconnectHoldMs, Number.POSITIVE_INFINITY);

  const shareZero = buildPreviewUrl({
    origin: "http://127.0.0.1:5181",
    scenario: "workspace-default",
    route: "/sessions/claude/sess-checkout-retry",
    theme: "light",
    lang: "en",
    reconnectHoldMs: 0,
  });
  assert.equal(parsePreviewUrl(shareZero).reconnectHoldMs, 0);
});

test("storage isolation keeps preview state off outer host storage, supports selective reset, and fails closed", () => {
  const outerLocal = new Map<string, string>([["rh.auth.token", "real-token"]]);
  const fakeWindow = {
    localStorage: {
      getItem: (k: string) => outerLocal.get(k) ?? null,
      setItem: (k: string, v: string) => outerLocal.set(k, v),
    },
    sessionStorage: {},
    indexedDB: {
      open: () => {
        throw new Error("must not open real IndexedDB");
      },
    },
  };

  const handle = installPreviewStorage(fakeWindow as unknown as typeof globalThis);
  assert.equal((fakeWindow as { indexedDB?: unknown }).indexedDB, undefined);
  assert.equal(handle.local.getItem("rh.auth.token"), null);

  handle.local.setItem("rh.theme", "dark");
  handle.local.setItem("rh.lang", "zh-CN");
  handle.local.setItem("rh.draft.claude.s1", "unsent draft");
  handle.session.setItem("rh.cloud.connection-log", "log");

  // Outer storage untouched
  assert.equal(outerLocal.get("rh.auth.token"), "real-token");
  assert.equal(outerLocal.has("rh.draft.claude.s1"), false);

  // Reset drops scenario drafts while keeping preserved preferences
  handle.reset(["rh.theme", "rh.lang"]);
  assert.equal(handle.local.getItem("rh.theme"), "dark");
  assert.equal(handle.local.getItem("rh.lang"), "zh-CN");
  assert.equal(handle.local.getItem("rh.draft.claude.s1"), null);
  assert.equal(handle.session.length, 0);

  // Fail-closed: non-configurable storage property must throw instead of falling back
  const lockedWindow = {};
  Object.defineProperty(lockedWindow, "localStorage", {
    configurable: false,
    writable: false,
    value: { getItem: () => "real-secret" },
  });
  assert.throws(
    () => installPreviewStorage(lockedWindow as unknown as typeof globalThis),
    (err: unknown) => err instanceof PreviewStorageIsolationError && err.property === "localStorage",
  );
});

test("Alt+P shortcut matches physical KeyP across layouts including macOS Option+P", () => {
  assert.equal(
    isPreviewToggleShortcut({ altKey: true, ctrlKey: false, metaKey: false, code: "KeyP" }),
    true,
  );
  assert.equal(
    isPreviewToggleShortcut({ altKey: true, ctrlKey: true, metaKey: false, code: "KeyP" }),
    false,
  );
  assert.equal(
    isPreviewToggleShortcut({ altKey: true, ctrlKey: false, metaKey: true, code: "KeyP" }),
    false,
  );
  assert.equal(
    isPreviewToggleShortcut({ altKey: false, ctrlKey: false, metaKey: false, code: "KeyP" }),
    false,
  );
  assert.equal(
    isPreviewToggleShortcut({ altKey: true, ctrlKey: false, metaKey: false, code: "KeyO" }),
    false,
  );
});

test("every registered scenario (local and cloud) loads cleanly with zero diagnostics (L-r2-2)", async (t) => {
  const clock = createClock(FIXED_NOW_MS);
  const consoleErrors: string[] = [];
  const origConsoleError = console.error;
  console.error = (...args: unknown[]) => {
    const line = args.map(String).join(" ");
    // Node 26 emits a one-time ExperimentalWarning on stderr when probing globalThis.localStorage.
    if (line.includes("ExperimentalWarning:")) return;
    consoleErrors.push(line);
  };
  t.after(() => {
    console.error = origConsoleError;
  });

  const localScenarios = PREVIEW_SCENARIOS.filter((s) => !s.cloud);
  const cloudScenarios = PREVIEW_SCENARIOS.filter((s) => s.cloud);
  assert.equal(localScenarios.length, 63);
  assert.equal(cloudScenarios.length, 16);
  assert.equal(localScenarios.length + cloudScenarios.length, PREVIEW_SCENARIOS.length);

  for (const scenario of PREVIEW_SCENARIOS) {
    const blocked: BlockedNetworkEvent[] = [];
    const serverDiagnostics: MockDiagnostic[] = [];
    const errorsBefore = consoleErrors.length;

    let activeLocal: ReturnType<typeof createMockServer> | null = null;
    let activeCloud: Awaited<ReturnType<typeof createMockCloud>> | null = null;

    class UnusedNativeWs {
      constructor(url: string | URL) {
        throw new Error(`unexpected native WebSocket for ${scenario.id}: ${String(url)}`);
      }
    }
    const target: NetworkGuardTarget = {
      fetch: async (input) => {
        throw new Error(`unexpected native fetch for ${scenario.id}: ${String(input)}`);
      },
      WebSocket: UnusedNativeWs,
    };

    const guard = installNetworkGuard(target, {
      baseOrigin: "http://127.0.0.1:5181",
      syntheticHubHttpOrigin: PREVIEW_HUB_HTTP_ORIGIN,
      syntheticHubWsOrigin: PREVIEW_HUB_ORIGIN,
      isSyntheticRelayHost: (host) => host.endsWith(".relay.example.test"),
      handleLocalFetch: (req) => (activeLocal ? activeLocal.transport.fetch(req) : null),
      handleSyntheticHubFetch: (_url, req) =>
        activeCloud
          ? (async () => {
              const body =
                req.method !== "GET" && req.method !== "HEAD" ? await req.clone().text() : undefined;
              return activeCloud!.hub.fetch(req.url, {
                method: req.method,
                headers: req.headers,
                ...(body !== undefined ? { body } : {}),
              });
            })()
          : null,
      handleSyntheticRelayFetch: (url, req) => {
        if (!activeCloud || url.pathname !== "/v1/ping" || req.method.toUpperCase() !== "GET") {
          return null;
        }
        return activeCloud.isHubOnline()
          ? Promise.resolve(new Response("ok", { status: 200 }))
          : Promise.reject(new TypeError("Failed to fetch: preview relay is offline"));
      },
      openLocalSocket: (pathname, url) =>
        activeLocal ? activeLocal.transport.openSocket(`${pathname}${url.search}`) : null,
      openSyntheticHubSocket: (url) => (activeCloud ? activeCloud.hub.makeSocket(url) : null),
      onBlocked: (evt) => blocked.push(evt),
    });

    try {
      if (scenario.cloud && scenario.createCloudPreset) {
        const queryClient = new QueryClient({
          defaultOptions: { queries: { retry: false } },
        });
        activeCloud = await createMockCloud(scenario.createCloudPreset(), queryClient);
        if (activeCloud.isHubOnline()) {
          const meRes = await target.fetch!(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/me`);
          assert.equal(meRes.status, 200, `${scenario.id}: /v1/me failed`);
          const relaysRes = await target.fetch!(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/relays`);
          assert.equal(relaysRes.status, 200, `${scenario.id}: /v1/relays failed`);
          const latestRes = await target.fetch!(`${PREVIEW_HUB_HTTP_ORIGIN}/v1/releases/latest`);
          assert.equal(latestRes.status, 200, `${scenario.id}: /v1/releases/latest failed`);
          const relayPing = await target.fetch!("https://nrt-1.relay.example.test/v1/ping");
          assert.equal(relayPing.status, 200, `${scenario.id}: relay /v1/ping failed`);
          const sock = new target.WebSocket!(`${PREVIEW_HUB_ORIGIN}/v1/client`) as {
            close: () => void;
          };
          await new Promise((r) => queueMicrotask(() => r(undefined)));
          sock.close();
        } else {
          assert.ok(activeCloud.shell, `${scenario.id}: offline cloud scenario must still hydrate HubShell`);
        }
        await new Promise((r) => queueMicrotask(() => r(undefined)));
        serverDiagnostics.length = 0;
        serverDiagnostics.push(...activeCloud.diagnostics());
      } else {
        activeLocal = createMockServer(scenario.createState(clock), { replyDelayMs: 0 });
        activeLocal.onDiagnostics(() => {
          serverDiagnostics.length = 0;
          serverDiagnostics.push(...activeLocal!.diagnostics());
        });

        for (const path of [
          "/api/auth/status",
          "/api/settings",
          "/api/prefs",
          "/api/sessions",
          "/api/accounts",
          "/api/stats/quota",
          "/api/acp/agents",
          "/api/plugins",
          "/api/scheduled-tasks",
          "/api/screens",
          "/api/terminals",
          "/api/chats",
          "/api/setup/tools",
          "/api/setup/progress",
          "/api/cloud",
        ]) {
          const res = await target.fetch!(`http://127.0.0.1:5181${path}`);
          assert.equal(res.status, 200, `${scenario.id} failed ${path}`);
        }

        // Open the real mux event socket and exercise ping + default-route session subscription
        const muxSock = new target.WebSocket!("ws://127.0.0.1:5181/api/events") as {
          send: (data: string) => void;
          close: () => void;
        };
        await new Promise((r) => queueMicrotask(() => r(undefined)));
        muxSock.send(JSON.stringify({ type: "ping" }));
        const sessionMatch = /^\/sessions\/(claude|codex|acp)\/([^/?]+)/.exec(scenario.defaultRoute);
        if (sessionMatch) {
          const [, src, rawId] = sessionMatch;
          const id = decodeURIComponent(rawId!);
          muxSock.send(JSON.stringify({ type: "sub", feeds: [{ sub: 1, source: src, id }] }));
        }
        await new Promise((r) => queueMicrotask(() => r(undefined)));
        muxSock.close();

        // Also open first terminal socket when scenario has terminals
        const firstTerminal = activeLocal.state.terminals.terminals[0];
        if (firstTerminal) {
          const termSock = new target.WebSocket!(
            `ws://127.0.0.1:5181/api/terminals/${encodeURIComponent(firstTerminal.id)}/ws`,
          ) as { close: () => void };
          await new Promise((r) => queueMicrotask(() => r(undefined)));
          termSock.close();
        }
        serverDiagnostics.length = 0;
        serverDiagnostics.push(...activeLocal.diagnostics());
      }

      const newErrors = consoleErrors.slice(errorsBefore);
      assert.equal(
        serverDiagnostics.length,
        0,
        `${scenario.id} produced mock-transport diagnostics: ${JSON.stringify(serverDiagnostics)}`,
      );
      assert.equal(
        blocked.length,
        0,
        `${scenario.id} triggered blocked-network diagnostics: ${JSON.stringify(blocked)}`,
      );
      assert.equal(
        newErrors.length,
        0,
        `${scenario.id} emitted console.error during load: ${JSON.stringify(newErrors)}`,
      );
    } finally {
      activeCloud?.dispose();
      activeLocal?.dispose();
      guard.dispose();
    }
  }
});
