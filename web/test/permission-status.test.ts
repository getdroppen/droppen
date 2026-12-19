import assert from "node:assert/strict";
import test from "node:test";
import {
  formatApplyConfirmMessage,
  formatApplyDisabledReason,
  formatPermissionNotice,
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
