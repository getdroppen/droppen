/*
 * The form's page: what stands in its place until the device has said which
 * tasks it has, and the copy of the task it opens on. That copy is taken once;
 * the list goes on refreshing under an open form without touching it.
 */
import { CaretLeftIcon } from "@phosphor-icons/react";
import { useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useMachineNavigate } from "@/app/machine-route";
import { useFeedSettings } from "@/app/global-feed";
import { Button } from "@/components/ui/button";
import { ListState } from "@/components/ui/list";
import { readNewSessionDraft } from "@/features/sessions/new-session";
import { SettingsPage } from "@/features/settings/settings-page";
import { useMachine } from "@/lib/machines/context";
import { safeLocalStorage } from "@/lib/storage";
import { asStartSessionSchedule, type SchedulesQueryResult, type StartSessionSchedule } from "../approval-model";
import { deviceClockDiff } from "../device-time";
import { scheduleSupport } from "../schedule-support";
import { copyForm, formOf, newForm } from "./editor-model";
import { editorSearch, SCHEDULES_SECTION, type EditorTarget } from "./schedule-address";
import { ScheduleEditor } from "./schedule-editor";

/** Nothing to fill in, and why, with the way back. */
function Standin({ children }: { children: ReactNode }) {
  const { t } = useTranslation();
  const navigate = useMachineNavigate();
  return (
    <SettingsPage>
      <Button
        variant="ghost"
        onClick={() => void navigate({ to: "/settings", search: { section: SCHEDULES_SECTION }, replace: true })}
        className="self-start px-1.5 pointer-coarse:h-11"
      >
        <CaretLeftIcon aria-hidden="true" />
        <span className="first-letter:uppercase">{t("scheduled tasks")}</span>
      </Button>
      <div data-schedule-editor="none">{children}</div>
    </SettingsPage>
  );
}

export function ScheduleEditorPage({
  target,
  result,
  retrying,
  refetch,
}: {
  target: EditorTarget;
  /** Undefined while the device has not answered. */
  result: SchedulesQueryResult | undefined;
  retrying: boolean;
  refetch: () => Promise<SchedulesQueryResult | undefined>;
}) {
  const { t } = useTranslation();
  const machine = useMachine();
  const navigate = useMachineNavigate();
  const serverVersion = useFeedSettings()?.serverVersion;
  const [copy, setCopy] = useState<{ schedule: StartSessionSchedule | null; atMs: number; n: number } | null>(null);

  if (!copy) {
    if (result?.status !== "ok") {
      return (
        <Standin>
          {result === undefined || result.status === "unsupported" ? (
            <ListState kind="loading">{t("loading…")}</ListState>
          ) : (
            <ListState
              kind="error"
              action={
                result.status === "forbidden" ? undefined : (
                  <Button variant="secondary" size="sm" disabled={retrying} onClick={() => void refetch()} className="pointer-coarse:h-11">
                    {t("retry")}
                  </Button>
                )
              }
            >
              {result.message}
            </ListState>
          )}
        </Standin>
      );
    }
    const found = target.kind === "new" ? null : result.schedules.find((schedule) => schedule.id === target.id);
    const schedule = found ? asStartSessionSchedule(found) : null;
    if (target.kind !== "new" && !schedule) {
      return (
        <Standin>
          <ListState kind="empty">{found ? t("This page cannot edit this task.") : t("this schedule no longer exists")}</ListState>
        </Standin>
      );
    }
    setCopy({ schedule, atMs: Date.now(), n: 0 });
    return null;
  }

  const { schedule, atMs } = copy;
  const known = result?.status === "ok" ? result.schedules : [];
  const opened = target.kind === "edit" ? schedule : null;
  const initial = () => {
    if (!schedule) {
      // The agent a new session would open on; its draft is only read.
      const { source, acpAgent } = readNewSessionDraft(safeLocalStorage(), machine);
      return { form: newForm({ source, acpAgent: acpAgent ?? null }, atMs), cwd: null };
    }
    const form = opened ? formOf(schedule, atMs) : copyForm(schedule, target.kind === "copy" ? t("{{name}} (copy)", { name: schedule.name }) : schedule.name, atMs);
    return { form, cwd: schedule.action.cwd };
  };
  const toList = () => void navigate({ to: "/settings", search: { section: SCHEDULES_SECTION }, replace: true });
  return (
    <OpenEditor
      key={copy.n}
      initial={initial}
      title={target.kind === "new" ? t("new task") : target.kind === "edit" ? t("edit task") : t("copy to a new task")}
      opened={opened}
      openedAtMs={atMs}
      replaces={target.kind === "replace" ? schedule : null}
      support={scheduleSupport(known, serverVersion)}
      clockDiff={deviceClockDiff(known)}
      reread={refetch}
      onLeave={toList}
      onReload={async () => {
        const list = await refetch();
        const found = list?.status === "ok" && schedule ? list.schedules.find((s) => s.id === schedule.id) : undefined;
        const latest = found ? asStartSessionSchedule(found) : null;
        // One this page cannot edit any more, or that is gone: say so from the start.
        setCopy(latest ? { schedule: latest, atMs: Date.now(), n: copy.n + 1 } : null);
      }}
      onReplace={() => schedule && void navigate({ to: "/settings", search: editorSearch({ kind: "replace", id: schedule.id }) })}
    />
  );
}

/** What the form starts with is worked out once, as it opens. */
function OpenEditor({
  initial,
  ...props
}: Omit<React.ComponentProps<typeof ScheduleEditor>, "initial"> & { initial: () => React.ComponentProps<typeof ScheduleEditor>["initial"] }) {
  const [start] = useState(initial);
  return <ScheduleEditor {...props} initial={start} />;
}
