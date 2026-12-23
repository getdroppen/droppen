/*
 * The line a composer shows once voice input has been cancelled by the window
 * crossing the phone breakpoint (`use-voice-input.ts`), or lost with the page
 * before this one in the tab: a reload while a recording or a transcription
 * was under way (`interrupted.ts`). On a phone the panes beside the routed
 * view are gone, their composers with them, and a reload builds everything
 * anew, so the composer that says it may be another one: the line is kept
 * here, outside every composer, for a few seconds, and shown by one composer on
 * screen, at the top of its box: the first the reader is in (its pane the
 * current one), else the first there is (the pane the reader is in may hold
 * no composer). There it takes room of its own: the text and the toolbar
 * below it stay where they are, none of them covered. Gone after those
 * seconds — after a reload, counted from when a composer first shows it, as
 * the page may take a while to have one — on its ×, or as a new recording
 * starts.
 *
 * It is read out from the page's one region for it (`announcer()`): a polite
 * status region of its own in the body, outside every layout, put there
 * empty as the first composer comes and kept, so a crossing only changes its
 * words. A region built with its words already in it, as a composer built
 * anew would bring, is not read out everywhere. The line in the composer is
 * no live region, so it is not read twice.
 */
import { XIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { usePaneTreeVisible } from "@/lib/pane-visibility";
import { takeInterruptedVoice } from "./interrupted";

export const RESIZED = "The window size changed: voice input was cancelled.";
export const RELOADED = "The page was reloaded: the recording or transcription under way was lost.";
/** How long the line stays. */
export const RESIZED_MS = 8_000;

interface Cancelled {
  id: number;
  /** When it goes, by `Date.now()`; null until a composer first shows it. */
  until: number | null;
  /** What cancelled it: the window crossing the breakpoint, or the page before this one going. */
  reason: "resized" | "reloaded";
}

let noted = 0;
// The page before this one in the tab went with voice input under way: said
// once this page has a composer.
let current: Cancelled | null = takeInterruptedVoice() ? { id: ++noted, until: null, reason: "reloaded" } : null;
const listeners = new Set<() => void>();
const changed = () => {
  for (const listener of listeners) listener();
};

let region: HTMLElement | null = null;

/** The page's region the line is read out from: made empty once, and kept. */
export function announcer(): HTMLElement | null {
  if (typeof document === "undefined") return null;
  if (!region?.isConnected) {
    region = document.createElement("div");
    region.setAttribute("role", "status");
    region.setAttribute("aria-live", "polite");
    region.className = "sr-only";
    region.dataset.voiceCancelledAnnounce = "";
    document.body.append(region);
  }
  return region;
}

/** Put `words` in the region (nothing, to clear it); the same words again change nothing. */
function announce(words: string): void {
  const into = announcer();
  if (into && into.textContent !== words) into.textContent = words;
}

/** Voice input was cancelled by the window crossing the breakpoint: say so, from now on for `RESIZED_MS`. */
export function noteResizeCancel(): void {
  // Emptied first: a second cancel while the first is still said is said again.
  announce("");
  current = { id: ++noted, until: Date.now() + RESIZED_MS, reason: "resized" };
  changed();
}

/** The page before this one in the tab went with voice input under way: say so. What loading this module does when it finds the mark; tests call it. */
export function noteReloadCancel(): void {
  announce("");
  current = { id: ++noted, until: null, reason: "reloaded" };
  changed();
}

/** The line's few seconds start, if they have not yet: it is on screen now. */
function startClock(id: number): void {
  if (!current || current.id !== id || current.until !== null) return;
  current = { ...current, until: Date.now() + RESIZED_MS };
  changed();
}

/** Take the line away, if it is still `id`'s. */
export function dismissResizeCancel(id?: number): void {
  if (!current || (id !== undefined && current.id !== id)) return;
  current = null;
  announce("");
  changed();
}

/** The line to show now, if any: a composer asks what has just closed its recording (tests read it, too). */
export function resizeCancelNow(): Cancelled | null {
  return current;
}

/** How many have been noted so far (tests read it). */
export function resizeCancelCount(): number {
  return noted;
}

/**
 * The composers on screen that can show the line, in the order they came on
 * screen, and whether the reader is in each. A composer keeps its place while
 * the reader moves from pane to pane; only going off screen (or away) takes it.
 */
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
  const hereRef = useRef(here);
  hereRef.current = here;
  // The region in the page long before a crossing: there is one as soon as there is a composer.
  useEffect(() => void announcer(), []);
  // A seat taken once on screen, at the end of the line, and given up off screen or gone.
  useEffect(() => {
    if (!visible) return;
    seats.set(seat, hereRef.current);
    changed();
    return () => {
      seats.delete(seat);
      changed();
    };
  }, [seat, visible]);
  // The reader moving in or out of its pane: the seat says so where it is.
  useEffect(() => {
    if (!seats.has(seat) || seats.get(seat) === here) return;
    seats.set(seat, here);
    changed();
  }, [seat, here]);
  const line = useSyncExternalStore(subscribe, () => (shower() === seat ? current : null), () => null);
  useEffect(() => {
    if (!line) return;
    if (line.until === null) {
      startClock(line.id);
      return;
    }
    const timer = setTimeout(() => dismissResizeCancel(line.id), Math.max(0, line.until - Date.now()));
    return () => clearTimeout(timer);
  }, [line]);
  // Past its few seconds it is not shown, even before the clock above has let it go.
  const shown = line && (line.until === null || line.until > Date.now()) ? line : null;
  const words = t(shown?.reason === "reloaded" ? RELOADED : RESIZED);
  // Read out by the region, as the line shows.
  useEffect(() => {
    if (shown) announce(words);
  }, [shown, words]);
  if (!shown) return null;
  return (
    <div data-voice-cancelled={shown.reason} className="flex items-start gap-1.5 px-2.5 pt-1.5 text-2xs leading-4">
      <span className="min-w-0 flex-1 text-muted">{words}</span>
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
  );
}
