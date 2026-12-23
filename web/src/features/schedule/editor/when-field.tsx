/*
 * When a task runs: once at a moment, or again and again. The presets are the
 * common shapes said in words; anything else is the expression itself.
 *
 * Two clocks. A one-time task's moment is this browser's, and says so; a
 * recurring one's hours are read by the device's own clock, and where the two
 * are known to differ the next run is said in both.
 */
import { useTranslation } from "react-i18next";
import { Input } from "@/components/ui/input";
import { SelectField } from "@/components/ui/select";
import { cn } from "@/lib/cn";
import { useMachineInfo } from "@/lib/machines/context";
import { LOCAL } from "@/lib/machines/key";
import type { TranslateFn } from "../approval-model";
import { formatCronSummary, hhmm, WEEKDAY_KEYS } from "../cron-format";
import { checkCron, nextOccurrences } from "../cron-model";
import { formatDayTime } from "../schedule-words";
import { exprOf, offsetLabel, switchWhen, whenProblem, type WhenKind, type WhenState } from "./editor-model";

const KINDS: readonly WhenKind[] = ["daily", "weekly", "hours", "once", "cron"];

function kindLabel(kind: WhenKind, t: TranslateFn): string {
  switch (kind) {
    case "once":
      return t("once");
    case "hours":
      return t("every few hours");
    case "daily":
      return t("every day");
    case "weekly":
      return t("every week");
    default:
      return t("cron expression");
  }
}

/** Monday first, as most calendars here are read. */
const WEEK = [1, 2, 3, 4, 5, 6, 0] as const;

/** A weekday in as few letters as the language has for one. */
function shortDay(day: number, locale: string): string {
  // 2023-01-01 was a Sunday.
  return new Intl.DateTimeFormat(locale, { weekday: "short" }).format(new Date(2023, 0, 1 + day));
}

function clamped(text: string, min: number, max: number, was: number): number {
  const n = Number.parseInt(text, 10);
  return Number.isNaN(n) ? was : Math.min(max, Math.max(min, n));
}

function DayToggles({ days, onChange }: { days: readonly number[]; onChange: (days: number[]) => void }) {
  const { t, i18n } = useTranslation();
  const locale = i18n.language && i18n.language !== "auto" ? i18n.language : "en";
  return (
    <div role="group" aria-label={t("days")} className="flex min-w-0 gap-1 max-md:w-full">
      {WEEK.map((day) => {
        const on = days.includes(day);
        return (
          <button
            key={day}
            type="button"
            aria-pressed={on}
            aria-label={t(WEEKDAY_KEYS[day])}
            data-weekday={day}
            onClick={() => onChange(on ? days.filter((d) => d !== day) : [...days, day].sort((a, b) => a - b))}
            className={cn(
              "h-8 min-w-9 rounded-sm border px-1.5 text-xs transition-colors max-md:h-11 max-md:min-w-0 max-md:flex-1 max-md:px-0",
              on ? "border-fg bg-selected font-medium text-fg" : "border-border-field bg-bg text-muted hover:border-border-strong hover:text-fg",
            )}
          >
            {shortDay(day, locale)}
          </button>
        );
      })}
    </div>
  );
}

