/*
 * Tracks whether focus came from keyboard Tab navigation rather than a pointer
 * click or initial autoFocus. Text inputs match `:focus-visible` on autoFocus
 * and mouse clicks in Chromium, stacking a 2px outline over a 1px
 * `focus:border-fg`. Keeping the outline for Tab navigation avoids a
 * double-thick border on auto-focused fields while preserving keyboard rings.
 */
import { useEffect, useState } from "react";

/** True after a keyboard `Tab` press until the next pointer interaction. */
export function useKeyboardFocusMode(): boolean {
  const [kbFocus, setKbFocus] = useState(false);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Tab") setKbFocus(true);
    };
    const onPointerDown = () => setKbFocus(false);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("pointerdown", onPointerDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("pointerdown", onPointerDown, true);
    };
  }, []);

  return kbFocus;
}
