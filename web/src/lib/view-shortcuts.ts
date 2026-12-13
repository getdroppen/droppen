/*
 * The app's own chords that change what is behind a modal: split or stack a
 * pane (Cmd/Ctrl+D, +Shift), open a new session (Cmd/Ctrl+Shift+O, and
 * Cmd/Ctrl+N in the desktop app), find in a session (Cmd/Ctrl+F). While
 * something holds them — the recording modal, whose transcription goes into
 * the composer behind it — they do nothing, and the browser's own use of the
 * chord (a bookmark, its find) is kept off too. Each of those shortcuts asks
 * `viewShortcutsHeld()` before it acts.
 */
let holds = 0;

/** Hold the chords until the returned function is called (once; later calls do nothing). */
export function holdViewShortcuts(): () => void {
  holds++;
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    holds--;
  };
}

export function viewShortcutsHeld(): boolean {
  return holds > 0;
}
