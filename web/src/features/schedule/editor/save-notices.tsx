/*
 * Why a save did not go through, in the form, with everything typed still in
 * it: what somebody else changed meanwhile and whose is to stay, a task since
 * deleted, a device that did not answer.
 */
import { useTranslation } from "react-i18next";
import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { SETTINGS_PROSE_MAX_WIDTH } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import type { ScheduleTrigger, TranslateFn } from "../approval-model";
import { UntrustedText } from "../approval-parts";
import { whenText } from "../schedule-words";
import { localInputOf, type FieldChange } from "./editor-model";
import type { SaveTrouble } from "./use-save-schedule";

const FIELD: Record<FieldChange["field"], string> = {
  name: "name",
  state: "on or off",
  trigger: "when",
  missed: "a time missed",
  overlap: "the last one still running",
  notifyOnFailure: "when it fails, tell",
  expiresAt: "until",
  maxRuns: "at most this many runs",
  jitterSeconds: "random delay",
  kind: "what it does",
  source: "agent",
  acpAgent: "agent",
  account: "account",
  model: "model",
  effort: "effort",
  permission: "permission",
  cwd: "working directory",
  prompt: "what to do",
  title: "session title",
  reportTo: "reports to",
  statusReceipts: "status receipts",
  afterRun: "when the first turn is over",
  target: "to session",
  message: "message",
  ifBusy: "when the session is busy",
};

const VALUE: Record<string, string> = {
  "state:active": "switched on",
  "state:paused": "paused",
  "state:completed": "finished",
  "state:expired": "ended",
  "state:needs_approval": "needs your approval",
  "missed:skip": "skip it",
  "missed:run_once": "run once when back",
  "overlap:skip": "skip this one",
  "overlap:allow": "start another beside it",
  "afterRun:archive": "archive the session",
  "ifBusy:queue": "wait in its queue",
  "ifBusy:skip": "skip this one",
  "kind:send_message": "sends a message",
  "kind:start_session": "starts a session",
};

function valueText({ field }: FieldChange, value: unknown, t: TranslateFn, lang: string): string {
  if (value === null || value === undefined || value === "") return field === "afterRun" ? t("keep the session") : t("none");
  if (field === "trigger") return whenText(value as ScheduleTrigger, t, lang).text;
  if (field === "expiresAt") return localInputOf(String(value)).replace("T", " ");
  const words = VALUE[`${field}:${String(value)}`];
  return words ? t(words) : String(value);
}

export function Panel({ tone, title, children, actions }: { tone: "warn" | "failed"; title: string; children?: ReactNode; actions?: ReactNode }) {
  return (
    <div
      role="alert"
      data-save-trouble=""
      data-signal={tone}
      className="flex flex-col gap-2 rounded-md border border-border bg-card p-3 text-xs leading-[18px] text-fg"
    >
      <p className={cn(tone === "warn" ? "font-medium text-warn-fg" : "font-medium text-danger", SETTINGS_PROSE_MAX_WIDTH)}>{title}</p>
      {children}
      {actions && <div className="flex flex-wrap gap-2">{actions}</div>}
    </div>
  );
}

const TOUCH = "pointer-coarse:h-11";

export function SaveNotices({
  trouble,
  saving,
  message = false,
  onReload,
  onMine,
  onSaveAsNew,
  onRetryRetire,
  onLeave,
}: {
  trouble: SaveTrouble | null;
  saving: boolean;
  /** The task sends a message: whether two of its runs overlap is no question there. */
  message?: boolean;
  /** Fill the form again from the task as it is now. */
  onReload: () => void;
  onMine: () => void;
  onSaveAsNew: () => void;
  onRetryRetire: () => void;
  onLeave: () => void;
}) {
  const { t, i18n } = useTranslation();
  if (!trouble) return null;
  switch (trouble.kind) {
    case "failed":
      return <Panel tone="failed" title={t("It was not saved: {{reason}}", { reason: trouble.message })} />;
    case "unread":
      return (
        <Panel tone="failed" title={t("It was not saved: the task as it is now could not be read. {{reason}}", { reason: trouble.message })} />
      );
    case "gone":
      return (
        <Panel
          tone="failed"
          title={t("This task was deleted after you opened it.")}
          actions={
            <Button variant="secondary" disabled={saving} onClick={onSaveAsNew} className={TOUCH}>
              {t("save as a new task")}
            </Button>
          }
        />
      );
    case "both-on":
      return (
        <Panel
          tone="failed"
          title={t("The new task is saved, but the old one could not be switched off: both are on. {{reason}}", { reason: trouble.message })}
          actions={
            <>
              <Button variant="secondary" disabled={saving} onClick={onRetryRetire} className={TOUCH}>
                {t("switch the old one off again")}
              </Button>
              <Button variant="ghost" onClick={onLeave} className={TOUCH}>
                {t("back to the list")}
              </Button>
            </>
          }
        />
      );
    case "kept":
      return (
        <Panel
          tone="failed"
          title={t("The new task is saved, but the old one was not deleted. {{reason}}", { reason: trouble.message })}
          actions={
            <Button variant="secondary" onClick={onLeave} className={TOUCH}>
              {t("back to the list")}
            </Button>
          }
        />
      );
    default:
      return (
        <Panel
          tone="warn"
          title={t("This task was changed somewhere else after you opened it. Nothing was saved yet.")}
          actions={
            <>
              <Button variant="secondary" disabled={saving} onClick={onReload} className={TOUCH}>
                {t("fill in again from the latest")}
              </Button>
              {trouble.mergeable && (
                <Button variant="ghost" disabled={saving} onClick={onMine} className={TOUCH}>
                  {t("save mine all the same")}
                </Button>
              )}
            </>
          }
        >
          <ul className="flex flex-col gap-1">
            {trouble.changes.map((change) => (
              <li key={change.field} data-changed-field={change.field} className="wrap-anywhere text-muted">
                <span className="text-fg first-letter:uppercase">{t(FIELD[change.field])}</span>
                {": "}
                <UntrustedText text={valueText(change, change.was, t, i18n.language)} preserveSingleLine />
                {" → "}
                <span className="text-fg">
                  <UntrustedText text={valueText(change, change.now, t, i18n.language)} preserveSingleLine />
                </span>
              </li>
            ))}
          </ul>
          <p className={cn("text-muted", SETTINGS_PROSE_MAX_WIDTH)}>{t("Saving yours changes only what you changed here; the rest stays as it is now.")}</p>
          {trouble.loses && (
            <p data-save-loses="" className={cn("text-fg", SETTINGS_PROSE_MAX_WIDTH)}>
              {message
                ? t("It runs once now, so what you set for a repeating task (end, limit) is left out.")
                : t("It runs once now, so what you set for a repeating task (overlap, end, limit) is left out.")}
            </p>
          )}
        </Panel>
      );
  }
}
