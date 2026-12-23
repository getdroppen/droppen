/*
 * Switching a schedule on and off, running it now and deleting it. Each
 * answers with the schedule or the run it changed, so the row says what came
 * of it at once instead of waiting for the next refresh.
 */
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { useApi, useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { mq } from "@/lib/machines/query";
import {
  classifyScheduleFailure,
  schedulesKey,
  type Schedule,
  type ScheduleRequest,
  type SchedulesQueryResult,
} from "./approval-model";
import type { ScheduleRun } from "./schedule-words";

export const scheduleRunsKey = (machine: MachineKey, id: string) => mq(machine, "schedule-runs", id);

interface Answer<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

export function useScheduleActions(id: string) {
  const api = useApi();
  const machine = useMachine();
  const { t } = useTranslation();
  const queryClient = useQueryClient();

  const refresh = () => queryClient.invalidateQueries({ queryKey: schedulesKey(machine) });

  /** The answer's body, or an error in the page's words. */
  const ask = async <T,>(what: ScheduleRequest, request: () => Promise<Answer<T>>): Promise<T | undefined> => {
    let answer: Answer<T>;
    try {
      answer = await request();
    } catch (thrown) {
      throw new Error(classifyScheduleFailure(null, null, t, thrown, what).message);
    }
    if (answer.error !== undefined || !answer.response.ok) {
      // Refused over something that changed elsewhere: show it as it is now.
      if (answer.response.status === 409 || answer.response.status === 404) void refresh();
      throw new Error(classifyScheduleFailure(answer.response.status, answer.error, t, undefined, what).message);
    }
    return answer.data;
  };

  const toggle = useMutation({
    mutationFn: (enabled: boolean) =>
      ask<Schedule>("change", () =>
        api.PATCH("/api/schedules/{id}", { params: { path: { id } }, body: { enabled } }),
      ),
    onSuccess: (saved) => {
      if (saved) {
        queryClient.setQueriesData<SchedulesQueryResult>({ queryKey: schedulesKey(machine) }, (known) =>
          known?.status === "ok"
            ? { ...known, schedules: known.schedules.map((s) => (s.id === saved.id ? saved : s)) }
            : known,
        );
      }
      void refresh();
    },
  });

  const run = useMutation({
    mutationFn: () =>
      ask<ScheduleRun | null>("run", () => api.POST("/api/schedules/{id}/run", { params: { path: { id } } })),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: scheduleRunsKey(machine, id) });
      void refresh();
    },
  });

  const remove = useMutation({
    mutationFn: () => ask("delete", () => api.DELETE("/api/schedules/{id}", { params: { path: { id } } })),
    // The row leaves once the list no longer has it, not a moment before.
    onSuccess: () => refresh(),
  });

  return { toggle, run, remove };
}
