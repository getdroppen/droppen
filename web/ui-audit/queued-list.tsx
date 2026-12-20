/*
 * Synthetic audit fixture (`?fixture=queued-list`) covering the session view's
 * queued message list with few vs many items:
 *   - `count=2`  (compact list, no scrolling or wasted vertical space)
 *   - `count=28` (overflowing queue mixing plain messages, long single-line
 *                 messages that ellipsize, cross-session messages, status
 *                 receipts, notices, and delivered/failed receipts)
 *
 * All device names, paths, accounts, models, and message text are synthetic
 * and brand-neutral.
 */
import { createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet, RouterProvider } from "@tanstack/react-router";
import { useState } from "react";
import type { components } from "@/api/schema";
import { ConfirmHost } from "@/components/confirm-dialog";
import { CANVAS } from "@/components/panel";
import { OutboxList } from "@/features/sessions/outbox-list";
import { SessionDetailInner } from "@/features/sessions/session-detail";
import type { MessageReceipt, OutgoingMessage } from "@/features/sessions/send-receipts";
import type { QueuedMessage } from "@/features/sessions/session-activity";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { cn } from "@/lib/cn";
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

const SESSION_ID = "c4d5e6f7-1a2b-4c3d-8e9f-0a1b2c3d4e5f";
const COMPANION_ID = "d5e6f7a8-2b3c-4d5e-9f0a-1b2c3d4e5f6a";
const ACCOUNT_WORK = "a2000000-0000-4000-8000-000000000001";

