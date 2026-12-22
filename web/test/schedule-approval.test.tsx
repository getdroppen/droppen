// Pending schedule approval list, confirmation dialog, untrusted text
// rendering, 409 conflict safety, legacy row integration, and dynamic dates.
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
  classifyPermission,
  countPromptStats,
  diffSchedules,
  formatApprovalOutcome,
  formatChangedReasons,
  formatEndCondition,
  formatTriggerSummary,
  tokenizeUntrustedText,
} = await import("../src/features/schedule/approval-model.js");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");

type Schedule = import("../src/api/schema.js").components["schemas"]["Schedule"];
type ScheduledTask = import("../src/api/schema.js").components["schemas"]["ScheduledTask"];
type ScheduleApprovedRun = import("../src/api/schema.js").components["schemas"]["ScheduleApprovedRun"];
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

test("pure helpers classify permissions, tokenize untrusted control chars, diff schedules, and work +1 year ahead", () => {
  assert.equal(classifyPermission("claude", "bypassPermissions", false), "dangerous");
  assert.equal(classifyPermission("codex", "full-access", false), "dangerous");
  assert.equal(classifyPermission("agy", "turbo", false), "dangerous");
  assert.equal(classifyPermission("claude", "mystery-flag", false), "unknown");
  assert.equal(classifyPermission("acp", "custom-agent-mode", false), "unknown");
  assert.equal(classifyPermission("claude", "acceptEdits", false), "safe");
  assert.equal(classifyPermission("claude", null, true), "cli_default");
  assert.equal(classifyPermission("claude", null, false), "safe");

  const tokens = tokenizeUntrustedText("safe\u202Eevil\u200B\u0007\u{E0001}");
  assert.deepEqual(
    tokens.filter((s) => s.kind === "control").map((s) => s.code),
    ["U+202E", "U+200B", "U+0007", "U+E0001"],
  );
  // Multiline prompt keeps \n readable while flagging bare \r and BiDi overrides.
  const multi = tokenizeUntrustedText("line1\r\nline2\rline3\u202E", { multiline: true });
  assert.deepEqual(
    multi.filter((s) => s.kind === "control").map((s) => s.code),
    ["U+000D", "U+202E"],
  );
  assert.deepEqual(countPromptStats("a\nb\nc"), { lines: 3, chars: 5 });

  // Dynamic date formatting stays valid when the clock is pushed 1 year forward.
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

  const modified = makeSchedule({
    name: "Changed name",
    expiresAt: null,
    maxRuns: null,
    action: { ...futureOnce.action, prompt: "New prompt", permission: "yolo" },
  });
  assert.deepEqual(diffSchedules(futureOnce, modified), ["name", "permission", "prompt", "trigger"]);
});

test("hides pending approval group when none exist or on 404 from older server", async (t) => {
  // Case 1: 0 pending schedules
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

  // Case 2: 404 unsupported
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

test("shows clear reasons on 403 and offline instead of blank screen", async (t) => {
  // 403 forbidden
  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ error: "limited_device" }, { status: 403 }),
    }),
  );
  const page1 = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  await until("403 error rendered", () => document.querySelector('[data-pending-schedule-approvals="forbidden"]') !== null);
  assert.match(document.querySelector('[data-pending-schedule-approvals="forbidden"]')?.textContent ?? "", /permission|limited device/i);
  page1.unmount();

  // 503 offline
  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ error: "machine_offline", message: "device is offline" }, { status: 503 }),
    }),
  );
  const page2 = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page2.unmount());
  await until("offline state rendered", () => document.querySelector('[data-pending-schedule-approvals="offline"]') !== null);
  assert.match(document.querySelector('[data-pending-schedule-approvals="offline"]')?.textContent ?? "", /offline/i);
});

