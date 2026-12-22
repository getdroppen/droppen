/*
 * Synthetic Composer audit fixture (`?fixture=composer`) for before/after
 * visual verification across session and new-session views.
 *
 * Query parameters:
 *   - `view=session|new` (default `session`)
 *   - `scenario=default|attach|long-paths|no-devices|offline-device|quota-warn|busy|disabled`
 *   - `theme=dark|light`
 *   - `lang=en|zh-CN`
 *
 * All device names, paths, branches, accounts, models, and transcript content
 * are synthetic and brand-neutral.
 */
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import type { components } from "@/api/schema";
import { AccountSettings } from "@/features/cloud/account-settings";
import { NewSessionView } from "@/features/sessions/new-session-view";
import { SessionDetailInner } from "@/features/sessions/session-detail";
import { sessionDraftKey, writeSessionDraft } from "@/features/sessions/session-draft";
import { applyLanguage, type LanguagePref } from "@/i18n";
import type { CloudAccount } from "@/lib/hub/account";
import type { SignInMethods } from "@/lib/hub/api";
import { LOCAL, type MachineKey } from "@/lib/machines/key";
import { openMachine, setShell } from "@/lib/machines/registry";
import type { MachineInfo } from "@/lib/machines/runtime";
import { constantStore } from "@/lib/machines/store";
import { SwitchingTransport } from "@/lib/transport/switching";
import type { Transport } from "@/lib/transport/types";
import { createClock } from "../fixtures/datasets/common";
import { createResident, createSessionRecord, createSessionSummary, createTranscriptItem } from "../fixtures/datasets/sessions";
import { createAccount, createQuotaWindow } from "../fixtures/datasets/settings";
import { createDefaultMockState, createMockServer, sessionRecordKey } from "../fixtures/mock-transport";
import { createVoiceProviders } from "../fixtures/voice";
import { clearLocalStorageSafely, noop, renderAuditApp } from "./harness";

type ModelList = components["schemas"]["ModelList"];
type ComposerScenario =
  | "default"
  | "attach"
  | "long-paths"
  | "no-devices"
  | "offline-device"
  | "quota-warn"
  | "busy"
  | "disabled"
  | "squeeze"
  | "safe-status"
  | "safe-status-stale"
  | "safe-status-7d"
  | "safe-status-long";

const SESSION_ID = "c0a1b2d3-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
const ACCOUNT_WORK = "a1000000-0000-4000-8000-000000000001";
const ACCOUNT_PERSONAL = "a1000000-0000-4000-8000-000000000002";

