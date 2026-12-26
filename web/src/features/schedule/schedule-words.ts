/*
 * What the scheduled tasks list says about a schedule and its runs, and how
 * loudly. No component here: the row and the run records share these words, so
 * one state never reads two ways on the same page.
 *
 * Green is kept for the one thing that is certain, a first turn that ended
 * well. A message that was delivered says only that it arrived: what the
 * session made of it is in the session, not in the run. "Running" is said only
 * of a first turn the session itself is still in (`first-turn.ts`).
 */
import type { components } from "@/api/schema";
import { failureParts, uncheckedText } from "@/features/sessions/auto-mode-failure";
import type { Schedule, ScheduleTrigger, TranslateFn } from "./approval-model";
import { describeCron } from "./cron-model";
import { formatCronSummary } from "./cron-format";

export type ScheduleRun = NonNullable<components["schemas"]["ScheduleRun"]>;

export type Tone = "neutral" | "ok" | "warn" | "danger";

export interface Words {
  text: string;
  tone: Tone;
}

export const TONE_CLASS: Record<Tone, string> = {
  neutral: "text-muted",
  ok: "text-ok",
  warn: "text-warn-fg",
  danger: "text-danger",
};

/** `data-signal` for a tone (docs/ui-spec.md: a coloured text says which signal it is). */
export const TONE_SIGNAL: Record<Tone, string | undefined> = {
  neutral: undefined,
  ok: "ok",
  warn: "warn",
  danger: "failed",
};

/** A run this much after its time was late; under it, the scheduler's own tick. */
const LATE_MS = 60_000;

const DAY_MS = 86_400_000;

function localeOf(lang: string | undefined): string {
  return lang && lang !== "auto" ? lang : "en";
}

/** Whole calendar days from `now`'s day to `at`'s, as this browser's clock counts them. */
function daysBetween(now: Date, at: Date): number {
  const day = (d: Date) => Date.UTC(d.getFullYear(), d.getMonth(), d.getDate());
  return Math.round((day(at) - day(now)) / DAY_MS);
}

/**
 * A moment as a person says it: "today 18:00", "tomorrow 09:00", "Fri 09:00"
 * within the week ahead, else the date, with the year when it is another one.
 * In this browser's time.
 */
