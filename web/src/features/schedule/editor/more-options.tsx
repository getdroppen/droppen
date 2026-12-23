/*
 * The rest of a task, folded away: most tasks need none of it. A row a task
 * cannot use is not there, rather than there and refused at the save.
 */
import { CaretRightIcon } from "@phosphor-icons/react";
import { useId, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { SelectField } from "@/components/ui/select";
import { SETTINGS_GROUP_BOX_CLASS, SettingRow } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import type { Schedule } from "../approval-model";
import type { ScheduleSupport } from "../schedule-support";
import { commonSet, endProblem, missedOf, nameOf, optionsSet, type CommonForm, type EditorForm } from "./editor-model";
import { SessionRefPicker } from "./session-ref-picker";

const TOUCH = "max-md:h-11";

export function MoreOptions({
  form,
  onChange,
  text,
  session,
  opened,
  support,
  open,
  onOpenChange,
  nowMs,
}: {
  form: CommonForm;
  onChange: (change: Partial<CommonForm>) => void;
  /** What it is told to do: its first line is the name of one given none. */
  text: string;
  /** For a task that starts a session. `legacy`, one made through the older routes, takes no title, no report target and no archiving. */
  session?: { form: EditorForm; onChange: (change: Partial<EditorForm>) => void; legacy: boolean };
  /** The task being edited. */
  opened: Schedule | null;
  support: ScheduleSupport;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  nowMs: number;
}) {
  const { t } = useTranslation();
  const panel = useId();
  const recurring = form.when.kind !== "once";
  const notices = support === "full";
  const set = session ? optionsSet(session.form, opened, { legacy: session.legacy, notices }) : commonSet(form, opened, { text, notices });
  const starts = session && !session.legacy ? session : null;
  const endIsWrong = endProblem(form.expiresAt, nowMs);

  const rows: ReactNode[] = [
    <SettingRow key="name" label={t("name")} hint={t("Left empty, it is the first line of what to do.")}>
      <Input
        aria-label={t("name")}
        data-schedule-name=""
        value={form.name}
        onChange={(e) => onChange({ name: e.target.value })}
        placeholder={nameOf({ name: "", prompt: text }) || t("nightly review")}
        className={TOUCH}
      />
    </SettingRow>,
    starts && (
      <SettingRow key="title" label={t("session title")} hint={t("{date} and {time} become the day and time of the run.")}>
        <Input
          aria-label={t("session title")}
          value={starts.form.title}
          onChange={(e) => starts.onChange({ title: e.target.value })}
          placeholder={`${t("nightly review")} {date}`}
          className={TOUCH}
        />
      </SettingRow>
    ),
    starts && (
      <SettingRow key="afterRun" label={t("when the first turn is over")}>
        <SelectField
          aria-label={t("when the first turn is over")}
          value={starts.form.afterRun}
          onValueChange={(afterRun) => starts.onChange({ afterRun })}
          options={[
            { value: "keep" as const, label: t("keep the session") },
            { value: "archive" as const, label: t("archive the session") },
          ]}
          className={TOUCH}
        />
      </SettingRow>
    ),
    starts && (
      <SettingRow key="reportTo" label={t("reports to")} hint={t("Every run's session tells this one what came of it.")}>
        <SessionRefPicker label={t("reports to")} none={t("no one")} value={starts.form.reportTo} onChange={(reportTo) => starts.onChange({ reportTo })} />
      </SettingRow>
    ),
    support === "full" ? (
      <SettingRow key="notifyOnFailure" label={t("when it fails, tell")} hint={t("Told once when runs start to fail, not at every one.")}>
        <SessionRefPicker
          label={t("when it fails, tell")}
          none={t("no one")}
          value={form.notifyOnFailure}
          onChange={(notifyOnFailure) => onChange({ notifyOnFailure })}
        />
      </SettingRow>
    ) : (
      <SettingRow key="notifyOnFailure" label={t("when it fails, tell")} hint={t("Update this device to be told of failures.")} />
    ),
    <SettingRow key="missed" label={t("a time missed")} hint={t("The device was off, or Droppen was not running.")}>
      <SelectField
        aria-label={t("a time missed")}
        value={missedOf(form, opened)}
        onValueChange={(missed) => onChange({ missed })}
        options={[
          { value: "skip" as const, label: t("skip it") },
          { value: "run_once" as const, label: t("run once when back") },
        ]}
        className={TOUCH}
      />
    </SettingRow>,
    recurring && session && (
      <SettingRow key="overlap" label={t("the last one still running")}>
        <SelectField
          aria-label={t("the last one still running")}
          value={session.form.overlap}
          onValueChange={(overlap) => session.onChange({ overlap })}
          options={[
            { value: "skip" as const, label: t("skip this one") },
            { value: "allow" as const, label: t("start another beside it") },
          ]}
          className={TOUCH}
        />
      </SettingRow>
    ),
    recurring && (
      <SettingRow
        key="expiresAt"
        label={t("until")}
        hint={t("Left empty, it goes on.")}
        labelExtra={
          endIsWrong && (
            <p role="alert" data-signal="failed" className="mt-0.5 text-xs leading-[18px] text-danger">
              {t(endIsWrong)}
            </p>
          )
        }
      >
        <Input
          type="datetime-local"
          aria-label={t("until")}
          value={form.expiresAt}
          onChange={(e) => onChange({ expiresAt: e.target.value })}
          className={TOUCH}
        />
      </SettingRow>
    ),
    recurring && (
      <SettingRow key="maxRuns" label={t("at most this many runs")} hint={t("Left empty, there is no limit.")}>
        <Input
          inputMode="numeric"
          aria-label={t("at most this many runs")}
          value={form.maxRuns}
          onChange={(e) => onChange({ maxRuns: e.target.value.replace(/\D/g, "").replace(/^0+/, "").slice(0, 6) })}
          className={TOUCH}
        />
      </SettingRow>
    ),
  ];

  return (
    <section data-schedule-more={open ? "open" : "closed"} className="-mt-3 flex flex-col gap-2">
      <Button
        variant="ghost"
        aria-expanded={open}
        aria-controls={panel}
        onClick={() => onOpenChange(!open)}
        className="-ml-1.5 justify-start self-start px-1.5 pointer-coarse:h-11"
      >
        <CaretRightIcon aria-hidden="true" className={cn("transition-transform duration-150 ease-out", open && "rotate-90")} />
        <span className="first-letter:uppercase">{t("more options")}</span>
        {/* Folded away, what is set there still runs with the task. */}
        {!open && set > 0 && (
          <>
            <span aria-hidden="true" className="text-muted">
              ·
            </span>
            <span data-options-set={set} className="font-normal text-muted">
              {t("{{n}} set", { n: set })}
            </span>
          </>
        )}
      </Button>
      <div id={panel} hidden={!open} data-settings-group-box="" className={cn(SETTINGS_GROUP_BOX_CLASS, "divide-y divide-border")}>
        {rows}
      </div>
    </section>
  );
}
