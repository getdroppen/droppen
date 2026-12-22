// Pending schedule approval list, confirmation dialog, untrusted text
// rendering, 409 anti-misclick flow, execution fields, forward compatibility,
// legacy row synchronization, and dynamic dates.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true, localStorage: true });
const { act } = await import("react");
const {
  asStartSessionSchedule,
  classifyPermission,
  countPromptStats,
  diffSchedules,
  formatApprovalOutcome,
  formatChangedReasons,
  formatEndCondition,
  formatTriggerSummary,
  isScheduleExpired,
  pastOneShotEffect,
  tokenizeUntrustedText,
} = await import("../src/features/schedule/approval-model.js");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");
const { closeMachine, openMachine, setShell } = await import("../src/lib/machines/registry.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const { createStore } = await import("../src/lib/machines/store.js");

type Schedule = import("../src/api/schema.js").components["schemas"]["Schedule"];
type ScheduledTask = import("../src/api/schema.js").components["schemas"]["ScheduledTask"];
type ScheduleApprovedRun = import("../src/api/schema.js").components["schemas"]["ScheduleApprovedRun"];
type MachineInfo = import("../src/lib/machines/runtime.js").MachineInfo;
type Transport = import("../src/lib/transport/index.js").Transport;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function click(el: Element) {
  await act(async () => {
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
    await sleep(20);
  });
}

function isoFromNow(offsetMs: number, baseMs = Date.now()): string {
  return new Date(baseMs + offsetMs).toISOString();
}

function makeSchedule(overrides: Partial<Schedule> = {}, baseMs = Date.now()): Schedule {
  const updatedAt = overrides.updatedAt ?? isoFromNow(-120_000, baseMs);
  return {
    id: "sched-1",
    name: "Nightly audit",
    state: "needs_approval",
    trigger: { cron: "0 9 * * *" },
    action: {
      kind: "start_session",
      source: "claude",
      cwd: "/home/dev/repo",
      prompt: "Check build status and summarize failures.",
      permission: "bypassPermissions",
      model: "model-alpha",
      effort: "high",
      account: "acc-1",
    },
    createdAt: isoFromNow(-300_000, baseMs),
    updatedAt,
    createdBy: "claude/11111111-2222-3333-4444-555555555555",
    expiresAt: isoFromNow(7 * 86_400_000, baseMs),
    finishedAt: null,
    jitterSeconds: 0,
    lastRun: null,
    legacyStart: false,
    maxRuns: 10,
    missed: "skip",
    nextRunAt: null,
    overlap: "skip",
    problem: null,
    runCount: 2,
    approval: {
      askedAt: isoFromNow(-120_000, baseMs),
      askedBy: "claude/11111111-2222-3333-4444-555555555555",
      changed: ["created"],
      then: "active",
    },
    ...overrides,
  };
}

function makeLegacyTask(schedule: Schedule): ScheduledTask {
  return {
    id: schedule.id,
    name: schedule.name,
    source: schedule.action.source === "codex" ? "codex" : schedule.action.source === "agy" ? "agy" : "claude",
    expr: "cron" in schedule.trigger ? schedule.trigger.cron : "0 9 * * *",
    cwd: schedule.action.cwd,
    prompt: schedule.action.prompt,
    model: schedule.action.model ?? null,
    effort: schedule.action.effort ?? null,
    permission: schedule.action.permission ?? null,
    skipIfBusy: schedule.overlap === "skip",
    enabled: false,
    createdAt: schedule.createdAt,
    lastRunAt: null,
    lastSessionId: null,
    lastStatus: null,
    lastError: null,
    nextRunAt: null,
  };
}

function makeTransport(handlers: {
  schedules?: () => Promise<Response> | Response;
  tasks?: () => Promise<Response> | Response;
  approve?: (id: string, body: { updatedAt: string }) => Promise<Response> | Response;
  deleteSchedule?: (id: string) => Promise<Response> | Response;
  patchLegacy?: (id: string, body: unknown) => Promise<Response> | Response;
  accountsDelayMs?: number;
}): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (url.pathname === "/api/schedules" && request.method === "GET") {
        return handlers.schedules
          ? await handlers.schedules()
          : Response.json({ schedules: [], total: 0, unsupported: [] });
      }
      if (url.pathname === "/api/scheduled-tasks" && request.method === "GET") {
        return handlers.tasks ? await handlers.tasks() : Response.json({ tasks: [] });
      }
      const approveMatch = /^\/api\/schedules\/([^/]+)\/approve$/.exec(url.pathname);
      if (approveMatch && request.method === "POST") {
        const body = (await request.json()) as { updatedAt: string };
        return handlers.approve
          ? await handlers.approve(approveMatch[1]!, body)
          : Response.json({ error: "not mocked" }, { status: 500 });
      }
      const deleteMatch = /^\/api\/schedules\/([^/]+)$/.exec(url.pathname);
      if (deleteMatch && request.method === "DELETE") {
        return handlers.deleteSchedule
          ? await handlers.deleteSchedule(deleteMatch[1]!)
          : new Response(null, { status: 204 });
      }
      const patchLegacyMatch = /^\/api\/scheduled-tasks\/([^/]+)$/.exec(url.pathname);
      if (patchLegacyMatch && request.method === "PATCH") {
        const body = await request.json();
        return handlers.patchLegacy
          ? await handlers.patchLegacy(patchLegacyMatch[1]!, body)
          : Response.json({ error: "unexpected legacy patch" }, { status: 409 });
      }
      if (url.pathname === "/api/accounts") {
        if (handlers.accountsDelayMs) await sleep(handlers.accountsDelayMs);
        return Response.json({
          accounts: [{ id: "acc-1", label: "Work Primary", kind: "oauth", provider: "claude" }],
          defaultAccountId: "acc-1",
          defaultCodexAccountId: null,
          local: {
            claude: { state: "signed_in", rest: [], isDefault: false },
            codex: { state: "signed_in", rest: [], isDefault: true },
          },
        });
      }
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [], presets: [] });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
}