export function formatDayTime(iso: string | null | undefined, lang?: string, nowMs: number = Date.now()): string {
  if (!iso) return "";
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  const now = new Date(nowMs);
  const locale = localeOf(lang);
  const time = new Intl.DateTimeFormat(locale, { hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(at);
  const days = daysBetween(now, at);
  if (Math.abs(days) <= 1) {
    return `${new Intl.RelativeTimeFormat(locale, { numeric: "auto" }).format(days, "day")} ${time}`;
  }
  if (days > 1 && days < 7) {
    return `${new Intl.DateTimeFormat(locale, { weekday: "short" }).format(at)} ${time}`;
  }
  const date = new Intl.DateTimeFormat(locale, {
    ...(at.getFullYear() === now.getFullYear() ? {} : { year: "numeric" as const }),
    month: "short",
    day: "numeric",
  }).format(at);
  return `${date} ${time}`;
}

/** A length of time in words: "48 s", "3 min 12 s", "2 h 5 min". */
export function formatSpan(ms: number, t: TranslateFn): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return t("{{n}} s", { n: seconds });
  if (seconds < 3600) {
    const [m, s] = [Math.floor(seconds / 60), seconds % 60];
    return s === 0 ? t("{{n}} min", { n: m }) : t("{{m}} min {{s}} s", { m, s });
  }
  const minutes = Math.round(seconds / 60);
  const [h, m] = [Math.floor(minutes / 60), minutes % 60];
  return m === 0 ? t("{{n}} h", { n: h }) : t("{{h}} h {{m}} min", { h, m });
}

/**
 * When a schedule fires, in words; `raw` for an expression with no short
 * phrasing, shown as it was written.
 */
export function whenText(trigger: ScheduleTrigger, t: TranslateFn, lang?: string, nowMs?: number): { text: string; raw: boolean } {
  if ("at" in trigger) return { text: t("once · {{when}}", { when: formatDayTime(trigger.at, lang, nowMs) }), raw: false };
  const described = describeCron(trigger.cron);
  if (!described || described.kind === "custom") return { text: trigger.cron, raw: true };
  return { text: formatCronSummary(trigger.cron, t, trigger.cron), raw: false };
}

/**
 * The server's own reasons a schedule cannot be placed (`reschedule` in
 * `schedule/mod.rs`, `note_problem` in `schedule/legacy.rs`). Anything else is
 * the cron parser's sentence about the expression, and is shown as it is.
 */
const KNOWN_PROBLEMS = new Set([
  "the schedule never comes round",
  "the schedule does not parse",
  "the schedule is empty",
  "the time is not an RFC 3339 time with an offset",
]);

export function problemText(problem: string, t: TranslateFn): string {
  return KNOWN_PROBLEMS.has(problem) ? t(problem) : problem;
}

/** A one-shot whose moment has gone by: switched on again, it would have nothing to wait for. */
export function isPastOneShot(schedule: Schedule, nowMs: number = Date.now()): boolean {
  if (!("at" in schedule.trigger)) return false;
  const at = Date.parse(schedule.trigger.at);
  return !Number.isNaN(at) && at <= nowMs;
}

/** What comes next for a schedule: its next time, or why there is none. */
export function nextWords(schedule: Schedule, t: TranslateFn, lang?: string, nowMs: number = Date.now()): Words {
  switch (schedule.state) {
    case "completed":
      return { text: t("finished"), tone: "neutral" };
    case "expired":
      return { text: t("ended"), tone: "neutral" };
    case "paused":
      return {
        text: isPastOneShot(schedule, nowMs) ? t("paused; its time has passed") : t("paused"),
        tone: "neutral",
      };
    case "active":
      if (schedule.nextRunAt) return { text: formatDayTime(schedule.nextRunAt, lang, nowMs), tone: "neutral" };
      return { text: schedule.problem ? t("will not run") : t("no next run"), tone: "warn" };
    default:
      return { text: t("needs your approval"), tone: "warn" };
  }
}

/**
 * How a run went. `running`: the session is still in the first turn the run
 * started. `short` leaves out what a one-line row already says around it.
 */
export function runWords(run: ScheduleRun, t: TranslateFn, { running, short = false }: { running: boolean; short?: boolean }): Words {
  switch (run.status) {
    case "started": {
      const took = run.durationMs != null ? formatSpan(run.durationMs, t) : null;
      switch (run.outcome) {
        case "completed":
          if (took === null) {
            return { text: short ? t("first turn done") : t("started a session; first turn done"), tone: "ok" };
          }
          return {
            text: short ? t("took {{span}}", { span: took }) : t("started a session; first turn took {{span}}", { span: took }),
            tone: "ok",
          };
        case "error":
          return { text: short ? t("first turn failed") : t("started a session; first turn failed"), tone: "danger" };
        case "exited":
          return {
            text: short ? t("the session exited") : t("started a session; it exited before its first turn was over"),
            tone: "danger",
          };
        default:
          // Over or not, nobody noted how it ended (a run carried over from an
          // older version, say): the session is all there is to tell of.
          return { text: running ? t("running; no result yet") : t("started a session"), tone: "neutral" };
      }
    }
    case "delivered":
      return { text: short ? t("delivered when sent") : t("delivered to the session when it was sent"), tone: "neutral" };
    case "queued":
      return {
        text: short ? t("queued when sent") : t("queued when it was sent; open the session for what came next"),
        tone: "neutral",
      };
    case "skipped_busy":
      return { text: t("skipped: {{reason}}", { reason: run.warning || t("the run before was not over") }), tone: "warn" };
    case "skipped_missed":
      return { text: short ? t("missed") : t("missed: the server was not running then"), tone: "warn" };
    case "failed":
      return { text: run.error ? t("failed: {{reason}}", { reason: run.error }) : t("failed"), tone: "danger" };
    default:
      return { text: t("unknown result “{{raw}}”", { raw: String(run.status) }), tone: "neutral" };
  }
}

/** "by hand", "caught up", "12 min late", and where archiving the session got to. */
export function runNotes(run: ScheduleRun, t: TranslateFn): string[] {
  const notes: string[] = [];
  if (run.trigger === "manual") notes.push(t("by hand"));
  if (run.trigger === "catch_up") notes.push(t("made up for a missed time"));
  // A run by hand has no time to be late for, and a skipped one did not run late.
  if (run.trigger !== "manual" && run.status !== "skipped_missed" && run.lateByMs > LATE_MS) {
    const late = Math.round(run.lateByMs / 60_000) * 60_000;
    notes.push(t("{{span}} late", { span: formatSpan(late, t) }));
  }
  if (run.archive === "archived") notes.push(t("session archived"));
  if (run.archive === "pending") notes.push(t("session waits to be archived"));
  return notes;
}

/** What a run wants noticed besides how it went: its warning, its first turn's error, an archive that failed. */
export function runWarnings(run: ScheduleRun, t: TranslateFn): Words[] {
  const out: Words[] = [];
  if (run.error && run.status !== "failed") {
    const { unchecked, other } = failureParts(run.error);
    if (other) out.push({ text: other, tone: "danger" });
    if (unchecked) out.push({ text: uncheckedText(t), tone: "danger" });
  }
  // A busy skip's reason is its warning, and is in the sentence already.
  if (run.warning && run.status !== "skipped_busy") {
    out.push({ text: t("note: {{text}}", { text: run.warning }), tone: "warn" });
  }
  if (run.archive === "gave_up") {
    out.push({
      text: run.archiveError
        ? t("the session was not archived: {{reason}}", { reason: run.archiveError })
        : t("the session was not archived"),
      tone: "warn",
    });
  }
  return out;
}
