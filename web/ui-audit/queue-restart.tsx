/*
 * Synthetic audit fixture (`?fixture=queue-restart`) covering the parked server
 * queue head ("Restart & send") across all lifecycle states:
 *   - `state=parked`      (default: 2 background tasks, permission acceptEdits → plan)
 *   - `state=parked-zero` (0 background tasks: finishing subtask wrap-up)
 *   - `state=confirm`     (2 background tasks + 1 scheduled task, ready to open dialog)
 *   - `state=dropping`    (DELETE request held in flight on parked head)
 *   - `state=restarting`  (steer request held in flight)
 *   - `state=success`     (steer succeeds, row disappears, 4s success notice remains)
 *   - `state=failed`      (steer returns 409 with server error sentence)
 *   - `state=timeout`     (steer times out via AbortSignal.timeout, re-reads session state)
 *
 * All device names, paths, accounts, models, and transcript content are
 * synthetic and brand-neutral.
 */
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import type { components } from "@/api/schema";
import { ConfirmHost } from "@/components/confirm-dialog";
import { SessionDetailInner } from "@/features/sessions/session-detail";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { LOCAL } from "@/lib/machines/key";
import { openMachine, setShell } from "@/lib/machines/registry";
import { constantStore } from "@/lib/machines/store";
import type { Transport } from "@/lib/transport/types";
import { createClock } from "../fixtures/datasets/common";
import {
  createResident,
  createSessionRecord,
  createSessionSummary,
  createTranscriptItem,
} from "../fixtures/datasets/sessions";
import { createAccount, createQuotaWindow } from "../fixtures/datasets/settings";
import { createDefaultMockState, createMockServer, sessionRecordKey } from "../fixtures/mock-transport";
import { clearLocalStorageSafely, noop, renderAuditApp } from "./harness";

type ModelList = components["schemas"]["ModelList"];
type QueueRestartState = "parked" | "parked-zero" | "confirm" | "dropping" | "restarting" | "success" | "failed" | "timeout";

const SESSION_ID = "d1a2b3c4-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
const ACCOUNT_WORK = "a2000000-0000-4000-8000-000000000001";

