import { useRef } from "react";

/**
 * How long after a field's `compositionend` an Enter (or Esc) on it still
 * belongs to the composition. Safari and the macOS app's WKWebView end some
 * CJK input methods' composition first and then deliver the key that
 * confirmed the candidate as an ordinary keydown — `isComposing` false,
 * `keyCode` 13, not 229 — a few milliseconds later.
 */
export const COMPOSITION_END_GRACE_MS = 100;

/** The clock the grace window reads; a test sets its own. */
export const imeClock = { now: (): number => performance.now() };

/** The keys a composition's confirmation arrives as once it has ended. */
const CONFIRMING_KEYS = ["Enter", "Escape"];
/** Keys that only qualify another, and say nothing of the reader having moved on. */
const MODIFIER_KEYS = ["Shift", "Control", "Alt", "AltGraph", "Meta", "CapsLock", "Fn"];

/** The last composition's end, and the one key that has taken its grace (`claimed`). */
let lastEnd: { target: EventTarget | null; at: number; claimed: KeyboardEvent | null } | null = null;

/** A composition ended on `event.target`: a key on the same field just after it is still the input method's. */
export function noteCompositionEnd(event: { target: EventTarget | null }): void {
  lastEnd = { target: event.target, at: imeClock.now(), claimed: null };
}

/**
 * Whether `event` is the one key the last composition's end gives its grace
 * to: an Enter or Esc on the same field, inside the window, and the first such
 * key — asked about as often as anything likes, it stays the same answer.
 * Held down, that key repeats: its repeats are the input method's as well,
 * for as long as it is held (see below for what lets it go).
 */
function graceFor(event: KeyboardEvent): boolean {
  if (lastEnd === null || !CONFIRMING_KEYS.includes(event.key) || lastEnd.target !== event.target) return false;
  if (lastEnd.claimed !== null) return lastEnd.claimed === event || (event.repeat && event.key === lastEnd.claimed.key);
  if (imeClock.now() - lastEnd.at >= COMPOSITION_END_GRACE_MS) return false;
  lastEnd.claimed = event;
  return true;
}

// Every field, not only the ones that track their own composition
// (`useImeComposition`): listeners on the document, in the capture phase, so
// that nothing below them can keep the end from being heard. Until a key has
// taken it, the grace ends with the first thing that is the reader's own
// rather than the input method's: another key pressed or let go, a character
// typed. It is spent on one key: an Enter or Esc that nobody asked about still
// takes it, on its way back up. Once taken, it is that key's while it is held,
// whatever else is pressed meanwhile (Ctrl, a letter); it is let go with the
// key's own key-up, with the key pressed anew (not its repeat: it was let go,
// whether or not that was heard), or with focus leaving the field, after which
// its key-up may go unheard.
if (typeof document !== "undefined") {
  const endGrace = () => {
    lastEnd = null;
  };
  document.addEventListener("compositionend", noteCompositionEnd, true);
  document.addEventListener(
    "keydown",
    (event) => {
      if (lastEnd === null || event.isComposing || event.keyCode === 229) return;
      const { claimed } = lastEnd;
      if (claimed !== null) {
        if (event !== claimed && event.key === claimed.key && !event.repeat) endGrace();
      } else if (!CONFIRMING_KEYS.includes(event.key) && !MODIFIER_KEYS.includes(event.key)) endGrace();
    },
    true,
  );
  document.addEventListener("keydown", (event) => void graceFor(event));
  document.addEventListener(
    "keyup",
    (event) => {
      if (lastEnd === null || event.isComposing) return;
      const { claimed } = lastEnd;
      if (claimed !== null ? event.key === claimed.key : !MODIFIER_KEYS.includes(event.key)) endGrace();
    },
    true,
  );
  document.addEventListener(
    "input",
    (event) => {
      if (lastEnd === null || lastEnd.claimed !== null) return;
      if ("inputType" in event && event.inputType === "insertText" && !(event as InputEvent).isComposing) endGrace();
    },
    true,
  );
  const focusGone = (event: Event) => {
    if (lastEnd !== null && lastEnd.claimed !== null && (event.target === window || event.target === lastEnd.target)) endGrace();
  };
  document.addEventListener("focusout", focusGone, true);
  window.addEventListener("blur", focusGone);
}

/**
 * True when this keydown belongs to an IME composition session — e.g. the
 * Enter that confirms a candidate — and must not trigger send/submit.
 * keyCode 229 covers Safari, where the confirming keydown can arrive after
 * compositionend has already fired; the grace after it covers the input
 * methods whose confirming key comes as a plain one instead: the first Enter
 * or Esc on that field inside the window, unless the reader did something
 * else first; and its repeats while it is held.
 */
export function isImeKeydown(e: KeyboardEvent | React.KeyboardEvent<Element>): boolean {
  const native = "nativeEvent" in e ? e.nativeEvent : e;
  if (native.isComposing || native.keyCode === 229) return true;
  return graceFor(native);
}

/** The send chord, held down or not: Enter, no IME, and the modifier the prefs ask for (otherwise Shift+Enter is a newline). */
export function isSendChord(e: React.KeyboardEvent<Element>, enterSendsModifier: boolean): boolean {
  if (e.key !== "Enter" || isImeKeydown(e)) return false;
  return enterSendsModifier ? e.metaKey || e.ctrlKey : !e.shiftKey;
}

/**
 * The send chord, pressed. A key held down repeats its keydown, and one press
 * is one message: a field swallows the repeats ([`isSendChord`]) rather than
 * typing them as newlines into the box the press emptied.
 */
export function isSendKeydown(e: React.KeyboardEvent<Element>, enterSendsModifier: boolean): boolean {
  return !e.repeat && isSendChord(e, enterSendsModifier);
}

/**
 * Tracks an active IME composition on a textarea. While composing, a
 * controlled value must only mirror the DOM (no persistence, no fan-out to
 * other subscribers): any externally-driven value rewrite aborts the
 * composition mid-way and commits the segmented preedit (e.g. macOS Pinyin's
 * "ba sh" for "bash") as literal text. onCommit fires with the final value
 * once the IME session ends — which is also where the grace window for its
 * confirming key starts ([`noteCompositionEnd`]).
 */
export function useImeComposition(onCommit: (value: string) => void) {
  const composingRef = useRef(false);
  return {
    isComposing: composingRef,
    props: {
      onCompositionStart: () => {
        composingRef.current = true;
      },
      onCompositionEnd: (e: React.CompositionEvent<HTMLTextAreaElement>) => {
        composingRef.current = false;
        noteCompositionEnd(e);
        onCommit(e.currentTarget.value);
      },
    },
  };
}