test("pure helpers: case-insensitive permissions, invisible character detection, past one-shot, paused outcome, +1 year clock", () => {
  // Case-insensitive dangerous checks; Claude default is omitted from known schedulable modes
  assert.equal(classifyPermission("claude", "bypassPermissions", false), "dangerous");
  assert.equal(classifyPermission("acp", "YOLO", false), "dangerous");
  assert.equal(classifyPermission("claude", "BypassPermissions", false), "dangerous");
  assert.equal(classifyPermission("codex", "full-access", false), "dangerous");
  assert.equal(classifyPermission("agy", "turbo", false), "dangerous");
  assert.equal(classifyPermission("claude", "default", false), "unknown");
  assert.equal(classifyPermission("claude", "mystery-flag", false), "unknown");
  assert.equal(classifyPermission("acp", "custom-agent-mode", false), "unknown");
  assert.equal(classifyPermission("claude", "acceptEdits", false), "safe");
  assert.equal(classifyPermission("claude", null, true), "cli_default");
  assert.equal(classifyPermission("claude", null, false), "safe");

  // Default_Ignorable, Cf, Cc, U+2800, non-ASCII Zs spaces, variation selectors, tags; emoji VS-16 allowed
  const tricky =
    "a\u202E\u200B\u0007\u{E0001}\u3164\u115F\u1160\uFFA0\u2800\u206A\uFE00\u{E0100}\uFFF9\u17B4\u180B\u{1D173}\u00A0\u2003\u3000b";
  const flagged = tokenizeUntrustedText(tricky)
    .filter((s) => s.kind === "control")
    .map((s) => s.code);
  assert.deepEqual(flagged, [
    "U+202E",
    "U+200B",
    "U+0007",
    "U+E0001",
    "U+3164",
    "U+115F",
    "U+1160",
    "U+FFA0",
    "U+2800",
    "U+206A",
    "U+FE00",
    "U+E0100",
    "U+FFF9",
    "U+17B4",
    "U+180B",
    "U+1D173",
    "U+00A0",
    "U+2003",
    "U+3000",
  ]);
  // Emoji + single VS-16 passes through, while standalone VS-16 is flagged.
  assert.deepEqual(
    tokenizeUntrustedText("ok \u26A0\uFE0F bare\uFE0F").filter((s) => s.kind === "control").map((s) => s.code),
    ["U+FE0F"],
  );
  // Multiline keeps \n readable while flagging bare \r and BiDi overrides.
  assert.deepEqual(
    tokenizeUntrustedText("line1\r\nline2\rline3\u202E", { multiline: true })
      .filter((s) => s.kind === "control")
      .map((s) => s.code),
    ["U+000D", "U+202E"],
  );
  assert.deepEqual(countPromptStats("a\nb\nc"), { lines: 3, chars: 5 });

  // Dynamic date formatting + pastOneShotEffect + paused outcome + jitter diff (clock +1 year)
  const oneYearLater = Date.now() + 365 * 86_400_000;
  const futureOnce = makeSchedule(
    {
      trigger: { at: isoFromNow(3_600_000, oneYearLater) },
      expiresAt: null,
      maxRuns: null,
      nextRunAt: isoFromNow(3_600_000, oneYearLater),
    },
    oneYearLater,
  );
  const t = (k: string, opts?: Record<string, unknown>) =>
    opts ? k.replace(/\{\{(\w+)\}\}/g, (_, name: string) => String(opts[name] ?? "")) : k;
  const triggerText = formatTriggerSummary(futureOnce.trigger, t, "en");
  assert.match(triggerText, /once on /);
  assert.ok(triggerText.includes(String(new Date(oneYearLater + 3_600_000).getFullYear())));
  assert.equal(formatEndCondition(futureOnce, t, "en"), "runs once");
  assert.deepEqual(formatChangedReasons(["state", "runCount", "prompt"], t), ["finished and restarting", "prompt"]);
  assert.match(formatApprovalOutcome({ run: "scheduled", schedule: futureOnce }, t, "en"), /Approved — scheduled/);

  // Past one-shot effect prediction
  const pastCatchUp = asStartSessionSchedule(
    makeSchedule({ trigger: { at: isoFromNow(-30 * 60_000, oneYearLater) }, missed: "run_once" }, oneYearLater),
  )!;
  assert.equal(pastOneShotEffect(pastCatchUp, oneYearLater), "runs_now");
  const pastSkip = asStartSessionSchedule(
    makeSchedule({ trigger: { at: isoFromNow(-30 * 60_000, oneYearLater) }, missed: "skip" }, oneYearLater),
  )!;
  assert.equal(pastOneShotEffect(pastSkip, oneYearLater), "will_not_run");
  const pastTooOld = asStartSessionSchedule(
    makeSchedule({ trigger: { at: isoFromNow(-26 * 3_600_000, oneYearLater) }, missed: "run_once" }, oneYearLater),
  )!;
  assert.equal(pastOneShotEffect(pastTooOld, oneYearLater), "will_not_run");

  // Paused vs completed outcome for run === "never"
  assert.match(
    formatApprovalOutcome({ run: "never", schedule: makeSchedule({ state: "paused", approval: null }) }, t, "en"),
    /currently paused; it starts running after you turn it on/i,
  );
  assert.match(
    formatApprovalOutcome({ run: "never", schedule: makeSchedule({ state: "completed", approval: null }) }, t, "en"),
    /will not run again/i,
  );

  // Expiration check
  assert.equal(isScheduleExpired(makeSchedule({ expiresAt: isoFromNow(-60_000, oneYearLater) }, oneYearLater), oneYearLater), true);
  assert.equal(isScheduleExpired(makeSchedule({ expiresAt: isoFromNow(60_000, oneYearLater) }, oneYearLater), oneYearLater), false);
  assert.equal(isScheduleExpired(makeSchedule({ expiresAt: null }, oneYearLater), oneYearLater), false);

  // Unknown enum values rejected, while unknown action field with null value is skipped
  assert.equal(
    asStartSessionSchedule(makeSchedule({ missed: "run_all" as unknown as Schedule["missed"] }, oneYearLater)),
    null,
  );
  assert.equal(
    asStartSessionSchedule(makeSchedule({ overlap: "queue" as unknown as Schedule["overlap"] }, oneYearLater)),
    null,
  );
  assert.equal(
    asStartSessionSchedule(
      makeSchedule(
        { action: { ...futureOnce.action, afterRun: "delete" as unknown as Schedule["action"]["afterRun"] } },
        oneYearLater,
      ),
    ),
    null,
  );
  assert.ok(
    asStartSessionSchedule(
      makeSchedule(
        { action: { ...futureOnce.action, futureOptionalFlag: null } as unknown as Schedule["action"] },
        oneYearLater,
      ),
    ) !== null,
    "unknown action field with null value must be skipped",
  );

  // Diff includes jitterSeconds
  const modified = makeSchedule(
    {
      name: "Changed name",
      expiresAt: null,
      maxRuns: null,
      jitterSeconds: 180,
      action: { ...futureOnce.action, prompt: "New prompt", permission: "yolo" },
    },
    oneYearLater,
  );
  assert.deepEqual(diffSchedules(futureOnce, modified), ["name", "permission", "prompt", "trigger", "jitterSeconds"]);
});

test("hides pending approval group when none exist or on 404 from older server", async (t) => {
  harness.openLocalMachine(
    makeTransport({
      schedules: () =>
        Response.json({
          schedules: [makeSchedule({ state: "active", approval: null })],
          total: 1,
          unsupported: [],
        }),
    }),
  );
  const page1 = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  await until("empty tasks state", () => document.querySelector('[data-list-state="empty"]') !== null);
  assert.equal(document.querySelector("[data-pending-schedule-approvals]"), null);
  page1.unmount();

  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ error: "not found" }, { status: 404 }),
    }),
  );
  const page2 = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page2.unmount());
  await until("empty tasks state after 404", () => document.querySelector('[data-list-state="empty"]') !== null);
  assert.equal(document.querySelector("[data-pending-schedule-approvals]"), null);
});

