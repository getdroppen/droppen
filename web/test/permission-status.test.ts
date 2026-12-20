import assert from "node:assert/strict";
import test from "node:test";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import {
  effectiveActivityBanner,
  formatApplyConfirmMessage,
  formatApplyDisabledReason,
  formatApplyFailureReason,
  formatPermissionNotice,
  hasParkedHeadOf,
  isPermissionApplied,
  permissionStatus,
  type PermissionResident,
} from "../src/features/sessions/permission-status.js";

const t = (key: string, opts?: Record<string, unknown>): string => {
  if (!opts) return key;
  return key.replace(/\{\{(\w+)\}\}/g, (_, k) => String(opts[k] ?? ""));
};

function makeResident(over: Partial<PermissionResident> = {}): PermissionResident {
  return {
    phase: "idle",
    permissionMode: "acceptEdits",
    background: 0,
    scheduled: 0,
    asking: false,
    awaitingBackground: false,
    ...over,
  };
}

test("no running process or unknown permissionMode produces no pending state", () => {
  const noProc = permissionStatus({ source: "claude", picked: "plan", resident: null });
  assert.equal(noProc.pending, false);
  assert.equal(noProc.effective, null);
  assert.equal(noProc.noticeKind, null);
  assert.equal(noProc.showApply, false);

  // Older server without `permissionMode` (or Claude instant chat): no dual state.
  const older = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ permissionMode: undefined }),
  });
  assert.equal(older.pending, false);
  assert.equal(older.effective, null);
  assert.equal(older.noticeKind, null);

  // Picked matches effective: no pending state.
  const matched = permissionStatus({
    source: "claude",
    picked: "acceptEdits",
    resident: makeResident({ permissionMode: "acceptEdits" }),
  });
  assert.equal(matched.pending, false);
  assert.equal(matched.effective, "acceptEdits");
  assert.equal(matched.noticeKind, null);
});

test("Claude idle without background or scheduled tasks allows Apply now without confirmation", () => {
  const st = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ phase: "idle", permissionMode: "acceptEdits", background: 0, scheduled: 0 }),
  });
  assert.equal(st.pending, true);
  assert.equal(st.effective, "acceptEdits");
  assert.equal(st.noticeKind, "claude-idle");
  assert.equal(st.showApply, true);
  assert.equal(st.canApply, true);
  assert.equal(st.needsConfirm, false);
  assert.equal(st.applyDisabledReason, null);
  assert.equal(
    formatPermissionNotice(st, t),
    "Selected plan, process still running acceptEdits; restarts on the next message.",
  );
});

test("Claude idle with background and/or scheduled tasks requires confirmation with exact counts", () => {
  const bgOnly = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ phase: "idle", permissionMode: "acceptEdits", background: 2, scheduled: 0 }),
  });
  assert.equal(bgOnly.noticeKind, "claude-idle-tasks");
  assert.equal(bgOnly.canApply, true);
  assert.equal(bgOnly.needsConfirm, true);
  assert.equal(bgOnly.backgroundCount, 2);
  assert.equal(bgOnly.scheduledCount, 0);
  assert.match(formatPermissionNotice(bgOnly, t) ?? "", /2 background tasks/);
  assert.match(formatApplyConfirmMessage(bgOnly, t), /2 background tasks/);

  const schedOnly = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ phase: "idle", permissionMode: "acceptEdits", background: 0, scheduled: 1 }),
  });
  assert.equal(schedOnly.noticeKind, "claude-idle-tasks");
  assert.equal(schedOnly.needsConfirm, true);
  assert.match(formatPermissionNotice(schedOnly, t) ?? "", /1 scheduled task/);
  assert.match(formatApplyConfirmMessage(schedOnly, t), /1 scheduled task/);

  const both = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ phase: "idle", permissionMode: "acceptEdits", background: 2, scheduled: 1 }),
  });
  assert.equal(both.noticeKind, "claude-idle-tasks");
  assert.equal(both.needsConfirm, true);
  assert.match(formatPermissionNotice(both, t) ?? "", /2 background tasks.*1 scheduled task/);
  assert.match(formatApplyConfirmMessage(both, t), /2 background tasks and 1 scheduled task/);
});

