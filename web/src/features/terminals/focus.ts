import { viewHeld } from "@/lib/view-hold";

/**
 * Keyboard-owning overlays matched by DOM query:
 * - `[role="dialog"][aria-modal="true"]` / `[role="alertdialog"][aria-modal="true"]`
 *   match hand-built modals such as the image lightbox and plugin frame dialogs.
 *   Base UI `Dialog` and `Popover` do not set `aria-modal`; while open they move
 *   focus inside the popup so `canClaimTerminalFocus` (and rename prompts via
 *   `viewHeld()`) already avoid stealing focus from them.
 * - `[role="menu"]`, `[role="listbox"]`, and `[data-voice-dialog]` match menus,
 *   select/combobox/search listboxes, and the voice modal.
 *
 * Hover tooltips (`RailHint` / `Tooltip`, which set `data-popup-open` on their
 * trigger) and hover-opened info popovers are intentionally excluded so resting
 * the pointer on a nav icon never blocks terminal focus or the escape chord.
 *
 * Candidates inside a `hidden` or `inert` subtree (such as Base UI `Select` /
 * `Combobox` listboxes kept mounted while closed) are ignored by
 * {@link hasBlockingOverlay}.
 */
const BLOCKING_OVERLAY_SELECTOR = [
  '[role="dialog"][aria-modal="true"]',
  '[role="alertdialog"][aria-modal="true"]',
  '[role="menu"]',
  '[role="listbox"]',
  '[data-voice-dialog]',
].join(", ");

/**
 * Whether auto-focusing a terminal would pop up a soft keyboard: touch-primary
 * devices (`pointer: coarse`, matching `session-detail.tsx` / `use-input-rail.ts`
 * / `peer-message.tsx`) or viewports below the 768px desktop breakpoint
 * (matching `new-session-view.tsx` / `schedule-editor.tsx`).
 */
export function isTouchOrMobile(
  win: Pick<Window, "matchMedia"> | undefined = typeof window !== "undefined" ? window : undefined,
): boolean {
  if (!win || typeof win.matchMedia !== "function") return false;
  return win.matchMedia("(pointer: coarse)").matches || win.matchMedia("(max-width: 767.98px)").matches;
}

/** Whether a blocking modal dialog, menu, listbox, or held overlay is open. */
export function hasBlockingOverlay(
  doc: Document | undefined = typeof document !== "undefined" ? document : undefined,
): boolean {
  if (viewHeld()) return true;
  if (!doc) return false;
  for (const el of doc.querySelectorAll(BLOCKING_OVERLAY_SELECTOR)) {
    if (!el.closest("[hidden], [inert]")) return true;
  }
  return false;
}

/**
 * Whether moving keyboard focus into a terminal `container` is safe and will
 * not steal focus from another control, pane, dialog, or menu.
 *
 * Callers blur the originating "+" or list button before issuing a one-shot
 * focus request, so `activeElement` is normally `null`, `body`, or
 * `documentElement` (or already inside `container`). If the user moved focus
 * elsewhere while the terminal was creating or lazy-loading, we leave it alone.
 */
export function canClaimTerminalFocus(
  container: Element | null,
  doc: Document | undefined = typeof document !== "undefined" ? document : undefined,
  win: Pick<Window, "matchMedia"> | undefined = typeof window !== "undefined" ? window : undefined,
): boolean {
  if (!container || !doc) return false;
  if (doc.visibilityState === "hidden") return false;
  if (isTouchOrMobile(win)) return false;
  if (hasBlockingOverlay(doc)) return false;
  const active = doc.activeElement;
  if (!active || active === doc.body || active === doc.documentElement) return true;
  return container.contains(active);
}

/**
 * Whether returning focus to a "+" / "new" button after a failed create is safe:
 * only when the button is connected and enabled, the tab is visible, no overlay
 * is open, and the user has not moved focus into another control in the meantime.
 */
export function canRestoreButtonFocus(
  button: HTMLButtonElement | null,
  doc: Document | undefined = typeof document !== "undefined" ? document : undefined,
): boolean {
  if (!button || button.disabled || !doc || !button.isConnected) return false;
  if (doc.visibilityState === "hidden") return false;
  if (hasBlockingOverlay(doc)) return false;
  const active = doc.activeElement;
  return !active || active === doc.body || active === doc.documentElement || active === button;
}

export function isMacPlatform(
  nav: Pick<Navigator, "platform" | "userAgent"> | undefined = typeof navigator !== "undefined" ? navigator : undefined,
): boolean {
  return Boolean(nav && /Mac|iPhone|iPad|iPod/.test(nav.platform || nav.userAgent));
}

export interface TerminalEscapeKey {
  key: string;
  code?: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  isComposing?: boolean;
  keyCode?: number;
}

/**
 * The chord that moves keyboard focus between a terminal and its surrounding
 * controls (list panel or split-pane header): Cmd+Shift+F6 on macOS,
 * Ctrl+Shift+F6 elsewhere, matching `root-layout.tsx` and `new-session.ts`.
 *
 * Bare F6 and Shift+F6 are deliberately left untouched so terminal programs
 * (`htop`, `mc`, etc.) keep receiving them unmodified.
 */
export function isTerminalEscapeChord(event: TerminalEscapeKey, isMac = isMacPlatform()): boolean {
  if (event.isComposing || event.keyCode === 229 || event.altKey || !event.shiftKey) return false;
  if (!(isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey)) return false;
  return event.key === "F6" || event.code === "F6";
}

/** Human-readable shortcut label for tooltips and accessible labels. */
export function terminalEscapeShortcut(isMac = isMacPlatform()): string {
  return isMac ? "⇧⌘F6" : "Ctrl+Shift+F6";
}

/** WAI-ARIA `aria-keyshortcuts` value for {@link isTerminalEscapeChord}. */
export function terminalEscapeAriaShortcut(isMac = isMacPlatform()): string {
  return isMac ? "Meta+Shift+F6" : "Control+Shift+F6";
}