test("shows clear reasons on 403 and offline, and refetches when device comes back online", async (t) => {
  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ error: "limited_device" }, { status: 403 }),
    }),
  );
  const page1 = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  await until("403 error rendered", () => document.querySelector('[data-pending-schedule-approvals="forbidden"]') !== null);
  assert.match(document.querySelector('[data-pending-schedule-approvals="forbidden"]')?.textContent ?? "", /limited device/i);
  page1.unmount();

  // Dynamic MachineInfo store: starts offline, then transitions to online -> automatically refetches!
  const infoStore = createStore<MachineInfo>({
    key: LOCAL,
    name: "workstation",
    state: "offline",
    since: 0,
    canManage: true,
    live: "copy",
  });
  let fetches = 0;
  const sched = makeSchedule({ id: "sched-after-reconnect", name: "Reconnected task" });
  const transport = makeTransport({
    schedules: () => {
      fetches += 1;
      return Response.json({ schedules: [sched], total: 1, unsupported: [] });
    },
  });
  closeMachine(LOCAL, { evenTheHome: true });
  openMachine(LOCAL, transport, { info: infoStore, ensureLive: () => undefined, dispose: () => undefined });
  setShell("local", LOCAL);

  const page2 = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page2.unmount());
  await until("offline banner shown", () => document.querySelector('[data-pending-schedule-approvals="offline"]') !== null);
  assert.equal(fetches, 0, "does not hit network while device info says offline");

  // Device comes back online -> automatically fetches and renders pending schedule!
  await act(async () => {
    infoStore.set({ key: LOCAL, name: "workstation", state: "online", since: 1, canManage: true, live: "live" });
    await sleep(40);
  });
  await until("pending row appears after reconnect", () => document.querySelector('[data-pending-schedule="sched-after-reconnect"]') !== null);
  assert.ok(fetches >= 1);
});

test("renders modal section order, full prompt with scroll chaining, untrusted text, ACP defaults, and execution rules", async (t) => {
  const longLines = Array.from({ length: 45 }, (_, i) => `Step ${i + 1}: inspect artifact #${i + 1}`).join("\n");
  const tailMarker = "FINAL_UNTRUNCATED_PROMPT_TAIL_999";
  const hostilePrompt = `**bold** [click](https://evil.example) <img src=x onerror=alert(1)>\nHidden:\u202Eflip\u200Bzw\u3164\u{E0100}\n${longLines}\n${tailMarker}`;
  const schedule = makeSchedule({
    id: "sched-untrusted",
    name: "Deploy  \u202E**prod** <script>alert(1)</script>",
    trigger: { at: isoFromNow(-20 * 60_000) },
    missed: "run_once",
    overlap: "allow",
    jitterSeconds: 120,
    expiresAt: null,
    maxRuns: null,
    action: {
      kind: "start_session",
      source: "acp",
      acpAgent: "custom-runner",
      cwd: "/srv/\u200Bproject/app",
      prompt: hostilePrompt,
      permission: "super-unknown\u202E",
      title: "Title [link](https://evil.example)",
      reportTo: "claude/99999999-aaaa-bbbb-cccc-dddddddddddd",
      statusReceipts: false,
      afterRun: "archive",
    },
    approval: {
      askedAt: isoFromNow(-60_000),
      askedBy: "claude/11111111-2222-3333-4444-555555555555",
      changed: ["state", "runCount", "prompt"],
      then: "active",
    },
  });

  // Deliberately delay /api/accounts by 150ms to verify account resolution waits cleanly.
  harness.openLocalMachine(
    makeTransport({
      accountsDelayMs: 150,
      schedules: () => Response.json({ schedules: [schedule], total: 1, unsupported: [] }),
    }),
  );
  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("pending row rendered", () => document.querySelector('[data-pending-schedule="sched-untrusted"]') !== null);
  const row = document.querySelector('[data-pending-schedule="sched-untrusted"]')!;
  assert.ok(row.querySelector('[data-permission-kind="unknown"]'), "marks unknown permission");
  assert.ok(row.querySelector('a[href*="/sessions/claude/11111111-2222-3333-4444-555555555555"]'), "askedBy links to session");
  assert.ok(row.querySelector('[data-invisible-char="U+202E"]'), "renders BiDi control char visibly in row");

  const reviewBtn = [...row.querySelectorAll("button")].find((b) => /review/i.test(b.textContent ?? ""))!;
  await click(reviewBtn);
  await until("approval dialog open", () => document.querySelector('[data-approval-dialog="sched-untrusted"]') !== null);

  const dialog = document.querySelector('[data-approval-dialog="sched-untrusted"]')!;

  // Modal section order: askedBy/changed -> core (name/permission/cwd/schedule) -> prompt -> extra
  const changedSection = dialog.querySelector("[data-approval-changed]")!;
  const coreSection = dialog.querySelector("[data-approval-core]")!;
  const promptSection = dialog.querySelector("[data-approval-prompt-section]")!;
  const extraSection = dialog.querySelector("[data-approval-extra]")!;
  assert.ok(Boolean(changedSection.compareDocumentPosition(coreSection) & window.Node.DOCUMENT_POSITION_FOLLOWING));
  assert.ok(Boolean(coreSection.compareDocumentPosition(promptSection) & window.Node.DOCUMENT_POSITION_FOLLOWING));
  assert.ok(Boolean(promptSection.compareDocumentPosition(extraSection) & window.Node.DOCUMENT_POSITION_FOLLOWING));

  // Full prompt untruncated + vertical scroll chaining + invisible character badges
  const promptBox = dialog.querySelector<HTMLElement>("[data-approval-prompt]")!;
  assert.ok(promptBox.textContent?.includes(tailMarker), "full prompt must not be truncated");
  assert.equal(promptBox.style.overscrollBehaviorY, "auto", "prompt box chains vertical scroll to outer modal");
  assert.match(dialog.querySelector("[data-prompt-stats]")?.textContent ?? "", /48 lines/);
  assert.ok(dialog.querySelector("[data-prompt-scroll-hint]"), "long prompt shows scroll hint");
  assert.equal(promptBox.querySelectorAll("a, img, script, strong").length, 0, "no HTML or Markdown rendered");
  assert.ok(promptBox.querySelector("bdi"), "prompt uses <bdi> isolation");
  assert.ok(promptBox.querySelector('[data-invisible-char="U+202E"]'));
  assert.ok(promptBox.querySelector('[data-invisible-char="U+3164"]'));
  assert.ok(promptBox.querySelector('[data-invisible-char="U+E0100"]'));

  // Concrete field value assertions inside their dedicated slots (including consecutive spaces and wrapped askedBy)
  const nameBdi = dialog.querySelector('[data-detail-field="name"] bdi')!;
  assert.ok(nameBdi.className.includes("whitespace-pre-wrap"), "preserves consecutive spaces in task name");
  assert.ok(nameBdi.textContent?.includes("Deploy  "), "keeps double space intact");
  const askedByBdi = dialog.querySelector("[data-approval-changed] bdi")!;
  assert.ok(askedByBdi.className.includes("whitespace-pre-wrap"), "askedBy wraps cleanly inside dialog");
  assert.ok(dialog.querySelector('[data-detail-field="cwd"]')?.textContent?.includes("/srv/"));
  assert.ok(dialog.querySelector('[data-detail-field="cwd"] [data-invisible-char="U+200B"]'));
  assert.ok(dialog.querySelector('[data-detail-field="title"]')?.textContent?.includes("Title [link](https://evil.example)"));
  assert.equal(dialog.querySelector('[data-detail-field="title"] a'), null);
  assert.ok(dialog.querySelector('[data-detail-field="reportTo"]')?.textContent?.includes("claude/99999999"));
  assert.equal(dialog.querySelector('[data-detail-field="reportTo"] a'), null, "reportTo must not be a link");

  // ACP defaults (not applicable account + agent default model)
  assert.match(dialog.querySelector('[data-detail-field="account"]')?.textContent ?? "", /not applicable \(ACP\)/i);
  assert.match(dialog.querySelector('[data-detail-field="model"]')?.textContent ?? "", /agent default/i);

  // Past one-shot warning, overlap, jitter, statusReceipts, afterRun
  assert.match(dialog.querySelector('[data-detail-field="trigger"]')?.textContent ?? "", /approving runs it right away/i);
  assert.match(dialog.querySelector('[data-detail-field="trigger"]')?.textContent ?? "", /browser time zone/i);
  assert.match(dialog.querySelector('[data-detail-field="overlap"]')?.textContent ?? "", /allow overlapping runs/i);
  assert.match(dialog.querySelector('[data-detail-field="jitterSeconds"]')?.textContent ?? "", /120s delay/i);
  assert.match(dialog.querySelector('[data-detail-field="statusReceipts"]')?.textContent ?? "", /will not receive automatic status receipts/i);
  assert.match(dialog.querySelector('[data-detail-field="afterRun"]')?.textContent ?? "", /archive session/i);

  // Lowercase action buttons consistent with the app
  const footerTexts = [...dialog.querySelectorAll("[data-approval-footer] button")].map((b) => b.textContent?.trim());
  assert.deepEqual(footerTexts, ["delete task", "not now", "approve"]);

  // One-shot guarded-field notice (runs once, not recurring, lists all guarded changes accurately)
  const noticeText = dialog.querySelector("[data-approval-notice]")?.textContent ?? "";
  assert.match(noticeText, /Once approved, it runs once automatically when due without asking again\./i);
  assert.match(noticeText, /CLI, or ACP agent, switches to another dangerous or an unknown permission/i);
  assert.match(noticeText, /turns a one-shot into a recurring schedule, or restarts a finished task/i);
});

