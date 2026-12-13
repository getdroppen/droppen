/*
 * While something holds the view — the recording modal, whose transcription
 * goes into the composer behind it — nothing changes what is behind it:
 * - the app's own chords do nothing: split or stack a pane (Cmd/Ctrl+D,
 *   +Shift), open a new session (Cmd/Ctrl+Shift+O, and Cmd/Ctrl+N in the
 *   desktop app), find in a session (Cmd/Ctrl+F); the browser's own use of
 *   the chord (a bookmark, its find) is kept off too. Each asks `viewHeld()`
 *   before it acts;
 * - the layout keeps to its side of the phone breakpoint (`PaneArea`, through
 *   `useViewHeld()`): the other side builds the routed view anew. It follows
 *   the window once the hold is let go.
 */
import { useSyncExternalStore } from "react";

let holds = 0;
const listeners = new Set<() => void>();
const changed = () => {
  for (const listener of listeners) listener();
};

/** Hold the view until the returned function is called (once; later calls do nothing). */
export function holdView(): () => void {
  holds++;
  if (holds === 1) changed();
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    holds--;
    if (holds === 0) changed();
  };
}

export function viewHeld(): boolean {
  return holds > 0;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** `viewHeld()`, for a component that re-renders as the hold comes and goes. */
export function useViewHeld(): boolean {
  return useSyncExternalStore(subscribe, viewHeld, viewHeld);
}
