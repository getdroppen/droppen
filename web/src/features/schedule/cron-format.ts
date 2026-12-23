/*
 * Shared human-readable cron formatting: the scheduled tasks list, its form
 * and the pending approval views.
 */
import { describeCron } from "./cron-model";

/** Sunday first, because `Date.getDay` and cron both number it zero. */
export const WEEKDAY_KEYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"] as const;

export function hhmm(hour: number, minute: number): string {
  return `${String(hour).padStart(2, "0")}:${String(minute).padStart(2, "0")}`;
}

type TranslateFn = (key: string, opts?: Record<string, unknown>) => string;

/** "a, b, c", with the language's own separator. */
function listed(parts: readonly string[], t: TranslateFn): string {
  return parts.slice(1).reduce((first, next) => t("{{first}}, {{next}}", { first, next }), parts[0] ?? "");
}

const MONDAY_TO_FRIDAY = "1,2,3,4,5";

/** Format a five-field cron expression into words, or return `fallback` when unpreviewable. */
export function formatCronSummary(
  expr: string,
  t: TranslateFn,
  fallback?: string,
): string {
  const described = describeCron(expr);
  if (!described) return fallback ?? t("this expression cannot be previewed here");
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
    case "dailyTimes":
      return t("every day at {{time}}", {
        time: listed(described.hours.map((hour) => hhmm(hour, described.minute)), t),
      });
    case "weekdays": {
      const time = hhmm(described.hour, described.minute);
      if (described.weekdays.join() === MONDAY_TO_FRIDAY) return t("Monday to Friday at {{time}}", { time });
      return t("every {{weekday}} at {{time}}", {
        weekday: listed(described.weekdays.map((day) => t(WEEKDAY_KEYS[day] ?? "")), t),
        time,
      });
    }
    case "monthly":
      return t("every month on day {{day}} at {{time}}", {
        day: described.day,
        time: hhmm(described.hour, described.minute),
      });
    default:
      return t("a custom schedule");
  }
}