test("paused approval.then, expired schedule, non-default missed rule, safe permission warning tone, and singular prompt count", async (t) => {
  const pausedSched = makeSchedule({
    id: "sched-paused-then",
    name: "Paused armed task",
    legacyStart: true,
    trigger: { cron: "0 9 * * *" },
    missed: "run_once",
    action: {
      kind: "start_session",
      source: "claude",
      cwd: "/home/dev/repo",
      prompt: "Run checks.",
      permission: "acceptEdits",
      account: undefined,
      model: undefined,
    },
    approval: {
      askedAt: isoFromNow(-60_000),
      askedBy: "claude/11111111-2222-3333-4444-555555555555",
      changed: ["created"],
      then: "paused",
    },
  });
  const expiredSched = makeSchedule({
    id: "sched-expired",
    name: "Expired recurring task",
    trigger: { cron: "0 9 * * *" },
    expiresAt: isoFromNow(-3_600_000),
    approval: {
      askedAt: isoFromNow(-60_000),
      askedBy: "claude/11111111-2222-3333-4444-555555555555",
      changed: ["created"],
      then: "active",
    },
  });

  harness.openLocalMachine(
    makeTransport({
      accountsDelayMs: 60,
      schedules: () => Response.json({ schedules: [pausedSched, expiredSched], total: 2, unsupported: [] }),
      approve: () =>
        Response.json({
          run: "never",
          schedule: { ...pausedSched, state: "paused", approval: null },
        }),
    }),
  );
  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("row ready", () => document.querySelector('[data-pending-schedule="sched-paused-then"]') !== null);

  // Waiting schedule with a safe permission still uses warning tone (never neutral)
  const safePermBadge = document.querySelector('[data-pending-schedule="sched-paused-then"] [data-permission-kind="safe"]')!;
  assert.equal(safePermBadge.getAttribute("data-signal"), "warn");
  assert.ok(safePermBadge.className.includes("text-warn-fg"));

  // Check expired recurring schedule first: shows expired warning and omits "Once approved, it runs..." sentence
  const expiredReviewBtn = [...document.querySelectorAll('[data-pending-schedule="sched-expired"] button')].find((b) =>
    /review/i.test(b.textContent ?? ""),
  )!;
  await click(expiredReviewBtn);
  await until("expired dialog open", () => document.querySelector('[data-approval-dialog="sched-expired"]') !== null);
  const expiredDialog = document.querySelector('[data-approval-dialog="sched-expired"]')!;
  assert.match(
    expiredDialog.querySelector('[data-detail-field="trigger"]')?.textContent ?? "",
    /End time already passed — approving will not run it/i,
  );
  assert.match(
    expiredDialog.querySelector('[data-detail-field="then"]')?.textContent ?? "",
    /End time already passed — approving will not run it/i,
  );
  const expiredNotice = expiredDialog.querySelector("[data-approval-notice]")?.textContent ?? "";
  assert.doesNotMatch(expiredNotice, /Once approved/i, "omits first sentence when schedule will not run after approval");
  assert.match(expiredNotice, /restarts a finished task/i);
  const notNowBtn = [...expiredDialog.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /not now/i.test(b.textContent ?? ""),
  )!;
  await click(notNowBtn);
  await until("expired dialog closed", () => document.querySelector('[data-approval-dialog="sched-expired"]') === null);

  // Now review the paused recurring schedule
  const reviewBtn = [...document.querySelectorAll('[data-pending-schedule="sched-paused-then"] button')].find((b) =>
    /review/i.test(b.textContent ?? ""),
  )!;
  await click(reviewBtn);
  await until("dialog open", () => document.querySelector('[data-approval-dialog="sched-paused-then"]') !== null);

  const dialog = document.querySelector('[data-approval-dialog="sched-paused-then"]')!;
  // Legacy task without account uses default account (not CLI default)
  assert.match(dialog.querySelector('[data-detail-field="account"]')?.textContent ?? "", /default account/i);
  assert.match(dialog.querySelector('[data-detail-field="model"]')?.textContent ?? "", /CLI default/i);
  // Cron displays server time zone
  assert.match(dialog.querySelector('[data-detail-field="trigger"]')?.textContent ?? "", /server time zone/i);
  // Non-default missed run rule renders explicitly
  assert.match(dialog.querySelector('[data-detail-field="missed"]')?.textContent ?? "", /run once if missed within 24 hours/i);
  // Singular line count for single-line prompt
  assert.equal(dialog.querySelector("[data-prompt-stats]")?.textContent?.trim(), "1 line · 11 chars");
  // Paused approval.then row and matching bottom notice do not contradict each other
  assert.match(dialog.querySelector('[data-detail-field="then"]')?.textContent ?? "", /Starts paused/i);
  const pausedNotice = dialog.querySelector("[data-approval-notice]")?.textContent ?? "";
  assert.match(pausedNotice, /Once approved, it starts paused and runs automatically without asking again after you turn it on\./i);
  assert.match(pausedNotice, /Other changes \(such as run time, model, report target, or on\/off state\) will not\./i);

  await click(document.querySelector<HTMLButtonElement>("[data-approve-submit]")!);
  await until("paused outcome banner", () => document.querySelector('[data-approval-outcome="never"]') !== null);
  assert.match(
    document.querySelector('[data-approval-outcome="never"]')?.textContent ?? "",
    /currently paused; it starts running after you turn it on/i,
  );
});