/** The next run, or why there is none, and whose clock that is. */
function WhenNote({ when, clockDiff, nowMs }: { when: WhenState; clockDiff: number | null; nowMs: number }) {
  const { t, i18n } = useTranslation();
  const { key, name } = useMachineInfo();
  const problem = whenProblem(when, nowMs);
  if (problem) {
    return (
      <p role="alert" data-when-problem="" data-signal="failed" className="text-xs leading-[18px] text-danger">
        {t(problem)}
      </p>
    );
  }
  const lang = i18n.language;
  if (when.kind === "once") {
    return (
      <p data-when-note="" className="text-xs leading-[18px] text-muted">
        {t("{{when}}, in your time ({{zone}})", {
          when: formatDayTime(new Date(when.at).toISOString(), lang, nowMs),
          zone: offsetLabel(Date.parse(when.at)),
        })}
      </p>
    );
  }
  const expr = exprOf(when) ?? "";
  const clock = key === LOCAL ? t("by this device's clock") : t("by {{device}}'s clock", { device: name });
  // The device's wall clock, read as if it were this browser's; `diff` is then
  // what brings it back to a moment here.
  const ahead = (clockDiff ?? 0) * 60_000;
  const next = nextOccurrences(expr, new Date(nowMs + ahead), 1)[0];
  const said = when.kind === "cron" ? formatCronSummary(expr, t, "") : "";
  const unread = checkCron(expr).kind === "unsupported";
  return (
    <p data-when-note="" className="text-xs leading-[18px] text-muted">
      {said && <>{said} · </>}
      {next
        ? t("next: {{when}}", { when: formatDayTime(next.toISOString(), lang, nowMs + ahead) })
        : unread
          ? t("this expression cannot be previewed here")
          : t("this never comes round")}
      {" · "}
      {clock}
      {next && ahead !== 0 && <> · {t("{{when}} for you", { when: formatDayTime(new Date(next.getTime() - ahead).toISOString(), lang, nowMs) })}</>}
    </p>
  );
}

export function WhenField({
  when,
  onChange,
  clockDiff,
  nowMs,
}: {
  when: WhenState;
  onChange: (when: WhenState) => void;
  /** Minutes the device's clock is ahead of this browser's; null when that is not known. */
  clockDiff: number | null;
  nowMs: number;
}) {
  const { t } = useTranslation();
  const time = (
    <Input
      type="time"
      aria-label={t("time")}
      value={hhmm(when.hour, when.minute)}
      onChange={(e) => {
        const [hour, minute] = e.target.value.split(":").map(Number);
        // Cleared, or half typed: the last whole time stays.
        if (hour !== undefined && minute !== undefined && !Number.isNaN(hour + minute)) onChange({ ...when, hour, minute });
      }}
      className="w-32 max-md:h-11 max-md:flex-1"
    />
  );
  return (
    <div data-when-field={when.kind} className="flex flex-col gap-1.5">
      <div className="flex flex-wrap items-center gap-2">
        <SelectField<WhenKind>
          aria-label={t("how often")}
          value={when.kind}
          onValueChange={(kind) => onChange(switchWhen(when, kind, nowMs))}
          options={KINDS.map((kind) => ({ value: kind, label: kindLabel(kind, t) }))}
          className={cn("w-36 max-md:h-11", when.kind === "daily" ? "max-md:flex-1" : "max-md:w-full")}
        />
        {when.kind === "weekly" && <DayToggles days={when.days} onChange={(days) => onChange({ ...when, days })} />}
        {(when.kind === "daily" || when.kind === "weekly") && time}
        {when.kind === "hours" && (
          <span className="flex min-w-0 items-center gap-2 text-xs text-muted">
            {t("every")}
            <Input
              type="number"
              inputMode="numeric"
              aria-label={t("hours between runs")}
              min={1}
              max={23}
              value={when.n}
              onChange={(e) => onChange({ ...when, n: clamped(e.target.value, 1, 23, when.n) })}
              className="w-16 max-md:h-11"
            />
            {t("hours, at minute")}
            <Input
              type="number"
              inputMode="numeric"
              aria-label={t("minute of the hour")}
              min={0}
              max={59}
              value={when.minute}
              onChange={(e) => onChange({ ...when, minute: clamped(e.target.value, 0, 59, when.minute) })}
              className="w-16 max-md:h-11"
            />
          </span>
        )}
        {when.kind === "once" && (
          <Input
            type="datetime-local"
            aria-label={t("date and time")}
            value={when.at}
            onChange={(e) => onChange({ ...when, at: e.target.value })}
            className="w-56 max-md:h-11 max-md:w-full"
          />
        )}
        {when.kind === "cron" && (
          <Input
            aria-label={t("cron expression")}
            value={when.expr}
            onChange={(e) => onChange({ ...when, expr: e.target.value })}
            spellCheck={false}
            autoCapitalize="off"
            autoCorrect="off"
            placeholder="0 9 * * 1-5"
            className="w-56 font-mono max-md:h-11 max-md:w-full"
          />
        )}
      </div>
      <WhenNote when={when} clockDiff={clockDiff} nowMs={nowMs} />
    </div>
  );
}
