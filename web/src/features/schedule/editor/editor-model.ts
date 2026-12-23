/*
 * The schedule forms without their controls: what it holds, how a schedule is
 * read into it, and what is sent when it is saved.
 *
 * An edit sends only the fields that were changed here. What counts as a
 * change is asked of the form, not of the values on the wire: a time shown to
 * the minute that nobody touched keeps the seconds it was stored with.
 */
import type { components } from "@/api/schema";
import type { SessionSource } from "@/features/sessions/new-session-flow";
import type { Schedule, ScheduleAction, ScheduleTrigger, SendMessageSchedule, StartSessionSchedule } from "../approval-model";
import { checkCron, dailyExpr, describeCron, everyNHoursExpr } from "../cron-model";

type ScheduleCreate = components["schemas"]["ScheduleCreate"];
type ScheduleUpdate = components["schemas"]["ScheduleUpdate"];
type Missed = components["schemas"]["ScheduleMissed"];
type Overlap = components["schemas"]["ScheduleOverlap"];
type AfterRun = components["schemas"]["ScheduleAfterRun"];
type StartAction = Extract<ScheduleAction, { kind: "start_session" }>;

export type WhenKind = "once" | "hours" | "daily" | "weekly" | "cron";

/**
 * Every control of 「when」, whichever kind is picked: going from "every day at
 * 09:00" to "every week" keeps the 09:00.
 */
export interface WhenState {
  kind: WhenKind;
  hour: number;
  minute: number;
  /** The `N` of "every N hours". */
  n: number;
  /** 0 = Sunday. */
  days: readonly number[];
  /** The expression, for `cron`. */
  expr: string;
  /** The moment of `once`, as a `datetime-local` field holds it: this browser's clock. `""` until there is one. */
  at: string;
}

const MINUTE_MS = 60_000;
const two = (n: number) => String(n).padStart(2, "0");

/** A moment as a `datetime-local` field shows it, on this browser's clock; `""` for no moment. */
export function localInputOf(moment: string | number | null | undefined): string {
  if (moment === null || moment === undefined) return "";
  const at = new Date(moment);
  if (Number.isNaN(at.getTime())) return "";
  return `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())}T${two(at.getHours())}:${two(at.getMinutes())}`;
}

/** What a `datetime-local` field holds, as a moment with this browser's offset; null when it names none (a clock change skipped it). */
export function momentOf(input: string): string | null {
  const at = new Date(input);
  if (Number.isNaN(at.getTime()) || localInputOf(at.getTime()) !== input.slice(0, 16)) return null;
  const offset = -at.getTimezoneOffset();
  const [h, m] = [Math.floor(Math.abs(offset) / 60), Math.abs(offset) % 60];
  return `${input.slice(0, 16)}:00${offset < 0 ? "-" : "+"}${two(h)}:${two(m)}`;
}

/** This browser's clock at `ms`, as people write it: "GMT+9", "GMT-3:30". */
export function offsetLabel(ms: number): string {
  const offset = -new Date(ms).getTimezoneOffset();
  const minutes = Math.abs(offset) % 60;
  return `GMT${offset < 0 ? "-" : "+"}${Math.floor(Math.abs(offset) / 60)}${minutes ? `:${two(minutes)}` : ""}`;
}

/** Tomorrow at `hour:minute`, for a one-time task nobody has given a time yet. */
function tomorrowAt(hour: number, minute: number, nowMs: number): string {
  const now = new Date(nowMs);
  return localInputOf(new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, hour, minute).getTime());
}

const DEFAULT_WHEN: WhenState = { kind: "daily", hour: 9, minute: 0, n: 6, days: [1, 2, 3, 4, 5], expr: dailyExpr(9, 0), at: "" };

function weeklyExpr(days: readonly number[], hour: number, minute: number): string {
  const sorted = [...days].sort((a, b) => a - b);
  const run = sorted.length > 2 && sorted.every((day, i) => i === 0 || day === sorted[i - 1]! + 1);
  return `${minute} ${hour} * * ${run ? `${sorted[0]}-${sorted[sorted.length - 1]}` : sorted.join(",")}`;
}

/** The expression the controls stand for; null for a one-time task, or a week with no day picked. */
export function exprOf(when: WhenState): string | null {
  switch (when.kind) {
    case "once":
      return null;
    case "hours":
      return everyNHoursExpr(when.n, when.minute);
    case "daily":
      return dailyExpr(when.hour, when.minute);
    case "weekly":
      return when.days.length > 0 ? weeklyExpr(when.days, when.hour, when.minute) : null;
    default:
      return when.expr.trim();
  }
}