test("409 conflict resets scroll, focuses banner, requires acknowledgement, shows cleared fields, and stays disabled on reload failure", async (t) => {
  const now = Date.now();
  const v1 = makeSchedule(
    {
      id: "sched-409",
      updatedAt: isoFromNow(-300_000, now),
      jitterSeconds: 0,
      action: {
        kind: "start_session",
        source: "claude",
        cwd: "/home/dev/app",
        prompt: "Original prompt v1",
        permission: "bypassPermissions",
        title: "Old title",
        reportTo: "claude/aaaabbbb",
        afterRun: "archive",
      },
    },
    now,
  );
  const v2 = makeSchedule(
    {
      id: "sched-409",
      updatedAt: isoFromNow(-10_000, now),
      jitterSeconds: 300,
      action: {
        kind: "start_session",
        source: "claude",
        cwd: "/home/dev/other",
        prompt: "Modified prompt v2",
        permission: "bypassPermissions",
        afterRun: "keep",
      },
    },
    now,
  );

  let currentVersion = v1;
  let releaseReload: (() => void) | null = null;
  let failReload = false;
  const approveCalls: string[] = [];

  harness.openLocalMachine(
    makeTransport({
      schedules: async () => {
        if (releaseReload) {
          await new Promise<void>((resolve) => {
            const done = releaseReload;
            releaseReload = null;
            (globalThis as Record<string, unknown>).__resumeReload = () => {
              done?.();
              resolve();
            };
          });
        }
        if (failReload) {
          return Response.json({ error: "temporary server error" }, { status: 500 });
        }
        return Response.json({ schedules: [currentVersion], total: 1, unsupported: [] });
      },
      approve: (_id, body) => {
        approveCalls.push(body.updatedAt);
        if (body.updatedAt !== currentVersion.updatedAt) {
          return Response.json({ error: "this schedule changed since you read it" }, { status: 409 });
        }
        return Response.json({
          run: "scheduled",
          schedule: { ...currentVersion, state: "active", approval: null, nextRunAt: isoFromNow(3_600_000, now) },
        });
      },
      deleteSchedule: () => Response.json({ error: "limited_device" }, { status: 403 }),
    }),
  );

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("row ready", () => document.querySelector('[data-pending-schedule="sched-409"]') !== null);
  const reviewBtn = [...document.querySelectorAll('[data-pending-schedule="sched-409"] button')].find((b) =>
    /review/i.test(b.textContent ?? ""),
  )!;
  await click(reviewBtn);
  await until("dialog open", () => document.querySelector('[data-approval-dialog="sched-409"]') !== null);

  // Simulate user having scrolled down both outer modal body and prompt box
  const bodyScroll = document.querySelector<HTMLElement>("[data-approval-body]")!;
  const promptBox = document.querySelector<HTMLElement>("[data-approval-prompt]")!;
  bodyScroll.scrollTop = 400;
  promptBox.scrollTop = 180;

  currentVersion = v2;
  releaseReload = () => undefined;

  await click(document.querySelector<HTMLButtonElement>("[data-approve-submit]")!);
  await until(
    "refreshing alert shown in pinned footer",
    () => document.querySelector('[data-approval-footer] [data-approval-conflict="refreshing"][role="alert"]') !== null,
  );
  assert.deepEqual(approveCalls, [v1.updatedAt], "must send displayed updatedAt and never auto-retry on 409");
  assert.equal(document.querySelector<HTMLButtonElement>("[data-approve-submit]")?.disabled, true);

  // Reload fails -> alert + reload button appear inside pinned footer (outside scroll area), Approve stays disabled!
  failReload = true;
  await act(async () => {
    ((globalThis as Record<string, unknown>).__resumeReload as (() => void))();
    await sleep(30);
  });
  await until(
    "refresh failed alert in pinned footer",
    () => document.querySelector('[data-approval-footer] [data-approval-conflict="refresh_failed"][role="alert"]') !== null,
  );
  assert.equal(document.querySelector<HTMLButtonElement>("[data-approve-submit]")?.disabled, true);
  assert.equal(approveCalls.length, 1);

  // Attempting delete while in refresh_failed and getting 403 shows delete-specific permission wording;
  // clicking cancel clears the delete error so the "reload latest" button reappears and works.
  const deleteTaskBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /delete task/i.test(b.textContent ?? ""),
  )!;
  await click(deleteTaskBtn);
  const removeBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /^remove$/i.test(b.textContent?.trim() ?? ""),
  )!;
  await click(removeBtn);
  await until(
    "delete 403 alert shown",
    () => document.querySelector('[data-approval-footer] [data-approval-action-error][role="alert"]') !== null,
  );
  const deleteErrText = document.querySelector("[data-approval-action-error]")?.textContent ?? "";
  assert.match(deleteErrText, /permission to delete schedules/i);
  assert.doesNotMatch(deleteErrText, /permission to approve schedules/i);

  const cancelDeleteBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /^cancel$/i.test(b.textContent?.trim() ?? ""),
  )!;
  await click(cancelDeleteBtn);
  await until(
    "reload latest button restored after cancelling failed delete",
    () => document.querySelector('[data-approval-footer] [data-approval-conflict="refresh_failed"][role="alert"]') !== null,
  );

  // Reload succeeds -> enters needs_ack gate!
  failReload = false;
  const reloadBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /reload latest/i.test(b.textContent ?? ""),
  )!;
  await click(reloadBtn);

  await until("needs_ack banner shown", () => document.querySelector('[data-approval-conflict="needs_ack"]') !== null);
  const dialog = document.querySelector('[data-approval-dialog="sched-409"]')!;
  const conflictBanner = dialog.querySelector<HTMLElement>('[data-approval-conflict="needs_ack"]')!;

  // Scroll positions reset to top, focus moves to conflict banner, Approve is replaced by acknowledgement button
  assert.equal(bodyScroll.scrollTop, 0, "outer modal body scrolled back to top");
  assert.equal(promptBox.scrollTop, 0, "prompt box scrolled back to top");
  assert.equal(document.activeElement, conflictBanner, "focus moved to conflict banner");
  assert.equal(dialog.querySelector("[data-approve-submit]"), null, "Approve button hidden behind ack gate");
  const footerHint = dialog.querySelector('[data-approval-footer] [data-footer-conflict-hint][role="alert"]');
  assert.ok(footerHint, "reminder shown in pinned footer alert slot");
  assert.match(footerHint?.textContent ?? "", /content just changed/i);
  const ackBtn = dialog.querySelector<HTMLButtonElement>("[data-approve-ack]")!;
  assert.equal(ackBtn.textContent?.trim(), "i've seen the changes");

  // Banner explicitly names changed fields (checked on banner itself, not whole dialog!)
  assert.match(conflictBanner.textContent ?? "", /working directory/i);
  assert.match(conflictBanner.textContent ?? "", /prompt/i);
  assert.match(conflictBanner.textContent ?? "", /jitter/i);

  // Cleared fields (title, reportTo, afterRun) still render rows marked changed
  assert.equal(dialog.querySelector('[data-detail-field="title"]')?.getAttribute("data-diff-changed"), "true");
  assert.equal(dialog.querySelector('[data-detail-field="reportTo"]')?.getAttribute("data-diff-changed"), "true");
  assert.equal(dialog.querySelector('[data-detail-field="afterRun"]')?.getAttribute("data-diff-changed"), "true");
  assert.equal(dialog.querySelector('[data-detail-field="jitterSeconds"]')?.getAttribute("data-diff-changed"), "true");
  assert.match(dialog.querySelector('[data-detail-field="afterRun"]')?.textContent ?? "", /keep session open/i);
  assert.equal(approveCalls.length, 1, "still no auto-retry");

  // Double-click (detail === 2) on "i've seen the changes" is ignored
  await act(async () => {
    ackBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 2 }));
    await sleep(20);
  });
  assert.ok(dialog.querySelector("[data-approve-ack]"), "double-click must not bypass acknowledgement button");
  assert.equal(dialog.querySelector("[data-approve-submit]"), null);

  // Single click (or Enter) on "i've seen the changes" swaps to a distinct disabled Approve button for 500ms
  // and focuses the conflict banner with preventScroll so the user's scroll position does not jump back to top.
  const focusArgs: Array<FocusOptions | undefined> = [];
  const origFocus = conflictBanner.focus.bind(conflictBanner);
  conflictBanner.focus = ((opts?: FocusOptions) => {
    focusArgs.push(opts);
    return origFocus(opts);
  }) as typeof conflictBanner.focus;
  await click(ackBtn);
  await until("approve button swapped in", () => dialog.querySelector<HTMLButtonElement>("[data-approve-submit]") !== null);
  const submitBtn = dialog.querySelector<HTMLButtonElement>("[data-approve-submit]")!;
  assert.notEqual(submitBtn, ackBtn, "ack and approve use distinct button instances via key");
  assert.equal(submitBtn.disabled, true, "approve stays disabled during 500ms post-ack cooldown");
  assert.equal(
    document.activeElement,
    dialog.querySelector('[data-approval-conflict="refreshed"]'),
    "focus returns to conflict banner after acknowledgement",
  );
  assert.deepEqual(focusArgs, [{ preventScroll: true }], "acknowledgement focuses banner with preventScroll: true");

  // Rapid Enter (detail: 0) or quick tap (detail: 1) during cooldown cannot submit approval
  await act(async () => {
    submitBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 0 }));
    submitBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
    await sleep(30);
  });
  assert.equal(approveCalls.length, 1, "rapid Enter/click during cooldown must not submit");

  // After 500ms cooldown expires, explicit click on Approve sends v2.updatedAt!
  await until("approve enabled after cooldown", () => !submitBtn.disabled, 2_000);
  await click(submitBtn);
  await until("dialog closed after approval", () => document.querySelector('[data-approval-dialog="sched-409"]') === null);
  assert.deepEqual(approveCalls, [v1.updatedAt, v2.updatedAt]);
});

