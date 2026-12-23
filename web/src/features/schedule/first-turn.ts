/*
 * Whether the first turn a run started is still going.
 *
 * A run without an outcome does not say so by itself: one carried over from an
 * older version never gets an outcome, and one the server lost sight of keeps
 * none. So the session has to say it too: it is working, and in a turn that
 * began when the run did, not in a later one.
 */
import { useCallback } from "react";
import { feedRow, useGlobalFeedSelector, type GlobalFeedState } from "@/app/global-feed";
import { useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import { parseScheduleSessionRef } from "./approval-model";
import type { ScheduleRun } from "./schedule-words";

/** A session's first turn begins within this of its run: the CLI has to start first. */
const STARTS_WITHIN_MS = 5 * 60_000;

export function firstTurnGoing(run: ScheduleRun | null | undefined, state: GlobalFeedState, machine: MachineKey): boolean {
  if (!run || run.status !== "started" || run.outcome !== null || run.finishedAt !== null) return false;
  const session = parseScheduleSessionRef(run.sessionRef);
  const row = session ? feedRow(state, { machine, ...session }) : undefined;
  if (row?.activity !== "working") return false;
  // Some CLIs do not say when the turn began; the open run is then the best there is.
  const began = Date.parse(row.resident?.turnStartedAt ?? "");
  return Number.isNaN(began) || began <= Date.parse(run.firedAt) + STARTS_WITHIN_MS;
}

export function useFirstTurnGoing(run: ScheduleRun | null | undefined): boolean {
  const machine = useMachine();
  const select = useCallback((state: GlobalFeedState) => firstTurnGoing(run, state, machine), [run, machine]);
  return useGlobalFeedSelector(select);
}