test("Claude mid-turn or waiting on approval disables Apply now with explicit reason", () => {
  const running = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ phase: "working", permissionMode: "acceptEdits" }),
  });
  assert.equal(running.pending, true);
  assert.equal(running.noticeKind, "claude-busy");
  assert.equal(running.showApply, true);
  assert.equal(running.canApply, false);
  assert.equal(running.applyDisabledReason, "turn-running");
  assert.equal(formatApplyDisabledReason(running.applyDisabledReason!, t), "Turn in progress");
  assert.match(formatPermissionNotice(running, t) ?? "", /after this turn ends/);

  const approval = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ phase: "working", permissionMode: "acceptEdits" }),
    hasPendingApproval: true,
  });
  assert.equal(approval.noticeKind, "claude-busy");
  assert.equal(approval.showApply, true);
  assert.equal(approval.canApply, false);
  assert.equal(approval.applyDisabledReason, "pending-approval");
  assert.equal(formatApplyDisabledReason(approval.applyDisabledReason!, t), "Pending approval");

  const asking = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ phase: "working", permissionMode: "acceptEdits", asking: true }),
  });
  assert.equal(asking.applyDisabledReason, "pending-approval");
});

test("Codex, ordinary ACP, and agy normal mode report next-turn with no Apply now", () => {
  for (const [source, effective, picked] of [
    ["codex", "auto", "read-only"],
    ["acp", "default", "plan"],
    ["agy", "default", "plan"],
  ] as const) {
    const st = permissionStatus({
      source,
      picked,
      resident: makeResident({
        phase: "working",
        permissionMode: effective,
        turbo: source === "agy" ? { on: false, wanted: false, unavailable: false, mode: effective } : undefined,
      }),
    });
    assert.equal(st.pending, true, source);
    assert.equal(st.noticeKind, "next-turn", source);
    assert.equal(st.showApply, false, source);
    assert.equal(st.canApply, false, source);
    assert.match(formatPermissionNotice(st, t) ?? "", /next turn/);
  }
});

test("agy Turbo handles pending on/off, idle restart, and unavailable fallback", () => {
  const restartingOn = permissionStatus({
    source: "agy",
    picked: "turbo",
    resident: makeResident({
      phase: "starting",
      permissionMode: "default",
      turbo: { on: false, wanted: true, unavailable: false, mode: "default" },
    }),
  });
  assert.equal(restartingOn.pending, true);
  assert.equal(restartingOn.noticeKind, "turbo-restarting");
  assert.equal(restartingOn.restartingAgent, true);
  assert.equal(restartingOn.turboPending, true);
  assert.equal(restartingOn.showApply, false);
  assert.equal(formatPermissionNotice(restartingOn, t), "Restarting agent…");

  const midTurnOn = permissionStatus({
    source: "agy",
    picked: "turbo",
    resident: makeResident({
      phase: "working",
      permissionMode: "default",
      turbo: { on: false, wanted: false, unavailable: false, mode: "default" },
    }),
  });
  assert.equal(midTurnOn.noticeKind, "turbo-pending-on");
  assert.equal(midTurnOn.turboPending, true);
  assert.equal(midTurnOn.restartingAgent, false);
  assert.match(formatPermissionNotice(midTurnOn, t) ?? "", /next message after this turn ends/);

  const midTurnOff = permissionStatus({
    source: "agy",
    picked: "default",
    resident: makeResident({
      phase: "working",
      permissionMode: "turbo",
      turbo: { on: true, wanted: true, unavailable: false, mode: "auto" },
    }),
  });
  assert.equal(midTurnOff.noticeKind, "turbo-pending-off");
  assert.equal(midTurnOff.turboStillOn, true);
  assert.match(
    formatPermissionNotice(midTurnOff, t, new Map([["default", "Default"]])) ?? "",
    /Default.*next message after this turn ends/,
  );

  const idleAfterMidTurnToggle = permissionStatus({
    source: "agy",
    picked: "turbo",
    resident: makeResident({
      phase: "idle",
      permissionMode: "default",
      turbo: { on: false, wanted: false, unavailable: false, mode: "default" },
    }),
    turboRestarting: false,
  });
  assert.equal(idleAfterMidTurnToggle.noticeKind, "turbo-pending-on-idle");

  const idleTriggerRestart = permissionStatus({
    source: "agy",
    picked: "turbo",
    resident: makeResident({
      phase: "idle",
      permissionMode: "default",
      turbo: { on: false, wanted: false, unavailable: false, mode: "default" },
    }),
    turboRestarting: true,
  });
  assert.equal(idleTriggerRestart.noticeKind, "turbo-restarting");
  assert.equal(idleTriggerRestart.restartingAgent, true);

  const unavailable = permissionStatus({
    source: "agy",
    picked: "turbo",
    resident: makeResident({
      phase: "idle",
      permissionMode: "default",
      turbo: { on: false, wanted: false, unavailable: true, mode: "default" },
    }),
  });
  assert.equal(unavailable.pending, false);
  assert.equal(unavailable.turboUnavailable, true);
});

