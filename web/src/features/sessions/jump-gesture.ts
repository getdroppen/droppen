/**
 * Pointer and keyboard gesture helpers for the floating jump-to-newest button.
 *
 * - Mouse primary click triggers immediately on `pointerdown` and suppresses
 *   the follow-up synthesized `click` so unmounting the button cannot click
 *   through onto newly exposed transcript content.
 * - Touch and pen record the origin on `pointerdown` and jump only on
 *   `pointerup` when pointer travel stays strictly below {@link JUMP_TAP_SLOP_PX},
 *   preventing accidental jumps when dragging from the bottom-right corner over
 *   the transcript while still firing cleanly during trailing momentum scroll.
 */

const CLICK_SUPPRESS_AFTER_UP_MS = 120;
const CLICK_SUPPRESS_MAX_MS = 2000;

/** Maximum travel (px) for a touch/pen press on the floating jump button to count as a tap. */
export const JUMP_TAP_SLOP_PX = 10;

/** Active touch/pen press origin recorded on `pointerdown` until `pointerup` or `pointercancel`. */
export interface JumpTouchOrigin {
  pointerId: number;
  x: number;
  y: number;
}

/**
 * Suppress the synthesized follow-up `click` after a pointer jump-to-bottom so
 * taps (including slow 450–500ms presses) cannot click through onto a newly
 * exposed bottom `<summary>` row when the floating jump button unmounts.
 */
export function suppressFollowUpPointerClick(
  doc: Document | null | undefined,
  pendingRef: { current: boolean },
  opts?: { afterRelease?: boolean },
): void {
  const win = doc?.defaultView;
  if (!win) return;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let armedNextPointer = false;
  let active = true;
  const cleanup = () => {
    if (!active) return;
    active = false;
    win.removeEventListener("click", onClick, true);
    win.removeEventListener("keydown", onKeyDown, true);
    win.removeEventListener("pointerup", onPointerRelease, true);
    win.removeEventListener("pointercancel", onPointerRelease, true);
    if (armedNextPointer) win.removeEventListener("pointerdown", onNextPointerDown, true);
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    pendingRef.current = false;
  };
  const onClick = (ev: MouseEvent) => {
    cleanup();
    ev.preventDefault();
    ev.stopPropagation();
  };
  const onPointerRelease = () => {
    if (!active) return;
    if (timer !== null) clearTimeout(timer);
    timer = setTimeout(cleanup, CLICK_SUPPRESS_AFTER_UP_MS);
  };
  const onKeyDown = () => cleanup();
  const onNextPointerDown = () => cleanup();
  win.addEventListener("click", onClick, true);
  win.addEventListener("keydown", onKeyDown, true);
  if (!opts?.afterRelease) {
    win.addEventListener("pointerup", onPointerRelease, true);
    win.addEventListener("pointercancel", onPointerRelease, true);
  }
  queueMicrotask(() => {
    if (!active) return;
    armedNextPointer = true;
    win.addEventListener("pointerdown", onNextPointerDown, true);
  });
  timer = setTimeout(cleanup, opts?.afterRelease ? CLICK_SUPPRESS_AFTER_UP_MS : CLICK_SUPPRESS_MAX_MS);
}

/**
 * Handle `pointerdown` on the floating jump-to-bottom button:
 * - Mouse primary button jumps immediately and suppresses click-through.
 * - Touch and pen only record the press origin and defer jumping until `pointerup`
 *   with travel < {@link JUMP_TAP_SLOP_PX}.
 */
export function handleJumpPointerDown(
  e: {
    pointerType: string;
    button: number;
    pointerId?: number;
    clientX?: number;
    clientY?: number;
    preventDefault(): void;
    currentTarget?: {
      ownerDocument?: Document | null;
      setPointerCapture?: (pointerId: number) => void;
    } | null;
  },
  pendingRef: { current: boolean },
  jump: () => void,
  originRef?: { current: JumpTouchOrigin | null },
): void {
  if (e.pointerType === "mouse") {
    if (e.button !== 0) return;
    if (originRef) originRef.current = null;
    e.preventDefault();
    pendingRef.current = true;
    suppressFollowUpPointerClick(e.currentTarget?.ownerDocument, pendingRef);
    jump();
    return;
  }
  if (!originRef) return;
  const pointerId = e.pointerId ?? 0;
  originRef.current = {
    pointerId,
    x: e.clientX ?? 0,
    y: e.clientY ?? 0,
  };
  if (typeof e.pointerId === "number") {
    try {
      e.currentTarget?.setPointerCapture?.(e.pointerId);
    } catch {
      // Synthetic PointerEvents in tests have no active browser pointer to capture.
    }
  }
}

/**
 * Complete a touch/pen gesture on the floating jump-to-bottom button:
 * jumps only when the pointer moved strictly less than {@link JUMP_TAP_SLOP_PX},
 * and arms click-through suppression before the button unmounts.
 */
export function handleJumpPointerUp(
  e: {
    pointerType: string;
    pointerId?: number;
    clientX?: number;
    clientY?: number;
    preventDefault?: () => void;
    currentTarget?: { ownerDocument?: Document | null } | null;
  },
  pendingRef: { current: boolean },
  originRef: { current: JumpTouchOrigin | null },
  jump: () => void,
): void {
  if (e.pointerType === "mouse") return;
  const origin = originRef.current;
  if (!origin) return;
  const pointerId = e.pointerId ?? 0;
  if (pointerId !== origin.pointerId) return;
  originRef.current = null;

  const dx = (e.clientX ?? origin.x) - origin.x;
  const dy = (e.clientY ?? origin.y) - origin.y;
  if (Math.hypot(dx, dy) >= JUMP_TAP_SLOP_PX) {
    // Reject the drag, and ignore any synthesized button `click` that may follow
    // if the finger still lifted inside the 44×44 touch target.
    pendingRef.current = true;
    const timer = setTimeout(() => {
      pendingRef.current = false;
    }, CLICK_SUPPRESS_AFTER_UP_MS);
    (timer as { unref?: () => void }).unref?.();
    return;
  }

  const ownerDoc = e.currentTarget?.ownerDocument;
  e.preventDefault?.();
  pendingRef.current = true;
  try {
    jump();
  } finally {
    // Start the post-release click-suppression window AFTER `jump()` returns so
    // a slow synchronous jump (>120ms on a long transcript) cannot expire the
    // timer before the browser dispatches its synthesized follow-up `click`.
    suppressFollowUpPointerClick(ownerDoc, pendingRef, { afterRelease: true });
  }
}

/** Cancel an in-progress touch/pen press on the floating jump-to-bottom button. */
export function handleJumpPointerCancel(
  e: { pointerId?: number },
  originRef: { current: JumpTouchOrigin | null },
): void {
  const origin = originRef.current;
  if (!origin) return;
  if (e.pointerId === undefined || e.pointerId === origin.pointerId) {
    originRef.current = null;
  }
}

/** Handle `click` on the jump-to-bottom button for keyboard activation without double-firing after pointer handling. */
export function handleJumpClick(
  e: { detail: number },
  pendingRef: { current: boolean },
  jump: () => void,
): void {
  if (e.detail !== 0 && pendingRef.current) {
    pendingRef.current = false;
    return;
  }
  pendingRef.current = false;
  jump();
}