const SYNTHETIC_MODELS: ModelList = {
  models: [
    { id: "model-alpha", label: "Model A", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "high" },
    { id: "model-beta", label: "Model B", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
  ],
  source: "cache",
};

declare global {
  interface Window {
    __queueRestartStateReads?: number;
  }
}

export async function mountQueueRestart(query: URLSearchParams): Promise<void> {
  clearLocalStorageSafely();
  const stateParam = (query.get("state") ?? "parked") as QueueRestartState;
  const lang = (query.get("lang") as LanguagePref | null) ?? "en";
  await applyLanguage(lang);

  window.__queueRestartStateReads = 0;

  if (stateParam === "timeout") {
    // Trigger the production timeout path quickly in the audit fixture without
    // modifying production timeout constants.
    AbortSignal.timeout = () => {
      const controller = new AbortController();
      setTimeout(() => controller.abort(new DOMException("timed out", "TimeoutError")), 120);
      return controller.signal;
    };
  }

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
  state.modelsBySource = { ...state.modelsBySource, claude: SYNTHETIC_MODELS, codex: SYNTHETIC_MODELS };
  state.composerPrefs = {
    defaults: { claude: { model: "model-alpha", effort: "high", permission: "plan", updatedAt: clock.minutesAgo(5) } },
    sessions: {
      [`claude/${SESSION_ID}`]: {
        model: "model-alpha",
        effort: "high",
        permission: "plan",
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
          createQuotaWindow("5h", 300, 28, clock.hoursFromNow(3)),
          createQuotaWindow("weekly", 10080, 42, clock.hoursFromNow(96)),
        ],
      },
    ],
    claude: null,
    codex: null,
  };

  const zeroBackground = stateParam === "parked-zero";
  const background = zeroBackground ? 0 : 2;
  const scheduled = stateParam === "confirm" ? 1 : 0;
  const tasks: components["schemas"]["BackgroundTask"][] = zeroBackground
    ? []
    : [
        {
          id: "bg-1",
          description: "Run integration test suite",
          startedAt: clock.minutesAgo(4),
          taskType: "local_bash",
          toolUseId: null,
        },
        {
          id: "bg-2",
          description: "Build release bundle",
          startedAt: clock.minutesAgo(2),
          taskType: "local_bash",
          toolUseId: null,
        },
      ];
  const queuedMessages =
    stateParam === "success" || zeroBackground
      ? [{ id: "q-parked-1", text: "Review the migration plan before applying changes", steered: false }]
      : [
          { id: "q-parked-1", text: "Review the migration plan before applying changes", steered: false },
          { id: "q-parked-2", text: "Then summarize any breaking schema changes", steered: false },
        ];

  const mainSummary = createSessionSummary(
    {
      id: SESSION_ID,
      source: "claude",
      title: "Review database migration steps",
      cwd: "/home/dev/work/app-core",
      gitBranch: "feat/migration-plan",
      updatedAt: clock.minutesAgo(1),
      activity: "queued",
      status: "idle",
      resident: createResident({
        phase: "idle",
        queued: queuedMessages.length,
        queuedMessages,
        background,
        scheduled,
        permissionMode: "acceptEdits",
        tasks,
        awaitingBackground: true,
        stalled: false,
        turnStartedAt: null,
      }),
    },
    clock,
  );

  state.sessions = new Map();
  const record = createSessionRecord(
    mainSummary,
    zeroBackground
      ? [
          createTranscriptItem({
            role: "user",
            text: "Run the background migration check, then we will switch to plan mode to review.",
            timestamp: clock.minutesAgo(5),
          }),
          createTranscriptItem({
            role: "assistant",
            text: "The background check just finished and is wrapping up. Switch to plan mode whenever you are ready to review the migration script.",
            timestamp: clock.minutesAgo(3),
          }),
        ]
      : [
          createTranscriptItem({
            role: "user",
            text: "Start the integration tests and release build in the background while we prepare the migration review.",
            timestamp: clock.minutesAgo(5),
          }),
          createTranscriptItem({
            role: "assistant",
            text: "Both background tasks are running. Switch to plan mode whenever you are ready to review the migration script.",
            timestamp: clock.minutesAgo(3),
          }),
        ],
    {
      account: { id: ACCOUNT_WORK, label: "Work" },
      contextTokens: 32_000,
      contextWindow: 200_000,
      canSend: true,
      cliChoice: { model: "model-alpha", effort: "high", permission: "acceptEdits", at: clock.minutesAgo(3) },
      receipts: [
        { clientMessageId: "c-parked-1", qid: "q-parked-1", status: "queued", at: clock.minutesAgo(1) },
      ],
    },
  );
  state.sessions.set(sessionRecordKey("claude", SESSION_ID), record);

  const server = createMockServer(state, {
    machineKey: LOCAL,
    machineName: "Workstation",
    replyDelayMs: 0,
    reconnectHoldMs: Infinity,
  });

  const transport: Transport = {
    ...server.transport,
    fetch: async (input, opts) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      const method = (opts?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase();
      const signal = opts?.signal ?? (input instanceof Request ? input.signal : undefined);

      if (method === "GET" && /\/api\/sessions\/[^/]+\/[^/]+(?:\?|$)/.test(url)) {
        window.__queueRestartStateReads = (window.__queueRestartStateReads ?? 0) + 1;
      }

      if (
        stateParam === "dropping" &&
        method === "DELETE" &&
        /\/api\/sessions\/[^/]+\/[^/]+\/queue\/[^/]+(?:\?|$)/.test(url)
      ) {
        return new Promise<Response>(() => undefined);
      }

      if (method === "POST" && /\/api\/sessions\/[^/]+\/[^/]+\/queue\/[^/]+\/steer(?:\?|$)/.test(url)) {
        if (stateParam === "restarting") {
          return new Promise<Response>(() => undefined);
        }
        if (stateParam === "timeout") {
          return new Promise<Response>((_resolve, reject) => {
            if (!signal) return;
            if (signal.aborted) {
              reject(signal.reason ?? new DOMException("timed out", "TimeoutError"));
              return;
            }
            signal.addEventListener(
              "abort",
              () => reject(signal.reason ?? new DOMException("timed out", "TimeoutError")),
              { once: true },
            );
          });
        }
        if (stateParam === "failed") {
          return Response.json(
            { error: "restart_failed", hint: "session process did not exit within 15s" },
            { status: 409 },
          );
        }
        if (stateParam === "success") {
          const current = state.sessions.get(sessionRecordKey("claude", SESSION_ID));
          if (current?.summary.resident) {
            current.sigSeq += 1;
            current.summary = {
              ...current.summary,
              activity: "working",
              status: "running",
              resident: {
                ...current.summary.resident,
                phase: "working",
                queued: 0,
                queuedMessages: [],
                background: 0,
                tasks: [],
                awaitingBackground: false,
                turnStartedAt: clock.isoOffset(0),
              },
            };
          }
          return Response.json({});
        }
      }
      return server.transport.fetch(input, opts);
    },
  };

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
        <SessionDetailInner source="claude" id={SESSION_ID} />
        <ConfirmHost />
      </div>
    ),
  });
  const settingsRoute = createRoute({ getParentRoute: () => rootRoute, path: "settings", component: () => null });
  const router = createRouter({
    routeTree: rootRoute.addChildren([sessionsRoute.addChildren([detailRoute]), settingsRoute]),
    history: createMemoryHistory({
      initialEntries: [`/sessions/claude/${SESSION_ID}`],
    }),
  });
  await router.load();

  renderAuditApp(<RouterProvider router={router} />, {
    machine: LOCAL,
    globalFeed: true,
    icons: true,
  });
}
