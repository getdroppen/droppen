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
  asStartSessionSchedule,
  schedulesKey,
  type Schedule,
  type SchedulesQueryResult,
  type StartSessionSchedule,
} from "../approval-model";
import { useScheduleRequests } from "../use-schedule-actions";
import { changesBetween, createBody, missedOf, updateBody, type FieldChange, type Filled } from "./editor-model";

export type SaveTrouble =
  /** Refused, or it never got there. Nothing was saved. */
  | { kind: "failed"; message: string }
  /** The task as it is now could not be read, so nothing was sent. */
  | { kind: "unread"; message: string }
  | { kind: "gone" }
  | { kind: "changed"; latest: StartSessionSchedule | null; changes: FieldChange[] }
  /** The copy is saved and on, and the task it stands in for could not be switched off. */
  | { kind: "both-on"; message: string };

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error));

export function useSaveSchedule({
  opened,
  openedAtMs,
  replaces,
  reread,
  onDone,
}: {
  /** The task being edited, as it was when the form opened; null for a new one. */
  opened: StartSessionSchedule | null;
  openedAtMs: number;
  /** An older task this new one stands in for. */
  replaces: Schedule | null;
  /** Ask the device for its schedules again. */
  reread: () => Promise<SchedulesQueryResult | undefined>;
  onDone: () => void;
}) {
  const { t } = useTranslation();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const requests = useScheduleRequests();
  const [saving, setSaving] = useState(false);
  const [trouble, setTrouble] = useState<SaveTrouble | null>(null);
  /** The copy the person has seen and said "mine all the same" about. */
  const seen = useRef<StartSessionSchedule | null>(null);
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

  const create = async (filled: Filled) => {
    show(await requests.create(createBody(filled)));
    if (replaces) await retire(replaces);
    else onDone();
  };

  const change = async (filled: Filled, before: StartSessionSchedule) => {
    const list = await reread();
    if (list?.status !== "ok") {
      setTrouble({ kind: "unread", message: list && "message" in list ? list.message : t("could not reach this device") });
      return;
    }
    const found = list.schedules.find((s) => s.id === before.id);
    if (!found) {
      setTrouble({ kind: "gone" });
      return;
    }
    const latest = asStartSessionSchedule(found);
    const known = seen.current ?? before;
    const changes = found.updatedAt === known.updatedAt ? [] : changesBetween(known, found);
    if (changes.length > 0 || !latest) {
      setTrouble({ kind: "changed", latest, changes });
      return;
    }
    const body = updateBody(filled, before, latest, openedAtMs);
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
  const save = (filled: Filled) => run(() => (opened ? change(filled, opened) : create(filled)));

  return {
    save,
    saving,
    trouble,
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