/** A trigger as the controls show it. One they cannot express opens on the expression itself. */
export function whenOf(trigger: ScheduleTrigger): WhenState {
  if ("at" in trigger) {
    const at = new Date(trigger.at);
    const known = !Number.isNaN(at.getTime());
    return {
      ...DEFAULT_WHEN,
      kind: "once",
      at: localInputOf(trigger.at),
      ...(known ? { hour: at.getHours(), minute: at.getMinutes() } : {}),
    };
  }
  const when: WhenState = { ...DEFAULT_WHEN, kind: "cron", expr: trigger.cron };
  const said = describeCron(trigger.cron);
  switch (said?.kind) {
    case "hourly":
      return { ...when, kind: "hours", n: 1, minute: said.minute };
    case "everyNHours":
      return { ...when, kind: "hours", n: said.n, minute: said.minute };
    case "daily":
      return { ...when, kind: "daily", hour: said.hour, minute: said.minute };
    case "weekly":
      return { ...when, kind: "weekly", days: [said.weekday], hour: said.hour, minute: said.minute };
    case "weekdays":
      return { ...when, kind: "weekly", days: said.weekdays, hour: said.hour, minute: said.minute };
    default:
      return when;
  }
}

/** Another kind picked: what the old one stood for carries over where the new one can show it. */
export function switchWhen(when: WhenState, kind: WhenKind, nowMs: number): WhenState {
  if (kind === when.kind) return when;
  if (kind === "cron") return { ...when, kind, expr: exprOf(when) ?? dailyExpr(when.hour, when.minute) };
  if (kind === "once" && !(Date.parse(when.at) > nowMs)) return { ...when, kind, at: tomorrowAt(when.hour, when.minute, nowMs) };
  return { ...when, kind };
}

/** What is wrong with 「when」, as words to translate; null for nothing the page can tell. */
export function whenProblem(when: WhenState, nowMs: number): string | null {
  if (when.kind === "once") {
    if (!when.at) return "pick a date and a time";
    const moment = momentOf(when.at);
    if (!moment) return "a clock change skips that time; pick another";
    return Date.parse(moment) + MINUTE_MS <= nowMs ? "that time has already passed" : null;
  }
  if (when.kind === "weekly" && when.days.length === 0) return "pick at least one day";
  const verdict = checkCron(exprOf(when) ?? "");
  if (verdict.kind !== "invalid") return null;
  switch (verdict.reason) {
    case "fieldCount":
      return "a schedule is five fields: minute hour day-of-month month day-of-week";
    case "tooLong":
      return "this expression is too long";
    case "empty":
      return "the schedule is empty";
    default:
      return "one of the five fields is not a value cron accepts";
  }
}

/** What is wrong with the end of a task, as words to translate; null for nothing, or no end. */
export function endProblem(expiresAt: string, nowMs: number): string | null {
  if (expiresAt === "") return null;
  const end = momentOf(expiresAt);
  if (end === null) return "a clock change skips that time; pick another";
  return Date.parse(end) <= nowMs ? "that time has already passed" : null;
}

/**
 * What keeps the times of a form from being saved. The moment a one-time task
 * already has (`before`, the form as it opened on it) is not for the form to
 * refuse: the task may be paused past it.
 */
export function timeProblem(form: CommonForm, before: CommonForm | null, nowMs: number): string | null {
  const once = form.when.kind === "once";
  if (once && before && JSON.stringify(form.when) === JSON.stringify(before.when)) return null;
  return whenProblem(form.when, nowMs) ?? (once ? null : endProblem(form.expiresAt, nowMs));
}

export interface AgentPick {
  source: SessionSource;
  acpAgent: string | null;
}

/** Model, effort and permission as picked here; a missing one has not been touched. `""` is the agent's own default. */
export interface ChoicePicks {
  model?: string;
  effort?: string;
  permission?: string;
}

/** What every task's form holds, whatever the task does. */
export interface CommonForm {
  name: string;
  when: WhenState;
  /** A session's ref, `""` for none. */
  notifyOnFailure: string;
  /** Null until picked: it follows the kind of 「when」. */
  missed: Missed | null;
  /** A `datetime-local` value, `""` for no end. */
  expiresAt: string;
  /** Digits, `""` for no limit. */
  maxRuns: string;
}