test("renders modal details, full untruncated prompt, untrusted text isolation, and visible control chars", async (t) => {
  const longLines = Array.from({ length: 45 }, (_, i) => `Step ${i + 1}: inspect artifact #${i + 1}`).join("\n");
  const tailMarker = "FINAL_UNTRUNCATED_PROMPT_TAIL_999";
  const hostilePrompt = `**bold** [click](https://evil.example) <img src=x onerror=alert(1)>\nHidden:\u202Eflip\u200Bzw\n${longLines}\n${tailMarker}`;
  const schedule = makeSchedule({
    id: "sched-untrusted",
    name: "Deploy \u202E**prod** <script>alert(1)</script>",
    trigger: { at: isoFromNow(2 * 3_600_000) },
    expiresAt: null,
    maxRuns: null,
    action: {
      kind: "start_session",
      source: "acp",
      acpAgent: "custom-runner",
      cwd: "/srv/\u200Bproject/app",
      prompt: hostilePrompt,
      permission: "super-unknown\u202E",
      model: "model-x",
      effort: "high",
      account: "acc-1",
      title: "Title [link](https://evil.example)",
      reportTo: "claude/99999999-aaaa-bbbb-cccc-dddddddddddd",
    },
    approval: {
      askedAt: isoFromNow(-60_000),
      askedBy: "claude/11111111-2222-3333-4444-555555555555",
      changed: ["state", "runCount", "prompt"],
      then: "active",
    },
  });

  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ schedules: [schedule], total: 1, unsupported: [] }),
    }),
  );
  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("pending row rendered", () => document.querySelector('[data-pending-schedule="sched-untrusted"]') !== null);
  const row = document.querySelector('[data-pending-schedule="sched-untrusted"]')!;
  assert.ok(row.querySelector('[data-permission-kind="unknown"]'), "marks unknown permission");
  assert.match(row.textContent ?? "", /unknown permission/i);
  assert.ok(row.querySelector('a[href*="/sessions/claude/11111111-2222-3333-4444-555555555555"]'), "askedBy links to session");
  assert.ok(row.querySelector('[data-invisible-char="U+202E"]'), "renders BiDi control char visibly in row");

  const reviewBtn = [...row.querySelectorAll("button")].find((b) => /review/i.test(b.textContent ?? ""))!;
  await click(reviewBtn);
  await until("approval dialog open", () => document.querySelector('[data-approval-dialog="sched-untrusted"]') !== null);

  const dialog = document.querySelector('[data-approval-dialog="sched-untrusted"]')!;
  // Full prompt is present without truncation, with line/char count and scroll hint.
  const promptBox = dialog.querySelector("[data-approval-prompt]")!;
  assert.ok(promptBox.textContent?.includes(tailMarker), "full prompt must not be truncated");
  assert.match(dialog.querySelector("[data-prompt-stats]")?.textContent ?? "", /48 lines/);
  assert.ok(dialog.querySelector("[data-prompt-scroll-hint]"), "long prompt shows scroll hint");

  // Untrusted text is plain text inside <bdi> with visible control chars and NO HTML/Markdown links.
  assert.equal(promptBox.querySelectorAll("a, img, script, strong").length, 0, "no HTML or Markdown rendered in prompt");
  assert.ok(promptBox.querySelector("bdi"), "prompt uses <bdi> isolation");
  assert.ok(promptBox.querySelector('[data-invisible-char="U+202E"]'), "shows U+202E in prompt");
  assert.ok(promptBox.querySelector('[data-invisible-char="U+200B"]'), "shows U+200B in prompt");

  // reportTo is plain text (not a link), and changed shows human-readable restart reason.
  assert.equal(dialog.querySelector('a[href*="99999999"]'), null, "reportTo must not be rendered as a link");
  assert.match(dialog.textContent ?? "", /Work Primary/);
  assert.match(dialog.textContent ?? "", /ACP \(custom-runner\)/);
  assert.match(dialog.textContent ?? "", /finished and restarting/i);
  assert.match(dialog.textContent ?? "", /runs once/i);
  assert.match(dialog.textContent ?? "", /runs automatically on time without asking again/i);
});

