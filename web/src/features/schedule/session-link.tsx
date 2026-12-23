/*
 * A session a schedule names (`<source>/<id>`): its title as the session list
 * has it, and whether the list has it at all. An archived session is not in
 * the list, and neither is a deleted one; the two cannot be told apart from
 * here, so the page only ever says the session cannot be found.
 */
import { useCallback } from "react";
import { feedRow, useGlobalFeedSelector, type GlobalFeedState } from "@/app/global-feed";
import { useMachine } from "@/lib/machines/context";
import { shortSessionRef } from "@/features/sessions/cross-session";
import { parseScheduleSessionRef } from "./approval-model";

/** The session's title, `null` when the list does not have it, `undefined` while that is not known (or `ref` names none). */
export function useSessionTitle(ref: string | null | undefined): string | null | undefined {
  const machine = useMachine();
  const select = useCallback(
    (state: GlobalFeedState): string | null | undefined => {
      const session = parseScheduleSessionRef(ref);
      if (!session || !state.sessions) return undefined;
      const row = feedRow(state, { machine, ...session });
      return row ? row.title?.trim() || shortSessionRef(ref!) : null;
    },
    [machine, ref],
  );
  return useGlobalFeedSelector(select);
}
