/*
 * Saving the schedule form.
 *
 * `PATCH` takes no version to compare, so the page compares: the list is read
 * again right before, and the change goes out only over the copy the form was
 * opened on. A task somebody else changed meanwhile is not written over
 * without a word; what they changed is shown, and the person says whose it is
 * to be.
 *
 * What was sent goes through whether the form is still there or not. What
 * comes of it is said, asked and followed only while the person is on it
 * (`use-leave-form.ts`); a task left on that should be off, the list says.
 */
import { useQueryClient } from "@tanstack/react-query";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useMachine } from "@/lib/machines/context";
import {
  asStartSessionSchedule,
  plainName,
  schedulesKey,
  type Schedule,
  type SchedulesQueryResult,
  type StartSessionSchedule,
} from "../approval-model";
import { forgetStillOn, noteStillOn } from "../still-on";
import { useScheduleRequests } from "../use-schedule-actions";
import { changesBetween, createBody, losesRecurring, missedOf, updateBody, type FieldChange, type Filled } from "./editor-model";
import { useLeaveForm } from "./use-leave-form";

export type SaveTrouble =
  /** Refused, or it never got there. Nothing was saved. */
  | { kind: "failed"; message: string }
  /** The task as it is now could not be read, so nothing was sent. */
  | { kind: "unread"; message: string }
  | { kind: "gone" }
  /** `loses`: it is a one-time task now, so what the form set for a recurring one has nowhere to go. */
  | { kind: "changed"; latest: StartSessionSchedule | null; changes: FieldChange[]; loses: boolean }
  /** The copy is saved and on, and the task it stands in for could not be switched off. */
  | { kind: "both-on"; message: string }
  /** The copy is saved, the other one is off, and it could not be deleted. */
  | { kind: "kept"; message: string };

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error));

export function useSaveSchedule({
  opened,
  replaces,
  dirty,
  onDone,
}: {
  /** The task being edited, as it was when the form opened; null for a new one. */
  opened: StartSessionSchedule | null;
  /** An older task this new one stands in for. */
  replaces: Schedule | null;
  /** Something is filled in that is saved nowhere yet. */
  dirty: boolean;
  /** All of it is saved. Not called once the form was left. */
  onDone: () => void;
}) {
  const { t } = useTranslation();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const requests = useScheduleRequests();
  const [saving, setSaving] = useState(false);
  const [stored, setStored] = useState(false);
  const [trouble, setTrouble] = useState<SaveTrouble | null>(null);
  /** The copy the person has seen and said "mine all the same" about. */
  const seen = useRef<StartSessionSchedule | null>(null);
  const busy = useRef(false);
  /** The new task of a form that stands in for another, once it is saved. */
  const made = useRef<Schedule | undefined>(undefined);
  const { stays, ask } = useLeaveForm(stored ? "nothing" : saving ? "saving" : dirty ? "changes" : "nothing");

  const finish = async () => {
    if (await stays()) onDone();
  };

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
    let off: Schedule | undefined;
    try {
      // Whatever it was as the form opened: somebody may have switched it on since. One that is off stays as it is.
      off = await requests.update(old.id, { enabled: false });
      show(off);
    } catch (error) {
      const now = await requests.read().catch(() => null);
      off = now?.find((s) => s.id === old.id);
      if (!now || off?.state === "active") {
        if (made.current) noteStillOn(machine, { old: old.id, made: made.current.id, reason: messageOf(error) });
        setTrouble({ kind: "both-on", message: messageOf(error) });
        return;
      }
      // Deleted meanwhile: there is none left to ask about.
      if (!off) return finish();
    }
    forgetStillOn(machine, old.id);
    const remove = await ask(
      off?.state === "needs_approval"
        ? t("The new task is saved. The old one still waits for your approval, and would run beside it. Delete the old one and its run records? The sessions it started are kept.")
        : t("The new task is saved, and the old one is off. Delete the old one and its run records? The sessions it started are kept."),
      {
        title: plainName(old.name),
        danger: true,
        confirmLabel: t("delete the old one"),
        cancelLabel: off?.state === "needs_approval" ? t("keep it") : t("keep it, switched off"),
      },
    );
    if (remove) {
      try {
        await requests.remove(old.id);
      } catch (error) {
        setTrouble({ kind: "kept", message: messageOf(error) });
        return;
      } finally {
        void requests.refresh();
      }
    }
    await finish();
  };

  const create = async (filled: Filled) => {
    made.current = await requests.create(createBody(filled));
    setStored(true);
    show(made.current);
    if (replaces) await retire(replaces);
    else await finish();
  };

  const change = async (filled: Filled, before: StartSessionSchedule) => {
    let now: Schedule[];
    try {
      now = await requests.read();
    } catch (error) {
      setTrouble({ kind: "unread", message: messageOf(error) });
      return;
    }
    const found = now.find((s) => s.id === before.id);
    if (!found) {
      setTrouble({ kind: "gone" });
      return;
    }
    const latest = asStartSessionSchedule(found);
    const known = seen.current ?? before;
    const changes = found.updatedAt === known.updatedAt ? [] : changesBetween(known, found);
    if (changes.length > 0 || !latest) {
      setTrouble({ kind: "changed", latest, changes, loses: losesRecurring(filled, before, found) });
      return;
    }
    const body = updateBody(filled, before, latest);
    if (body) show(await requests.update(before.id, body));
    setStored(true);
    await finish();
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
  const save = (filled: Filled) => run(() => (opened ? change(filled, opened) : create(filled)));

  return {
    save,
    saving,
    /** Nothing of the form is left to lose, whatever is still to be said about another task. */
    stored,
    trouble,
    ask,
    /** Save over what somebody else changed: only what this form changed, on top of theirs. */
    saveMine: (filled: Filled, latest: StartSessionSchedule) => {
      seen.current = latest;
      return save(filled);
    },
    /** The task was deleted meanwhile: what is in the form, as a task of its own. */
    saveAsNew: (filled: Filled) =>
      run(() => create({ ...filled, form: { ...filled.form, missed: missedOf(filled.form, opened) } })),
    retryRetire: () => run(async () => (replaces ? retire(replaces) : undefined)),
  };
}
