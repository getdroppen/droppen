/*
 * Mobile idle-collapse behavior for existing-session composers (`< 768px` / `max-md`).
 *
 * When an existing session has no draft, no attachments/notices, no open
 * composer menu/popover, no active voice capture/transcription, and no focus
 * inside the composer, the card shrinks to a single-row 44px bar holding the
 * real `<textarea>` (always mounted so iOS Safari opens the keyboard natively
 * on the first tap), the microphone trigger, and (when Turbo or another
 * skip-permissions danger mode is active) an icon-only safety indicator.
 */
import { ShieldWarningIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState, type FocusEvent, type RefObject } from "react";
import { useMediaQuery } from "usehooks-ts";
import { DANGER_PERMISSIONS, TURBO_PERMISSION, type PermissionResident } from "@/features/sessions/permission-status";

const MOBILE_VIEWPORT_QUERY = "(max-width: 767px)";
const COMPOSER_PORTAL_SELECTOR = '[role="listbox"], [data-tray-summary-popover], [data-voice-dialog], [data-voice-backdrop]';
// Fallback window when a touch/pointer gesture inside the composer never emits
// `click` (e.g. long-press or drag-off); wide enough to cover delayed synthetic
// blur/click dispatch on busy iOS Safari main threads.
const POINTER_FALLBACK_MS = 350;

export interface ComposerCollapseInputs {
  collapsible: boolean;
  mobileViewport: boolean;
  engaged: boolean;
  text: string;
  hasAttachmentsOrNotices: boolean;
  hasOpenOverlay: boolean;
  voiceActive: boolean;
  disabled: boolean;
}

/** Pure collapse predicate: collapses only when every idle condition holds. */
export function shouldCollapseComposer(input: ComposerCollapseInputs): boolean {
  if (!input.collapsible || !input.mobileViewport || input.disabled) return false;
  if (input.engaged) return false;
  if (input.text.trim().length > 0) return false;
  if (input.hasAttachmentsOrNotices) return false;
  if (input.hasOpenOverlay) return false;
  if (input.voiceActive) return false;
  return true;
}

/** Whether any composer menu/select/popover or custom model text input is currently open. */
export function hasComposerOverlay(card: HTMLElement | null): boolean {
  if (!card) return false;
  return Boolean(card.querySelector("[data-popup-open], [data-custom-model-input]"));
}

/** Whether `node` (including WebKit touchstart `Text` targets) lives inside a portalled popup owned by the composer. */
export function isInsideComposerPortal(node: Node | null, voiceModal: HTMLElement | null): boolean {
  if (!node) return false;
  if (voiceModal?.contains(node)) return true;
  const el = node instanceof Element ? node : node.parentElement;
  if (!el) return false;
  return Boolean(el.closest(COMPOSER_PORTAL_SELECTOR));
}

/**
 * Accessible label for the collapsed danger-permission shield (Turbo or any
 * skip-permissions mode), or `null` when a normal permission mode is active.
 */
export function collapsedDangerLabel(
  choice: {
    activePermission: string;
    permissionOptions: readonly { value: string; label: string; danger?: boolean }[];
    turboStillOn?: boolean;
  },
  resident: PermissionResident | null | undefined,
  t: (key: string) => string,
): string | null {
  const activeOption = choice.permissionOptions.find((o) => o.value === choice.activePermission);
  const turboOn = choice.activePermission === TURBO_PERMISSION || choice.turboStillOn === true || resident?.turbo?.on === true;
  const danger = turboOn || DANGER_PERMISSIONS.has(choice.activePermission) || activeOption?.danger === true;
  if (!danger) return null;
  const modeLabel = turboOn ? "Turbo" : (activeOption?.label ?? choice.activePermission);
  return `${t("permission")}: ${modeLabel}`;
}

/**
 * Non-interactive icon-only danger shield rendered inside the collapsed bar so
 * Turbo / skip-permissions warnings remain unmistakable while taps on the bar
 * still fall directly through to the native `<textarea>`.
 */
export function CollapsedDangerBadge({ label }: { label: string }) {
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      data-collapsed-danger=""
      data-signal="danger"
      className="pointer-events-none flex size-7.5 shrink-0 items-center justify-center rounded-sm bg-danger/10 text-danger"
    >
      <ShieldWarningIcon aria-hidden="true" className="size-3.5 shrink-0" />
    </span>
  );
}

/**
 * Tracks mobile idle-collapse engagement, portalled overlays, and pointer taps
 * inside `[data-composer]` so WebKit/iOS toolbar button taps never lose their
 * target when `textarea` blurs before `click`.
 */
