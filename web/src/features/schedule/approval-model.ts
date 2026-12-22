/*
 * Data fetching, classification, diffing and untrusted-text sanitization for
 * schedules waiting for human approval (`GET /api/schedules`,
 * `POST /api/schedules/{id}/approve`).
 */
import { useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { ApiError, errorText, hostRefusalText } from "@/api/errors";
import { describeCron } from "@/features/schedule/cron-model";
import { PERMISSION_OPTIONS } from "@/features/sessions/composer-controls";
import { DANGER_PERMISSIONS, TURBO_PERMISSION } from "@/features/sessions/permission-status";
import { useApi, useMachine, useMachineInfo } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { mq } from "@/lib/machines/query";
import { PROVIDER_NAME } from "@/lib/provider-name";

export type Schedule = components["schemas"]["Schedule"];
export type ScheduleAction = components["schemas"]["ScheduleAction"];
export type ScheduleApproval = NonNullable<components["schemas"]["ScheduleApproval"]>;
export type ScheduleApproved = components["schemas"]["ScheduleApproved"];
export type ScheduleApprovedRun = components["schemas"]["ScheduleApprovedRun"];
export type ScheduleTrigger = components["schemas"]["ScheduleTrigger"];
export type Source = components["schemas"]["Source"];

/** A schedule whose action this web version knows how to inspect and approve. */
export type StartSessionSchedule = Schedule & {
  action: ScheduleAction & { kind: "start_session" };
};

/**
 * Narrow `schedule` to one whose action this version understands (`start_session`).
 * Newer server versions may introduce additional action kinds without `source`,
 * `cwd`, or `prompt`; callers narrow once here before reading any action field.
 */
export function asStartSessionSchedule(schedule: Schedule): StartSessionSchedule | null {
  const action = schedule.action as { kind?: unknown } | null | undefined;
  if (!action || action.kind !== "start_session") return null;
  return schedule as StartSessionSchedule;
}

export const schedulesKey = (machine: MachineKey) => mq(machine, "schedules");

/** Known Antigravity permission modes (`crates/droppen-provider-agy/src/models.rs`). */
const AGY_KNOWN_PERMISSIONS: readonly string[] = ["accept-edits", "auto", "plan", "default", TURBO_PERMISSION];

const WEEKDAY_KEYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

const SESSION_REF_RE = /^(claude|codex|acp|agy)\/([^\s/]+)$/;

export type SchedulesQueryResult =
  | { status: "ok"; schedules: Schedule[] }
  | { status: "unsupported" }
  | { status: "forbidden"; message: string }
  | { status: "offline"; message: string }
  | { status: "error"; message: string };

export type ApiFailureKind = "conflict" | "forbidden" | "not_found" | "offline" | "error";

export interface ClassifiedFailure {
  kind: ApiFailureKind;
  message: string;
}

type TranslateFn = (key: string, opts?: Record<string, unknown>) => string;

function isOfflineErrorBody(body: unknown): boolean {
  if (!body || typeof body !== "object") return false;
  const code = (body as { error?: unknown }).error;
  return code === "machine_offline";
}

function isNetworkError(err: unknown): boolean {
  if (err instanceof TypeError) return true;
  if (err instanceof Error) {
    return /offline|network|failed to fetch|load failed|connection refused|unreachable/i.test(err.message);
  }
  return false;
}

/** Classify a response error or thrown exception into actionable UI categories. */
export function classifyScheduleFailure(
  status: number | null,
  body: unknown,
  t: TranslateFn,
  thrown?: unknown,
): ClassifiedFailure {
  if (status === 409) {
    return {
      kind: "conflict",
      message: body ? errorText(new ApiError(body)) : t("this schedule changed since you read it; look at it again before approving"),
    };
  }
  if (status === 403) {
    const apiErr = new ApiError(body);
    const hostMsg = hostRefusalText(apiErr.code, apiErr.body);
    const detail = hostMsg ?? apiErr.hint ?? (apiErr.code !== "request failed" ? apiErr.code : null);
    return {
      kind: "forbidden",
      message: detail
        ? t("you do not have permission to approve schedules on this device: {{reason}}", { reason: detail })
        : t("you do not have permission to approve schedules on this device"),
    };
  }
  if (status === 404) {
    return {
      kind: "not_found",
      message: t("this schedule no longer exists"),
    };
  }
  if (status === 503 || isOfflineErrorBody(body) || (status === null && isNetworkError(thrown))) {
    const detail = body ? errorText(new ApiError(body)) : null;
    return {
      kind: "offline",
      message: detail && detail !== "machine_offline" && detail !== "request failed"
        ? detail
        : t("this device is offline; reconnect to review and approve schedules"),
    };
  }
  if (body) {
    return { kind: "error", message: errorText(new ApiError(body)) };
  }
  return {
    kind: "error",
    message: thrown ? errorText(thrown) : t("could not reach this device"),
  };
}

/** Fetch schedules from `GET /api/schedules` on the active device. */
export function useSchedules() {
  const api = useApi();
  const machine = useMachine();
  const machineInfo = useMachineInfo();
  const { t } = useTranslation();

  return useQuery<SchedulesQueryResult>({
    queryKey: schedulesKey(machine),
    queryFn: async () => {
      if (machineInfo.state === "offline") {
        return {
          status: "offline",
          message: t("this device is offline; reconnect to review and approve schedules"),
        };
      }
      try {
        const res = await api.GET("/api/schedules");
        if (res.response.status === 404) {
          return { status: "unsupported" };
        }
        if (res.response.status === 403) {
          const failure = classifyScheduleFailure(403, res.error, t);
          return { status: "forbidden", message: failure.message };
        }
        if (res.response.status === 503 || isOfflineErrorBody(res.error)) {
          const failure = classifyScheduleFailure(res.response.status, res.error, t);
          return { status: "offline", message: failure.message };
        }
        if (!res.data) {
          const failure = classifyScheduleFailure(res.response.status, res.error, t);
          return { status: "error", message: failure.message };
        }
        if (!Array.isArray(res.data.schedules)) {
          return { status: "unsupported" };
        }
        return { status: "ok", schedules: res.data.schedules };
      } catch (err) {
        const failure = classifyScheduleFailure(null, null, t, err);
        if (failure.kind === "offline") {
          return { status: "offline", message: failure.message };
        }
        return { status: "error", message: failure.message };
      }
    },
    staleTime: 15_000,
  });
}

/** Return only schedules currently waiting for human approval. */
export function pendingApprovalSchedules(schedules: readonly Schedule[] | undefined): Schedule[] {
  return (schedules ?? []).filter((schedule) => schedule.state === "needs_approval");
}

/** Parse `<source>/<id>` for a clickable session link, or `null` for non-session refs. */
export function parseScheduleSessionRef(ref: string | null | undefined): { source: Source; id: string } | null {
  if (!ref) return null;
  const match = SESSION_REF_RE.exec(ref.trim());
  if (!match) return null;
  return { source: match[1] as Source, id: match[2]! };
}

export type PermissionKind = "dangerous" | "unknown" | "cli_default" | "safe";

/** Classify a schedule's permission mode using the same rules as the server. */
export function classifyPermission(
  source: Source,
  permission: string | null | undefined,
  legacyStart: boolean,
): PermissionKind {
  const trimmed = permission?.trim() ?? "";
  if (trimmed === "") {
    return legacyStart ? "cli_default" : "safe";
  }
  if (DANGER_PERMISSIONS.has(trimmed)) {
    return "dangerous";
  }
  if (source === "claude") {
    return PERMISSION_OPTIONS.claude.includes(trimmed) ? "safe" : "unknown";
  }
  if (source === "codex") {
    return PERMISSION_OPTIONS.codex.includes(trimmed) ? "safe" : "unknown";
  }
  if (source === "agy") {
    return AGY_KNOWN_PERMISSIONS.includes(trimmed) ? "safe" : "unknown";
  }
  // ACP agent modes are agent-defined and unknown to Droppen.
  return "unknown";
}

export function sourceDisplayName(source: Source, acpAgent?: string | null): string {
  if (source === "acp") {
    return acpAgent ? `ACP (${acpAgent})` : "ACP";
  }
  return PROVIDER_NAME[source];
}

export type TextSegment =
  | { kind: "text"; value: string }
  | { kind: "control"; code: string; raw: string };

function isVisibleControlCodePoint(cp: number, multiline: boolean): boolean {
  if (multiline && (cp === 0x0a || cp === 0x09)) return false;
  if (cp <= 0x1f || cp === 0x7f || (cp >= 0x80 && cp <= 0x9f)) return true;
  if (cp === 0x00ad || cp === 0x034f || cp === 0x061c || cp === 0x180e || cp === 0xfeff) return true;
  if (cp >= 0x200b && cp <= 0x200f) return true;
  if (cp >= 0x2028 && cp <= 0x202e) return true;
  if (cp >= 0x2060 && cp <= 0x2069) return true;
  if (cp >= 0xe0000 && cp <= 0xe007f) return true;
  return false;
}

function formatCodePoint(cp: number): string {
  return `U+${cp.toString(16).toUpperCase().padStart(4, "0")}`;
}

/**
 * Split session-supplied untrusted text into plain text runs and explicit
 * markers for zero-width, BiDi override, and control characters so hidden
 * characters cannot disguise content.
 */
export function tokenizeUntrustedText(
  input: string,
  options: { multiline?: boolean } = {},
): TextSegment[] {
  const multiline = options.multiline ?? false;
  const normalized = multiline ? input.replace(/\r\n/g, "\n") : input;
  const segments: TextSegment[] = [];
  let buffer = "";

  for (const ch of normalized) {
    const cp = ch.codePointAt(0);
    if (cp !== undefined && isVisibleControlCodePoint(cp, multiline)) {
      if (buffer.length > 0) {
        segments.push({ kind: "text", value: buffer });
        buffer = "";
      }
      segments.push({ kind: "control", code: formatCodePoint(cp), raw: ch });
    } else {
      buffer += ch;
    }
  }
  if (buffer.length > 0) {
    segments.push({ kind: "text", value: buffer });
  }
  return segments;
}

/** Count lines and Unicode code points in a prompt without truncating it. */
export function countPromptStats(prompt: string): { lines: number; chars: number } {
  const normalized = prompt.replace(/\r\n/g, "\n");
  const chars = [...normalized].length;
  const lines = normalized.length === 0 ? 0 : normalized.split("\n").length;
  return { lines, chars };
}

function hhmm(hour: number, minute: number): string {
  return `${String(hour).padStart(2, "0")}:${String(minute).padStart(2, "0")}`;
}

/** Format an ISO-8601 timestamp dynamically in the user's locale. */
export function formatScheduleDateTime(iso: string | null | undefined, lang?: string): string {
  if (!iso) return "";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const locale = lang && lang !== "auto" ? lang : undefined;
  try {
    return new Intl.DateTimeFormat(locale, {
      year: "numeric",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    }).format(date);
  } catch {
    return new Intl.DateTimeFormat("en", {
      year: "numeric",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    }).format(date);
  }
}

/** Format a cron expression or one-shot timestamp into human-readable text. */
export function formatTriggerSummary(
  trigger: ScheduleTrigger,
  t: TranslateFn,
  lang?: string,
): string {
  if ("at" in trigger) {
    return t("once on {{when}}", { when: formatScheduleDateTime(trigger.at, lang) });
  }
  const described = describeCron(trigger.cron);
  if (!described) return trigger.cron;
  switch (described.kind) {
    case "everyMinute":
      return t("every minute");
    case "everyNMinutes":
      return t("every {{n}} minutes", { n: described.n });
    case "hourly":
      return t("every hour at :{{minute}}", { minute: String(described.minute).padStart(2, "0") });
    case "everyNHours":
      return t("every {{n}} hours, at :{{minute}}", {
        n: described.n,
        minute: String(described.minute).padStart(2, "0"),
      });
    case "daily":
      return t("every day at {{time}}", { time: hhmm(described.hour, described.minute) });
    case "weekly":
      return t("every {{weekday}} at {{time}}", {
        weekday: t(WEEKDAY_KEYS[described.weekday] ?? ""),
        time: hhmm(described.hour, described.minute),
      });
    default:
      return t("a custom schedule");
  }
}

/** Format a schedule's end condition in plain language. */
export function formatEndCondition(schedule: Schedule, t: TranslateFn, lang?: string): string {
  if ("at" in schedule.trigger) {
    return t("runs once");
  }
  const parts: string[] = [];
  if (schedule.expiresAt) {
    parts.push(t("until {{when}}", { when: formatScheduleDateTime(schedule.expiresAt, lang) }));
  }
  if (schedule.maxRuns != null) {
    parts.push(
      schedule.runCount > 0
        ? t("up to {{max}} runs ({{done}} done)", { max: schedule.maxRuns, done: schedule.runCount })
        : t("up to {{max}} runs", { max: schedule.maxRuns }),
    );
  }
  return parts.length > 0 ? parts.join(" · ") : t("no end condition");
}

/** Translate `approval.changed` tokens into human-readable labels. */
export function formatChangedReasons(changed: readonly string[], t: TranslateFn): string[] {
  const labels: string[] = [];
  let restartingAdded = false;
  for (const field of changed) {
    let label: string;
    switch (field) {
      case "created":
        label = t("new schedule");
        break;
      case "state":
      case "runCount":
        if (restartingAdded) continue;
        restartingAdded = true;
        label = t("finished and restarting");
        break;
      case "name":
        label = t("task name");
        break;
      case "source":
        label = t("CLI");
        break;
      case "acpAgent":
        label = t("ACP agent");
        break;
      case "cwd":
        label = t("working directory");
        break;
      case "prompt":
        label = t("prompt");
        break;
      case "account":
        label = t("account");
        break;
      case "permission":
        label = t("permission");
        break;
      case "trigger":
        label = t("schedule");
        break;
      case "expiresAt":
        label = t("end time");
        break;
      case "maxRuns":
        label = t("run limit");
        break;
      case "action":
        label = t("action");
        break;
      default:
        label = field;
        break;
    }
    if (!labels.includes(label)) {
      labels.push(label);
    }
  }
  return labels;
}

export type ScheduleDiffField =
  | "name"
  | "action"
  | "source"
  | "acpAgent"
  | "account"
  | "model"
  | "effort"
  | "permission"
  | "cwd"
  | "prompt"
  | "title"
  | "reportTo"
  | "trigger"
  | "expiresAt"
  | "maxRuns"
  | "missed"
  | "overlap"
  | "afterRun"
  | "statusReceipts";

function sameTrigger(a: ScheduleTrigger, b: ScheduleTrigger): boolean {
  if ("cron" in a && "cron" in b) return a.cron === b.cron;
  if ("at" in a && "at" in b) return a.at === b.at;
  return false;
}

/** Identify which user-visible fields changed between two snapshots of a schedule (e.g. after 409). */
export function diffSchedules(before: Schedule, after: Schedule): ScheduleDiffField[] {
  const diff: ScheduleDiffField[] = [];
  if (before.name !== after.name) diff.push("name");
  const beforeKnown = asStartSessionSchedule(before);
  const afterKnown = asStartSessionSchedule(after);
  if (beforeKnown && afterKnown) {
    if (beforeKnown.action.source !== afterKnown.action.source) diff.push("source");
    if ((beforeKnown.action.acpAgent ?? null) !== (afterKnown.action.acpAgent ?? null)) diff.push("acpAgent");
    if ((beforeKnown.action.account ?? null) !== (afterKnown.action.account ?? null)) diff.push("account");
    if ((beforeKnown.action.model ?? null) !== (afterKnown.action.model ?? null)) diff.push("model");
    if ((beforeKnown.action.effort ?? null) !== (afterKnown.action.effort ?? null)) diff.push("effort");
    if ((beforeKnown.action.permission ?? null) !== (afterKnown.action.permission ?? null)) diff.push("permission");
    if (beforeKnown.action.cwd !== afterKnown.action.cwd) diff.push("cwd");
    if (beforeKnown.action.prompt !== afterKnown.action.prompt) diff.push("prompt");
    if ((beforeKnown.action.title ?? null) !== (afterKnown.action.title ?? null)) diff.push("title");
    if ((beforeKnown.action.reportTo ?? null) !== (afterKnown.action.reportTo ?? null)) diff.push("reportTo");
    if ((beforeKnown.action.afterRun ?? "keep") !== (afterKnown.action.afterRun ?? "keep")) diff.push("afterRun");
    if ((beforeKnown.action.statusReceipts ?? true) !== (afterKnown.action.statusReceipts ?? true)) {
      diff.push("statusReceipts");
    }
  } else if (JSON.stringify(before.action) !== JSON.stringify(after.action)) {
    diff.push("action");
  }
  if (!sameTrigger(before.trigger, after.trigger)) diff.push("trigger");
  if (before.expiresAt !== after.expiresAt) diff.push("expiresAt");
  if (before.maxRuns !== after.maxRuns) diff.push("maxRuns");
  if (before.missed !== after.missed) diff.push("missed");
  if (before.overlap !== after.overlap) diff.push("overlap");
  return diff;
}

/** Human-readable label for a diff field shown after a 409 refresh. */
export function formatDiffField(field: ScheduleDiffField, t: TranslateFn): string {
  switch (field) {
    case "name":
      return t("task name");
    case "action":
      return t("action");
    case "source":
      return t("CLI");
    case "acpAgent":
      return t("ACP agent");
    case "account":
      return t("account");
    case "model":
      return t("model");
    case "effort":
      return t("effort");
    case "permission":
      return t("permission");
    case "cwd":
      return t("working directory");
    case "prompt":
      return t("prompt");
    case "title":
      return t("session title");
    case "reportTo":
      return t("report to");
    case "trigger":
      return t("schedule");
    case "expiresAt":
      return t("end time");
    case "maxRuns":
      return t("run limit");
    case "missed":
      return t("missed run rule");
    case "overlap":
      return t("overlap rule");
    case "afterRun":
      return t("after run");
    case "statusReceipts":
      return t("status receipts");
  }
}

/** Human-readable result banner shown after approving a schedule. */
export function formatApprovalOutcome(
  approved: ScheduleApproved,
  t: TranslateFn,
  lang?: string,
): string {
  const { run, schedule } = approved;
  switch (run) {
    case "scheduled":
      return schedule.nextRunAt
        ? t("Approved — scheduled (next: {{when}})", {
            when: formatScheduleDateTime(schedule.nextRunAt, lang),
          })
        : t("Approved — scheduled");
    case "now":
      return t("Approved — running now");
    case "missed":
      return t("Approved — time already passed, will not run");
    case "never":
      return t("Approved — will not run again");
  }
}