const SYNTHETIC_MODELS: ModelList = {
  models: [
    { id: "model-a", label: "Model A", efforts: ["low", "medium", "high"], defaultEffort: "high" },
    { id: "model-b", label: "Model B", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
  ],
  source: "cache",
};

declare global {
  interface Window {
    __queuedListDropped?: string[];
    __outboxRemoved?: string[];
  }
}

function OutboxAuditShell({ count, paused }: { count: number; paused: boolean }) {
  const [queue, setQueue] = useState<OutgoingMessage[]>(() =>
    Array.from({ length: count }, (_, i) => ({
      clientMessageId: `out-${i + 1}`,
      text:
        i === 1
          ? "Draft outbox note about layout spacing across desktop, split panes, and narrow mobile screens that truncates cleanly with an ellipsis"
          : `Outbox draft ${i + 1}: follow-up layout verification note`,
      state: i === 0 && paused ? "unsent" : "saved",
    })),
  );
  return (
    <div data-fixture-root="" className="session-pane-container flex h-full min-h-0 min-w-0 flex-1 flex-col bg-bg">
      <div className="transcript-scroll min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-4 py-3 text-xs leading-5 text-muted">
        <div className="rounded-md border border-border bg-raised px-3.5 py-2.5 text-fg">
          Verify local outbox queue height cap and sticky header alignment.
        </div>
        <p className="mt-3">
          When messages wait locally in this tab, the outbox strip shares the same cap and internal scroll rules as the server queue.
        </p>
      </div>
      <div className="pb-safe shrink-0 border-t border-border bg-panel">
        <OutboxList
          queue={queue}
          paused={paused}
          steering={false}
          headAction="send"
          checking={false}
          onSendHead={noop}
          onSteerHead={noop}
          onResend={noop}
          onCheck={noop}
          onRemove={(message) => {
            window.__outboxRemoved = [...(window.__outboxRemoved ?? []), message.clientMessageId];
            setQueue((prev) => prev.filter((item) => item.clientMessageId !== message.clientMessageId));
          }}
        />
        <div className="px-4 py-3 font-mono text-2xs text-faint">Composer input dock</div>
      </div>
    </div>
  );
}

const envelope = (from: string, name: string, body: string) =>
  `<cross-session-message from="${from}" from-name="${name}" hop="1">\n\n${body}\n</cross-session-message>`;

const statusReceipt = (at: string, subject: string, name: string, summary: string) =>
  `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="turn_end" subject="${subject}" subject-name="${name}" status="idle" since="${at}" sent="${at}" id="r-${subject}" depth="1">\n\n<status-receipt>\n<session ref="${subject}" name="${name}"/>\n<state event="turn_end" status="idle" for="3m"/>\n<last-line truncated="false">${summary}</last-line>\n</status-receipt>\n</cross-session-message>`;

function buildQueuedMessages(count: number, isoAt: string): { messages: QueuedMessage[]; receipts: MessageReceipt[] } {
  const longLine =
    "Draft note about layout spacing across desktop, compact split panes, and narrow mobile screens so that long single-line entries clip cleanly with an ellipsis without forcing horizontal overflow";
  const templates: Array<{ text: string; status: MessageReceipt["status"] }> = [
    { text: "Message 1: confirm spacing around the footer controls", status: "queued" },
    { text: longLine, status: "queued" },
    {
      text: envelope("claude/7d1e", "@worker-a", "Draft layout measurements are ready for a quick pass."),
      status: "queued",
    },
    { text: "Message 4: retry failed delivery note after network hiccup", status: "failed" },
    { text: statusReceipt(isoAt, "claude/7d1e", "@worker-a", "Finished checking compact header spacing."), status: "queued" },
    { text: "[Droppen] This session switched from account primary to standby after a quota window.", status: "queued" },
    { text: "Draft note about typography scale in narrow viewports", status: "sent" },
    {
      text: envelope("codex/4c8a", "@worker-b", "Verified border alignment and focus outline contrast across themes."),
      status: "queued",
    },
  ];

  const messages: QueuedMessage[] = [];
  const receipts: MessageReceipt[] = [];
  for (let i = 0; i < count; i++) {
    const id = `q-${i + 1}`;
    let text: string;
    let status: MessageReceipt["status"] = "queued";
    if (i < templates.length) {
      text = templates[i]!.text;
      status = templates[i]!.status;
    } else if (i === 14) {
      text = `Message ${i + 1}: follow-up delivery that failed while the queue was paused`;
      status = "failed";
    } else if (i % 7 === 0) {
      text = `Message ${i + 1}: ${longLine}`;
    } else if (i % 5 === 0) {
      text = envelope(
        i % 2 === 0 ? "claude/7d1e" : "codex/4c8a",
        i % 2 === 0 ? "@worker-a" : "@worker-b",
        `Status update #${i + 1}: completed verification pass on compact layout metrics.`,
      );
    } else {
      text = `Message ${i + 1}: draft note about layout section ${i + 1}`;
    }
    messages.push({ id, text, steered: false });
    receipts.push({ clientMessageId: `c-${i + 1}`, qid: id, status, at: isoAt });
  }
  return { messages, receipts };
}

export async function mountQueuedList(query: URLSearchParams): Promise<void> {
  clearLocalStorageSafely();
  const mode = query.get("mode") ?? "session";
  const parsed = Number.parseInt(query.get("count") ?? "28", 10);
  const count = Number.isFinite(parsed) && parsed > 0 ? parsed : 28;
  const paused = query.get("paused") === "1";
  const lang = (query.get("lang") as LanguagePref | null) ?? "en";
  await applyLanguage(lang);

  window.__queuedListDropped = [];
  window.__outboxRemoved = [];

  if (mode === "outbox") {
    renderAuditApp(<OutboxAuditShell count={count} paused={paused} />, { icons: true });
    return;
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
    defaults: { claude: { model: "model-a", effort: "high", permission: "acceptEdits", updatedAt: clock.minutesAgo(5) } },
    sessions: {
      [`claude/${SESSION_ID}`]: {
        model: "model-a",
        effort: "high",
        permission: "acceptEdits",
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
          createQuotaWindow("5h", 300, 24, clock.hoursFromNow(3)),
          createQuotaWindow("weekly", 10080, 38, clock.hoursFromNow(96)),
        ],
      },
    ],
    claude: null,
    codex: null,
  };

  const { messages: queuedMessages, receipts } = buildQueuedMessages(count, clock.minutesAgo(1));

  const mainSummary = createSessionSummary(
    {
      id: SESSION_ID,
      source: "claude",
      title: "Review layout spacing notes",
      cwd: "/home/dev/work/app-core",
      gitBranch: "feat/layout-notes",
      updatedAt: clock.minutesAgo(1),
      activity: "working",
      status: "running",
      resident: createResident({
        phase: "working",
        queued: queuedMessages.length,
        queuedMessages,
        background: 0,
        scheduled: 0,
        permissionMode: "acceptEdits",
        tasks: [],
        awaitingBackground: false,
        stalled: false,
        turnStartedAt: clock.minutesAgo(2),
      }),
    },
    clock,
  );

  const peerA = createSessionRecord(
    createSessionSummary(
      {
        id: "7d1e",
        source: "claude",
        title: "Draft layout notes",
        cwd: "/home/dev/work/app-core",
        gitBranch: "feat/layout-notes",
        updatedAt: clock.minutesAgo(3),
        agentName: "worker-a",
      },
      clock,
    ),
    [],
  );
  const peerB = createSessionRecord(
    createSessionSummary(
      {
        id: "4c8a",
        source: "codex",
        title: "Check header spacing",
        cwd: "/home/dev/work/app-core",
        gitBranch: "feat/layout-notes",
        updatedAt: clock.minutesAgo(2),
        agentName: "worker-b",
      },
      clock,
    ),
    [],
  );

  const transcript = [
    createTranscriptItem({
      role: "user",
      text: "Audit the session view spacing when multiple queued items pile up while a turn is running.",
      timestamp: clock.minutesAgo(18),
    }),
    createTranscriptItem({
      role: "assistant",
      text: "Starting with the transcript flex column and footer dock. The transcript pane holds the conversation history while the composer dock stays pinned below it.",
      model: "model-a",
      timestamp: clock.minutesAgo(17),
    }),
    createTranscriptItem({
      role: "user",
      text: "Check desktop, compact 600px height windows, and 390px mobile screens so the conversation remains readable.",
      timestamp: clock.minutesAgo(14),
    }),
    createTranscriptItem({
      role: "assistant",
      text: "Measured the fixed chrome heights: the session header, activity strip, and composer card take a predictable band, leaving the middle area for conversation messages.",
      model: "model-a",
      timestamp: clock.minutesAgo(12),
    }),
    createTranscriptItem({
      role: "user",
      text: "Keep short queues compact without extra empty space, and make sure row controls stay reachable when scrolled.",
      timestamp: clock.minutesAgo(8),
    }),
    createTranscriptItem({
      role: "assistant",
      text: "Confirmed. When there are only one to three queued messages, the list should fit its natural content height. When many messages accumulate, the queue should cap its height and scroll internally with the header pinned.",
      model: "model-a",
      timestamp: clock.minutesAgo(5),
    }),
    createTranscriptItem({
      role: "user",
      text: "Also verify that wheel and touch scrolling inside the queue list does not chain into the transcript stream.",
      timestamp: clock.minutesAgo(3),
    }),
    createTranscriptItem({
      role: "assistant",
      text: "Checking the scroll container containment and running the layout measurements across light and dark themes now.",
      model: "model-a",
      timestamp: clock.minutesAgo(2),
    }),
  ];

  const companionSummary = createSessionSummary(
    {
      id: COMPANION_ID,
      source: "claude",
      title: "Companion split pane notes",
      cwd: "/home/dev/work/app-core",
      gitBranch: "feat/layout-notes",
      updatedAt: clock.minutesAgo(4),
      activity: "idle",
      status: "idle",
      resident: null,
    },
    clock,
  );

  state.sessions = new Map();
  state.sessions.set(
    sessionRecordKey("claude", SESSION_ID),
    createSessionRecord(mainSummary, transcript, {
      account: { id: ACCOUNT_WORK, label: "Work" },
      contextTokens: 38_000,
      contextWindow: 200_000,
      canSend: true,
      cliChoice: { model: "model-a", effort: "high", permission: "acceptEdits", at: clock.minutesAgo(2) },
      receipts,
    }),
  );
  state.sessions.set(
    sessionRecordKey("claude", COMPANION_ID),
    createSessionRecord(
      companionSummary,
      [
        createTranscriptItem({
          role: "user",
          text: "Compare spacing in the lower split pane while the upper pane holds a deep queue.",
          timestamp: clock.minutesAgo(6),
        }),
        createTranscriptItem({
          role: "assistant",
          text: "Both panes stay readable in a 50/50 vertical split without squeezing the conversation area.",
          model: "model-a",
          timestamp: clock.minutesAgo(4),
        }),
      ],
      {
        account: { id: ACCOUNT_WORK, label: "Work" },
        contextTokens: 18_000,
        contextWindow: 200_000,
        canSend: true,
        cliChoice: { model: "model-a", effort: "high", permission: "acceptEdits", at: clock.minutesAgo(4) },
      },
    ),
  );
  state.sessions.set(sessionRecordKey("claude", "7d1e"), peerA);
  state.sessions.set(sessionRecordKey("codex", "4c8a"), peerB);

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
      const steerMatch =
        method === "POST" ? /\/api\/sessions\/[^/]+\/[^/]+\/queue\/([^/?]+)\/steer(?:\?|$)/.exec(url) : null;
      if (steerMatch) {
        const qid = decodeURIComponent(steerMatch[1] ?? "");
        const current = state.sessions.get(sessionRecordKey("claude", SESSION_ID));
        if (current?.summary.resident) {
          const next = (current.summary.resident.queuedMessages ?? []).map((m) =>
            m.id === qid ? { ...m, steered: true } : m,
          );
          current.sigSeq += 1;
          current.summary = {
            ...current.summary,
            resident: {
              ...current.summary.resident,
              queued: next.length,
              queuedMessages: next,
            },
          };
        }
        return Response.json({});
      }
      const dropMatch =
        method === "DELETE" ? /\/api\/sessions\/[^/]+\/[^/]+\/queue\/([^/?]+)/.exec(url) : null;
      if (dropMatch) {
        const qid = decodeURIComponent(dropMatch[1] ?? "");
        window.__queuedListDropped = [...(window.__queuedListDropped ?? []), qid];
        const current = state.sessions.get(sessionRecordKey("claude", SESSION_ID));
        if (current?.summary.resident) {
          const next = (current.summary.resident.queuedMessages ?? []).filter((m) => m.id !== qid);
          current.sigSeq += 1;
          current.summary = {
            ...current.summary,
            resident: {
              ...current.summary.resident,
              queued: next.length,
              queuedMessages: next,
            },
          };
        }
        return Response.json({});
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
    component: () => {
      if (mode === "split" || mode === "split-row") {
        const isColumn = mode === "split";
        return (
          <div data-fixture-root="" className="flex h-full min-h-0 min-w-0 flex-1 bg-app">
            <div className={cn("relative flex min-h-0 min-w-0 flex-1", isColumn && "flex-col")}>
              <div className="flex min-h-0 min-w-0 overflow-hidden" style={{ flex: "1 1 50%" }}>
                <div data-pane-id="pane-top" className="relative flex min-h-0 min-w-0 flex-1 overflow-hidden">
                  <div data-canvas="" className={cn("flex min-h-0 min-w-0 flex-1 flex-col md:m-2", CANVAS)}>
                    <SessionDetailInner source="claude" id={SESSION_ID} />
                  </div>
                </div>
              </div>
              <div className={cn("shrink-0 bg-border", isColumn ? "h-px w-full" : "h-full w-px")} />
              <div className="flex min-h-0 min-w-0 overflow-hidden" style={{ flex: "1 1 50%" }}>
                <div data-pane-id="pane-bottom" className="relative flex min-h-0 min-w-0 flex-1 overflow-hidden">
                  <div data-canvas="" className={cn("flex min-h-0 min-w-0 flex-1 flex-col md:m-2", CANVAS)}>
                    <SessionDetailInner source="claude" id={COMPANION_ID} />
                  </div>
                </div>
              </div>
            </div>
            <ConfirmHost />
          </div>
        );
      }
      return (
        <div data-fixture-root="" className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-bg">
          <SessionDetailInner source="claude" id={SESSION_ID} />
          <ConfirmHost />
        </div>
      );
    },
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