export function useComposerCollapse({
  cardRef,
  voiceModalRef,
  collapsible,
  resetKey,
  text,
  hasAttachmentsOrNotices,
  voiceActive,
  disabled,
}: {
  cardRef: RefObject<HTMLDivElement | null>;
  voiceModalRef: RefObject<HTMLDivElement | null>;
  collapsible: boolean;
  resetKey?: string;
  text: string;
  hasAttachmentsOrNotices: boolean;
  voiceActive: boolean;
  disabled: boolean;
}) {
  const mobileViewport = useMediaQuery(MOBILE_VIEWPORT_QUERY, {
    defaultValue: false,
    initializeWithValue: true,
  });
  // Scope engagement to `resetKey` so switching sessions resets synchronously on frame 1.
  const [engagedState, setEngagedState] = useState<{ key: string | undefined; value: boolean }>({
    key: resetKey,
    value: false,
  });
  const engaged = engagedState.key === resetKey ? engagedState.value : false;
  const setEngaged = (value: boolean) =>
    setEngagedState((prev) => (prev.key === resetKey && prev.value === value ? prev : { key: resetKey, value }));

  const [popupOpen, setPopupOpen] = useState(false);
  const pointerInsideRef = useRef(false);
  const pendingOutsideRef = useRef(false);
  const releaseTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const outsideTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const idleReadyRef = useRef(false);
  idleReadyRef.current = !disabled && text.trim().length === 0 && !hasAttachmentsOrNotices && !voiceActive;

  const activeFeature = collapsible && mobileViewport;

  // Whether it is in use is followed on a phone only. As the window becomes as
  // narrow, it is if the focus is in it, or a menu it opened is there still.
  // Settled in the very render that asks, so that it is never drawn collapsed
  // under the caret, not for a frame.
  const [followed, setFollowed] = useState(activeFeature);
  if (followed !== activeFeature) {
    setFollowed(activeFeature);
    const card = activeFeature ? cardRef.current : null;
    const overlay = hasComposerOverlay(card);
    setPopupOpen(overlay);
    setEngaged(overlay || (card?.contains(document.activeElement) ?? false));
  }

  useEffect(() => {
    if (!activeFeature) {
      pointerInsideRef.current = false;
      pendingOutsideRef.current = false;
      return;
    }
    const card = cardRef.current;
    if (!card || typeof MutationObserver === "undefined") return;
    const sync = () => setPopupOpen(hasComposerOverlay(card));
    sync();
    const mo = new MutationObserver(sync);
    mo.observe(card, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ["data-popup-open"],
    });
    return () => mo.disconnect();
  }, [activeFeature, cardRef]);

  useEffect(() => {
    if (!activeFeature) return;
    const finishOutsideCollapse = (fromClick: boolean) => {
      if (!pendingOutsideRef.current) return;
      pendingOutsideRef.current = false;
      if (outsideTimerRef.current !== null) {
        clearTimeout(outsideTimerRef.current);
        outsideTimerRef.current = null;
      }
      // Gestures without a `click` (e.g. scrolling the transcript) only clear
      // the pending state and never blur or collapse the composer, even when
      // focus has already fallen back to `document.body` after a button tap.
      if (!fromClick) return;
      const card = cardRef.current;
      // Never blur or disengage when any keep-expanded condition holds (draft,
      // attachments/notices, active voice, disabled, or open composer overlay).
      if (!idleReadyRef.current || hasComposerOverlay(card)) return;
      const active = document.activeElement;
      if (card && active instanceof HTMLElement && card.contains(active)) {
        active.blur();
      }
      setEngaged(false);
    };

    const scheduleGestureRelease = (e: Event) => {
      if (pointerInsideRef.current) {
        if (releaseTimerRef.current !== null) clearTimeout(releaseTimerRef.current);
        releaseTimerRef.current = setTimeout(() => {
          pointerInsideRef.current = false;
          releaseTimerRef.current = null;
        }, POINTER_FALLBACK_MS);
      }
      if (!pendingOutsideRef.current) return;
      if (e.type === "pointercancel" || e.type === "touchcancel") {
        // A cancelled pointer/touch (such as native scroll takeover) will never
        // emit `click`; resolve immediately without blurring.
        finishOutsideCollapse(false);
        return;
      }
      if (outsideTimerRef.current !== null) clearTimeout(outsideTimerRef.current);
      outsideTimerRef.current = setTimeout(() => finishOutsideCollapse(false), POINTER_FALLBACK_MS);
    };

    const onDocumentClick = () => {
      if (pointerInsideRef.current) {
        if (releaseTimerRef.current !== null) clearTimeout(releaseTimerRef.current);
        releaseTimerRef.current = setTimeout(() => {
          pointerInsideRef.current = false;
          releaseTimerRef.current = null;
        }, 0);
      }
      finishOutsideCollapse(true);
    };

    window.addEventListener("pointerup", scheduleGestureRelease, true);
    window.addEventListener("pointercancel", scheduleGestureRelease, true);
    window.addEventListener("touchend", scheduleGestureRelease, true);
    window.addEventListener("touchcancel", scheduleGestureRelease, true);
    document.addEventListener("click", onDocumentClick, false);
    return () => {
      if (releaseTimerRef.current !== null) clearTimeout(releaseTimerRef.current);
      if (outsideTimerRef.current !== null) clearTimeout(outsideTimerRef.current);
      window.removeEventListener("pointerup", scheduleGestureRelease, true);
      window.removeEventListener("pointercancel", scheduleGestureRelease, true);
      window.removeEventListener("touchend", scheduleGestureRelease, true);
      window.removeEventListener("touchcancel", scheduleGestureRelease, true);
      document.removeEventListener("click", onDocumentClick, false);
    };
  }, [activeFeature, cardRef, voiceModalRef, resetKey]);

  useEffect(() => {
    if (!activeFeature) return;
    const onOutsideStart = (e: Event) => {
      const target = e.target as Node | null;
      const card = cardRef.current;
      if (card && target && card.contains(target)) return;
      if (isInsideComposerPortal(target, voiceModalRef.current)) return;
      // A new pointer/touch starting outside releases any pending inside-tap guard.
      if (pointerInsideRef.current) {
        if (releaseTimerRef.current !== null) {
          clearTimeout(releaseTimerRef.current);
          releaseTimerRef.current = null;
        }
        pointerInsideRef.current = false;
      }
      if (!engaged || voiceActive) return;
      // Keep expanded while a menu/popover is open so outside tap only dismisses the menu.
      if (hasComposerOverlay(card)) return;
      // Defer collapsing until after `click` so sibling controls above the
      // composer (e.g. Apply now, Approve, Stop) never shift under a tap.
      if (outsideTimerRef.current !== null) {
        clearTimeout(outsideTimerRef.current);
        outsideTimerRef.current = null;
      }
      pendingOutsideRef.current = true;
    };
    document.addEventListener("pointerdown", onOutsideStart, true);
    document.addEventListener("touchstart", onOutsideStart, true);
    return () => {
      document.removeEventListener("pointerdown", onOutsideStart, true);
      document.removeEventListener("touchstart", onOutsideStart, true);
    };
  }, [activeFeature, engaged, voiceActive, cardRef, voiceModalRef, resetKey]);

  const collapsed = shouldCollapseComposer({
    collapsible,
    mobileViewport,
    engaged,
    text,
    hasAttachmentsOrNotices,
    hasOpenOverlay: popupOpen,
    voiceActive,
    disabled,
  });

  const markPointerInside = () => {
    if (!activeFeature) return;
    if (releaseTimerRef.current !== null) {
      clearTimeout(releaseTimerRef.current);
      releaseTimerRef.current = null;
    }
    if (outsideTimerRef.current !== null) {
      clearTimeout(outsideTimerRef.current);
      outsideTimerRef.current = null;
    }
    pendingOutsideRef.current = false;
    pointerInsideRef.current = true;
  };

  const onFocusCapture = (e: FocusEvent<HTMLDivElement>) => {
    if (!activeFeature) return;
    // Focusing the collapsed microphone button must not expand before `click` runs:
    // expanding swaps `<VoiceControls>` from the collapsed overlay into `[data-composer-bar]`,
    // which would unmount the button mid-tap and swallow the click. Once `click` starts
    // recording or opens a voice explanation, `voiceActive` expands the composer cleanly.
    const target = e.target as Element | null;
    if (collapsed && target?.closest("[data-voice-button]")) return;
    if (outsideTimerRef.current !== null) {
      clearTimeout(outsideTimerRef.current);
      outsideTimerRef.current = null;
    }
    pendingOutsideRef.current = false;
    setEngaged(true);
  };

  const onBlurCapture = (e: FocusEvent<HTMLDivElement>) => {
    if (!activeFeature) return;
    if (pointerInsideRef.current || pendingOutsideRef.current) return;
    const card = cardRef.current;
    const related = e.relatedTarget as Node | null;
    if (card && related && card.contains(related)) return;
    if (isInsideComposerPortal(related, voiceModalRef.current)) return;
    if (hasComposerOverlay(card)) return;
    // A control inside the composer becoming disabled (e.g. Send disabling itself
    // after submitting a message) drops focus to `document.body` without the user
    // leaving the composer; keep expanded until an outside tap or real focus move.
    if (related === null && e.target instanceof HTMLElement && e.target.matches(":disabled")) return;
    setEngaged(false);
  };

  return {
    collapsed,
    onFocusCapture,
    onBlurCapture,
    onPointerDownCapture: markPointerInside,
    onTouchStartCapture: markPointerInside,
  };
}