test("409 transitioning to unsupported, resolved, or deleted, and 404 on approve", async (t) => {
  const variants: Array<{
    name: string;
    approveStatus: number;
    reloadBody: unknown;
    expectedConflict: string;
  }> = [
    {
      name: "unsupported after 409",
      approveStatus: 409,
      reloadBody: { schedules: [], total: 0, unsupported: [{ id: "sched-edge", name: "Upgraded task", reason: "unknown" }] },
      expectedConflict: "unsupported",
    },
    {
      name: "already approved after 409",
      approveStatus: 409,
      reloadBody: {
        schedules: [
          makeSchedule({
            id: "sched-edge",
            state: "paused",
            approval: null,
            trigger: { at: isoFromNow(-20 * 60_000) },
            missed: "run_once",
          }),
        ],
        total: 1,
        unsupported: [],
      },
      expectedConflict: "resolved",
    },
    {
      name: "deleted after 409",
      approveStatus: 409,
      reloadBody: { schedules: [], total: 0, unsupported: [] },
      expectedConflict: "gone",
    },
    {
      name: "404 directly on approve",
      approveStatus: 404,
      reloadBody: { schedules: [], total: 0, unsupported: [] },
      expectedConflict: "gone",
    },
  ];

  for (const v of variants) {
    const sched = makeSchedule({ id: "sched-edge", name: v.name });
    let phase: "initial" | "reloaded" = "initial";
    harness.openLocalMachine(
      makeTransport({
        schedules: () =>
          phase === "initial"
            ? Response.json({ schedules: [sched], total: 1, unsupported: [] })
            : Response.json(v.reloadBody),
        approve: () => {
          phase = "reloaded";
          return Response.json({ error: "conflict or gone" }, { status: v.approveStatus });
        },
      }),
    );

    const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
    t.after(() => page.unmount());

    await until(`row ${v.name}`, () => document.querySelector('[data-pending-schedule="sched-edge"]') !== null);
    const reviewBtn = [...document.querySelectorAll('[data-pending-schedule="sched-edge"] button')].find((b) =>
      /review/i.test(b.textContent ?? ""),
    )!;
    await click(reviewBtn);
    await until(`dialog ${v.name}`, () => document.querySelector('[data-approval-dialog="sched-edge"]') !== null);

    await click(document.querySelector<HTMLButtonElement>("[data-approve-submit]")!);
    await until(
      `conflict ${v.expectedConflict} in pinned footer`,
      () => document.querySelector(`[data-approval-footer] [data-approval-conflict="${v.expectedConflict}"][role="alert"]`) !== null,
    );
    assert.equal(document.querySelector<HTMLButtonElement>("[data-approve-submit]")?.disabled, true);
    // Resolved/gone/unsupported states hide "after approval" row and past-due warning
    assert.equal(document.querySelector('[data-detail-field="then"]'), null);
    assert.doesNotMatch(
      document.querySelector('[data-detail-field="trigger"]')?.textContent ?? "",
      /approving runs it right away/i,
    );
    page.unmount();
  }
});

test("keeps modal snapshot stable across background refetches, blocks double-click, and blocks closing while busy", async (t) => {
  const v1 = makeSchedule({
    id: "sched-snap",
    updatedAt: isoFromNow(-300_000),
    action: { kind: "start_session", source: "claude", cwd: "/home/dev/v1", prompt: "Prompt v1", permission: "bypassPermissions" },
  });
  const v2 = makeSchedule({
    id: "sched-snap",
    updatedAt: isoFromNow(-10_000),
    action: { kind: "start_session", source: "claude", cwd: "/home/dev/v2", prompt: "Prompt v2", permission: "bypassPermissions" },
  });

  let serverSchedules = [v1];
  const approveCalls: string[] = [];
  let resolveApprove: (() => void) | null = null;

  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ schedules: serverSchedules, total: serverSchedules.length, unsupported: [] }),
      approve: async (_id, body) => {
        approveCalls.push(body.updatedAt);
        await new Promise<void>((resolve) => {
          resolveApprove = resolve;
        });
        return Response.json({ run: "now", schedule: { ...v1, state: "active", approval: null } });
      },
    }),
  );

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("row ready", () => document.querySelector('[data-pending-schedule="sched-snap"]') !== null);
  const reviewBtn = [...document.querySelectorAll('[data-pending-schedule="sched-snap"] button')].find((b) =>
    /review/i.test(b.textContent ?? ""),
  )!;
  await click(reviewBtn);
  await until("dialog open", () => document.querySelector('[data-approval-dialog="sched-snap"]') !== null);

  // Background refetch with v2 does not swap modal snapshot
  serverSchedules = [v2];
  await act(async () => {
    await page.queryClient.invalidateQueries();
    await sleep(40);
  });
  const dialog = document.querySelector('[data-approval-dialog="sched-snap"]')!;
  assert.match(dialog.textContent ?? "", /Prompt v1/);
  assert.doesNotMatch(dialog.textContent ?? "", /Prompt v2/);

  // Rapid double-click sends only ONE request with v1.updatedAt
  const approveBtn = document.querySelector<HTMLButtonElement>("[data-approve-submit]")!;
  await act(async () => {
    approveBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
    approveBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 2 }));
    approveBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
    await sleep(20);
  });
  assert.deepEqual(approveCalls, [v1.updatedAt]);

  // Clicking Close / Esc while in-flight cannot dismiss modal while submitting
  const closeBtn = document.querySelector<HTMLButtonElement>('button[aria-label="close"]');
  if (closeBtn) await click(closeBtn);
  assert.ok(document.querySelector('[data-approval-dialog="sched-snap"]'), "modal stays open while approval is in flight");

  await act(async () => {
    resolveApprove?.();
    await sleep(30);
  });
  await until("outcome shown", () => document.querySelector('[data-approval-outcome="now"]') !== null);
});

