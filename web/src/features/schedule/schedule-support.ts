/*
 * What a device with `/api/schedules` can do beyond the first release of it,
 * read from what it already sent: asking would mean making a schedule.
 *
 * - `basic`: the first release. It starts sessions, and nothing more.
 * - `full`: it also sends messages to a session and tells one of failures.
 *
 * A device writes every field it knows, so a schedule with `notifyOnFailure`
 * on it (as null, too) settles it. With no schedule to read, its version has
 * to do, and a build between two releases carries the older one's number: it
 * is taken for the older, until the first schedule says otherwise.
 */
import { useQueryClient } from "@tanstack/react-query";
import { useFeedSettings } from "@/app/global-feed";
import { useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { mq } from "@/lib/machines/query";
// Types only: what reads a schedule is not to load with every session.
import type { Schedule, SchedulesQueryResult } from "./approval-model";

export const schedulesKey = (machine: MachineKey) => mq(machine, "schedules");

export type ScheduleSupport = "basic" | "full";

/** The last release without messages and failure notices. */
const LAST_BASIC: readonly [number, number, number] = [0, 2, 160];

function isNewer(version: string | null | undefined): boolean {
  const trimmed = version?.trim() ?? "";
  if (/\+preview\b/i.test(trimmed)) return true;
  const match = /^v?(\d+)\.(\d+)\.(\d+)/.exec(trimmed);
  if (!match) return false;
  const parts = [Number(match[1]), Number(match[2]), Number(match[3])];
  const at = parts.findIndex((part, i) => part !== LAST_BASIC[i]);
  return at >= 0 && parts[at]! > LAST_BASIC[at]!;
}

export function scheduleSupport(schedules: readonly Schedule[], serverVersion: string | null | undefined): ScheduleSupport {
  // The type says every one has it; the first release's have not.
  if (schedules.some((schedule) => Object.hasOwn(schedule, "notifyOnFailure") || schedule.action.kind === "send_message")) return "full";
  if (schedules.length > 0) return "basic";
  return isNewer(serverVersion) ? "full" : "basic";
}

/** Whether this device can send a session a message at a set time, by what the page already knows of it: nothing is asked. */
export function useSendsMessages(): boolean {
  const machine = useMachine();
  const version = useFeedSettings()?.serverVersion;
  const seen = useQueryClient().getQueriesData<SchedulesQueryResult>({ queryKey: schedulesKey(machine) });
  const schedules = seen.flatMap(([, result]) => (result?.status === "ok" ? result.schedules : []));
  return scheduleSupport(schedules, version) === "full";
}
