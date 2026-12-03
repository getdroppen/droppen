import { useCallback, useEffect, useLayoutEffect, useRef, useState, type SyntheticEvent } from "react";
import { FOLD_MOUNTED_EVENT, OPEN_FOLD_EVENT } from "@/features/sessions/session-search";

/** Dispatch a custom fold event using the element's own window `Event` constructor. */
export function dispatchFoldEvent(el: Element, type: string, bubbles = false): void {
  const EventCtor = el.ownerDocument?.defaultView?.Event ?? Event;
  el.dispatchEvent(new EventCtor(type, { bubbles }));
}

/**
 * Controlled `<details>` disclosure state that defers mounting the fold's body
 * until opened, while still responding to in-session search's `OPEN_FOLD_EVENT`
 * (including when a row transitions from a plain `<div>` to `<details>` after
 * mount) and signalling `FOLD_MOUNTED_EVENT` right after the body commits.
 */
export function useLazyFold(defaultOpen = false) {
  const [open, setOpen] = useState(defaultOpen);
  const elRef = useRef<HTMLDetailsElement | null>(null);
  const onOpenFoldRef = useRef<(() => void) | null>(null);
  if (!onOpenFoldRef.current) onOpenFoldRef.current = () => setOpen(true);

  const ref = useCallback((node: HTMLDetailsElement | null) => {
    const prev = elRef.current;
    if (prev === node) return;
    const handler = onOpenFoldRef.current!;
    if (prev) prev.removeEventListener(OPEN_FOLD_EVENT, handler);
    elRef.current = node;
    if (node) node.addEventListener(OPEN_FOLD_EVENT, handler);
  }, []);

  useEffect(() => {
    return () => {
      if (elRef.current && onOpenFoldRef.current) {
        elRef.current.removeEventListener(OPEN_FOLD_EVENT, onOpenFoldRef.current);
      }
    };
  }, []);

  useLayoutEffect(() => {
    if (!open) return;
    let cancelled = false;
    queueMicrotask(() => {
      if (cancelled || !elRef.current?.isConnected) return;
      dispatchFoldEvent(elRef.current, FOLD_MOUNTED_EVENT, true);
    });
    return () => {
      cancelled = true;
    };
  }, [open]);

  const onToggle = useCallback((e: SyntheticEvent<HTMLDetailsElement>) => {
    if (e.target !== e.currentTarget) return;
    setOpen(e.currentTarget.open);
  }, []);

  return { open, ref, onToggle };
}
