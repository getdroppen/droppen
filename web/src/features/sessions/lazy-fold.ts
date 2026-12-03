import { useCallback, useEffect, useRef, useState, type SyntheticEvent } from "react";
import { OPEN_FOLD_EVENT } from "@/features/sessions/session-search";

/**
 * Controlled `<details>` disclosure state that defers mounting the fold's body
 * until opened, while still responding to in-session search's `OPEN_FOLD_EVENT`.
 */
export function useLazyFold(defaultOpen = false) {
  const [open, setOpen] = useState(defaultOpen);
  const ref = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const onOpenFold = () => setOpen(true);
    el.addEventListener(OPEN_FOLD_EVENT, onOpenFold);
    return () => el.removeEventListener(OPEN_FOLD_EVENT, onOpenFold);
  }, []);
  const onToggle = useCallback((e: SyntheticEvent<HTMLDetailsElement>) => {
    if (e.target !== e.currentTarget) return;
    setOpen(e.currentTarget.open);
  }, []);
  return { open, ref, onToggle };
}
