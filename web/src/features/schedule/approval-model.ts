/*
 * Data fetching, narrowing, classification, diffing and untrusted-text
 * sanitization for schedules (`GET /api/schedules`) and for the ones waiting
 * for human approval (`POST /api/schedules/{id}/approve`).
 */
import { useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { ApiError, errorText, hostRefusalText } from "@/api/errors";
import { PERMISSION_OPTIONS } from "@/features/sessions/composer-controls";
import { DANGER_PERMISSIONS, TURBO_PERMISSION } from "@/features/sessions/permission-status";
import { useApi, useMachine, useMachineInfo } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { PROVIDER_NAME } from "@/lib/provider-name";
import { formatCronSummary } from "./cron-format";

export type Schedule = components["schemas"]["Schedule"];
export type ScheduleAction = components["schemas"]["ScheduleAction"];
export type ScheduleApproval = NonNullable<components["schemas"]["ScheduleApproval"]>;
export type ScheduleApproved = components["schemas"]["ScheduleApproved"];
export type ScheduleApprovedRun = components["schemas"]["ScheduleApprovedRun"];
export type ScheduleTrigger = components["schemas"]["ScheduleTrigger"];
export type Source = components["schemas"]["Source"];
export type UnsupportedSchedule = components["schemas"]["UnsupportedSchedule"];

export { schedulesKey } from "./schedule-support";

/**
 * Known schedulable permissions per provider — kept in sync with the server's
 * `Models::permission_is_known` implementations (Claude deliberately omits
 * interactive `default` for unattended schedules).
 */
const CLAUDE_KNOWN_PERMISSIONS: readonly string[] = PERMISSION_OPTIONS.claude.filter((p) => p !== "default");
const AGY_KNOWN_PERMISSIONS: readonly string[] = ["accept-edits", "auto", "plan", "default", TURBO_PERMISSION];
const DANGER_PERMISSIONS_LOWER = new Set([...DANGER_PERMISSIONS].map((p) => p.toLowerCase()));

const KNOWN_STATES = new Set<string>(["active", "paused", "completed", "expired", "needs_approval"]);
const KNOWN_SOURCES = new Set<string>(["claude", "codex", "agy", "acp"]);
const KNOWN_MISSED = new Set<string>(["skip", "run_once"]);
const KNOWN_OVERLAP = new Set<string>(["skip", "allow"]);
const KNOWN_AFTER_RUN = new Set<string>(["keep", "archive"]);
const KNOWN_START_SESSION_ACTION_KEYS = new Set<string>([
  "kind",
  "source",
  "acpAgent",
  "account",
  "model",
  "effort",
  "permission",
  "cwd",
  "prompt",
  "title",
  "reportTo",
  "statusReceipts",
  "afterRun",
]);

const KNOWN_IF_BUSY = new Set<string>(["queue", "skip"]);
const KNOWN_SEND_MESSAGE_ACTION_KEYS = new Set<string>(["kind", "target", "message", "ifBusy"]);

/** Matches server `schedule/timing.rs`: 5 min grace, 24h catch-up window. */
const LATE_GRACE_MS = 5 * 60_000;
const CATCH_UP_WINDOW_MS = 24 * 3_600_000;

const SESSION_REF_RE = /^(claude|codex|acp|agy)\/([^\s/]+)$/;

/** A schedule whose trigger, source, and action fields this web version understands. */
export type StartSessionSchedule = Schedule & {
  action: ScheduleAction & { kind: "start_session" };
};

function isKnownTrigger(trigger: unknown): trigger is ScheduleTrigger {
  if (!trigger || typeof trigger !== "object" || Array.isArray(trigger)) return false;
  const keys = Object.keys(trigger as Record<string, unknown>);
  if (keys.length !== 1) return false;
  const key = keys[0];
  const value = (trigger as Record<string, unknown>)[key!];
  return (key === "cron" || key === "at") && typeof value === "string";
}

/**
 * Narrow `schedule` to one whose trigger, source, and action this version fully
 * understands (`start_session`, known trigger/source, no unknown action fields).
 * Newer server versions may introduce additional action kinds, trigger kinds,
 * sources, or action fields; callers narrow once here before reading any field.
 */
export function asStartSessionSchedule(schedule: Schedule): StartSessionSchedule | null {
  if (!isKnownTrigger(schedule.trigger)) return null;
  if (typeof schedule.missed !== "string" || !KNOWN_MISSED.has(schedule.missed)) return null;
  if (typeof schedule.overlap !== "string" || !KNOWN_OVERLAP.has(schedule.overlap)) return null;
  const action = schedule.action as Record<string, unknown> | null | undefined;
  if (!action || typeof action !== "object" || Array.isArray(action)) return null;
  if (action.kind !== "start_session") return null;
  if (typeof action.source !== "string" || !KNOWN_SOURCES.has(action.source)) return null;
  if (typeof action.cwd !== "string" || typeof action.prompt !== "string") return null;
  if (
    action.afterRun !== undefined &&
    action.afterRun !== null &&
    (typeof action.afterRun !== "string" || !KNOWN_AFTER_RUN.has(action.afterRun))
  ) {
    return null;
  }
  for (const [key, value] of Object.entries(action)) {
    // Per server compat rules, unknown fields whose value is `null` are unused and safe to ignore.
    if (value !== undefined && value !== null && !KNOWN_START_SESSION_ACTION_KEYS.has(key)) {
      return null;
    }
  }
  return schedule as StartSessionSchedule;
}

/** A schedule that sends a message to a session, all of whose fields this web version understands. */
export type SendMessageSchedule = Schedule & {
  action: ScheduleAction & { kind: "send_message" };
};

/** As {@link asStartSessionSchedule}, for the ones that send a message. */
export function asSendMessageSchedule(schedule: Schedule): SendMessageSchedule | null {
  if (!isKnownTrigger(schedule.trigger)) return null;
  if (typeof schedule.missed !== "string" || !KNOWN_MISSED.has(schedule.missed)) return null;
  const action = schedule.action as Record<string, unknown> | null | undefined;
  if (!action || typeof action !== "object" || action.kind !== "send_message") return null;
  if (typeof action.target !== "string" || typeof action.message !== "string") return null;
  if (action.ifBusy != null && (typeof action.ifBusy !== "string" || !KNOWN_IF_BUSY.has(action.ifBusy))) return null;
  for (const [key, value] of Object.entries(action)) {
    if (value !== undefined && value !== null && !KNOWN_SEND_MESSAGE_ACTION_KEYS.has(key)) return null;
  }
  return schedule as SendMessageSchedule;
}

/** The schedule, once its state and everything it does are known here; null for one a newer server wrote. */
export function readSchedule(schedule: Schedule): StartSessionSchedule | SendMessageSchedule | null {
  if (!KNOWN_STATES.has(schedule.state)) return null;
  return asStartSessionSchedule(schedule) ?? asSendMessageSchedule(schedule);
}

/** Whether a schedule's `expiresAt` end time has already passed (server will mark it expired on approve). */
export function isScheduleExpired(schedule: Schedule, nowMs: number = Date.now()): boolean {
  if (!schedule.expiresAt) return false;
  const expiresMs = Date.parse(schedule.expiresAt);
  if (Number.isNaN(expiresMs)) return false;
  return expiresMs <= nowMs;
}

export type SchedulesQueryResult =
  | {
      status: "ok";
      schedules: Schedule[];
      /** What the device itself cannot read (a newer version wrote it): listed, and only ever deleted. */
      unsupported: UnsupportedSchedule[];
    }
  /** The device has no `/api/schedules`: it predates it. */
  | { status: "unsupported" }
  | { status: "forbidden"; message: string }
  | { status: "offline"; message: string }
  | { status: "error"; message: string };

export type ApiFailureKind = "conflict" | "forbidden" | "not_found" | "offline" | "error";

export interface ClassifiedFailure {
  kind: ApiFailureKind;
  message: string;
}

export type TranslateFn = (key: string, opts?: Record<string, unknown>) => string;

/** What was being done when it failed: a refusal says which right is missing. */
export type ScheduleRequest = "approve" | "delete" | "list" | "change" | "run";

function forbiddenText(action: ScheduleRequest, t: TranslateFn): string {
  switch (action) {
    case "delete":
      return t("you do not have permission to delete schedules on this device");
    case "list":
      return t("you do not have permission to see schedules on this device");
    case "change":
      return t("you do not have permission to change schedules on this device");
    case "run":
      return t("you do not have permission to run schedules on this device");
    default:
      return t("you do not have permission to approve schedules on this device");
  }
}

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

function offlineText(action: ScheduleRequest, t: TranslateFn): string {
  return action === "approve"
    ? t("this device is offline; reconnect to review and approve schedules")
    : t("this device is offline; try again once it is back");
}

/** Classify a response error or thrown exception into actionable UI categories. */
export function classifyScheduleFailure(
  status: number | null,
  body: unknown,
  t: TranslateFn,
  thrown?: unknown,
  action: ScheduleRequest = "approve",
): ClassifiedFailure {
  if (status === 409) {
    return {
      kind: "conflict",
      message: body
        ? errorText(new ApiError(body))
        : t("this schedule changed since you read it; look at it again before approving"),
    };
  }
  if (status === 403) {
    const apiErr = new ApiError(body);
    const hostMsg = hostRefusalText(apiErr.code, apiErr.body);
    const detail = hostMsg ?? apiErr.hint ?? (apiErr.code !== "request failed" ? apiErr.code : null);
    const said = forbiddenText(action, t);
    return {
      kind: "forbidden",
      message: detail ? t("{{said}}: {{reason}}", { said, reason: detail }) : said,
    };
  }
  if (status === 404) {
    // The same answer for a session the task names, which it says by.
    const session = /^target session not found/.test(new ApiError(body).code);
    return {
      kind: "not_found",
      message: session ? t("a session this task sends to is no longer there") : t("this schedule no longer exists"),
    };
  }
  if (status === 503 || isOfflineErrorBody(body) || (status === null && isNetworkError(thrown))) {
    const detail = body ? errorText(new ApiError(body)) : null;
    return {
      kind: "offline",
      message:
        detail && detail !== "machine_offline" && detail !== "request failed"
          ? detail
          : offlineText(action, t),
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

/**
 * Fetch schedules from `GET /api/schedules` on the active device.
 *
 * Includes `machineInfo.state` in the query key (as a suffix under
 * `schedulesKey(machine)`) so returning from `offline` to `online` triggers a
 * fresh fetch immediately while `invalidateQueries({ queryKey: schedulesKey(machine) })`
 * still matches by prefix.
 */
export function useSchedules() {
  return useQuery<SchedulesQueryResult>({
    ...useSchedulesQuery(),
    staleTime: 15_000,
    // Runs come and go with nobody pressing anything; a page in the background stops asking.
    refetchInterval: 30_000,
  });
}

/** The device's schedules for a view that needs them once: it does not follow them. */
export function useSchedulesOnce() {
  return useQuery<SchedulesQueryResult>({ ...useSchedulesQuery(), staleTime: 15_000 });
}

function useSchedulesQuery() {
  const api = useApi();
  const machine = useMachine();
  const machineInfo = useMachineInfo();
  const { t } = useTranslation();

  return {
    queryKey: mq(machine, "schedules", machineInfo.state),
    queryFn: async (): Promise<SchedulesQueryResult> => {
      if (machineInfo.state === "offline") {
        return {
          status: "offline",
          message: offlineText("list", t),
        };
      }
      try {
        const res = await api.GET("/api/schedules");
        // Reached through the account, a device from before the route answers
        // 403 `not_offered` rather than 404: its agent lets no unknown path by.
        if (res.response.status === 404 || new ApiError(res.error).code === "not_offered") {
          return { status: "unsupported" };
        }
        if (res.response.status === 403) {
          const failure = classifyScheduleFailure(403, res.error, t, undefined, "list");
          return { status: "forbidden", message: failure.message };
        }
        if (res.response.status === 503 || isOfflineErrorBody(res.error)) {
          const failure = classifyScheduleFailure(res.response.status, res.error, t, undefined, "list");
          return { status: "offline", message: failure.message };
        }
        if (!res.data) {
          const failure = classifyScheduleFailure(res.response.status, res.error, t, undefined, "list");
          return { status: "error", message: failure.message };
        }
        if (!Array.isArray(res.data.schedules)) {
          return { status: "unsupported" };
        }
        return { status: "ok", schedules: res.data.schedules, unsupported: res.data.unsupported ?? [] };
      } catch (err) {
        const failure = classifyScheduleFailure(null, null, t, err, "list");
        if (failure.kind === "offline") {
          return { status: "offline", message: failure.message };
        }
        return { status: "error", message: failure.message };
      }
    },
  };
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

/**
 * Classify a schedule's permission mode using the same rules as the server:
 * dangerous checks are case-insensitive (matching `composer_prefs::is_dangerous`),
 * and Claude's interactive `default` is not a known unattended schedule mode.
 */
export function classifyPermission(
  source: Source,
  permission: string | null | undefined,
  legacyStart: boolean,
): PermissionKind {
  const trimmed = permission?.trim() ?? "";
  if (trimmed === "") {
    return legacyStart ? "cli_default" : "safe";
  }
  if (DANGER_PERMISSIONS_LOWER.has(trimmed.toLowerCase())) {
    return "dangerous";
  }
  if (source === "claude") {
    return CLAUDE_KNOWN_PERMISSIONS.includes(trimmed) ? "safe" : "unknown";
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

const DEFAULT_IGNORABLE_RE = /\p{Default_Ignorable_Code_Point}/u;
const FORMAT_OR_CONTROL_RE = /[\p{Cf}\p{Cc}]/u;
const SPACE_SEPARATOR_RE = /\p{Zs}/u;
const EMOJI_BASE_RE = /\p{Extended_Pictographic}/u;

function isFlaggedInvisibleChar(ch: string, cp: number, multiline: boolean, prevChar: string | null): boolean {
  if (multiline && (cp === 0x0a || cp === 0x09)) return false;
  // Allow a single VS-16 (U+FE0F) immediately after an emoji pictograph so
  // ordinary emoji display normally, while flagging standalone/repeated VS-16
  // and all other variation selectors (including U+E0100..U+E01EF).
  if (cp === 0xfe0f && prevChar !== null && EMOJI_BASE_RE.test(prevChar)) {
    return false;
  }
  if (cp === 0x2800) return true;
  if (cp === 0x2028 || cp === 0x2029) return true;
  if (cp !== 0x20 && SPACE_SEPARATOR_RE.test(ch)) return true;
  if (DEFAULT_IGNORABLE_RE.test(ch) || FORMAT_OR_CONTROL_RE.test(ch)) return true;
  return false;
}

function formatCodePoint(cp: number): string {
  return `U+${cp.toString(16).toUpperCase().padStart(4, "0")}`;
}

/**
 * Split session-supplied untrusted text into plain text runs and explicit
 * markers for invisible, zero-width, BiDi, variation-selector, control, and
 * non-ASCII space characters so hidden text cannot disguise a schedule.
 */
export function tokenizeUntrustedText(
  input: string,
  options: { multiline?: boolean } = {},
): TextSegment[] {
  const multiline = options.multiline ?? false;
  const normalized = multiline ? input.replace(/\r\n/g, "\n") : input;
  const segments: TextSegment[] = [];
  let buffer = "";
  let prevChar: string | null = null;

  for (const ch of normalized) {
    const cp = ch.codePointAt(0);
    if (cp !== undefined && isFlaggedInvisibleChar(ch, cp, multiline, prevChar)) {
      if (buffer.length > 0) {
        segments.push({ kind: "text", value: buffer });
        buffer = "";
      }
      segments.push({ kind: "control", code: formatCodePoint(cp), raw: ch });
      prevChar = null;
    } else {
      buffer += ch;
      prevChar = ch;
    }
  }
  if (buffer.length > 0) {
    segments.push({ kind: "text", value: buffer });
  }
  return segments;
}

/** A name for a plain-text question: the characters nobody can see are spelled out in it too. */
export function plainName(name: string): string {
  return tokenizeUntrustedText(name)
    .map((segment) => (segment.kind === "text" ? segment.value : `[${segment.code}]`))
    .join("");
}

/** Count lines and Unicode code points in a prompt without truncating it. */
export function countPromptStats(prompt: string): { lines: number; chars: number } {
  const normalized = prompt.replace(/\r\n/g, "\n");
  const chars = [...normalized].length;
  const lines = normalized.length === 0 ? 0 : normalized.split("\n").length;
  return { lines, chars };
}

/** Current browser IANA time zone name (e.g. "Asia/Tokyo"), or "UTC" fallback. */
export function browserTimeZone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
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
  return formatCronSummary(trigger.cron, t, trigger.cron);
}

/**
 * Predict what happens when approving a one-shot whose scheduled time is already
 * in the past, matching `crates/droppen-drive/src/schedule/timing.rs`.
 */
export type PastOneShotEffect = "runs_now" | "will_not_run" | null;

export function pastOneShotEffect(schedule: StartSessionSchedule, nowMs = Date.now()): PastOneShotEffect {
  if (!("at" in schedule.trigger)) return null;
  if (schedule.approval && schedule.approval.then !== "active") return null;
  const atMs = Date.parse(schedule.trigger.at);
  if (Number.isNaN(atMs)) return null;
  const lateMs = nowMs - atMs;
  if (lateMs <= 0) return null;
  if (lateMs <= LATE_GRACE_MS) return "runs_now";
  if (schedule.missed === "run_once" && lateMs <= CATCH_UP_WINDOW_MS) return "runs_now";
  return "will_not_run";
}

/** Format a schedule's end condition in plain language. */
export function formatEndCondition(schedule: Schedule, t: TranslateFn, lang?: string): string {
  if ("at" in schedule.trigger) {
    return t("runs once");
  }
  const parts: string[] = [];
  if (schedule.expiresAt) {
    parts.push(
      t("until {{when}} ({{zone}})", {
        when: formatScheduleDateTime(schedule.expiresAt, lang),
        zone: browserTimeZone(),
      }),
    );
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
  | "jitterSeconds"
  | "afterRun"
  | "statusReceipts"
  | "then";

function sameTrigger(a: unknown, b: unknown): boolean {
  if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
  const ra = a as Record<string, unknown>;
  const rb = b as Record<string, unknown>;
  if ("cron" in ra && "cron" in rb) return ra.cron === rb.cron;
  if ("at" in ra && "at" in rb) return ra.at === rb.at;
  return JSON.stringify(a) === JSON.stringify(b);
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
  if (before.jitterSeconds !== after.jitterSeconds) diff.push("jitterSeconds");
  if ((before.approval?.then ?? null) !== (after.approval?.then ?? null)) diff.push("then");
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
    case "jitterSeconds":
      return t("jitter");
    case "afterRun":
      return t("after run");
    case "statusReceipts":
      return t("status receipts");
    case "then":
      return t("after approval");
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
      if (schedule.state === "paused") {
        return t("Approved — currently paused; it starts running after you turn it on");
      }
      return t("Approved — will not run again");
  }
}