/** The form of a task that starts a session. The directory is `useDirectoryChoice`'s, beside it. */
export interface EditorForm extends CommonForm {
  agent: AgentPick;
  /** As the account picker has it: an account's id, or null for the one a new session starts on. */
  account: string | null;
  picks: ChoicePicks;
  prompt: string;
  title: string;
  /** A session's ref, `""` for none. */
  reportTo: string;
  afterRun: AfterRun;
  overlap: Overlap;
}

export const newCommon = (): CommonForm => ({
  name: "", when: DEFAULT_WHEN, notifyOnFailure: "", missed: null, expiresAt: "", maxRuns: "",
});

export function newForm(agent: AgentPick): EditorForm {
  return {
    ...newCommon(),
    agent,
    account: null,
    picks: {},
    prompt: "",
    title: "",
    reportTo: "",
    afterRun: "keep",
    overlap: "skip",
  };
}

export function commonOf(schedule: Schedule): CommonForm {
  return {
    name: schedule.name,
    when: whenOf(schedule.trigger),
    notifyOnFailure: schedule.notifyOnFailure ?? "",
    missed: null,
    expiresAt: localInputOf(schedule.expiresAt),
    maxRuns: schedule.maxRuns ? String(schedule.maxRuns) : "",
  };
}

export function formOf(schedule: StartSessionSchedule): EditorForm {
  const { action } = schedule;
  return {
    ...commonOf(schedule),
    agent: { source: action.source, acpAgent: action.acpAgent ?? null },
    account: action.account ?? null,
    picks: {},
    prompt: action.prompt,
    title: action.title ?? "",
    reportTo: action.reportTo ?? "",
    afterRun: action.afterRun ?? "keep",
    overlap: schedule.overlap,
  };
}

/** What a copy takes over of another task's form: a time already past is not worth copying. */
export function copyCommon(schedule: Schedule, name: string, nowMs: number): CommonForm {
  const form = commonOf(schedule);
  const past = (at: string) => !(Date.parse(at) > nowMs);
  return {
    ...form,
    name,
    when: form.when.kind === "once" && past(form.when.at) ? { ...form.when, at: tomorrowAt(form.when.hour, form.when.minute, nowMs) } : form.when,
    missed: schedule.missed,
    expiresAt: form.expiresAt && past(form.expiresAt) ? "" : form.expiresAt,
  };
}

/**
 * A new task's form filled in from another's: everything it was set to do.
 * What that one left to a default is picked for the new one as for any other.
 */
export function copyForm(schedule: StartSessionSchedule, name: string, nowMs: number): EditorForm {
  const { model, effort, permission } = schedule.action;
  return {
    ...formOf(schedule),
    ...copyCommon(schedule, name, nowMs),
    picks: { ...(model ? { model } : {}), ...(effort ? { effort } : {}), ...(permission ? { permission } : {}) },
  };
}

/** What a missed time does here: the pick, else what the task had while it was of this kind, else the server's default for it. */
export function missedOf(form: Pick<CommonForm, "missed" | "when">, opened: Schedule | null): Missed {
  if (form.missed) return form.missed;
  const once = form.when.kind === "once";
  if (opened && "at" in opened.trigger === once) return opened.missed;
  return once ? "run_once" : "skip";
}

/**
 * How many of the options that are folded away hold something other than what
 * an untouched form has. Only the ones on the page count.
 */
export function commonSet(form: CommonForm, opened: Schedule | null, { text, notices }: { text: string; notices: boolean }): number {
  const recurring = form.when.kind !== "once";
  const name = form.name.trim();
  return [
    name !== "" && name !== nameOf({ name: "", prompt: text }),
    notices && form.notifyOnFailure !== "",
    missedOf(form, opened) !== (recurring ? "skip" : "run_once"),
    recurring && form.expiresAt !== "",
    recurring && form.maxRuns !== "",
  ].filter(Boolean).length;
}

/** The same for a task that starts a session, with the options only it has. */
export function optionsSet(form: EditorForm, opened: Schedule | null, { legacy, notices }: { legacy: boolean; notices: boolean }): number {
  return (
    commonSet(form, opened, { text: form.prompt, notices }) +
    [
      !legacy && form.title.trim() !== "",
      !legacy && form.afterRun !== "keep",
      !legacy && form.reportTo !== "",
      form.when.kind !== "once" && form.overlap !== "skip",
    ].filter(Boolean).length
  );
}

const NAME_CHARS = 60;

