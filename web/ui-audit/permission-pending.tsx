/*
 * Synthetic permission pending & apply-now audit fixture
 * (`?fixture=permission-pending`) for before/after visual verification and
 * automated invariant checks.
 *
 * Query parameters:
 *   - `scenario`:
 *       claude-idle | claude-tasks | claude-parked | claude-busy |
 *       claude-unavailable | codex-next-turn | agy-turbo-restarting |
 *       agy-turbo-pending-on-busy | agy-turbo-pending-off-busy |
 *       agy-turbo-pending-on-idle | agy-turbo-pending-off-idle |
 *       claude-apply-hang | claude-apply-ok | claude-apply-fail |
 *       claude-apply-timeout | claude-save-fail
 *   - `theme=dark|light`
 *   - `lang=en|zh-CN|zh-TW|ja`
 *
 * All device names, paths, branches, accounts, models, and transcript content
 * are synthetic and brand-neutral.
 */
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import type { components } from "@/api/schema";
import { ConfirmHost } from "@/components/confirm-dialog";
import { permissionApplyTiming, resetPermissionApplyStore } from "@/features/sessions/permission-pending-bar";
import { SessionDetailInner } from "@/features/sessions/session-detail";
import { SETTINGS_COLUMN_MAX_WIDTH } from "@/features/settings/layout";
import { ScheduleSection } from "@/features/settings/schedule-section";
import { cn } from "@/lib/cn";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { LOCAL } from "@/lib/machines/key";
import { openMachine, setShell } from "@/lib/machines/registry";
import { constantStore } from "@/lib/machines/store";
import type { Transport } from "@/lib/transport/types";
import { createClock } from "../fixtures/datasets/common";
import { createResident, createSessionRecord, createSessionSummary, createTranscriptItem } from "../fixtures/datasets/sessions";
import { createAccount, createQuotaWindow } from "../fixtures/datasets/settings";
import { createDefaultMockState, createMockServer, sessionRecordKey } from "../fixtures/mock-transport";
import { createVoiceProviders } from "../fixtures/voice";
import { clearLocalStorageSafely, noop, renderAuditApp } from "./harness";

type ModelList = components["schemas"]["ModelList"];
type Source = components["schemas"]["Source"];

export type PermissionPendingScenario =
  | "claude-idle"
  | "claude-tasks"
  | "claude-parked"
  | "claude-busy"
  | "claude-unavailable"
  | "claude-stored-default"
  | "claude-schedule-form"
  | "codex-next-turn"
  | "agy-turbo-restarting"
  | "agy-turbo-pending-on-busy"
  | "agy-turbo-pending-off-busy"
  | "agy-turbo-pending-on-idle"
  | "agy-turbo-pending-off-idle"
  | "claude-apply-hang"
  | "claude-apply-ok"
  | "claude-apply-fail"
  | "claude-apply-timeout"
  | "claude-save-fail";

const SESSION_ID = "d4e5f6a7-8b9c-4d0e-9f1a-2b3c4d5e6f70";
const ACCOUNT_WORK = "a1000000-0000-4000-8000-000000000001";