test("isPermissionApplied returns true when resident exits or permissionMode converges", () => {
  assert.equal(isPermissionApplied(null, "plan"), true);
  assert.equal(isPermissionApplied(undefined, "plan"), true);
  assert.equal(isPermissionApplied({ permissionMode: "plan" }, "plan"), true);
  assert.equal(isPermissionApplied({ permissionMode: "acceptEdits" }, "plan"), false);
  assert.equal(isPermissionApplied({}, "plan"), false);
});

test("parked queue head suppresses the pending bar while keeping picker dual-state", () => {
  const parkedResident = makeResident({
    phase: "idle",
    permissionMode: "acceptEdits",
    background: 2,
    awaitingBackground: true,
    queued: 1,
    queuedMessages: [{ id: "q-1", text: "next prompt", steered: false }],
  });
  assert.equal(hasParkedHeadOf(parkedResident), true);
  assert.equal(
    hasParkedHeadOf(makeResident({ awaitingBackground: true, queuedMessages: [{ id: "q-1", text: "x", steered: true }] })),
    false,
  );

  const st = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: parkedResident,
    hasParkedQueueHead: true,
  });
  assert.equal(st.pending, true, "picker keeps amber dot and dropdown hints");
  assert.equal(st.effective, "acceptEdits");
  assert.equal(st.suppressedByParkedHead, true);
  assert.equal(st.noticeKind, null, "pending bar stays hidden to avoid duplicating parked row");
  assert.equal(st.showApply, false);
  assert.equal(st.canApply, false);
});