test("displays all four post-approval run outcomes with untrusted task name and refreshes both lists", async (t) => {
  const cases: Array<{ run: ScheduleApprovedRun; state: Schedule["state"]; pattern: RegExp }> = [
    { run: "scheduled", state: "active", pattern: /scheduled/i },
    { run: "now", state: "active", pattern: /running now/i },
    { run: "missed", state: "completed", pattern: /already passed/i },
    { run: "never", state: "completed", pattern: /will not run again/i },
  ];

  for (const item of cases) {
    const schedule = makeSchedule({
      id: `sched-${item.run}`,
      name: `Task ${item.run} \u202E**check**`,
    });
    let schedulesFetchCount = 0;
    let tasksFetchCount = 0;
    let approved = false;

    harness.openLocalMachine(
      makeTransport({
        schedules: () => {
          schedulesFetchCount += 1;
          return Response.json({
            schedules: approved ? [{ ...schedule, state: item.state, approval: null }] : [schedule],
            total: 1,
            unsupported: [],
          });
        },
        tasks: () => {
          tasksFetchCount += 1;
          return Response.json({ tasks: [] });
        },
        approve: () => {
          approved = true;
          return Response.json({
            run: item.run,
            schedule: {
              ...schedule,
              state: item.state,
              approval: null,
              nextRunAt: item.run === "scheduled" ? isoFromNow(3_600_000) : null,
            },
          });
        },
      }),
    );

    const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
    t.after(() => page.unmount());

    await until(`row ${item.run}`, () => document.querySelector(`[data-pending-schedule="sched-${item.run}"]`) !== null);
    const beforeSchedules = schedulesFetchCount;
    const beforeTasks = tasksFetchCount;

    const reviewBtn = [...document.querySelectorAll(`[data-pending-schedule="sched-${item.run}"] button`)].find((b) =>
      /review/i.test(b.textContent ?? ""),
    )!;
    await click(reviewBtn);
    await until(`dialog ${item.run}`, () => document.querySelector(`[data-approval-dialog="sched-${item.run}"]`) !== null);
    await click(document.querySelector<HTMLButtonElement>("[data-approve-submit]")!);

    await until(`outcome ${item.run}`, () => document.querySelector(`[data-approval-outcome="${item.run}"]`) !== null);
    const outcome = document.querySelector(`[data-approval-outcome="${item.run}"]`)!;
    assert.match(outcome.textContent ?? "", item.pattern);
    const nameEl = outcome.querySelector("[data-approval-outcome-name]")!;
    assert.ok(nameEl.querySelector("bdi"), "outcome schedule name uses <bdi>");
    assert.ok(nameEl.querySelector('[data-invisible-char="U+202E"]'), "outcome schedule name flags BiDi char");
    assert.ok(nameEl.className.includes("truncate"), "outcome schedule name truncates");
    assert.ok(schedulesFetchCount > beforeSchedules, "refreshes /api/schedules after approval");
    assert.ok(tasksFetchCount > beforeTasks, "refreshes /api/scheduled-tasks after approval");
    page.unmount();
  }
});

test("legacy list row: disabled while schedules load, shows 'waiting for approval', opens modal without PATCH 409, refreshes on rename and PATCH 409", async (t) => {
  const schedule = makeSchedule({ id: "sched-legacy", name: "Legacy waiting task" });
  const otherPausedTask = makeLegacyTask(
    makeSchedule({ id: "sched-other", name: "Other paused task", state: "paused", approval: null }),
  );
  const legacyTask = makeLegacyTask(schedule);
  let legacyPatchCalls = 0;
  let schedulesFetches = 0;
  let releaseSchedules: (() => void) | null = null;
  let taskName = otherPausedTask.name;

  harness.openLocalMachine(
    makeTransport({
      schedules: async () => {
        schedulesFetches += 1;
        if (!releaseSchedules) {
          await new Promise<void>((resolve) => {
            releaseSchedules = resolve;
          });
        }
        return Response.json({ schedules: [schedule], total: 1, unsupported: [] });
      },
      tasks: () => Response.json({ tasks: [legacyTask, { ...otherPausedTask, name: taskName }] }),
      patchLegacy: (id, body) => {
        legacyPatchCalls += 1;
        const patch = body as { name?: string; enabled?: boolean };
        if (id === "sched-other" && typeof patch.name === "string") {
          taskName = patch.name;
          return Response.json({ ...otherPausedTask, name: taskName });
        }
        return Response.json({ error: "waiting for approval" }, { status: 409 });
      },
    }),
  );

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("legacy task row rendered", () => document.querySelector('[data-scheduled-task="sched-legacy"]') !== null);
  // While GET /api/schedules is still loading, paused toggle button is disabled so clicking cannot hit 409
  const initialBtn = document.querySelector<HTMLButtonElement>('[data-scheduled-task="sched-legacy"] button')!;
  assert.equal(initialBtn.disabled, true, "paused legacy toggle disabled while /api/schedules is loading");

  await act(async () => {
    releaseSchedules?.();
    await sleep(40);
  });

  await until("waiting for approval label rendered", () =>
    /waiting for approval/i.test(document.querySelector('[data-scheduled-task="sched-legacy"]')?.textContent ?? ""),
  );

  const legacyRow = document.querySelector('[data-scheduled-task="sched-legacy"]')!;
  assert.doesNotMatch(legacyRow.textContent ?? "", /\bpaused\b/i, "must not display as paused while waiting for approval");

  const enableBtn = legacyRow.querySelector<HTMLButtonElement>('button[aria-label*="waiting for approval"]')!;
  await click(enableBtn);

  await until("approval modal opened from legacy row", () => document.querySelector('[data-approval-dialog="sched-legacy"]') !== null);
  assert.equal(legacyPatchCalls, 0, "clicking enable on waiting legacy row must open modal directly without PATCH 409");

  // Close modal and verify: (a) renaming a task invalidates /api/schedules, (b) PATCH 409 refetches /api/schedules
  const notNowBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /not now/i.test(b.textContent ?? ""),
  )!;
  await click(notNowBtn);
  await until("modal closed", () => document.querySelector('[data-approval-dialog="sched-legacy"]') === null);

  const fetchesBeforeRename = schedulesFetches;
  const otherRow = document.querySelector('[data-scheduled-task="sched-other"]')!;
  const renameTrigger = [...otherRow.querySelectorAll("button")].find((b) => /Other paused task/.test(b.textContent ?? ""))!;
  await click(renameTrigger);
  const renameInput = otherRow.querySelector<HTMLInputElement>("input")!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
    setter.call(renameInput, "Renamed paused task");
    renameInput.dispatchEvent(new window.Event("input", { bubbles: true }));
    renameInput.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await sleep(40);
  });
  await until("rename invalidated /api/schedules", () => schedulesFetches > fetchesBeforeRename);

  const fetchesBefore409 = schedulesFetches;
  const otherToggle = otherRow.querySelector<HTMLButtonElement>("button")!;
  await click(otherToggle);
  await until("PATCH 409 refetched /api/schedules", () => schedulesFetches > fetchesBefore409);
});