/** The name given, else the first line of what it is to do: "schedule 12" says nothing in a list. */
export function nameOf(form: { name: string; prompt: string }): string {
  const given = form.name.trim();
  if (given) return given;
  const line = form.prompt.trim().split(/\r?\n/, 1)[0]!.trim();
  const chars = [...line];
  return chars.length > NAME_CHARS ? `${chars.slice(0, NAME_CHARS - 1).join("").trimEnd()}…` : line;
}

/** The form with what only the page around it knows: the directory, and what model, effort and permission come to. */
export interface Filled {
  form: EditorForm;
  cwd: string;
  model: string | null;
  effort: string | null;
  permission: string | null;
}

function triggerOf(when: WhenState): ScheduleTrigger {
  return when.kind === "once" ? { at: momentOf(when.at) ?? when.at } : { cron: exprOf(when) ?? "" };
}

/** The action as the form has it, with only what is set. */
function actionOf({ form, cwd, model, effort, permission }: Filled): StartAction {
  const { agent } = form;
  return {
    kind: "start_session",
    source: agent.source,
    ...(agent.acpAgent ? { acpAgent: agent.acpAgent } : {}),
    ...(form.account && agent.source !== "acp" ? { account: form.account } : {}),
    model,
    effort,
    permission,
    cwd,
    prompt: form.prompt.trim(),
    ...(form.title.trim() ? { title: form.title.trim() } : {}),
    ...(form.reportTo ? { reportTo: form.reportTo } : {}),
    ...(form.afterRun === "archive" ? { afterRun: form.afterRun } : {}),
  };
}

/** Everything of a new task but its name and what it does. */
export function commonCreate(form: CommonForm): Omit<ScheduleCreate, "action" | "name"> {
  const recurring = form.when.kind !== "once";
  return {
    trigger: triggerOf(form.when),
    ...(form.missed ? { missed: form.missed } : {}),
    ...(form.notifyOnFailure ? { notifyOnFailure: form.notifyOnFailure } : {}),
    ...(recurring && form.expiresAt ? { expiresAt: momentOf(form.expiresAt) ?? form.expiresAt } : {}),
    ...(recurring && form.maxRuns ? { maxRuns: Number(form.maxRuns) } : {}),
  };
}

/** `POST /api/schedules` */
export function createBody(filled: Filled): ScheduleCreate {
  const { form } = filled;
  const name = nameOf(form);
  return {
    ...(name ? { name } : {}),
    ...commonCreate(form),
    action: actionOf(filled),
    ...(form.when.kind !== "once" && form.overlap !== "skip" ? { overlap: form.overlap } : {}),
  };
}

const ACTION_KEYS = [
  "source", "acpAgent", "account", "model", "effort", "permission", "cwd", "prompt", "title", "reportTo", "statusReceipts", "afterRun",
] as const satisfies readonly (keyof StartAction)[];
type ActionKey = (typeof ACTION_KEYS)[number];

/** An action's value for `key` with every way to say "not set" made one. */
function actionValue(action: StartAction, key: ActionKey): unknown {
  const value = action[key] ?? null;
  return key === "afterRun" && value === "keep" ? null : value;
}

/** Which of the action's fields the form changed from the copy it was opened on. */
function changedActionKeys(filled: Filled, opened: StartSessionSchedule, untouched: EditorForm): ActionKey[] {
  const now = actionOf(filled);
  return ACTION_KEYS.filter((key) => {
    // Not on the form, so not changed on it.
    if (key === "statusReceipts") return false;
    if (key === "account") return filled.form.account !== untouched.account || now.source !== opened.action.source;
    if (key === "prompt") return filled.form.prompt !== untouched.prompt;
    if (key === "title") return filled.form.title !== untouched.title;
    return actionValue(now, key) !== actionValue(opened.action, key);
  });
}

/** `latest` with the form's own changes on top: the action is sent whole. */
function mergedAction(filled: Filled, keys: readonly ActionKey[], latest: StartAction): StartAction {
  const now = actionOf(filled);
  const merged: Record<string, unknown> = { ...latest };
  for (const key of keys) {
    if (now[key] === undefined) delete merged[key];
    else merged[key] = now[key];
  }
  return merged as StartAction;
}

/** What the task is once `body` is saved, which another person's change may have settled. */
const runsOnce = (body: ScheduleUpdate, latest: Schedule) => "at" in (body.trigger ?? latest.trigger);