test("effectiveActivityBanner hides the working activity bar only during an explicit local idle Turbo restart", () => {
  const workingBanner = { kind: "working", queued: 0, stalled: false };
  const restarting = makeResident({
    phase: "starting",
    permissionMode: "default",
    turbo: { on: false, wanted: true, unavailable: false, mode: "default" },
    turnStartedAt: null,
  });
  assert.equal(
    effectiveActivityBanner(workingBanner, {
      source: "agy",
      picked: "turbo",
      resident: restarting,
      turnRunning: false,
      turboRestarting: true,
    }),
    null,
    "local idle Turbo toggle hides generic working bar",
  );

  // Dequeuing a user message while Turbo is pending also puts the resident into
  // `phase: "starting"` with `queued: 0` and `turnStartedAt: null`, but
  // `turboRestarting` is false — the activity bar (and Stop button) must stay visible.
  assert.equal(
    effectiveActivityBanner(workingBanner, {
      source: "agy",
      picked: "turbo",
      resident: restarting,
      turnRunning: false,
      turboRestarting: false,
    }),
    workingBanner,
    "message-triggered restart keeps activity bar and Stop button visible",
  );
  assert.equal(
    effectiveActivityBanner(workingBanner, {
      source: "agy",
      picked: "default",
      resident: makeResident({
        phase: "starting",
        permissionMode: "turbo",
        turbo: { on: true, wanted: false, unavailable: false, mode: "default" },
        turnStartedAt: null,
      }),
      turnRunning: false,
      turboRestarting: false,
    }),
    workingBanner,
    "message-triggered Turbo-off restart keeps activity bar visible",
  );

  // Real turn with turnStartedAt, queued message, or turnRunning keeps the activity bar even if turboRestarting was set.
  assert.equal(
    effectiveActivityBanner(workingBanner, {
      source: "agy",
      picked: "turbo",
      resident: { ...restarting, turnStartedAt: "2026-12-19T00:00:00Z" },
      turnRunning: false,
      turboRestarting: true,
    }),
    workingBanner,
  );
  assert.equal(
    effectiveActivityBanner({ kind: "working", queued: 1, stalled: false }, {
      source: "agy",
      picked: "turbo",
      resident: restarting,
      turnRunning: false,
      turboRestarting: true,
    })?.queued,
    1,
  );
  assert.equal(
    effectiveActivityBanner(workingBanner, {
      source: "claude",
      picked: "plan",
      resident: makeResident({ phase: "starting", permissionMode: "acceptEdits" }),
      turnRunning: false,
      turboRestarting: true,
    }),
    workingBanner,
  );
});

test("formatApplyFailureReason localizes 409 by refreshed session state and handles race fallback", () => {
  const base = {
    statusCode: 409,
    serverReason: "a turn is running; the new settings apply once it ends, or stop it first",
    resident: makeResident({ phase: "working" }),
    hasPendingApproval: false,
    turnRunning: false,
    canApply: false,
  };
  assert.equal(
    formatApplyFailureReason(base, t),
    "Turn in progress: takes effect on the next message after this turn ends, or stop the turn first.",
  );
  assert.equal(
    formatApplyFailureReason({ ...base, hasPendingApproval: true }, t),
    "Answer the pending question or permission request first.",
  );
  assert.equal(
    formatApplyFailureReason({ ...base, resident: makeResident({ phase: "idle", asking: true }) }, t),
    "Answer the pending question or permission request first.",
  );
  // Race: turn ended right as 409 came back and refreshed state is now idle + canApply.
  assert.equal(
    formatApplyFailureReason({ ...base, resident: makeResident({ phase: "idle" }), canApply: true }, t),
    "Could not apply just now; you can retry now.",
  );
  // Unrecognized persistent 409 reason falls back to the server message.
  assert.equal(
    formatApplyFailureReason(
      {
        ...base,
        serverReason: "the queue is held after a usage limit; the new settings apply when it moves",
        resident: makeResident({ phase: "idle" }),
        canApply: true,
      },
      t,
    ),
    "the queue is held after a usage limit; the new settings apply when it moves",
  );
  // Non-409 keeps the server message as-is.
  assert.equal(
    formatApplyFailureReason({ ...base, statusCode: 500, serverReason: "internal error" }, t),
    "internal error",
  );
  // Request timeout or network loss returns the localized retryable no-reply message.
  assert.equal(
    formatApplyFailureReason({ ...base, statusCode: null, serverReason: "TimeoutError", transportFailure: "timeout" }, t),
    "No reply received; you can retry.",
  );
  assert.equal(
    formatApplyFailureReason({ ...base, statusCode: null, serverReason: "Failed to fetch", transportFailure: "network" }, t),
    "No reply received; you can retry.",
  );
});

