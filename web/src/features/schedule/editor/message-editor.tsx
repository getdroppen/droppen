/*
 * The form of a task that sends a message to a session: on the page of its
 * own, from the list, and in a dialog over the session it is written in
 * (`message-dialog.tsx`).
 *
 * It asks for no account, model, permission or directory: the message is read
 * by the session as it is then, with what that has.
 */
import { CheckCircleIcon } from "@phosphor-icons/react";
import { useEffect, useState, type RefObject } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { useMachineNavigate } from "@/app/machine-route";
import { Button } from "@/components/ui/button";
import { SelectField } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { SettingsHeading } from "@/features/settings/layout";
import { useSchedulesOnce, type Schedule, type SchedulesQueryResult, type SendMessageSchedule } from "../approval-model";
import { deviceClockDiff } from "../device-time";
import { formatDayTime } from "../schedule-words";
import type { ScheduleSupport } from "../schedule-support";
import { endProblem, timeProblem } from "./editor-model";
import { EditorButtons, EditorPage } from "./editor-shell";
import { isTooLong, MESSAGE_LIMIT, newMessage, type MessageForm } from "./message-model";
import { MoreOptions } from "./more-options";
import { SaveNotices } from "./save-notices";
import { SCHEDULES_SECTION } from "./schedule-address";
import { SessionRefPicker } from "./session-ref-picker";
import { useLeaveForm, type LeaveForm } from "./use-leave-form";
import { MESSAGE_WIRE, useSaveSchedule } from "./use-save-schedule";
import { WhenField } from "./when-field";

interface MessageFormProps {
  initial: MessageForm;
  /** The task being changed, as it was when the form opened. */
  opened: SendMessageSchedule | null;
  /** It is written in the session it goes to: there is no other to pick. */
  here: boolean;
  support: ScheduleSupport;
  clockDiff: number | null;
  reread: () => Promise<SchedulesQueryResult | undefined>;
  onDone: (made?: Schedule) => void;
  /** Away from it; `saved`, with nothing to ask about first. */
  onLeave: (saved?: boolean) => void;
  onReload: () => void;
}

/** The form: what stands in the middle, what stands at the bottom, and the way out. */
function useMessageForm({ initial, opened, here, support, clockDiff, reread, onDone, onLeave, onReload }: MessageFormProps) {
  const { t } = useTranslation();
  const wide = useMediaQuery("(min-width: 768px)");
  const [form, setForm] = useState(initial);
  const [more, setMore] = useState(() => endProblem(initial.expiresAt, Date.now()) !== null);
  const change = (part: Partial<MessageForm>) => setForm((now) => ({ ...now, ...part }));
  const saving = useSaveSchedule({ wire: MESSAGE_WIRE, opened, replaces: null, reread, onDone: (made) => leave.saved(() => onDone(made)) });
  const dirty = JSON.stringify(form) !== JSON.stringify(initial);
  const leave = useLeaveForm(saving.stored ? "nothing" : saving.saving ? "saving" : dirty ? "changes" : "nothing");
  const goAway = () => void leave.close(() => onLeave(true));

  const nowMs = Date.now();
  const wrongTime = timeProblem(form, opened && initial, nowMs);
  const lacks = !form.target
    ? t("pick a session first")
    : !form.message.trim()
      ? t("write the message first")
      : isTooLong(form.message)
        ? t("the message is too long: at most {{n}} KB", { n: MESSAGE_LIMIT / 1024 })
        : wrongTime && t(wrongTime);
  const canSave = lacks === null && !saving.saving && !saving.stored;

  const fields = (
    <>
      {!here && (
        <section data-message-target="">
          <SettingsHeading>{t("to session")}</SettingsHeading>
          <SessionRefPicker label={t("to session")} value={form.target} onChange={(target) => change({ target })} />
        </section>
      )}
      <section>
        <SettingsHeading>{t("message")}</SettingsHeading>
        <Textarea
          aria-label={t("message")}
          data-message-text=""
          rows={4}
          autoFocus={wide && opened === null}
          disabled={saving.saving}
          value={form.message}
          onChange={(e) => change({ message: e.target.value })}
          placeholder={t("what should the session be told?")}
          className="block max-h-[40dvh] min-h-20 [field-sizing:content]"
        />
        <p className="mt-1.5 text-xs leading-[18px] text-muted">
          {t("It is read with the account, model and permission the session has then.")}
        </p>
      </section>
      <section>
        <SettingsHeading>{t("when")}</SettingsHeading>
        <WhenField when={form.when} onChange={(when) => change({ when })} clockDiff={clockDiff} nowMs={nowMs} />
      </section>
      <section>
        <SettingsHeading>{t("when the session is busy")}</SettingsHeading>
        <SelectField
          aria-label={t("when the session is busy")}
          value={form.ifBusy}
          onValueChange={(ifBusy) => change({ ifBusy })}
          options={[
            { value: "queue" as const, label: t("wait in its queue") },
            { value: "skip" as const, label: t("skip this one") },
          ]}
          className="w-56 max-md:h-11 max-md:w-full"
        />
        {form.when.kind !== "once" && (
          <p className="mt-1.5 text-xs leading-[18px] text-muted">
            {t("While the last one still waits in the queue, no other is sent.")}
          </p>
        )}
      </section>
      <MoreOptions
        form={form}
        onChange={change}
        text={form.message}
        opened={opened}
        support={support}
        open={more}
        onOpenChange={setMore}
        nowMs={nowMs}
      />
    </>
  );
  const footer = (
    <>
      <SaveNotices
        trouble={saving.trouble}
        saving={saving.saving}
        onReload={onReload}
        onMine={() => void saving.saveMine(form)}
        onSaveAsNew={() => void saving.saveAsNew(form)}
        onRetryRetire={() => {}}
        onLeave={() => onLeave(true)}
      />
      <EditorButtons
        note={saving.stored ? null : lacks}
        canSave={canSave}
        saving={saving.saving}
        onCancel={goAway}
        onSave={() => canSave && void saving.save(form)}
      />
    </>
  );
  return { fields, footer, leave, goAway };
}