const SYNTHETIC_MODELS: ModelList = {
  models: [
    { id: "model-alpha", label: "Model A", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "high" },
    { id: "model-beta", label: "Model B", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
    { id: "model-gamma", label: "Model C", efforts: [], defaultEffort: null },
  ],
  source: "cache",
};

const SYNTHETIC_AGY_MODELS: ModelList = {
  models: [
    { id: "model-alpha", label: "Model A", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "high" },
    { id: "model-beta", label: "Model B", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
  ],
  source: "cache",
  permissions: [
    { id: "default", label: "Default" },
    { id: "accept-edits", label: "Accept edits" },
    { id: "auto", label: "Auto" },
    { id: "plan", label: "Plan" },
    {
      id: "turbo",
      label: "Turbo",
      description:
        "Restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks",
      dangerous: true,
    },
  ],
  defaultPermission: "default",
};

function isAgyScenario(scenario: PermissionPendingScenario): boolean {
  return (
    scenario === "agy-turbo-restarting" ||
    scenario === "agy-turbo-pending-on-busy" ||
    scenario === "agy-turbo-pending-off-busy" ||
    scenario === "agy-turbo-pending-on-idle" ||
    scenario === "agy-turbo-pending-off-idle"
  );
}

function sourceFor(scenario: PermissionPendingScenario): Source {
  if (scenario === "codex-next-turn") return "codex";
  if (isAgyScenario(scenario)) return "agy";
  return "claude";
}

function pickedFor(scenario: PermissionPendingScenario): string {
  if (scenario === "codex-next-turn") return "read-only";
  if (scenario === "agy-turbo-pending-on-busy" || scenario === "agy-turbo-pending-on-idle") return "turbo";
  if (
    scenario === "agy-turbo-restarting" ||
    scenario === "agy-turbo-pending-off-busy" ||
    scenario === "agy-turbo-pending-off-idle"
  ) {
    return "default";
  }
  if (scenario === "claude-unavailable") return "auto";
  if (scenario === "claude-stored-default") return "default";
  if (scenario === "claude-save-fail") return "acceptEdits";
  return "plan";
}

function withScenarioRoutes(
  base: Transport,
  scenario: PermissionPendingScenario,
  onApplied: () => void,
  onConflictBusy: () => void,
  onTurboRestarting: () => void,
): Transport {
  return {
    ...base,
    fetch: async (input, opts) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      const method = (opts?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase();

      if (method === "POST" && /\/api\/sessions\/[^/]+\/[^/]+\/settings\/apply(?:\?|$)/.test(url)) {
        if (scenario === "claude-apply-hang") {
          return new Promise<Response>(() => undefined);
        }
        if (scenario === "claude-apply-ok") {
          onApplied();
          return Response.json({ applied: "retired" });
        }
        if (scenario === "claude-apply-fail") {
          onConflictBusy();
          return Response.json(
            { error: "a turn is running; the new settings apply once it ends, or stop it first" },
            { status: 409 },
          );
        }
        if (scenario === "claude-apply-timeout") {
          return new Promise<Response>(() => undefined);
        }
        onApplied();
        return Response.json({ applied: "retired" });
      }

      if (scenario === "claude-save-fail" && method === "PUT" && /\/api\/composer-prefs\//.test(url)) {
        return Response.json({ error: "disk full while saving composer preferences" }, { status: 500 });
      }

      if (scenario === "agy-turbo-restarting" && method === "PUT" && /\/api\/composer-prefs\//.test(url)) {
        const res = await base.fetch(input, opts);
        onTurboRestarting();
        return res;
      }

      return base.fetch(input, opts);
    },
  };
}

export async function mountPermissionPending(query: URLSearchParams): Promise<void> {
  clearLocalStorageSafely();
  resetPermissionApplyStore();
  const scenario = (query.get("scenario") ?? "claude-idle") as PermissionPendingScenario;
  permissionApplyTiming.timeoutMs = scenario === "claude-apply-timeout" ? 120 : 30_000;
  permissionApplyTiming.requestTimeoutMs = 60_000;
  const lang = (query.get("lang") as LanguagePref | null) ?? "en";
  await applyLanguage(lang);

  const source = sourceFor(scenario);
  const picked = pickedFor(scenario);
  const clock = createClock();
  const state = createDefaultMockState(clock);

  state.prefs = {
    ...state.prefs,
    composerSend: "enter",
    sessionGrouping: "flat",
    transcriptStyle: "flat",
    fontSize: "default",
    language: lang,
  };
  state.settings = { ...state.settings, homeDir: "/home/dev" };
  state.voiceProviders = createVoiceProviders(clock);
  state.modelsBySource = {
    ...state.modelsBySource,
    claude: SYNTHETIC_MODELS,
    codex: SYNTHETIC_MODELS,
    agy: SYNTHETIC_AGY_MODELS,
  };
  state.composerPrefs = {
    defaults: {
      claude: { model: "model-alpha", effort: "high", permission: "acceptEdits", updatedAt: clock.minutesAgo(10) },
      codex: { model: "model-alpha", effort: "high", permission: "auto", updatedAt: clock.minutesAgo(10) },
      agy: { model: "model-alpha", effort: "high", permission: "default", updatedAt: clock.minutesAgo(10) },
    },
    sessions: {
      [`${source}/${SESSION_ID}`]: {
        model: "model-alpha",
        effort: "high",
        permission: picked,
        updatedAt: clock.minutesAgo(1),
      },
    },
  };
  state.accounts = {
    accounts: [createAccount({ id: ACCOUNT_WORK, label: "Work", email: "dev@example.test" })],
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
        label: "Work",
        provider: "claude",
        kind: "oauth_token",
        email: "dev@example.test",
        plan: "Pro",
        usageEnabled: true,
        updatedAt: clock.minutesAgo(1),
        source: "session",
        windows: [
          createQuotaWindow("5h", 300, 34, clock.hoursFromNow(3)),
          createQuotaWindow("weekly", 10080, 46, clock.hoursFromNow(96)),
        ],
      },
    ],
    claude: null,
    codex: null,
  };

  const resident =
    scenario === "claude-tasks"
      ? createResident({
          phase: "idle",
          permissionMode: "acceptEdits",
          background: 2,
          scheduled: 1,
          tasks: [
            { id: "task-1", kind: "bash", summary: "pnpm test:watch", startedAt: clock.minutesAgo(5) },
            { id: "task-2", kind: "agent", summary: "audit stream boundary tests", startedAt: clock.minutesAgo(3) },
          ],
          turnStartedAt: null,
        })
      : scenario === "claude-parked"
        ? createResident({
            phase: "idle",
            permissionMode: "acceptEdits",
            background: 2,
            awaitingBackground: true,
            queued: 1,
            queuedMessages: [
              { id: "q-1", text: "Review the chunk boundary tests under plan mode.", steered: false },
            ],
            tasks: [
              { id: "task-1", kind: "bash", summary: "pnpm test:watch", startedAt: clock.minutesAgo(5) },
              { id: "task-2", kind: "agent", summary: "audit stream boundary tests", startedAt: clock.minutesAgo(3) },
            ],
            turnStartedAt: null,
          })
        : scenario === "claude-busy"
          ? createResident({
              phase: "working",
              permissionMode: "acceptEdits",
              turnStartedAt: clock.minutesAgo(1),
            })
          : scenario === "claude-unavailable"
            ? createResident({
                phase: "idle",
                permissionMode: "default",
                requestedPermissionMode: "auto",
                turnStartedAt: null,
              })
          : scenario === "claude-stored-default"
            ? createResident({
                phase: "idle",
                permissionMode: "default",
                turnStartedAt: null,
              })
          : scenario === "codex-next-turn"
            ? createResident({
                phase: "working",
                permissionMode: "auto",
                turnStartedAt: clock.minutesAgo(1),
              })
            : scenario === "agy-turbo-restarting"
              ? createResident({
                  phase: "idle",
                  permissionMode: "default",
                  turbo: { on: false, wanted: false, unavailable: false, mode: "default" },
                  turnStartedAt: null,
                })
              : scenario === "agy-turbo-pending-on-busy"
                ? createResident({
                    phase: "working",
                    permissionMode: "default",
                    turbo: { on: false, wanted: false, unavailable: false, mode: "default" },
                    turnStartedAt: clock.minutesAgo(1),
                  })
                : scenario === "agy-turbo-pending-off-busy"
                  ? createResident({
                      phase: "working",
                      permissionMode: "turbo",
                      turbo: { on: true, wanted: true, unavailable: false, mode: "default" },
                      turnStartedAt: clock.minutesAgo(1),
                    })
                  : scenario === "agy-turbo-pending-on-idle"
                    ? createResident({
                        phase: "idle",
                        permissionMode: "default",
                        turbo: { on: false, wanted: false, unavailable: false, mode: "default" },
                        turnStartedAt: null,
                      })
                    : scenario === "agy-turbo-pending-off-idle"
                      ? createResident({
                          phase: "idle",
                          permissionMode: "turbo",
                          turbo: { on: true, wanted: true, unavailable: false, mode: "default" },
                          turnStartedAt: null,
                        })
                      : createResident({
                          phase: "idle",
                          permissionMode: "acceptEdits",
                          turnStartedAt: null,
                        });

  const isWorking =
    scenario === "claude-busy" ||
    scenario === "codex-next-turn" ||
    scenario === "agy-turbo-pending-on-busy" ||
    scenario === "agy-turbo-pending-off-busy";
  const summary = createSessionSummary(
    {
      id: SESSION_ID,
      source,
      title: "Fix CRLF split across stream chunks",
      cwd: "/home/dev/work/tokenizer",
      gitBranch: "feat/crlf-fix",
      updatedAt: clock.minutesAgo(1),
      activity: isWorking
        ? "working"
        : scenario === "claude-parked"
          ? "queued"
          : scenario === "claude-tasks"
            ? "background"
            : "idle",
      status: isWorking ? "running" : "idle",
      resident,
    },
    clock,
  );

  const items = [
    createTranscriptItem({
      role: "user",
      text: "Switch to plan mode before touching the buffer pool, then review the chunk boundary tests.",
      timestamp: clock.minutesAgo(4),
    }),
    createTranscriptItem({
      role: "assistant",
      text: "Added `crlf_split_across_chunks` to `tests/stream.rs` — all 38 tests pass with zero measurable regression.",
      timestamp: clock.minutesAgo(2),
    }),
    ...(isWorking
      ? [
          createTranscriptItem({
            kind: "tool_use",
            role: "assistant",
            toolName: "Read",
            toolUseId: "tool-1",
            text: "src/chunker.rs",
            detail: "src/chunker.rs",
            timestamp: clock.isoOffset(-40_000),
          }),
          createTranscriptItem({
            role: "assistant",
            text: "Checking the EOF flush path before updating the benchmark suite.",
            timestamp: clock.isoOffset(-15_000),
          }),
        ]
      : []),
  ];

  const record = createSessionRecord(summary, items, {
    account: source === "claude" ? { id: ACCOUNT_WORK, label: "Work" } : undefined,
    contextTokens: 46_000,
    contextWindow: 200_000,
    canSend: true,
    cliChoice: {
      model: "model-alpha",
      effort: "high",
      permission: resident.permissionMode ?? "acceptEdits",
      at: clock.minutesAgo(2),
    },
    injection: isWorking
      ? {
          state: "running",
          startedAt: clock.minutesAgo(1),
          completedAt: null,
          error: null,
          interrupted: false,
        }
      : null,
  });

  state.sessions = new Map([[sessionRecordKey(source, SESSION_ID), record]]);

  const server = createMockServer(state, {
    machineKey: LOCAL,
    machineName: "Workstation",
    replyDelayMs: 0,
    reconnectHoldMs: Infinity,
  });

  const transport = withScenarioRoutes(
    server.transport,
    scenario,
    () => {
      const current = state.sessions.get(sessionRecordKey(source, SESSION_ID));
      if (current) {
        current.summary = { ...current.summary, activity: "idle", status: "idle", resident: null };
      }
    },
    () => {
      const current = state.sessions.get(sessionRecordKey(source, SESSION_ID));
      if (current && current.summary.resident) {
        current.summary = {
          ...current.summary,
          activity: "working",
          status: "running",
          resident: { ...current.summary.resident, phase: "working", turnStartedAt: clock.isoOffset(-5_000) },
        };
      }
    },
    () => {
      const current = state.sessions.get(sessionRecordKey(source, SESSION_ID));
      if (current && current.summary.resident) {
        current.summary = {
          ...current.summary,
          activity: "working",
          status: "running",
          resident: {
            ...current.summary.resident,
            phase: "starting",
            turbo: { on: false, wanted: true, unavailable: false, mode: "default" },
            turnStartedAt: null,
          },
        };
        server.pushSessionState(source, SESSION_ID);
      }
    },
  );

  openMachine(LOCAL, transport, {
    ...server.driver,
    info: constantStore({
      key: LOCAL,
      name: "Workstation",
      state: "online",
      since: 0,
      canManage: true,
      live: "live",
      path: { kind: "direct", rttMs: 12 },
    }),
    hold: () => noop,
  });
  setShell("local", LOCAL);

  const rootRoute = createRootRoute({ component: () => <Outlet /> });
  const sessionsRoute = createRoute({ getParentRoute: () => rootRoute, path: "sessions", component: () => <Outlet /> });
  const detailRoute = createRoute({
    getParentRoute: () => sessionsRoute,
    path: "$source/$id",
    component: () => (
      <div data-fixture-root="" className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-bg">
        {scenario === "claude-schedule-form" ? (
          <div className={cn("@container/settings mx-auto w-full p-4", SETTINGS_COLUMN_MAX_WIDTH)}>
            <ScheduleSection />
          </div>
        ) : (
          <SessionDetailInner source={source} id={SESSION_ID} />
        )}
        <ConfirmHost />
      </div>
    ),
  });
  const settingsRoute = createRoute({ getParentRoute: () => rootRoute, path: "settings", component: () => null });
  const router = createRouter({
    routeTree: rootRoute.addChildren([sessionsRoute.addChildren([detailRoute]), settingsRoute]),
    history: createMemoryHistory({ initialEntries: [`/sessions/${source}/${SESSION_ID}`] }),
  });
  await router.load();

  renderAuditApp(<RouterProvider router={router} />, {
    machine: LOCAL,
    globalFeed: true,
    icons: true,
  });
}
