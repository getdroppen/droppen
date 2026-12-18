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

let lastEnd: { target: EventTarget | null; at: number } | null = null;

/** A composition ended on `event.target`: a key on the same field just after it is still the input method's. */
export function noteCompositionEnd(event: { target: EventTarget | null }): void {
  lastEnd = { target: event.target, at: imeClock.now() };
}

// Every field, not only the ones that track their own composition
// (`useImeComposition`): one listener on the document, in the capture phase,
// so that nothing below it can keep the end from being heard.
if (typeof document !== "undefined") document.addEventListener("compositionend", noteCompositionEnd, true);

/**
 * True when this keydown belongs to an IME composition session — e.g. the
 * Enter that confirms a candidate — and must not trigger send/submit.
 * keyCode 229 covers Safari, where the confirming keydown can arrive after
 * compositionend has already fired; the grace window after it covers the
 * input methods whose confirming key comes as a plain one instead.
 */
export function isImeKeydown(e: KeyboardEvent | React.KeyboardEvent<Element>): boolean {
  const native = "nativeEvent" in e ? e.nativeEvent : e;
  if (native.isComposing || native.keyCode === 229) return true;
  return lastEnd !== null && lastEnd.target === native.target && imeClock.now() - lastEnd.at < COMPOSITION_END_GRACE_MS;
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