/** On the page of its own, from the list of tasks. */
export function MessageEditor({ title, ...props }: Omit<MessageFormProps, "here" | "onDone"> & { title: string }) {
  const { fields, footer, goAway } = useMessageForm({ ...props, here: false, onDone: () => props.onLeave(true) });
  return (
    <EditorPage
      title={title}
      onBack={goAway}
      data-schedule-editor={props.opened ? "edit" : "new"}
      data-schedule-message=""
      footer={footer}
    >
      {fields}
    </EditorPage>
  );
}

const PART = "-mx-3 px-3";

/** In the dialog over the session it goes to. `leaveRef`: how the dialog's own ways out ask first. */
export function MessageDialogForm({
  target,
  leaveRef,
  onClose,
}: {
  target: string;
  leaveRef: RefObject<LeaveForm["close"] | null>;
  onClose: () => void;
}) {
  const { data } = useSchedulesOnce();
  const [initial] = useState(() => newMessage(target, Date.now()));
  const [made, setMade] = useState<Schedule | null>(null);
  const known = data?.status === "ok" ? data.schedules : [];
  const { fields, footer, leave } = useMessageForm({
    initial,
    opened: null,
    here: true,
    support: "full",
    clockDiff: deviceClockDiff(known),
    // A new one is compared with nothing.
    reread: async () => undefined,
    onDone: (schedule) => (schedule ? setMade(schedule) : onClose()),
    onLeave: () => onClose(),
    onReload: () => {},
  });
  useEffect(() => {
    leaveRef.current = made ? null : leave.close;
  });
  if (made) return <MessageScheduled schedule={made} onClose={onClose} />;
  return (
    <>
      <div className={`${PART} flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto @container/settings pb-4`}>{fields}</div>
      <div data-schedule-footer="" className={`${PART} flex shrink-0 flex-col gap-2 border-t border-border pt-3`}>
        {footer}
      </div>
    </>
  );
}

/** Saved: when it goes out, and where it is found from now on. */
function MessageScheduled({ schedule, onClose }: { schedule: Schedule; onClose: () => void }) {
  const { t, i18n } = useTranslation();
  const navigate = useMachineNavigate();
  return (
    <div data-message-scheduled="" className="flex flex-1 flex-col gap-4">
      <p role="status" className="flex items-start gap-2 text-ui text-fg">
        <CheckCircleIcon aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-ok" />
        <span className="min-w-0 wrap-anywhere">
          {schedule.nextRunAt
            ? t("Scheduled. Next: {{when}}.", { when: formatDayTime(schedule.nextRunAt, i18n.language) })
            : t("Scheduled.")}
          <span className="block text-muted">{t("It is with the scheduled tasks in the settings.")}</span>
        </span>
      </p>
      <div className="flex justify-end gap-2 max-md:mt-auto">
        <Button
          variant="secondary"
          onClick={() => void navigate({ to: "/settings", search: { section: SCHEDULES_SECTION } })}
          className="h-8 px-4 max-md:h-11 max-md:px-5"
        >
          {t("see scheduled tasks")}
        </Button>
        <Button variant="primary" autoFocus data-message-done="" onClick={onClose} className="h-8 px-4 max-md:h-11 max-md:px-5">
          {t("done")}
        </Button>
      </div>
    </div>
  );
}
