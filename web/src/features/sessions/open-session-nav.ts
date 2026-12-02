/*
 * The way a transcript's rows open another session of the same device: the
 * value of `OpenSessionContext` for the view that shows them.
 */
import { useMemo, useRef } from "react";
import { useMachineNavigate } from "@/app/machine-route";
import { useHomeMachine, useMachine } from "@/lib/machines/context";
import { machinePath } from "@/lib/machines/routes";
import { sessionAddress, type OpenSessionNav } from "@/features/sessions/transcript-context";

/**
 * Open a session of this view's machine: `onOpenSession` when the view shows
 * sessions in its own place (a split pane), else the session's page.
 *
 * Stable for as long as the machine is: the callback is read when a link is
 * followed, not when the rows are drawn, so a view that passes a new one on
 * every render does not redraw every row that links somewhere.
 */
export function useOpenSessionNav(onOpenSession?: (source: "claude" | "codex" | "acp", id: string) => void): OpenSessionNav {
  const machine = useMachine();
  const home = useHomeMachine();
  const navigate = useMachineNavigate();
  const latest = useRef(onOpenSession);
  latest.current = onOpenSession;
  return useMemo(
    () => ({
      href: (source, id) => machinePath(machine, sessionAddress(source, id), home),
      open: (source, id) => {
        const open = latest.current;
        if (open) open(source, id);
        else void navigate({ to: "/sessions/$source/$id", params: { source, id } });
      },
    }),
    [machine, home, navigate],
  );
}