test("handles unrecognized future action.kind, trigger, source, and unknown action fields without crashing", async (t) => {
  const now = Date.now();
  const futureKind = makeSchedule(
    {
      id: "sched-future-kind",
      name: "Future message task",
      action: { kind: "send_message", target: "claude/abc", message: "ping" } as unknown as Schedule["action"],
    },
    now,
  );
  const futureTrigger = makeSchedule(
    {
      id: "sched-future-trigger",
      name: "Future interval task",
      trigger: { everySeconds: 300 } as unknown as Schedule["trigger"],
    },
    now,
  );
  const futureSource = makeSchedule(
    {
      id: "sched-future-source",
      name: "Future CLI task",
      action: { ...makeSchedule({}, now).action, source: "future-cli" as unknown as Schedule["action"]["source"] },
    },
    now,
  );
  const extraField = makeSchedule(
    {
      id: "sched-extra-field",
      name: "Extra action field task",
      action: { ...makeSchedule({}, now).action, networkAccess: "unrestricted" } as unknown as Schedule["action"],
    },
    now,
  );
  const knownSchedule = makeSchedule({ id: "sched-known-kind", name: "Normal start-session task" }, now);

  assert.equal(asStartSessionSchedule(futureKind), null);
  assert.equal(asStartSessionSchedule(futureTrigger), null);
  assert.equal(asStartSessionSchedule(futureSource), null);
  assert.equal(asStartSessionSchedule(extraField), null);
  assert.deepEqual(diffSchedules(knownSchedule, futureKind), ["name", "action"]);

  harness.openLocalMachine(
    makeTransport({
      schedules: () =>
        Response.json({
          schedules: [futureKind, futureTrigger, futureSource, extraField, knownSchedule],
          total: 5,
          unsupported: [],
        }),
    }),
  );

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  for (const id of ["sched-future-kind", "sched-future-trigger", "sched-future-source", "sched-extra-field"]) {
    await until(`unsupported row ${id}`, () => document.querySelector(`[data-pending-schedule="${id}"]`) !== null);
    const row = document.querySelector(`[data-pending-schedule="${id}"]`)!;
    assert.match(row.textContent ?? "", /cannot read this schedule yet; update before approving/i);
    assert.equal(row.querySelectorAll("button").length, 0, `no review or approve button for ${id}`);
  }

  const knownRow = document.querySelector('[data-pending-schedule="sched-known-kind"]')!;
  assert.ok(knownRow.querySelector("button"), "known sibling still offers review");
});

test("403 approve error in alert slot, offline disables approve inside open modal, and inline delete works", async (t) => {
  const schedule = makeSchedule({ id: "sched-403-del", name: "Delete or 403 task" });
  const deletedIds: string[] = [];
  const infoStore = createStore<MachineInfo>({
    key: LOCAL,
    name: "workstation",
    state: "online",
    since: 0,
    canManage: true,
    live: "live",
  });
  const transport = makeTransport({
    schedules: () =>
      Response.json({
        schedules: deletedIds.includes(schedule.id) ? [] : [schedule],
        total: deletedIds.includes(schedule.id) ? 0 : 1,
        unsupported: [],
      }),
    approve: () => Response.json({ error: "limited_device" }, { status: 403 }),
    deleteSchedule: (id) => {
      deletedIds.push(id);
      return new Response(null, { status: 204 });
    },
  });
  closeMachine(LOCAL, { evenTheHome: true });
  openMachine(LOCAL, transport, { info: infoStore, ensureLive: () => undefined, dispose: () => undefined });
  setShell("local", LOCAL);

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("row ready", () => document.querySelector('[data-pending-schedule="sched-403-del"]') !== null);
  const reviewBtn = [...document.querySelectorAll('[data-pending-schedule="sched-403-del"] button')].find((b) =>
    /review/i.test(b.textContent ?? ""),
  )!;
  await click(reviewBtn);
  await until("dialog open", () => document.querySelector('[data-approval-dialog="sched-403-del"]') !== null);

  // Going offline while dialog is open shows offline alert in pinned footer and disables Approve
  await act(async () => {
    infoStore.set({ key: LOCAL, name: "workstation", state: "offline", since: 1, canManage: true, live: "copy" });
    await sleep(30);
  });
  await until(
    "offline alert inside pinned footer",
    () => document.querySelector('[data-approval-footer] [data-approval-offline][role="alert"]') !== null,
  );
  assert.equal(document.querySelector<HTMLButtonElement>("[data-approve-submit]")?.disabled, true);

  // Come back online, then clicking Approve receives 403 -> pinned footer alert slot shows limited device refusal (outside scroll area).
  await act(async () => {
    infoStore.set({ key: LOCAL, name: "workstation", state: "online", since: 2, canManage: true, live: "live" });
    await sleep(30);
  });
  await click(document.querySelector<HTMLButtonElement>("[data-approve-submit]")!);
  await until(
    "403 alert slot inside pinned footer",
    () => document.querySelector('[data-approval-footer] [data-approval-action-error][role="alert"]') !== null,
  );
  assert.match(document.querySelector("[data-approval-action-error]")?.textContent ?? "", /limited device/i);

  // Clicking "delete task" clears the previous approve 403 error before showing inline two-step confirm
  const deleteBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /delete task/i.test(b.textContent ?? ""),
  )!;
  await click(deleteBtn);
  await until("inline delete confirm", () => /delete this task\?/i.test(document.querySelector("[data-approval-footer]")?.textContent ?? ""));
  assert.equal(document.querySelector("[data-approval-action-error]"), null, "previous approve error cleared when opening delete confirm");
  const removeBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /^remove$/i.test(b.textContent?.trim() ?? ""),
  )!;
  await click(removeBtn);

  await until("dialog closed after delete", () => document.querySelector('[data-approval-dialog="sched-403-del"]') === null);
  assert.deepEqual(deletedIds, ["sched-403-del"]);
});

test("unmounting dialog while approval is in flight still invalidates schedule caches on success", async () => {
  const schedule = makeSchedule({ id: "sched-unmount", name: "Unmount while approving" });
  let resolveApprove: (() => void) | null = null;
  let schedulesInvalidated = false;
  let tasksInvalidated = false;

  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ schedules: [schedule], total: 1, unsupported: [] }),
      approve: async () => {
        await new Promise<void>((resolve) => {
          resolveApprove = resolve;
        });
        return Response.json({ run: "now", schedule: { ...schedule, state: "active", approval: null } });
      },
    }),
  );

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  const origInvalidate = page.queryClient.invalidateQueries.bind(page.queryClient);
  page.queryClient.invalidateQueries = ((filters?: { queryKey?: readonly unknown[] }) => {
    const key = filters?.queryKey ?? [];
    if (key.includes("schedules")) schedulesInvalidated = true;
    if (key.includes("scheduled-tasks")) tasksInvalidated = true;
    return origInvalidate(filters);
  }) as typeof page.queryClient.invalidateQueries;

  await until("row ready", () => document.querySelector('[data-pending-schedule="sched-unmount"]') !== null);
  const reviewBtn = [...document.querySelectorAll('[data-pending-schedule="sched-unmount"] button')].find((b) =>
    /review/i.test(b.textContent ?? ""),
  )!;
  await click(reviewBtn);
  await until("dialog open", () => document.querySelector('[data-approval-dialog="sched-unmount"]') !== null);

  await click(document.querySelector<HTMLButtonElement>("[data-approve-submit]")!);
  await until("approve in flight", () => resolveApprove !== null);

  // User navigates away (unmounts page/dialog) while request is in flight
  page.unmount();

  await act(async () => {
    resolveApprove?.();
    await sleep(30);
  });
  assert.equal(schedulesInvalidated, true, "schedules cache invalidated even after unmount");
  assert.equal(tasksInvalidated, true, "scheduled-tasks cache invalidated even after unmount");
});
