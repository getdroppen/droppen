/*
 * Saving the schedule form.
 *
 * `PATCH` takes no version to compare, so the page compares: the list is read
 * again right before, and the change goes out only over the copy the form was
 * opened on. A task somebody else changed meanwhile is not written over
 * without a word; what they changed is shown, and the person says whose it is
 * to be.
 */
import { useQueryClient } from "@tanstack/react-query";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { requestConfirm } from "@/components/confirm-dialog";
import { useMachine } from "@/lib/machines/context";
import {
  asSendMessageSchedule,
  asStartSessionSchedule,
  schedulesKey,
  type Schedule,
  type SchedulesQueryResult,
  type SendMessageSchedule,
  type StartSessionSchedule,
} from "../approval-model";
import { useScheduleRequests, type ScheduleCreate, type ScheduleUpdate } from "../use-schedule-actions";
import { changesBetween, createBody, missedOf, updateBody, type FieldChange, type Filled } from "./editor-model";
import { createMessageBody, updateMessageBody, type MessageForm } from "./message-model";

export type SaveTrouble =
  /** Refused, or it never got there. Nothing was saved. */
  | { kind: "failed"; message: string }
  /** The task as it is now could not be read, so nothing was sent. */
  | { kind: "unread"; message: string }
  | { kind: "gone" }
  /** `mergeable`: the form can still go on top of what it is now. */
  | { kind: "changed"; mergeable: boolean; changes: FieldChange[] }
  /** The copy is saved and on, and the task it stands in for could not be switched off. */
  | { kind: "both-on"; message: string };

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** How one kind of task is read, and what its form (`F`) sends. */
interface TaskWire<S extends Schedule, F> {
  read: (schedule: Schedule) => S | null;
  create: (form: F) => ScheduleCreate;
  update: (form: F, opened: S, latest: S) => ScheduleUpdate | null;
  /** The form as a task of its own, once the one it was opened on is gone. */
  asNew: (form: F, opened: S | null) => F;
}

export const SESSION_WIRE: TaskWire<StartSessionSchedule, Filled> = {
  read: asStartSessionSchedule,
  create: createBody,
  update: updateBody,
  asNew: (filled, opened) => ({ ...filled, form: { ...filled.form, missed: missedOf(filled.form, opened) } }),
};

export const MESSAGE_WIRE: TaskWire<SendMessageSchedule, MessageForm> = {
  read: asSendMessageSchedule,
  create: createMessageBody,
  update: updateMessageBody,
  asNew: (form, opened) => ({ ...form, missed: missedOf(form, opened) }),
};

export function useSaveSchedule<S extends StartSessionSchedule | SendMessageSchedule, F>({
  wire,
  opened,
  replaces,
  reread,
  onDone,
}: {
  wire: TaskWire<S, F>;
  /** The task being edited, as it was when the form opened; null for a new one. */
  opened: S | null;
  /** An older task this new one stands in for. */
  replaces: Schedule | null;
  /** Ask the device for its schedules again. */
  reread: () => Promise<SchedulesQueryResult | undefined>;
  /** Saved, with the new task when there is one. */
  onDone: (made?: Schedule) => void;
}) {
  const { t } = useTranslation();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const requests = useScheduleRequests();
  const [saving, setSaving] = useState(false);
  const [trouble, setTrouble] = useState<SaveTrouble | null>(null);
  /** The copy the person has seen and said "mine all the same" about. */
  const seen = useRef<S | null>(null);
  const found = useRef<S | null>(null);
  const busy = useRef(false);

  const show = (saved: Schedule | undefined) => {
    if (saved) {
      queryClient.setQueriesData<SchedulesQueryResult>({ queryKey: schedulesKey(machine) }, (known) => {
        if (known?.status !== "ok") return known;
        const listed = known.schedules.some((s) => s.id === saved.id);
        return { ...known, schedules: listed ? known.schedules.map((s) => (s.id === saved.id ? saved : s)) : [...known.schedules, saved] };
      });
    }
    void requests.refresh();
  };

  /** The task this one stands in for goes off, and then away if the person says so. */
  const retire = async (old: Schedule) => {
    if (old.state === "active") {
      try {
        show(await requests.update(old.id, { enabled: false }));
      } catch (error) {
        setTrouble({ kind: "both-on", message: messageOf(error) });
        return;
      }
    }
    const remove = await requestConfirm(t("The new task is saved, and the old one is off. Delete the old one and its run records? The sessions it started are kept."), {
      title: old.name,
      danger: true,
      confirmLabel: t("delete the old one"),
      cancelLabel: t("keep it, switched off"),
    });
    if (remove) {
      // Off already: a delete that fails leaves nothing running twice, and the old task in the list.
      await requests.remove(old.id).catch(() => undefined);
      void requests.refresh();
    }
    onDone();
  };

  const create = async (form: F) => {
    const made = await requests.create(wire.create(form));
    show(made);
    if (replaces) await retire(replaces);
    else onDone(made);
  };

  const change = async (form: F, before: S) => {
    const list = await reread();
    if (list?.status !== "ok") {
      setTrouble({ kind: "unread", message: list && "message" in list ? list.message : t("could not reach this device") });
      return;
    }
    const listed = list.schedules.find((s) => s.id === before.id);
    if (!listed) {
      setTrouble({ kind: "gone" });
      return;
    }
    const latest = wire.read(listed);
    const known = seen.current ?? before;
    const changes = listed.updatedAt === known.updatedAt ? [] : changesBetween(known, listed);
    if (changes.length > 0 || !latest) {
      found.current = latest;
      setTrouble({ kind: "changed", mergeable: latest !== null, changes });
      return;
    }
    const body = wire.update(form, before, latest);
    if (body) show(await requests.update(before.id, body));
    onDone();
  };

  /** One at a time, with whatever stops it said in the form. */
  const run = async (step: () => Promise<void>) => {
    if (busy.current) return;
    busy.current = true;
    setSaving(true);
    setTrouble(null);
    try {
      await step();
    } catch (error) {
      setTrouble({ kind: "failed", message: messageOf(error) });
    } finally {
      busy.current = false;
      setSaving(false);
    }
  };
  const save = (form: F) => run(() => (opened ? change(form, opened) : create(form)));

  return {
    save,
    saving,
    trouble,
    /** Save over what somebody else changed: only what this form changed, on top of theirs. */
    saveMine: (form: F) => {
      seen.current = found.current;
      return save(form);
    },
    /** The task was deleted meanwhile: what is in the form, as a task of its own. */
    saveAsNew: (form: F) => run(() => create(wire.asNew(form, opened))),
    retryRetire: () => run(async () => (replaces ? retire(replaces) : undefined)),
  };
}
