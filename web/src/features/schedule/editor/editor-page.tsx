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
import {
  asSendMessageSchedule,
  asStartSessionSchedule,
  type Schedule,
  type SchedulesQueryResult,
  type SendMessageSchedule,
  type StartSessionSchedule,
} from "../approval-model";
import { deviceClockDiff } from "../device-time";
import { scheduleSupport } from "../schedule-support";
import { copyForm, formOf, newForm } from "./editor-model";
import { MessageEditor } from "./message-editor";
import { copyMessage, messageOf } from "./message-model";
import { editorSearch, SCHEDULES_SECTION, type EditorTarget } from "./schedule-address";
import { ScheduleEditor } from "./schedule-editor";

type Editable = StartSessionSchedule | SendMessageSchedule;

/** A task one of the forms here can hold. An older task's stand-in starts sessions, as that one does. */
function editable(schedule: Schedule | undefined, kind: EditorTarget["kind"]): Editable | null {
  if (!schedule) return null;
  return asStartSessionSchedule(schedule) ?? (kind === "replace" ? null : asSendMessageSchedule(schedule));
}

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
  const [copy, setCopy] = useState<{ schedule: Editable | null; n: number } | null>(null);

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
    const found = target.kind === "new" ? undefined : result.schedules.find((schedule) => schedule.id === target.id);
    const schedule = editable(found, target.kind);
    if (target.kind !== "new" && !schedule) {
      return (
        <Standin>
          <ListState kind="empty">{found ? t("This page cannot edit this task.") : t("this schedule no longer exists")}</ListState>
        </Standin>
      );
    }
    setCopy({ schedule, n: 0 });
    return null;
  }

  const { schedule } = copy;
  const known = result?.status === "ok" ? result.schedules : [];
  const toList = (saved = false) =>
    void navigate({ to: "/settings", search: { section: SCHEDULES_SECTION }, replace: true, ignoreBlocker: saved });
  const shared = {
    title: target.kind === "new" ? t("new task") : target.kind === "edit" ? t("edit task") : t("copy to a new task"),
    support: scheduleSupport(known, serverVersion),
    clockDiff: deviceClockDiff(known),
    reread: refetch,
    onLeave: toList,
    onReload: async () => {
      const list = await refetch();
      const latest = list?.status === "ok" ? editable(list.schedules.find((s) => s.id === schedule?.id), target.kind) : null;
      // One this page cannot edit any more, or that is gone: say so from the start.
      setCopy(latest ? { schedule: latest, n: copy.n + 1 } : null);
    },
  };
  const copyName = (name: string) => (target.kind === "copy" ? t("{{name}} (copy)", { name }) : name);

  const message = schedule && asSendMessageSchedule(schedule);
  if (message) {
    return (
      <OpenOnce
        key={copy.n}
        start={() => (target.kind === "edit" ? messageOf(message) : copyMessage(message, copyName(message.name), Date.now()))}
      >
        {(initial) => <MessageEditor {...shared} initial={initial} opened={target.kind === "edit" ? message : null} />}
      </OpenOnce>
    );
  }
  const session = schedule && asStartSessionSchedule(schedule);
  const start = () => {
    if (!session) {
      // The agent a new session would open on; its draft is only read.
      const { source, acpAgent } = readNewSessionDraft(safeLocalStorage(), machine);
      return { form: newForm({ source, acpAgent: acpAgent ?? null }), cwd: null };
    }
    const form = target.kind === "edit" ? formOf(session) : copyForm(session, copyName(session.name), Date.now());
    return { form, cwd: session.action.cwd };
  };
  return (
    <OpenOnce key={copy.n} start={start}>
      {(initial) => (
        <ScheduleEditor
          {...shared}
          initial={initial}
          opened={target.kind === "edit" ? session : null}
          replaces={target.kind === "replace" ? session : null}
          onReplace={() => session && void navigate({ to: "/settings", search: editorSearch({ kind: "replace", id: session.id }) })}
        />
      )}
    </OpenOnce>
  );
}

/** What a form starts with is worked out once, as it opens. */
function OpenOnce<T>({ start, children }: { start: () => T; children: (initial: T) => ReactNode }) {
  const [initial] = useState(start);
  return children(initial);
}