test("Claude CLI downgrade reports unavailable instead of pending and never offers Apply now", () => {
  for (const phase of ["idle", "working", "starting"] as const) {
    const s = permissionStatus({
      source: "claude",
      picked: "auto",
      resident: makeResident({
        phase,
        permissionMode: "default",
        requestedPermissionMode: "auto",
        background: 2,
        scheduled: 1,
      }),
    });
    assert.equal(s.effective, "default");
    assert.equal(s.picked, "auto");
    assert.equal(s.unavailable, true, `phase=${phase}`);
    assert.equal(s.pending, false, `phase=${phase}`);
    assert.equal(s.noticeKind, "claude-unavailable");
    assert.equal(s.showApply, false);
    assert.equal(s.canApply, false);
    assert.equal(s.needsConfirm, false);
  }

  // Switching the pick away from the downgraded mode returns to normal pending with Apply now.
  const repicked = permissionStatus({
    source: "claude",
    picked: "acceptEdits",
    resident: makeResident({
      phase: "idle",
      permissionMode: "default",
      requestedPermissionMode: "auto",
    }),
  });
  assert.equal(repicked.unavailable, false);
  assert.equal(repicked.pending, true);
  assert.equal(repicked.noticeKind, "claude-idle");
  assert.equal(repicked.showApply, true);
  assert.equal(repicked.canApply, true);

  // Without requestedPermissionMode (older server), keeps existing pending semantics.
  const olderServer = permissionStatus({
    source: "claude",
    picked: "auto",
    resident: makeResident({
      phase: "idle",
      permissionMode: "default",
    }),
  });
  assert.equal(olderServer.unavailable, false);
  assert.equal(olderServer.pending, true);
  assert.equal(olderServer.noticeKind, "claude-idle");
  assert.equal(olderServer.showApply, true);

  // Non-Claude engines never enter claude-unavailable.
  for (const source of ["codex", "acp", "agy"] as const) {
    const other = permissionStatus({
      source,
      picked: "auto",
      resident: makeResident({
        phase: "idle",
        permissionMode: "default",
        requestedPermissionMode: "auto",
      }),
    });
    assert.equal(other.unavailable, false, `source=${source}`);
    assert.equal(other.pending, true, `source=${source}`);
    assert.equal(other.noticeKind, "next-turn", `source=${source}`);
  }
});

test("a Claude process taken over in another mode than picked is pending with Apply now, while a downgrade stays unavailable", () => {
  // What the server publishes for a process whose own word it cannot vouch
  // for: the mode the process says it runs in, and no mode as asked for.
  const takenOver = { permissionMode: "acceptEdits" } as const;

  const idle = permissionStatus({ source: "claude", picked: "plan", resident: makeResident(takenOver) });
  assert.equal(idle.effective, "acceptEdits");
  assert.equal(idle.unavailable, false);
  assert.equal(idle.pending, true);
  assert.equal(idle.noticeKind, "claude-idle");
  assert.equal(idle.showApply, true);
  assert.equal(idle.canApply, true);
  assert.equal(idle.needsConfirm, false);
  assert.equal(
    formatPermissionNotice(idle, t),
    "Selected plan, process still running acceptEdits; restarts on the next message.",
  );

  const beside = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ ...takenOver, background: 1 }),
  });
  assert.equal(beside.noticeKind, "claude-idle-tasks");
  assert.equal(beside.canApply, true);
  assert.equal(beside.needsConfirm, true);

  const mid = permissionStatus({
    source: "claude",
    picked: "plan",
    resident: makeResident({ ...takenOver, phase: "working" }),
  });
  assert.equal(mid.noticeKind, "claude-busy");
  assert.equal(mid.showApply, true);
  assert.equal(mid.canApply, false);

  // The pick in force: nothing pending.
  const same = permissionStatus({ source: "claude", picked: "acceptEdits", resident: makeResident(takenOver) });
  assert.equal(same.noticeKind, null);

  // The server names a mode as asked for beside another in force only for the
  // CLI's own downgrade, which a restart cannot cure.
  const downgraded = permissionStatus({
    source: "claude",
    picked: "auto",
    resident: makeResident({ permissionMode: "default", requestedPermissionMode: "auto" }),
  });
  assert.equal(downgraded.noticeKind, "claude-unavailable");
  assert.equal(downgraded.showApply, false);
});