test("409 never auto-retries, disables Approve until reloaded, highlights diffs, and keeps disabled if reload fails", async (t) => {
  const v1 = makeSchedule({
    id: "sched-409",
    updatedAt: isoFromNow(-300_000),
    action: {
      kind: "start_session",
      source: "claude",
      cwd: "/home/dev/app",
      prompt: "Original prompt v1",
      permission: "bypassPermissions",
    },
  });
  const v2 = makeSchedule({
    id: "sched-409",
    updatedAt: isoFromNow(-10_000),
    action: {
      kind: "start_session",
      source: "claude",
      cwd: "/home/dev/other",
      prompt: "Modified prompt v2",
      permission: "bypassPermissions",
    },
  });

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
            // Store resolver for test control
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
          schedule: { ...currentVersion, state: "active", approval: null, nextRunAt: isoFromNow(3_600_000) },
        });
      },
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

  // Server updates schedule behind the scenes, AND reload pauses so we can inspect the disabled state.
  currentVersion = v2;
  releaseReload = () => undefined;

  const approveBtn = document.querySelector<HTMLButtonElement>("[data-approve-submit]")!;
  await click(approveBtn);

  // Must send v1.updatedAt once and NOT auto-retry; Approve button must be disabled while refreshing!
  await until("refreshing banner shown", () => document.querySelector('[data-approval-conflict="refreshing"]') !== null);
  assert.deepEqual(approveCalls, [v1.updatedAt], "must send displayed updatedAt and never auto-retry on 409");
  assert.equal(document.querySelector<HTMLButtonElement>("[data-approve-submit]")?.disabled, true, "Approve disabled while reloading");

  // First test reload failure: Approve must STAY disabled!
  failReload = true;
  await act(async () => {
    ((globalThis as Record<string, unknown>).__resumeReload as (() => void))();
    await sleep(30);
  });
  await until("refresh failed banner", () => document.querySelector('[data-approval-conflict="refresh_failed"]') !== null);
  assert.equal(document.querySelector<HTMLButtonElement>("[data-approve-submit]")?.disabled, true, "Approve stays disabled when reload fails");
  assert.equal(approveCalls.length, 1, "still no auto-retry");

  // Now allow reload to succeed via Reload button
  failReload = false;
  const reloadBtn = [...document.querySelectorAll("button")].find((b) => /reload latest/i.test(b.textContent ?? ""))!;
  await click(reloadBtn);

  await until("refreshed banner shown", () => document.querySelector('[data-approval-conflict="refreshed"]') !== null);
  const dialog = document.querySelector('[data-approval-dialog="sched-409"]')!;
  assert.match(dialog.textContent ?? "", /Modified prompt v2/);
  assert.match(dialog.textContent ?? "", /working directory/i);
  assert.match(dialog.textContent ?? "", /prompt/i);
  assert.ok(dialog.querySelectorAll('[data-diff-changed="true"]').length >= 2, "changed fields marked");
  assert.equal(document.querySelector<HTMLButtonElement>("[data-approve-submit]")?.disabled, false, "Approve re-enabled after fresh version renders");
  assert.equal(approveCalls.length, 1, "still waits for explicit human click");

  // Explicit second click sends v2.updatedAt and succeeds!
  await click(document.querySelector<HTMLButtonElement>("[data-approve-submit]")!);
  await until("dialog closed after approval", () => document.querySelector('[data-approval-dialog="sched-409"]') === null);
  assert.deepEqual(approveCalls, [v1.updatedAt, v2.updatedAt]);
});

test("keeps modal snapshot stable across background refetches and prevents duplicate requests on double click", async (t) => {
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

  // Trigger a background refetch with v2 while modal is open: displayed content MUST stay v1!
  serverSchedules = [v2];
  await act(async () => {
    await page.queryClient.invalidateQueries();
    await sleep(40);
  });
  const dialog = document.querySelector('[data-approval-dialog="sched-snap"]')!;
  assert.match(dialog.textContent ?? "", /Prompt v1/, "background refetch must not silently replace modal snapshot");
  assert.doesNotMatch(dialog.textContent ?? "", /Prompt v2/);

  // Rapid double-click must send only ONE request, using v1.updatedAt!
  const approveBtn = document.querySelector<HTMLButtonElement>("[data-approve-submit]")!;
  await act(async () => {
    approveBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
    approveBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 2 }));
    approveBtn.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
    await sleep(20);
  });
  assert.deepEqual(approveCalls, [v1.updatedAt], "double click sends only one approve request with displayed updatedAt");

  await act(async () => {
    resolveApprove?.();
    await sleep(30);
  });
  await until("outcome shown", () => document.querySelector('[data-approval-outcome="now"]') !== null);
});

