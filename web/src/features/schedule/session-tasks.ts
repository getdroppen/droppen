/*
 * The scheduled tasks that have to do with a session: those whose message,
 * whose reports or whose failures it is sent.
 */
import type { ApiClient } from "@/api/client";
import { plainName, type Schedule } from "./approval-model";

/** Whether it runs, or will once a person has approved it. */
function goesOn(schedule: Schedule): boolean {
  return schedule.state === "active" || (schedule.state === "needs_approval" && schedule.approval?.then === "active");
}

/** The refs of the sessions a task sends anything to. */
function receivers({ action, notifyOnFailure }: Schedule): (string | null | undefined)[] {
  return [action.kind === "send_message" ? action.target : action.reportTo, notifyOnFailure];
}

export interface SendingTask {
  id: string;
  name: string;
}

/** The tasks that go on sending to any of `sessions`; none on a device that has no such tasks. */
export async function tasksSendingTo(
  api: ApiClient,
  sessions: readonly { source: string; id: string }[],
): Promise<SendingTask[]> {
  const refs = new Set<string | null | undefined>(sessions.map(({ source, id }) => `${source}/${id}`));
  const { data } = await api.GET("/api/schedules");
  if (!Array.isArray(data?.schedules)) return [];
  const sending = data.schedules.filter((schedule) => goesOn(schedule) && receivers(schedule).some((ref) => refs.has(ref)));
  return sending.map(({ id, name }) => ({ id, name: plainName(name) }));
}