test("unavailable permission copy is translated in all four languages", () => {
  const s = permissionStatus({
    source: "claude",
    picked: "auto",
    resident: makeResident({
      phase: "idle",
      permissionMode: "default",
      requestedPermissionMode: "auto",
    }),
  });
  const translate = (dict: Record<string, string>) => (key: string, opts?: Record<string, unknown>) =>
    t(dict[key] ?? key, opts);

  assert.equal(
    formatPermissionNotice(s, t),
    "auto is not supported by the current model; process is running default. Switch models or choose another mode.",
  );
  assert.equal(
    formatPermissionNotice(s, translate(zhCN)),
    "当前模型不支持 auto，进程按 default 运行；换个模型或选别的模式",
  );
  assert.equal(
    formatPermissionNotice(s, translate(zhTW)),
    "目前模型不支援 auto，程序按 default 執行；換個模型或選別的模式",
  );
  assert.equal(
    formatPermissionNotice(s, translate(ja)),
    "現在のモデルは auto に対応していません。プロセスは default で実行中です。モデルを切り替えるか、別のモードを選択してください。",
  );
  assert.equal(zhCN.Unavailable, "当前不可用");
  assert.equal(zhTW.Unavailable, "目前無法使用");
  assert.equal(ja.Unavailable, "現在利用不可");
});

test("parked queue head suppresses the unavailable bar when a downgraded session has a queued message waiting on background tasks", () => {
  const parkedDowngraded = makeResident({
    phase: "idle",
    permissionMode: "default",
    requestedPermissionMode: "auto",
    background: 1,
    awaitingBackground: true,
    queued: 1,
    queuedMessages: [{ id: "q-1", text: "retry after switching model", steered: false }],
  });
  assert.equal(hasParkedHeadOf(parkedDowngraded), true);

  const st = permissionStatus({
    source: "claude",
    picked: "auto",
    resident: parkedDowngraded,
    hasParkedQueueHead: true,
  });
  assert.equal(st.suppressedByParkedHead, true);
  assert.equal(st.noticeKind, null, "unavailable bar stays hidden when parked queue head owns the notice");
  assert.equal(formatPermissionNotice(st, t), null);
  assert.equal(st.unavailable, false);
  assert.equal(st.pending, true);
  assert.equal(st.showApply, false);
  assert.equal(st.canApply, false);
});

test("picking default on a session downgraded to default clears unavailable without pending or restart", () => {
  const downgraded = makeResident({
    phase: "idle",
    permissionMode: "default",
    requestedPermissionMode: "auto",
  });

  // Before picking default: unavailable with effective="default".
  const before = permissionStatus({ source: "claude", picked: "auto", resident: downgraded });
  assert.equal(before.effective, "default");
  assert.equal(before.unavailable, true);
  assert.equal(before.pending, false);
  assert.equal(before.noticeKind, "claude-unavailable");

  // Once the user picks default, effective === picked so bar and hints disappear without restarting.
  const after = permissionStatus({ source: "claude", picked: "default", resident: downgraded });
  assert.equal(after.effective, "default");
  assert.equal(after.picked, "default");
  assert.equal(after.unavailable, false);
  assert.equal(after.pending, false);
  assert.equal(after.noticeKind, null);
  assert.equal(after.showApply, false);
  assert.equal(after.canApply, false);

  // An API-stored default running on a default process reports neither pending nor unavailable.
  const storedDefault = permissionStatus({
    source: "claude",
    picked: "default",
    resident: makeResident({ phase: "idle", permissionMode: "default" }),
  });
  assert.equal(storedDefault.effective, "default");
  assert.equal(storedDefault.picked, "default");
  assert.equal(storedDefault.unavailable, false);
  assert.equal(storedDefault.pending, false);
  assert.equal(storedDefault.noticeKind, null);
});
