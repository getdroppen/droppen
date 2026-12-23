/**
 * `/api/schedules` and the older `/api/scheduled-tasks` over it, as a device
 * answers them: one store behind both, so what one route changes the other
 * shows. `schedulesRoute` makes it a device from before the first of them
 * (`absent`), one that refuses it, or one that fails.
 */
import type { paths } from "@/api/schema";
import { createClock } from "./datasets/common";
import {
  nextRunOf,
  scheduledTaskOf,
  scheduleOfTask,
  type Schedule,
  type ScheduleList,
  type ScheduleRun,
} from "./datasets/schedules";
import type { TypedRouter } from "./typed-router";

export interface ScheduleState {
  schedules: ScheduleList;
  /** Every schedule's runs, newest first. */
  scheduleRuns: Map<string, ScheduleRun[]>;
  /** How `/api/schedules` answers when it does not simply answer. */
  schedulesRoute?: "absent" | "error" | "forbidden";
}

const NOT_FOUND = { error: "schedule not found" };

export function registerScheduleRoutes(router: TypedRouter<paths>, state: ScheduleState, newId: (prefix: string) => string): void {
  const find = (id: string) => state.schedules.schedules.find((s) => s.id === id);
  const put = (schedules: Schedule[]) => {
    state.schedules = { ...state.schedules, schedules, total: schedules.length };
  };
  const replace = (changed: Schedule) => {
    put(state.schedules.schedules.map((s) => (s.id === changed.id ? changed : s)));
    return changed;
  };
  const remove = (id: string) => {
    const known = Boolean(find(id)) || state.schedules.unsupported.some((s) => s.id === id);
    state.schedules = { ...state.schedules, unsupported: state.schedules.unsupported.filter((s) => s.id !== id) };
    put(state.schedules.schedules.filter((s) => s.id !== id));
    return known;
  };
  const switched = (schedule: Schedule, enabled: boolean): Schedule => ({
    ...schedule,
    state: enabled ? "active" : "paused",
    nextRunAt: !enabled ? null : "cron" in schedule.trigger ? nextRunOf(schedule.trigger.cron, Date.now()) : schedule.trigger.at,
    updatedAt: new Date().toISOString(),
  });

  // Raw: a device from before the route, or one that fails, answers what the route does not document.
  router.onRaw("get", "/api/schedules", () => {
    switch (state.schedulesRoute) {
      case "absent":
        return Response.json({ error: "not_found" }, { status: 404 });
      case "forbidden":
        return Response.json({ error: "limited_device" }, { status: 403 });
      case "error":
        return Response.json({ error: "the schedules could not be read" }, { status: 500 });
      default:
        return Response.json(state.schedules satisfies ScheduleList);
    }
  });

  router.on("post", "/api/schedules", ({ body, reply }) => {
    const { trigger } = body;
    if ("at" in trigger && Date.parse(trigger.at) <= Date.now()) return reply(400, { error: "that time has already passed" });
    const now = new Date().toISOString();
    const made: Schedule = {
      id: newId("sched-preview"),
      name: body.name?.trim() || `schedule ${state.schedules.schedules.length + 1}`,
      state: "active",
      trigger,
      action: body.action,
      createdAt: now,
      updatedAt: now,
      createdBy: null,
      expiresAt: body.expiresAt ?? null,
      finishedAt: null,
      jitterSeconds: body.jitterSeconds ?? 0,
      lastRun: null,
      legacyStart: false,
      maxRuns: body.maxRuns ?? null,
      missed: body.missed ?? ("at" in trigger ? "run_once" : "skip"),
      nextRunAt: null,
      notifyOnFailure: body.notifyOnFailure ?? null,
      overlap: body.overlap ?? "skip",
      problem: null,
      runCount: 0,
      approval: null,
    };
    const placed = switched(made, body.enabled ?? true);
    put([...state.schedules.schedules, placed]);
    return placed;
  });

  router.on("patch", "/api/schedules/{id}", ({ params, body, reply }) => {
    const existing = find(params.id);
    if (!existing) return reply(404, NOT_FOUND);
    if (body.enabled && existing.state === "needs_approval") {
      return reply(409, { error: "this schedule waits for approval" });
    }
    // As the device reads them: `""` and `0` clear, and what is absent stays.
    const changed: Schedule = {
      ...existing,
      name: body.name?.trim() || existing.name,
      trigger: body.trigger ?? existing.trigger,
      action: body.action ?? existing.action,
      missed: body.missed ?? existing.missed,
      overlap: body.overlap ?? existing.overlap,
      jitterSeconds: body.jitterSeconds ?? existing.jitterSeconds,
      expiresAt: body.expiresAt === undefined ? existing.expiresAt : body.expiresAt || null,
      maxRuns: body.maxRuns === undefined ? existing.maxRuns : body.maxRuns || null,
      ...(body.notifyOnFailure === undefined ? {} : { notifyOnFailure: body.notifyOnFailure || null }),
      updatedAt: new Date().toISOString(),
    };
    // Switching off changes only one that is on: what waits for approval goes on waiting.
    if (!body.enabled && existing.state !== "active") return replace(changed);
    return replace(switched(changed, body.enabled ?? true));
  });

  router.on("delete", "/api/schedules/{id}", ({ params, reply }) =>
    remove(params.id) ? { accepted: true } : reply(404, NOT_FOUND),
  );

  router.on("post", "/api/schedules/{id}/approve", ({ params, body, reply }) => {
    const existing = find(params.id);
    if (!existing) return reply(404, NOT_FOUND);
    if (existing.updatedAt !== body.updatedAt) {
      return reply(409, { error: "this schedule changed since you read it; look at it again before you approve it" });
    }
    return { run: "scheduled" as const, schedule: replace({ ...switched(existing, true), approval: null }) };
  });

  router.on("get", "/api/schedules/{id}/runs", ({ params, query, reply }) => {
    if (!find(params.id)) return reply(404, NOT_FOUND);
    const before = query.before ? Date.parse(query.before) : Number.POSITIVE_INFINITY;
    const runs = (state.scheduleRuns.get(params.id) ?? []).filter((r) => Date.parse(r.firedAt) < before);
    return { runs: runs.slice(0, Number(query.limit ?? 20)) };
  });

  router.on("post", "/api/schedules/{id}/run", ({ params, reply }) => {
    const existing = find(params.id);
    if (!existing) return reply(404, NOT_FOUND);
    if (existing.state === "needs_approval") return reply(409, { error: "this schedule waits for approval" });
    const now = new Date().toISOString();
    const sends = existing.action.kind === "send_message";
    const made: ScheduleRun = {
      runId: newId("run-preview"),
      scheduleId: existing.id,
      scheduledFor: now,
      firedAt: now,
      lateByMs: 0,
      trigger: "manual",
      status: sends ? "delivered" : "started",
      sessionRef: existing.action.kind === "send_message" ? existing.action.target : "claude/sess-checkout-retry",
      outcome: null,
      finishedAt: null,
      durationMs: null,
      archive: null,
      archiveError: null,
      error: null,
      warning: null,
      qid: null,
    };
    state.scheduleRuns.set(existing.id, [made, ...(state.scheduleRuns.get(existing.id) ?? [])]);
    replace({ ...existing, lastRun: made, runCount: existing.runCount + 1 });
    return made;
  });

  router.on("get", "/api/scheduled-tasks", () => ({
    tasks: state.schedules.schedules.map(scheduledTaskOf).filter((task) => task !== null),
  }));

  router.on("post", "/api/scheduled-tasks", ({ body }) => {
    const made = scheduleOfTask(newId("sched-preview"), body, createClock());
    put([...state.schedules.schedules, made]);
    return scheduledTaskOf(made)!;
  });

  router.on("patch", "/api/scheduled-tasks/{id}", ({ params, body, reply }) => {
    const existing = find(params.id);
    if (!existing || !scheduledTaskOf(existing) || existing.action.kind !== "start_session") {
      return reply(404, { error: "scheduled_task_not_found" });
    }
    const { action } = existing;
    const trigger = body.expr !== undefined ? { cron: body.expr } : existing.trigger;
    const changed: Schedule = {
      ...existing,
      name: body.name ?? existing.name,
      trigger,
      overlap: body.skipIfBusy === undefined ? existing.overlap : body.skipIfBusy ? "skip" : "allow",
      action: {
        ...action,
        source: body.source ?? action.source,
        cwd: body.cwd ?? action.cwd,
        prompt: body.prompt ?? action.prompt,
        ...(body.model !== undefined ? { model: body.model || null } : {}),
        ...(body.effort !== undefined ? { effort: body.effort || null } : {}),
        ...(body.permission !== undefined ? { permission: body.permission || null } : {}),
      },
    };
    const enabled = body.enabled ?? existing.state === "active";
    return scheduledTaskOf(replace(switched(changed, enabled)))!;
  });

  router.on("delete", "/api/scheduled-tasks/{id}", ({ params, reply }) =>
    remove(params.id) ? { accepted: true } : reply(404, { error: "scheduled_task_not_found" }),
  );
}
