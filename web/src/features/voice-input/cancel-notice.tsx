/*
 * The line a composer shows once voice input has been cancelled by the window
 * crossing the phone breakpoint (`use-voice-input.ts`). The layout on the
 * other side is built anew, so the composer that says it is most often a new
 * one: the line is kept here, outside every composer, for a few seconds, and
 * shown by one composer on screen, at the top of its box: the first the
 * reader is in (its pane the current one), else the first there is (the pane
 * the reader is in may hold no composer). There it takes room of its own: the
 * text and the toolbar below it stay where they are, none of them covered.
 * Gone after those seconds, on its ×, or as a new recording starts. Read out
 * politely: its region is in the page before the line is put in it.
 */
import { XIcon } from "@phosphor-icons/react";
import { useEffect, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { usePaneTreeVisible } from "@/lib/pane-visibility";

export const RESIZED = "The window size changed: voice input was cancelled.";
/** How long the line stays. */
export const RESIZED_MS = 8_000;

interface Cancelled {
  id: number;
  /** When it goes, by `Date.now()`. */
  until: number;
}

let current: Cancelled | null = null;
let noted = 0;
const listeners = new Set<() => void>();
const changed = () => {
  for (const listener of listeners) listener();
};

/** Voice input was cancelled by the window crossing the breakpoint: say so, from now on for `RESIZED_MS`. */
export function noteResizeCancel(): void {
  current = { id: ++noted, until: Date.now() + RESIZED_MS };
  changed();
}

/** Take the line away, if it is still `id`'s. */
export function dismissResizeCancel(id?: number): void {
  if (!current || (id !== undefined && current.id !== id)) return;
  current = null;
  changed();
}

/** The line to show now, if any (tests read it). */
export function resizeCancelNow(): Cancelled | null {
  return current;
}

/** How many have been noted so far (tests read it). */
export function resizeCancelCount(): number {
  return noted;
}

/** The composers on screen that can show the line, in the order they came, and whether the reader is in each. */
const seats = new Map<number, boolean>();
let seated = 0;

/** The one that shows it: the first the reader is in, else the first there is. */
function shower(): number | undefined {
  let first: number | undefined;
  for (const [seat, here] of seats) {
    if (here) return seat;
    first ??= seat;
  }
  return first;
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => void listeners.delete(listener);
}

/** The line, in a composer's box; `here`: the reader is in that composer's pane. */
export function VoiceCancelled({ here }: { here: boolean }) {
  const { t } = useTranslation();
  const visible = usePaneTreeVisible();
  const [seat] = useState(() => ++seated);
  // Taken once on screen, after the region is in the page: a line already in
  // it as it appears is not read out everywhere.
  useEffect(() => {
    if (!visible) return;
    seats.set(seat, here);
    changed();
    return () => {
      seats.delete(seat);
      changed();
    };
  }, [seat, here, visible]);
  const line = useSyncExternalStore(subscribe, () => (shower() === seat ? current : null), () => null);
  useEffect(() => {
    if (!line) return;
    const timer = setTimeout(() => dismissResizeCancel(line.id), Math.max(0, line.until - Date.now()));
    return () => clearTimeout(timer);
  }, [line]);
  // Past its few seconds it is not shown, even before the clock above has let it go.
  const shown = line && line.until > Date.now() ? line : null;
  return (
    <div role="status">
      {shown && (
        <div data-voice-cancelled="" className="flex items-start gap-1.5 px-2.5 pt-1.5 text-2xs leading-4">
          <span className="min-w-0 flex-1 text-muted">{t(RESIZED)}</span>
          <button
            type="button"
            title={t("dismiss")}
            aria-label={t("dismiss")}
            onClick={() => dismissResizeCancel(shown.id)}
            className="flex size-4 shrink-0 items-center justify-center text-faint hover:text-fg"
          >
            <XIcon className="size-3" />
          </button>
        </div>
      )}
    </div>
  );
}