const SYNTHETIC_MODELS: ModelList = {
  models: [
    { id: "model-alpha", label: "Model A", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "high" },
    { id: "model-beta", label: "Model B", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
    { id: "model-gamma", label: "Model C", efforts: [], defaultEffort: null },
    { id: "model-long", label: "Model Alpha Extended 2026", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "xhigh" },
  ],
  source: "cache",
};

const FLAME_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" fill="#18181b"/><rect x="4" y="48" width="56" height="8" fill="#52525b"/><rect x="4" y="38" width="32" height="8" fill="#71717a"/><rect x="38" y="38" width="22" height="8" fill="#a1a1aa"/><rect x="8" y="28" width="20" height="8" fill="#d4d4d8"/><rect x="38" y="28" width="16" height="8" fill="#a1a1aa"/><rect x="40" y="18" width="10" height="8" fill="#f4f4f5"/></svg>`;

function withSyntheticImage(base: Transport, holdSend = false): Transport {
  return {
    ...base,
    tunneled: true,
    fetch: async (input, opts) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      const method = (opts?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase();
      if (holdSend && method === "POST" && /\/api\/sessions\/[^/]+\/[^/]+\/message(?:\?|$)/.test(url)) {
        return new Promise<Response>(() => undefined);
      }
      if (url.includes("/api/fs/raw") || url.includes("flamegraph.png")) {
        return new Response(FLAME_SVG, { status: 200, headers: { "content-type": "image/svg+xml" } });
      }
      return base.fetch(input, opts);
    },
  };
}

function registerDevice(
  key: MachineKey,
  info: MachineInfo,
  customize: (state: ReturnType<typeof createDefaultMockState>, clock: ReturnType<typeof createClock>) => void,
  opts: { holdSend?: boolean; offlineCopy?: boolean } = {},
) {
  const clock = createClock();
  const state = createDefaultMockState(clock);
  customize(state, clock);
  const server = createMockServer(state, {
    machineKey: key,
    machineName: info.name,
    replyDelayMs: 0,
    reconnectHoldMs: Infinity,
  });
  const baseTransport = withSyntheticImage(server.transport, opts.holdSend === true);
  const transport = opts.offlineCopy
    ? new SwitchingTransport({ offline: baseTransport, live: baseTransport }, "offline")
    : baseTransport;
  openMachine(key, transport, { ...server.driver, info: constantStore(info), hold: () => noop });
  return server;
}

export async function mountComposerAudit(query: URLSearchParams): Promise<void> {
  clearLocalStorageSafely();
  const view = query.get("view") === "new" ? "new" : query.get("view") === "passkey" ? "passkey" : "session";
  const scenario = (query.get("scenario") ?? "default") as ComposerScenario;
  const lang = (query.get("lang") as LanguagePref | null) ?? "en";
  const paneWidthRaw = Number(query.get("paneWidth") ?? "");
  const paneWidth = Number.isFinite(paneWidthRaw) && paneWidthRaw > 0 ? paneWidthRaw : null;
  const sessionSource: components["schemas"]["Source"] = scenario === "squeeze" ? "agy" : "claude";
  await applyLanguage(lang);

  if (view === "passkey") {
    const now = Date.now();
    const fakeAccount = {
      account: "acct_demo_01",
      standing: "active",
      isAdmin: true,
      upgraded: true,
      hasPasskeyJoin: true,
      hasRecovery: true,
      passkeySlotFor: (hash: string) => (hash === "hash-1" ? { slot: 1 } : null),
      deviceName: "Workstation",
      deviceId: "dev_demo_01",
      api: {},
    } as unknown as CloudAccount;
    const methods: SignInMethods = {
      hasPassword: true,
      max: 10,
      passkeys: [
        {
          id: "pk-1",
          credentialId: "Y3JlZC0x",
          label: "Primary Security Passkey",
          provider: "Platform Authenticator",
          backupEligible: true,
          backupState: true,
          createdMs: now - 14 * 86_400_000,
          lastUsedMs: now - 3 * 3_600_000,
        },
        {
          id: "pk-2",
          credentialId: "Y3JlZC0y",
          label: "Hardware Token",
          provider: "USB Key",
          backupEligible: false,
          backupState: false,
          createdMs: now - 60 * 86_400_000,
          lastUsedMs: null,
        },
      ],
    };
    const hashes = new Map<string, string>([
      ["pk-1", "hash-1"],
      ["pk-2", "hash-2"],
    ]);
    renderAuditApp(
      <div data-fixture-root="" className="min-h-full w-full bg-bg">
        <AccountSettings
          account={fakeAccount}
          email="dev@example.test"
          verified
          methods={methods}
          hashes={hashes}
          loadError={null}
          rpId="example.test"
          token="demo-token"
          onChanged={noop}
          onWords={noop}
        />
      </div>,
      { icons: true },
    );
    return;
  }

  const clock = createClock();
  const cwd =
    scenario === "long-paths"
      ? "/home/dev/workspaces/monorepo-platform/packages/streaming-chunker-core"
      : scenario === "squeeze"
        ? "/home/dev/work/shop-api"
        : "/home/dev/work/tokenizer";
  const gitBranch =
    scenario === "long-paths"
      ? "feat/very-long-branch-name-for-utf8-streaming-chunker-boundary-fix"
      : "feat/crlf-fix";
  const singleDevice = scenario === "no-devices";
  const offlinePrimary = scenario === "offline-device";
  const primaryKey: MachineKey = singleDevice ? LOCAL : offlinePrimary ? "m-laptop" : "m-workstation";

  const recentDirs = [
    ...(scenario === "long-paths"
      ? [{ cwd, title: "Fix UTF-8 streaming chunker boundary handling", mins: 1 }]
      : []),
    { cwd: "/home/dev/work/tokenizer", title: "Fix CRLF split across stream chunks", mins: 2 },
    { cwd: "/home/dev/work/docs-site", title: "Draft v3 configuration migration", mins: 6 },
    { cwd: "/home/dev/work/ingest", title: "Backfill parquet partitions", mins: 9 },
    { cwd: "/home/dev/work/mobile-app", title: "Stabilize snapshot runner", mins: 60 },
    { cwd: "/home/dev/work/raytracer", title: "Optimize BVH traversal loop", mins: 2880 },
    { cwd: "/home/dev/work/infra-core", title: "Review cluster resource limits", mins: 5760 },
  ];

  const setupState = (state: ReturnType<typeof createDefaultMockState>) => {
    state.prefs = { ...state.prefs, composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: lang };
    state.settings = { ...state.settings, homeDir: "/home/dev" };
    state.voiceProviders = createVoiceProviders(clock);
    const squeezeModels: ModelList = {
      models: [
        { id: "model-extended", label: "Model A Extended Reasoning Preview", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "high" },
        ...SYNTHETIC_MODELS.models,
      ],
      permissions: [
        { id: "auto", label: "Auto" },
        { id: "turbo", label: "Turbo", dangerous: true },
      ],
      defaultPermission: "auto",
      source: "cache",
    };
    const modelsForScenario: ModelList =
      scenario === "long-paths"
        ? { ...SYNTHETIC_MODELS, models: [SYNTHETIC_MODELS.models[3]!, ...SYNTHETIC_MODELS.models.slice(0, 3)] }
        : SYNTHETIC_MODELS;
    state.modelsBySource = { ...state.modelsBySource, claude: modelsForScenario, codex: modelsForScenario, agy: squeezeModels };
    const initialModel = scenario === "squeeze" ? "model-extended" : scenario === "long-paths" ? "model-long" : "model-alpha";
    const initialEffort = scenario === "long-paths" ? "xhigh" : "high";
    const initialPermission = scenario === "squeeze" ? "turbo" : "auto";
    state.composerPrefs = {
      defaults: {
        claude: { model: initialModel, effort: initialEffort, permission: "auto", updatedAt: clock.minutesAgo(5) },
        agy: { model: initialModel, effort: initialEffort, permission: "auto", updatedAt: clock.minutesAgo(5) },
      },
      sessions: {
        [`${sessionSource}/${SESSION_ID}`]: { model: initialModel, effort: initialEffort, permission: initialPermission, updatedAt: clock.minutesAgo(1) },
      },
    };
    const warnRest =
      scenario === "quota-warn"
        ? [
            {
              scope: "5h",
              class: "rate_limit" as const,
              untilAt: clock.minutesFromNow(42),
              reason: "5h window nearing cap",
              observedAt: clock.minutesAgo(2),
              sessionId: SESSION_ID,
              source: "claude:result",
            },
          ]
        : [];
    const workLabel =
      scenario === "safe-status-long"
        ? "very-long-production-workspace-account-name-2026"
        : scenario === "safe-status" ||
            scenario === "safe-status-stale" ||
            scenario === "safe-status-7d" ||
            scenario === "quota-warn"
          ? "work"
          : "Work";
    state.accounts = {
      accounts: [
        createAccount({ id: ACCOUNT_WORK, provider: sessionSource, label: workLabel, email: "dev@example.test", rest: warnRest }),
        createAccount({ id: ACCOUNT_PERSONAL, provider: sessionSource, label: "demo", email: "demo@example.test" }),
      ],
      defaultAccountId: ACCOUNT_WORK,
      defaultCodexAccountId: null,
      local: {
        claude: { state: "signed_in", rest: [], isDefault: false },
        codex: { state: "signed_in", rest: [], isDefault: true },
      },
    };
    state.quota = {
      accounts: [
        {
          id: ACCOUNT_WORK,
          label: workLabel,
          provider: sessionSource,
          kind: "oauth_token",
          email: "dev@example.test",
          plan: "Pro",
          usageEnabled: true,
          updatedAt: scenario === "safe-status-stale" ? clock.minutesAgo(35) : clock.minutesAgo(1),
          source: "session",
          windows:
            scenario === "quota-warn"
              ? [
                  createQuotaWindow("5h", 300, 92, clock.minutesFromNow(42)),
                  createQuotaWindow("7d", 10080, 19, clock.hoursFromNow(72)),
                ]
              : scenario === "safe-status-long"
                ? [
                    createQuotaWindow("5h", 300, 19, clock.hoursFromNow(3)),
                    createQuotaWindow("weekly (model a)", 10080, 26, clock.hoursFromNow(72)),
                    createQuotaWindow("7d", 10080, 92, clock.hoursFromNow(52)),
                  ]
                : scenario === "safe-status-7d"
                  ? [
                      createQuotaWindow("5h", 300, 28, clock.hoursFromNow(3)),
                      createQuotaWindow("7d", 10080, 82, clock.hoursFromNow(52)),
                    ]
                  : scenario === "safe-status" || scenario === "safe-status-stale"
                    ? [
                        createQuotaWindow("5h", 300, 38, clock.hoursFromNow(3)),
                        createQuotaWindow("7d", 10080, 19, clock.hoursFromNow(96)),
                      ]
                    : scenario === "squeeze"
                      ? [
                          createQuotaWindow("5h", 300, 89, clock.minutesFromNow(55)),
                          createQuotaWindow("weekly", 10080, 62, clock.hoursFromNow(72)),
                        ]
                      : [
                          createQuotaWindow("5h", 300, 34, clock.hoursFromNow(3)),
                          createQuotaWindow("weekly", 10080, 46, clock.hoursFromNow(96)),
                        ],
        },
        {
          id: ACCOUNT_PERSONAL,
          label: "demo",
          provider: sessionSource,
          kind: "oauth_token",
          email: "demo@example.test",
          plan: "Pro",
          usageEnabled: true,
          updatedAt: clock.minutesAgo(2),
          source: "session",
          windows: [
            createQuotaWindow("5h", 300, 12, clock.hoursFromNow(4)),
          ],
        },
      ],
      claude: null,
      codex: null,
    };

    const readOnlyCopy = scenario === "disabled" || offlinePrimary;
    const mainSummary = createSessionSummary(
      {
        id: SESSION_ID,
        source: sessionSource,
        title: scenario === "squeeze" ? "Add rate-limit retry middleware to shop-api" : "Fix CRLF split across stream chunks",
        cwd,
        gitBranch,
        ...(scenario === "long-paths" ? { createdAt: clock.minutesAgo(1) } : {}),
        updatedAt: clock.minutesAgo(1),
        activity: "idle",
        status: "idle",
        resident: createResident({
          phase: "idle",
          turnStartedAt: null,
          ...(scenario === "squeeze" ? { turbo: { flag: "--dangerously-skip-permissions", mode: "auto", on: true } } : {}),
        }),
      },
      clock,
    );
    const recentSummaries = recentDirs.map((d, idx) =>
      createSessionSummary(
        {
          id: `b0000000-0000-4000-8000-00000000000${idx + 1}`,
          source: "claude",
          title: d.title,
          cwd: d.cwd,
          ...(scenario === "long-paths" ? { createdAt: clock.minutesAgo(d.mins) } : {}),
          updatedAt: clock.minutesAgo(d.mins),
        },
        clock,
      ),
    );
    state.sessions = new Map();
    const record = createSessionRecord(
      mainSummary,
      [
        createTranscriptItem({
          role: "user",
          text: "Nice. Bench the hot path before and after, so we know the hold-back costs nothing.",
          timestamp: clock.minutesAgo(4),
        }),
        createTranscriptItem({
          role: "assistant",
          text: "Added `crlf_split_across_chunks` to `tests/stream.rs` — all 38 tests pass and the hot path shows zero measurable regression.",
          timestamp: clock.minutesAgo(2),
        }),
      ],
      {
        account: readOnlyCopy ? undefined : { id: ACCOUNT_WORK, label: workLabel },
        contextTokens: readOnlyCopy ? undefined : 46_000,
        contextWindow: 200_000,
        canSend: !readOnlyCopy,
        sendBlockReason: scenario === "disabled" ? "read-only preview" : null,
        cliChoice: readOnlyCopy ? undefined : { model: initialModel, effort: initialEffort, permission: initialPermission, at: clock.minutesAgo(2) },
        checklist: readOnlyCopy
          ? undefined
          : {
              done: 2,
              total: 3,
              items: [
                { id: "1", title: "Handle trailing CR across chunks", status: "completed" },
                { id: "2", title: "Add unit tests for split boundaries", status: "completed" },
                { id: "3", title: "Verify throughput benchmark", status: "in_progress" },
              ],
            },
      },
    );
    state.sessions.set(sessionRecordKey(sessionSource, SESSION_ID), record);
    for (const summary of recentSummaries) {
      state.sessions.set(
        sessionRecordKey(summary.source, summary.id),
        createSessionRecord(summary, [
          createTranscriptItem({ role: "user", text: summary.title, timestamp: summary.updatedAt }),
        ]),
      );
    }
    state.recentCwds = recentDirs.map((d) => d.cwd);
  };

  if (singleDevice) {
    registerDevice(
      LOCAL,
      {
        key: LOCAL,
        name: "Workstation",
        state: "online",
        since: 0,
        canManage: true,
        live: "live",
        path: { kind: "direct", rttMs: 12 },
      },
      setupState,
    );
    setShell("local", LOCAL);
  } else {
    registerDevice(
      "m-workstation",
      {
        key: "m-workstation",
        name: scenario === "long-paths" ? "engineering-workstation-01" : "Workstation",
        state: "online",
        since: 0,
        canManage: true,
        live: scenario === "disabled" ? "copy" : "live",
        path:
          scenario === "long-paths"
            ? { kind: "relay", relay: "relay-region-east-01", rttMs: 148 }
            : { kind: "relay", relay: "nrt-1", rttMs: 18 },
      },
      setupState,
      { holdSend: scenario === "busy", offlineCopy: scenario === "disabled" },
    );
    registerDevice(
      "m-runner",
      {
        key: "m-runner",
        name: "Build Node",
        state: "online",
        since: 0,
        canManage: true,
        live: "live",
        path: { kind: "direct", rttMs: 9 },
      },
      setupState,
    );
    registerDevice(
      "m-laptop",
      {
        key: "m-laptop",
        name: "Travel Laptop",
        state: "offline",
        since: 0,
        canManage: true,
        live: "copy",
        copyAsOf: Date.now() - 3 * 3600_000,
      },
      setupState,
      { offlineCopy: true },
    );
    setShell("hub", primaryKey);
  }

  if (scenario === "attach" || scenario === "default" || scenario === "busy") {
    const key = sessionDraftKey({ machine: primaryKey, source: "claude", id: SESSION_ID });
    const draftAttachments =
      scenario === "attach"
        ? [
            { path: "/tmp/flamegraph.png", name: "flamegraph.png", isImage: true },
            { path: "/tmp/bench-before.csv", name: "bench-before.csv", isImage: false },
          ]
        : [];
    const draftText =
      scenario === "attach"
        ? "Also make finish() flush a lone trailing \\r at EOF, and cover it with a test."
        : scenario === "busy"
          ? "Run the benchmark suite across both chunk sizes."
          : "Also make finish() flush a lone trailing \\r at EOF.";
    writeSessionDraft(localStorage, key, draftText, draftAttachments);
  }

  const rootRoute = createRootRoute({ component: () => <Outlet /> });
  const sessionsRoute = createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => <Outlet /> });
  const newRoute = createRoute({
    getParentRoute: () => sessionsRoute,
    path: "new",
    component: () => (
      <div data-fixture-root="" className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-bg">
        <NewSessionView onCreated={noop} onDevice={singleDevice ? undefined : noop} />
      </div>
    ),
  });
  const detailRoute = createRoute({
    getParentRoute: () => sessionsRoute,
    path: "$source/$id",
    component: () => (
      <div
        data-fixture-root=""
        className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-bg"
        style={paneWidth ? { width: `${paneWidth}px`, maxWidth: "100%", borderRight: "1px solid var(--color-border)" } : undefined}
      >
        <SessionDetailInner source={sessionSource} id={SESSION_ID} />
      </div>
    ),
  });
  const settingsRoute = createRoute({ getParentRoute: () => rootRoute, path: "settings", component: () => null });
  const router = createRouter({
    routeTree: rootRoute.addChildren([sessionsRoute.addChildren([newRoute, detailRoute]), settingsRoute]),
    history: createMemoryHistory({
      initialEntries: [view === "new" ? "/sessions/new" : `/sessions/${sessionSource}/${SESSION_ID}`],
    }),
  });
  await router.load();

  renderAuditApp(<RouterProvider router={router} />, {
    machine: primaryKey,
    globalFeed: true,
    icons: true,
  });
}
