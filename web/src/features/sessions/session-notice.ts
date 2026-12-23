/*
 * What the strip over the list of sessions says: a failure, what went with an
 * archived session, one that was not archived after all. Said while there is
 * no list on the page, it waits for the next one.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import type { NoticeSignal } from "@/components/notice";

interface SessionNotice {
  message: string;
  signal: NoticeSignal;
  copyValue?: string;
}

const SAY = "droppen:session-notice";
const TAKE_BACK = "droppen:session-notice-back";

/** What no list has shown yet. */
let unheard: SessionNotice | null = null;

/** Put a notice in the strip, in place of the one that is there. */
export function emitSessionNotice(message: string, signal: NoticeSignal = "warn", copyValue?: string) {
  if (typeof window === "undefined" || !message) return;
  const notice = { message, signal, copyValue };
  // A list that shows it cancels the event.
  const missed = window.dispatchEvent(new CustomEvent(SAY, { detail: notice, cancelable: true }));
  unheard = missed ? notice : null;
}

/** Take a notice out of the strip again. False when it was no longer there: dismissed, or another took its place. */
export function takeBackSessionNotice(message: string): boolean {
  if (typeof window === "undefined" || !message) return false;
  if (unheard?.message === message) {
    unheard = null;
    return true;
  }
  return !window.dispatchEvent(new CustomEvent(TAKE_BACK, { detail: message, cancelable: true }));
}

/** The strip of the list that is on the page, and what puts something in it. */
export function useSessionNotice() {
  const [notice, setShown] = useState<SessionNotice | null>(null);
  const shown = useRef<SessionNotice | null>(null);
  const show = useCallback((next: SessionNotice | null) => {
    shown.current = next;
    setShown(next);
  }, []);
  const setNotice = useCallback(
    (message: string | null, signal: NoticeSignal = "failed", copyValue?: string) => show(message ? { message, signal, copyValue } : null),
    [show],
  );
  useEffect(() => {
    if (unheard) {
      show(unheard);
      unheard = null;
    }
    const onSay = (e: Event) => {
      e.preventDefault();
      show((e as CustomEvent<SessionNotice>).detail);
    };
    const onTakeBack = (e: Event) => {
      if (shown.current?.message !== (e as CustomEvent<string>).detail) return;
      e.preventDefault();
      show(null);
    };
    window.addEventListener(SAY, onSay);
    window.addEventListener(TAKE_BACK, onTakeBack);
    return () => {
      window.removeEventListener(SAY, onSay);
      window.removeEventListener(TAKE_BACK, onTakeBack);
    };
  }, [show]);
  return [notice, setNotice] as const;
}