test("displays all four post-approval run outcomes and refreshes both lists", async (t) => {
  const cases: Array<{ run: ScheduleApprovedRun; pattern: RegExp }> = [
    { run: "scheduled", pattern: /scheduled/i },
    { run: "now", pattern: /running now/i },
    { run: "missed", pattern: /already passed/i },
    { run: "never", pattern: /will not run again/i },
  ];

  for (const item of cases) {
    const schedule = makeSchedule({ id: `sched-${item.run}` });
    let schedulesFetchCount = 0;
    let tasksFetchCount = 0;
    let approved = false;

    harness.openLocalMachine(
      makeTransport({
        schedules: () => {
          schedulesFetchCount += 1;
          return Response.json({
            schedules: approved ? [{ ...schedule, state: "active", approval: null }] : [schedule],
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
              state: "active",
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
    assert.match(document.querySelector(`[data-approval-outcome="${item.run}"]`)?.textContent ?? "", item.pattern);
    assert.ok(schedulesFetchCount > beforeSchedules, "refreshes /api/schedules after approval");
    assert.ok(tasksFetchCount > beforeTasks, "refreshes /api/scheduled-tasks after approval");
    page.unmount();
  }
});

test("legacy list row shows 'waiting for approval' instead of 'paused' and opens modal on enable without hitting 409", async (t) => {
  const schedule = makeSchedule({ id: "sched-legacy", name: "Legacy waiting task" });
  const legacyTask = makeLegacyTask(schedule);
  let legacyPatchCalls = 0;

  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ schedules: [schedule], total: 1, unsupported: [] }),
      tasks: () => Response.json({ tasks: [legacyTask] }),
      patchLegacy: () => {
        legacyPatchCalls += 1;
        return Response.json({ error: "waiting for approval" }, { status: 409 });
      },
    }),
  );

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("legacy task row rendered", () => document.querySelector('[data-scheduled-task="sched-legacy"]') !== null);
  await until("waiting for approval label rendered", () => {
    const row = document.querySelector('[data-scheduled-task="sched-legacy"]');
    return /waiting for approval/i.test(row?.textContent ?? "");
  });

  const legacyRow = document.querySelector('[data-scheduled-task="sched-legacy"]')!;
  assert.doesNotMatch(legacyRow.textContent ?? "", /\bpaused\b/i, "must not display as paused while waiting for approval");

  const enableBtn = legacyRow.querySelector<HTMLButtonElement>('button[aria-label*="waiting for approval"]')!;
  assert.ok(enableBtn, "enable button carries waiting-for-approval aria-label");
  await click(enableBtn);

  await until("approval modal opened from legacy row", () => document.querySelector('[data-approval-dialog="sched-legacy"]') !== null);
  assert.equal(legacyPatchCalls, 0, "clicking enable on waiting legacy row must open modal directly without PATCH 409");
});

test("handles unrecognized future action.kind without crashing, showing only task name and update message", async (t) => {
  const now = Date.now();
  const futureSchedule = makeSchedule(
    {
      id: "sched-future-kind",
      name: "Future message task",
      // Simulate a newer server action kind that has no cwd, source, or prompt.
      action: { kind: "send_message", target: "claude/abc", message: "ping" } as unknown as Schedule["action"],
    },
    now,
  );
  const knownSchedule = makeSchedule(
    {
      id: "sched-known-kind",
      name: "Normal start-session task",
    },
    now,
  );

  // diffSchedules must also handle unknown action.kind safely without throwing.
  assert.deepEqual(diffSchedules(knownSchedule, futureSchedule), ["name", "action"]);

  harness.openLocalMachine(
    makeTransport({
      schedules: () => Response.json({ schedules: [futureSchedule, knownSchedule], total: 2, unsupported: [] }),
    }),
  );

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("unsupported row rendered", () => document.querySelector('[data-pending-schedule="sched-future-kind"]') !== null);
  const futureRow = document.querySelector('[data-pending-schedule="sched-future-kind"]')!;
  assert.match(futureRow.textContent ?? "", /Future message task/);
  assert.match(futureRow.textContent ?? "", /cannot read this schedule yet; update before approving/i);
  assert.equal(futureRow.querySelectorAll("button").length, 0, "no review or approve button for unsupported action.kind");

  // Sibling known schedule still renders normally beside it.
  const knownRow = document.querySelector('[data-pending-schedule="sched-known-kind"]')!;
  assert.ok(knownRow.querySelector("button"), "known sibling still offers review");
});

test("shows clear error on 403 approve and supports inline two-step delete in modal", async (t) => {
  const schedule = makeSchedule({ id: "sched-403-del", name: "Delete or 403 task" });
  const deletedIds: string[] = [];

  harness.openLocalMachine(
    makeTransport({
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
    }),
  );

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("row ready", () => document.querySelector('[data-pending-schedule="sched-403-del"]') !== null);
  const reviewBtn = [...document.querySelectorAll('[data-pending-schedule="sched-403-del"] button')].find((b) =>
    /review/i.test(b.textContent ?? ""),
  )!;
  await click(reviewBtn);
  await until("dialog open", () => document.querySelector('[data-approval-dialog="sched-403-del"]') !== null);

  // Clicking Approve receives 403 and displays clear reason without closing dialog.
  await click(document.querySelector<HTMLButtonElement>("[data-approve-submit]")!);
  await until("403 error inside dialog", () =>
    /permission|limited device/i.test(document.querySelector('[data-approval-dialog="sched-403-del"]')?.textContent ?? ""),
  );

  // Two-step inline delete inside modal footer.
  const deleteBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /delete task/i.test(b.textContent ?? ""),
  )!;
  await click(deleteBtn);
  await until("inline delete confirm", () => /delete this task\?/i.test(document.querySelector("[data-approval-footer]")?.textContent ?? ""));
  const removeBtn = [...document.querySelectorAll("[data-approval-footer] button")].find((b) =>
    /^remove$/i.test(b.textContent?.trim() ?? ""),
  )!;
  await click(removeBtn);

  await until("dialog closed after delete", () => document.querySelector('[data-approval-dialog="sched-403-del"]') === null);
  assert.deepEqual(deletedIds, ["sched-403-del"]);
});
