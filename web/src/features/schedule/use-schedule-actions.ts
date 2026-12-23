/*
 * Switching a schedule on and off, running it now and deleting it. Each
 * answers with the schedule or the run it changed, so the row says what came
 * of it at once instead of waiting for the next refresh.
 */
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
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

export type ScheduleCreate = components["schemas"]["ScheduleCreate"];
export type ScheduleUpdate = components["schemas"]["ScheduleUpdate"];
type ScheduleList = components["schemas"]["ScheduleList"];

/** A schedule's runs, by how many are asked for at a time; without `page`, all of them, to invalidate. */
export const scheduleRunsKey = (machine: MachineKey, id: string, page?: number) =>
  page === undefined ? mq(machine, "schedule-runs", id) : mq(machine, "schedule-runs", id, page);

/** Ask again for the list, and for `id`'s runs when some are on the page. */
export function useRefreshSchedules(): (id?: string) => Promise<void> {
  const machine = useMachine();
  const queryClient = useQueryClient();
  return async (id) => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: schedulesKey(machine) }),
      id !== undefined ? queryClient.invalidateQueries({ queryKey: scheduleRunsKey(machine, id) }) : undefined,
    ]);
  };
}

interface Answer<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

/** Make a request about a schedule: its answer's body, or an error in the page's words. */
function useAsk() {
  const { t } = useTranslation();
  const refresh = useRefreshSchedules();
  return async <T,>(what: ScheduleRequest, request: () => Promise<Answer<T>>): Promise<T | undefined> => {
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
}

export function useToggleSchedule(id: string) {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const ask = useAsk();
  const refresh = useRefreshSchedules();
  return useMutation({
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
}

export function useRunSchedule(id: string) {
  const api = useApi();
  const ask = useAsk();
  const refresh = useRefreshSchedules();
  return useMutation({
    mutationFn: () =>
      ask<ScheduleRun | null>("run", () => api.POST("/api/schedules/{id}/run", { params: { path: { id } } })),
    onSuccess: () => void refresh(id),
  });
}

export function useRemoveSchedule(id: string) {
  const api = useApi();
  const ask = useAsk();
  const refresh = useRefreshSchedules();
  return useMutation({
    mutationFn: async () => {
      await ask("delete", () => api.DELETE("/api/schedules/{id}", { params: { path: { id } } }));
      // The row leaves once the list no longer has it, not a moment before.
      await refresh();
    },
  });
}

/** The form's requests, one after another as its save needs them; each throws in the page's words. */
export function useScheduleRequests() {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const ask = useAsk();
  const refresh = useRefreshSchedules();
  return {
    refresh,
    /** Every schedule of this device as it is now, whatever page or device is on the screen by then. */
    read: async (): Promise<Schedule[]> => {
      const list = await ask<ScheduleList>("list", () => api.GET("/api/schedules"));
      if (!Array.isArray(list?.schedules)) throw new Error(t("could not reach this device"));
      const { schedules, unsupported } = list;
      queryClient.setQueriesData<SchedulesQueryResult>({ queryKey: schedulesKey(machine) }, (known) =>
        known?.status === "ok" ? { ...known, schedules, unsupported: unsupported ?? [] } : known,
      );
      return schedules;
    },
    create: (body: ScheduleCreate) => ask<Schedule>("change", () => api.POST("/api/schedules", { body })),
    update: (id: string, body: ScheduleUpdate) =>
      ask<Schedule>("change", () => api.PATCH("/api/schedules/{id}", { params: { path: { id } }, body })),
    remove: (id: string) => ask("delete", () => api.DELETE("/api/schedules/{id}", { params: { path: { id } } })),
  };
}