/** What was changed of the fields every task has, said against `latest`. `named` is the name the form stands for now. */
export function commonUpdate(form: CommonForm, named: string, opened: Schedule, latest: Schedule): ScheduleUpdate {
  const untouched = commonOf(opened);
  const body: ScheduleUpdate = {};
  if (form.name !== untouched.name && named && named !== opened.name) body.name = named;
  if (JSON.stringify(form.when) !== JSON.stringify(untouched.when)) {
    const trigger = triggerOf(form.when);
    if (JSON.stringify(trigger) !== JSON.stringify(opened.trigger)) body.trigger = trigger;
  }
  const missed = missedOf(form, opened);
  if (missed !== opened.missed) body.missed = missed;
  if (form.notifyOnFailure !== untouched.notifyOnFailure) body.notifyOnFailure = form.notifyOnFailure;
  if (runsOnce(body, latest)) {
    // A one-time task takes none of these: what the recurring one had is cleared.
    if (latest.expiresAt) body.expiresAt = "";
    if (latest.maxRuns) body.maxRuns = 0;
    if (latest.jitterSeconds) body.jitterSeconds = 0;
  } else {
    if (form.expiresAt !== untouched.expiresAt) body.expiresAt = form.expiresAt ? (momentOf(form.expiresAt) ?? form.expiresAt) : "";
    if (form.maxRuns !== untouched.maxRuns) body.maxRuns = Number(form.maxRuns || 0);
  }
  return body;
}

/**
 * `PATCH /api/schedules/{id}`: what was changed on the form since `opened`,
 * said against `latest` (the same one, unless somebody else saved meanwhile
 * and theirs is to stay where the form did not touch it). Null when nothing was.
 */
export function updateBody(filled: Filled, opened: StartSessionSchedule, latest: StartSessionSchedule): ScheduleUpdate | null {
  const { form } = filled;
  const untouched = formOf(opened);
  const body = commonUpdate(form, nameOf(form), opened, latest);
  const keys = changedActionKeys(filled, opened, untouched);
  if (keys.length > 0) body.action = mergedAction(filled, keys, latest.action);
  if (!runsOnce(body, latest) && form.overlap !== untouched.overlap) body.overlap = form.overlap;
  return Object.keys(body).length > 0 ? body : null;
}

/** Whether the form changed what only a recurring task has, and `latest` was made a one-time one meanwhile: that is not saved. */
export function losesRecurring(
  { form }: { form: CommonForm & Partial<Pick<EditorForm, "overlap">> },
  opened: Schedule,
  latest: Schedule,
): boolean {
  const untouched = commonOf(opened);
  return (
    "at" in latest.trigger &&
    JSON.stringify(form.when) === JSON.stringify(untouched.when) &&
    (form.expiresAt !== untouched.expiresAt || form.maxRuns !== untouched.maxRuns || (form.overlap ?? opened.overlap) !== opened.overlap)
  );
}

/** One field somebody else changed while the form was open. */
export interface FieldChange {
  field: "name" | "state" | "trigger" | (typeof SCHEDULE_KEYS)[number] | ActionKey | (typeof MESSAGE_KEYS)[number] | "kind";
  was: unknown;
  now: unknown;
}

const SCHEDULE_KEYS = ["name", "state", "missed", "overlap", "notifyOnFailure", "expiresAt", "maxRuns", "jitterSeconds"] as const;

const MESSAGE_KEYS = ["target", "message", "ifBusy"] as const;

/** What is different between the copy the form was opened on and the one the device has now. */
export function changesBetween(opened: StartSessionSchedule | SendMessageSchedule, latest: Schedule): FieldChange[] {
  const changes: FieldChange[] = [];
  if (JSON.stringify(opened.trigger) !== JSON.stringify(latest.trigger)) {
    changes.push({ field: "trigger", was: opened.trigger, now: latest.trigger });
  }
  for (const field of SCHEDULE_KEYS) {
    const [was, now] = [opened[field] ?? null, latest[field] ?? null];
    if (was !== now) changes.push({ field, was, now });
  }
  const [before, after] = [opened.action, latest.action];
  if (before.kind === "start_session" && after.kind === "start_session") {
    for (const field of ACTION_KEYS) {
      const [was, now] = [actionValue(before, field), actionValue(after, field)];
      if (was !== now) changes.push({ field, was, now });
    }
  } else if (before.kind === "send_message" && after.kind === "send_message") {
    for (const field of MESSAGE_KEYS) {
      const [was, now] = [before[field] ?? "queue", after[field] ?? "queue"];
      if (was !== now) changes.push({ field, was, now });
    }
  } else {
    changes.push({ field: "kind", was: before.kind, now: after.kind });
  }
  return changes;
}
