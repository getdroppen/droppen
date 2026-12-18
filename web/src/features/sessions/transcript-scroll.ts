/**
 * The transcript's scroll discipline: when the view is pinned to the newest
 * rows, when the user has taken it off the bottom, and what the jump-to-bottom
 * control says while they are away.
 *
 * Pure, and deliberately not inside `session-detail.tsx`: the browser half of
 * this — a `ResizeObserver` chasing a height that is still settling — is
 * exactly the part no test can drive, so the decisions must not be tangled up
 * in it.
 */

import { LIVE_WINDOW_CAP, scrollTopAfterPrepend } from "./session-feed-state.js";

/** Distance from the bottom, in px, that still counts as "at the newest". */
export const BOTTOM_SLACK_PX = 80;

/**
 * Maximum distance from the bottom, in px, at which an unpinned reader
 * scrolling downwards re-pins onto the newest rows.
 */
export const REPIN_GAP_PX = 8;

/**
 * Grace window, in ms, after triggering the jump-to-bottom button during which
 * trailing momentum wheel/touch events neither cancel a pending tail resync nor
 * unpin the view.
 */
export const JUMP_GRACE_MS = 200;

/**
 * Maximum upward pull, in px, that {@link rowStartAtTop} may apply to line up
 * a clipped top row. Strictly below {@link BOTTOM_SLACK_PX} so lining up a
 * tall message on a narrow mobile viewport can never pull the view out of
 * {@link isAtBottom}.
 */
export const ROW_SNAP_MAX_CUT_PX = BOTTOM_SLACK_PX - 8;

/** Tolerance, in px, for movement and bottom-clamp comparisons. */
const BOTTOM_EPSILON_PX = 0.5;

/** The three numbers a scroll container answers about where it is. */
export interface ScrollBox {
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
}

/** A {@link ScrollBox} that may also offer `scrollTo` for smooth scrolling. */
export interface ScrollableBox extends ScrollBox {
  scrollTo?(options: { top: number; behavior?: ScrollBehavior }): void;
}

/** The largest valid `scrollTop` for `box`, never negative. */
export function maxScrollTop(box: Pick<ScrollBox, "scrollHeight" | "clientHeight">): number {
  return Math.max(0, box.scrollHeight - box.clientHeight);
}

/**
 * Move a scroller to its clamped bottom (`maxScrollTop`), never writing the
 * out-of-bounds `scrollHeight`.
 *
 * In instant mode (`smooth` falsy), writes are skipped when `scrollTop` is
 * already within {@link BOTTOM_EPSILON_PX} of `maxTop` so WebKit does not
 * receive redundant scroll commits on no-op layout ticks. Returns `maxTop`.
 */
export function scrollToBottom(
  el: ScrollableBox,
  opts?: {
    smooth?: boolean;
    scrollTo?: (options: { top: number; behavior?: ScrollBehavior }) => void;
  },
): number {
  const maxTop = maxScrollTop(el);
  if (opts?.smooth) {
    const smoothScroll =
      opts.scrollTo ?? (typeof el.scrollTo === "function" ? el.scrollTo.bind(el) : undefined);
    if (smoothScroll) {
      smoothScroll({ top: maxTop, behavior: "smooth" });
    } else {
      el.scrollTop = maxTop;
    }
    return maxTop;
  }
  if (Math.abs(el.scrollTop - maxTop) > BOTTOM_EPSILON_PX) {
    el.scrollTop = maxTop;
  }
  return maxTop;
}

/**
 * Whether `event` is an explicit upward vertical wheel gesture intended for
 * `scroller` (ignoring trackpad pinch-zoom `ctrlKey` and wheel events targeting
 * an inner scrollable region that can still scroll up on its own).
 */
export function isUpwardWheel(event: Event, scroller?: HTMLElement | null): boolean {
  const w = event as { deltaY?: unknown; deltaX?: unknown; ctrlKey?: unknown; target?: unknown };
  if (w.ctrlKey === true) return false;
  if (typeof w.deltaY !== "number" || w.deltaY >= 0) return false;
  const dx = typeof w.deltaX === "number" ? Math.abs(w.deltaX) : 0;
  if (Math.abs(w.deltaY) < dx) return false;
  if (scroller && typeof Element !== "undefined") {
    let cur: Element | null =
      w.target instanceof Element
        ? w.target
        : w.target && typeof w.target === "object" && "parentElement" in w.target
          ? ((w.target as { parentElement?: Element | null }).parentElement ?? null)
          : null;
    const win = scroller.ownerDocument?.defaultView;
    while (cur && cur !== scroller) {
      if (cur instanceof HTMLElement && cur.scrollTop > 0 && cur.scrollHeight > cur.clientHeight) {
        const overflowY = win?.getComputedStyle(cur).overflowY ?? cur.style.overflowY;
        if (overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") {
          return false;
        }
      }
      cur = cur.parentElement;
    }
  }
  return true;
}

const CANCEL_TAIL_JUMP_KEYS = new Set(["ArrowUp", "PageUp", "Home"]);
const CLICK_SUPPRESS_AFTER_UP_MS = 120;
const CLICK_SUPPRESS_MAX_MS = 2000;

/**
 * Attach `wheel`, `touchmove`, `pointerdown`, and scroll-key listeners to a
 * transcript scroller with momentum-grace protection after clicking jump-to-bottom.
 */
export function bindTranscriptScrollInput(
  el: HTMLElement,
  opts: {
    inJumpGrace: () => boolean;
    isWaitingTailResync: () => boolean;
    onGraceInput: () => void;
    onClearLanding: (cancelPendingJump: boolean) => void;
    onExplicitPointerDown: () => void;
    onUpwardWheel: () => void;
  },
): () => void {
  const win = el.ownerDocument?.defaultView;
  const onPointerDown = () => {
    opts.onExplicitPointerDown();
    opts.onClearLanding(true);
  };
  const onScrollInput = (e: Event) => {
    if (opts.inJumpGrace()) {
      opts.onGraceInput();
      return;
    }
    const upward = isUpwardWheel(e, el);
    // While waiting on a detached-window tail resync (which may exceed 200ms on
    // remote links), trailing non-upward momentum wheel/touchmove must not wipe
    // `pendingJumpToTail`; only explicit upward wheel, pointerdown, or scroll
    // keys cancel it.
    const cancelPending = upward || !opts.isWaitingTailResync();
    opts.onClearLanding(cancelPending);
    if (upward && maxScrollTop(el) > 0 && el.scrollTop > 0) {
      opts.onUpwardWheel();
    }
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (!opts.isWaitingTailResync() || !CANCEL_TAIL_JUMP_KEYS.has(e.key)) return;
    const doc = el.ownerDocument;
    const target = e.target as Node | null;
    const inScope =
      target === null ||
      target === doc?.body ||
      target === doc?.documentElement ||
      el.contains(target);
    if (!inScope) return;
    const targetEl = target as HTMLElement | null;
    if (
      targetEl &&
      (targetEl.isContentEditable ||
        targetEl.tagName === "INPUT" ||
        targetEl.tagName === "TEXTAREA" ||
        targetEl.tagName === "SELECT")
    ) {
      return;
    }
    opts.onClearLanding(true);
  };
  el.addEventListener("wheel", onScrollInput, { passive: true });
  el.addEventListener("touchmove", onScrollInput, { passive: true });
  el.addEventListener("pointerdown", onPointerDown);
  win?.addEventListener("keydown", onKeyDown);
  return () => {
    el.removeEventListener("wheel", onScrollInput);
    el.removeEventListener("touchmove", onScrollInput);
    el.removeEventListener("pointerdown", onPointerDown);
    win?.removeEventListener("keydown", onKeyDown);
  };
}

/**
 * Compensate an unpinned scroller after `startIndex` moved forward (head trim,
 * reset, or cached-to-live snapshot replacement). Returns `"pinned"` only when
 * replacing a stale cached copy whose anchor was dropped; live unpinned readers
 * are never kicked to the bottom.
 */
export function compensateUnpinnedHeadShift(
  el: HTMLElement,
  rows: HTMLElement | null,
  opts: {
    anchor: ViewportAnchor | null;
    windowStart: number;
    windowEnd: number;
    prevHeight: number;
    fallBackToBottom: boolean;
  },
): "anchored" | "pinned" | "preserved" {
  const { anchor, windowStart, windowEnd, prevHeight, fallBackToBottom } = opts;
  const delta =
    anchor && anchor.index >= windowStart && anchor.index < windowEnd
      ? anchorScrollDelta(el, rows, anchor)
      : null;
  if (delta !== null) {
    if (Math.abs(delta) > BOTTOM_EPSILON_PX) el.scrollTop = Math.max(0, el.scrollTop + delta);
    return "anchored";
  }
  if (fallBackToBottom) {
    scrollToBottom(el);
    return "pinned";
  }
  if (anchor && anchor.index < windowStart) {
    // Anchored row was evicted ahead of the new window; land at the surviving
    // window top instead of applying a distorted net height difference.
    el.scrollTop = 0;
    return "preserved";
  }
  if (prevHeight > 0) {
    el.scrollTop = Math.min(maxScrollTop(el), scrollTopAfterPrepend(el.scrollTop, prevHeight, el.scrollHeight));
  }
  return "preserved";
}

/**
 * Suppress the synthesized follow-up `click` after a pointerdown jump-to-bottom
 * so touch taps (including slow 450–500ms presses) cannot click through onto a
 * newly exposed bottom `<summary>` row when the control bar unmounts.
 */
export function suppressFollowUpPointerClick(
  doc: Document | null | undefined,
  pendingRef: { current: boolean },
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
  win.addEventListener("pointerup", onPointerRelease, true);
  win.addEventListener("pointercancel", onPointerRelease, true);
  queueMicrotask(() => {
    if (!active) return;
    armedNextPointer = true;
    win.addEventListener("pointerdown", onNextPointerDown, true);
  });
  timer = setTimeout(cleanup, CLICK_SUPPRESS_MAX_MS);
}

/** Handle `pointerdown` on the jump-to-bottom button so inertia cannot swallow the click. */
export function handleJumpPointerDown(
  e: {
    pointerType: string;
    button: number;
    preventDefault(): void;
    currentTarget?: { ownerDocument?: Document | null } | null;
  },
  pendingRef: { current: boolean },
  jump: () => void,
): void {
  if (e.pointerType === "mouse" && e.button !== 0) return;
  e.preventDefault();
  pendingRef.current = true;
  suppressFollowUpPointerClick(e.currentTarget?.ownerDocument, pendingRef);
  jump();
}

/** Handle `click` on the jump-to-bottom button for keyboard activation without double-firing after `pointerdown`. */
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

/**
 * Clamp `el.scrollTop` to `maxScrollTop(el)` if it overshot `maxTop` by any
 * amount or drifted away by more than {@link BOTTOM_EPSILON_PX}. Returns true
 * when a corrective write was performed.
 */
export function clampScrollToBottomIfDrifted(el: ScrollBox): boolean {
  const maxTop = maxScrollTop(el);
  if (el.scrollTop > maxTop || Math.abs(el.scrollTop - maxTop) > BOTTOM_EPSILON_PX) {
    el.scrollTop = maxTop;
    return true;
  }
  return false;
}

/**
 * Cancellable single-frame `requestAnimationFrame` guard used after a pinned
 * shrink or `display: none` return so a late compositor clamp cannot leave
 * `scrollTop` off `maxScrollTop`.
 */
export interface BottomClampGuard {
  schedule(verify: () => void): void;
  cancel(): void;
}

export function createBottomClampGuard(): BottomClampGuard {
  let rafId: number | null = null;
  const cancel = () => {
    if (rafId !== null && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(rafId);
    }
    rafId = null;
  };
  const schedule = (verify: () => void) => {
    if (typeof requestAnimationFrame !== "function") return;
    cancel();
    rafId = requestAnimationFrame(() => {
      rafId = null;
      verify();
    });
  };
  return { schedule, cancel };
}

/** How far the last row is below the bottom edge of the viewport. */
export function bottomGap(box: ScrollBox): number {
  return Math.max(0, box.scrollHeight - box.scrollTop - box.clientHeight);
}

export function isAtBottom(box: ScrollBox, slack = BOTTOM_SLACK_PX): boolean {
  return bottomGap(box) < slack;
}

/**
 * Where `scrollTop` goes so the view's bottom edge is `gap` px above the end of
 * the rows again, after the box changed height under it — the phone keyboard
 * opening or closing. The bottom edge is the one that
 * holds, as in a phone's own messaging apps: `0` keeps a pinned view on the
 * newest row, and a reader partway up keeps the lines just above the composer.
 */
export function scrollTopForGap(gap: number, box: Pick<ScrollBox, "scrollHeight" | "clientHeight">): number {
  return Math.max(0, box.scrollHeight - box.clientHeight - gap);
}

/**
 * Hold a scroller's bottom edge across a resize from below. Call it before the
 * resize, with whether the view is pinned (a pinned view's gap is none); call
 * what it returns after, and it puts the edge back and returns the new
 * `scrollTop`.
 *
 * The caller records that as its last-seen position straight away, before the
 * scroll event the assignment queues comes in: that event is the shell moving,
 * not the reader, and measured against the old position `pinAfterScroll`
 * would read a keyboard going down as an upward drag.
 */
export function holdBottomEdge(el: ScrollBox, pinned: boolean): () => number {
  const gap = pinned ? 0 : bottomGap(el);
  return () => {
    el.scrollTop = scrollTopForGap(gap, el);
    return el.scrollTop;
  };
}

/**
 * Whether the view is still pinned after a scroll event.
 *
 * The rule is *not* "is it at the bottom": a pinned transcript is regularly not
 * at the bottom for a frame or two, because the height it was pinned against
 * moved afterwards — an image decoded, a fold opened, the socket delivered.
 * Reading that as "the user has scrolled up" is what left sessions parked in
 * the middle: one stick against a stale height, an immediate self-inflicted
 * unpin, and no state frame afterwards for an idle session to re-stick from.
 * So a bottom running away downwards keeps the pin, and the `ResizeObserver`
 * that noticed the growth chases it.
 *
 * Moving *up* is the other half, and it is decided before the bottom slack is
 * consulted. Only two things move a view up: the user, and the browser clamping
 * `scrollTop` when the content under it shrank. The clamp lands exactly on the
 * bottom — that is what clamping means — so it keeps the pin, and everything
 * else surrenders it. Asking "is it at the bottom" first instead made the first
 * {@link BOTTOM_SLACK_PX} of every upward drag re-pin the view, and any resize
 * landing inside that window — a streamed token, a row settling — sent the
 * observer's `scrollTop = scrollHeight` to yank the reader back down mid-drag.
 * On a phone, where a drag starts slowly and the finger is still on the glass,
 * that reads as the transcript fighting back.
 */
export function pinAfterScroll(pinned: boolean, box: ScrollBox, previousTop: number): boolean {
  if (box.scrollTop < previousTop - BOTTOM_EPSILON_PX) {
    return pinned && bottomGap(box) <= BOTTOM_EPSILON_PX;
  }
  if (box.scrollTop > previousTop + BOTTOM_EPSILON_PX && bottomGap(box) <= REPIN_GAP_PX) {
    return true;
  }
  if (pinned && isAtBottom(box)) return true;
  return pinned;
}

/**
 * The pin once something that took it away has finished: a search closed, or a
 * page of history settled in.
 *
 * Both unpin on purpose and neither scrolls back, and on a transcript too short
 * to scroll nothing else ever will either — no scroll event, no jump button
 * (the gap is under the slack) — so the view would stay "away from the newest"
 * for good, and the session could never again count as read. So at those two
 * moments, and only those, the geometry decides. Not on every frame: a reader
 * who has just dragged a few pixels up must keep the pin they gave away (see
 * [`pinAfterScroll`]).
 */
export function pinOnSettle(pinned: boolean, box: ScrollBox): boolean {
  return pinned || isAtBottom(box);
}

/**
 * Whether the floating "back to the newest" button belongs on screen.
 *
 * Pinned views never show it, even while they are catching up with a height
 * that just changed, or it would blink on every streamed token.
 *
 * `contentBottom` is the scroller-coordinate bottom of the last row with
 * anything in it, when the caller measured one. A turn that ends on consumed
 * tool results leaves rows with no text in them; measured against the
 * scroller's own end, those rows keep the button up while every line on screen
 * is readable. Without a measurement, the end of the box is the end.
 */
export function showJumpToBottom(
  pinned: boolean,
  box: ScrollBox,
  contentBottom?: number | null,
  hasMoreAfter = false,
): boolean {
  if (hasMoreAfter) return true;
  if (pinned) return false;
  const gap =
    contentBottom == null
      ? bottomGap(box)
      : Math.max(0, contentBottom - box.scrollTop - box.clientHeight);
  return gap > BOTTOM_SLACK_PX;
}

/** The part of a scroller and of its rows that {@link lastContentBottom} reads. */
export interface RowSource {
  getBoundingClientRect(): { top: number };
  querySelectorAll(selector: string): ArrayLike<{ textContent: string | null; getBoundingClientRect(): { bottom: number } }>;
}

/**
 * The bottom of the last row that has anything to read, in the scroller's own
 * coordinates, or `null` when the last `rows` of them all say nothing.
 *
 * Bounded rather than a full walk: this runs on every frame the reader
 * scrolls, and a run of empty rows longer than the bound is not a shape a
 * transcript produces.
 */
export function lastContentBottom(scroller: RowSource, scrollTop: number, rows = 12): number | null {
  const all = scroller.querySelectorAll("[data-ti]");
  const top = scroller.getBoundingClientRect().top;
  for (let i = all.length - 1; i >= 0 && i >= all.length - rows; i--) {
    const row = all[i]!;
    if (row.textContent?.trim()) {
      return row.getBoundingClientRect().bottom - top + scrollTop;
    }
  }
  return null;
}

/** The part of a scroller and of its rows that {@link rowStartAtTop} reads. */
export interface SnapSource {
  scrollTop: number;
  scrollHeight?: number;
  clientHeight?: number;
  getBoundingClientRect(): { top: number };
  querySelectorAll(selector: string): ArrayLike<{
    getClientRects(): ArrayLike<unknown>;
    getBoundingClientRect(): { top: number; bottom: number; height: number };
  }>;
}

/**
 * The scroll position that brings the row cut by the top edge up to that edge,
 * or `null` when the edge already falls on a row's start, or when pulling up
 * would exceed the bounded cut cap or break {@link isAtBottom}.
 *
 * A view pinned by assigning `scrollHeight` lands wherever the last screenful
 * happens to begin, which is regularly mid-sentence: the first line on screen
 * is then a continuation whose head and timestamp are above the fold. On a
 * narrow phone screen a single long message can exceed the whole viewport, so
 * pulling unconditionally to its start would yank the reader hundreds of pixels
 * away from the newest content and surrender the bottom pin. Bounding the pull
 * to {@link ROW_SNAP_MAX_CUT_PX} (and 20% of the viewport when known) keeps
 * small clips tidy while leaving tall messages anchored at the bottom. Rows
 * with no box are passed over — a consumed tool result has nothing at the edge
 * to align to.
 */
export function rowStartAtTop(scroller: SnapSource, minCut = 1): number | null {
  const edge = scroller.getBoundingClientRect().top;
  const rows = scroller.querySelectorAll("[data-ti]");
  const visibleRect = (index: number) => {
    const row = rows[index]!;
    if (row.getClientRects().length === 0) return null;
    const rect = row.getBoundingClientRect();
    return rect.height > 0 ? rect : null;
  };
  // Rows with layout boxes stack monotonically top-to-bottom, while rows inside
  // collapsed folds or consumed results carry no box. Binary-search the first
  // visible row whose bottom crosses `edge`, stepping past invisible runs at
  // each probe.
  let lo = 0;
  let hi = rows.length - 1;
  let bestRect: { top: number; bottom: number; height: number } | null = null;
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    let probe = mid;
    let rect: { top: number; bottom: number; height: number } | null = null;
    while (probe <= hi) {
      rect = visibleRect(probe);
      if (rect !== null) break;
      probe++;
    }
    if (rect === null) {
      hi = mid - 1;
    } else if (rect.bottom <= edge) {
      lo = probe + 1;
    } else {
      bestRect = rect;
      hi = mid - 1;
    }
  }
  if (bestRect === null) return null;
  const cut = edge - bestRect.top;
  if (cut < minCut) return null;
  const maxCut =
    typeof scroller.clientHeight === "number" && scroller.clientHeight > 0
      ? Math.min(ROW_SNAP_MAX_CUT_PX, scroller.clientHeight * 0.2)
      : ROW_SNAP_MAX_CUT_PX;
  if (cut > maxCut) return null;
  const nextTop = Math.max(0, scroller.scrollTop - cut);
  if (
    typeof scroller.scrollHeight === "number" &&
    typeof scroller.clientHeight === "number" &&
    scroller.clientHeight > 0 &&
    !isAtBottom({
      scrollTop: nextTop,
      scrollHeight: scroller.scrollHeight,
      clientHeight: scroller.clientHeight,
    })
  ) {
    return null;
  }
  return nextTop;
}

/**
 * Whether an unpinned scroll position reflects a deliberate browse back into
 * history rather than a minor touch jitter or bounce near the bottom. Used
 * during the cached-copy wait so `cached -> live` re-pins unless the reader
 * intentionally scrolled well away from the newest messages.
 */
export function isDeliberateHistoryBrowse(box: ScrollBox): boolean {
  const threshold = Math.max(BOTTOM_SLACK_PX * 2, box.clientHeight * 0.5);
  return bottomGap(box) > threshold;
}

/**
 * Whether a previously saved unpinned scroll position should still be restored
 * when re-entering a session. Any new items arriving since the reader left
 * supersede the old offset so the session opens at its newest messages instead
 * of piling newly arrived items below the fold.
 */
export function shouldRestoreSavedScroll(
  saved: { stickToBottom: boolean; endIndex: number; totalItems?: number } | null,
  currentTotalItems: number,
): boolean {
  if (!saved || saved.stickToBottom) return false;
  const savedTotal = saved.totalItems ?? saved.endIndex;
  return currentTotalItems <= savedTotal;
}

/**
 * Whether the transcript should go and fetch an earlier page by itself.
 *
 * The rule being encoded is small — "the loaded window does not fill its
 * viewport, so there is nothing to scroll and no way for the reader to ask for
 * more" — and the two guards around it are the whole reason this is a named
 * function instead of an `if` in the layout effect. Both of them cost a real
 * incident.
 *
 * `clientHeight > 0` is the load-bearing one. A session pane inside a screen
 * the user has switched away from stays mounted and goes `display: none` (see
 * `features/screens/screen-frames.tsx`, which is keeping the promise in
 * docs/manual.zh-CN.md that a screen you come back to is exactly as you left
 * it). An element with no
 * layout box reports every scroll metric as `0`, so "is the content shorter
 * than the viewport" reads `0 <= 0 + 80` — true, and true again however many
 * pages arrive, because nothing that lands can ever make a hidden box taller.
 * The pane then walks the *entire* transcript into the item array and into the
 * DOM, 200 items at a time (`SESSION_PAGE_SIZE`), in a tab nobody is looking at. One hidden screen on the machine this was found on held a 77 MB
 * session; the tab reached 1.6 GB of renderer memory. A zero-height scroller is
 * not a short transcript, it is an undisplayed one, and the answer is no.
 *
 * `alreadyLoadedFrom` is the second. `prependHistoryPage` rejects a page whose
 * range no longer meets the window, which a *live* session produces routinely:
 * a delta lands between the request going out and the answer coming back. A
 * rejected page leaves the window exactly where it was and raises no error, so
 * the caller's effect re-runs on the loading edge, finds this condition still
 * true, and asks for the same page again — as fast as the server can answer,
 * for ever. Keyed on `startIndex` because a page that was really accepted
 * always moves it, so a legitimate second top-up is never blocked.
 *
 * `loadedItems` is the third, and it exists because of the trim that keeps a
 * live window bounded ([`trimLiveWindow`]). Trimming and topping up are exact
 * opposites — one drops the oldest items, the other fetches the page before the
 * oldest item — so a window that can do both is a window that can do them to
 * each other, for ever: the trim shortens the box, the box no longer fills the
 * viewport, this fires, the server hands back precisely what was just dropped,
 * the window is over the cap again, and round it goes at whatever rate the
 * server can serve a history page. Neither guard above catches it, because
 * every one of those fetches is legitimately a *different* `startIndex` that
 * really was accepted.
 *
 * The rule that breaks it is a structural one rather than a guess about
 * heights. A trim always leaves exactly `LIVE_WINDOW_CAP` items, and nothing
 * else in the client ever removes items — deltas append, history pages prepend,
 * a reset replaces the window with a fresh page at most `SESSION_PAGE_SIZE`
 * long. So a window holding fewer than the cap has provably never been trimmed,
 * and a window holding at least the cap is provably not short of content: the
 * cap is many viewports tall by construction. Refusing to auto-fetch at or
 * above the cap therefore cannot suppress a real top-up, and makes the loop
 * impossible rather than merely unlikely — including in the case where the box
 * is reporting a height that has not settled yet.
 */
export function shouldTopUpHistory(input: {
  hasMoreBefore: boolean;
  /** A request is already out; one at a time or the pages interleave. */
  loading: boolean;
  /** The last attempt failed and is showing a retry; do not loop on it. */
  failed: boolean;
  /** The window's current first absolute index. */
  startIndex: number;
  /** The `startIndex` a top-up was last fired for; -1 before the first. */
  alreadyLoadedFrom: number;
  /** How many items the window holds; at the cap it is never topped up. */
  loadedItems: number;
  box: ScrollBox;
  slack?: number;
}): boolean {
  if (!input.hasMoreBefore || input.loading || input.failed) return false;
  if (input.alreadyLoadedFrom === input.startIndex) return false;
  // A window this long has either been trimmed or is about to be. Either way it
  // is not short of content, and fetching more would only feed the trim.
  if (input.loadedItems >= LIVE_WINDOW_CAP) return false;
  // Not "short": not displayed. See the note above.
  if (input.box.clientHeight <= 0) return false;
  return input.box.scrollHeight <= input.box.clientHeight + (input.slack ?? BOTTOM_SLACK_PX);
}

/** What has arrived below the viewport since the user scrolled away from it. */
export interface UnreadCursor {
  /** Exclusive end of the window when it was last seen; -1 before the first. */
  endIndex: number;
  count: number;
}

/** No window seen yet — the next one is adopted without counting as unread. */
export const NO_UNREAD: UnreadCursor = { endIndex: -1, count: 0 };

/**
 * Fold the newest window end into the unread count.
 *
 * Only growth at the end counts: loading earlier history moves `startIndex` and
 * leaves `endIndex` alone, so reading back through a session never invents
 * unread messages.
 */
export function trackUnread(prev: UnreadCursor, totalItems: number, pinned: boolean): UnreadCursor {
  if (pinned) return { endIndex: totalItems, count: 0 };
  // A reconnect replaces the window rather than extending it, and a count
  // carried across that has nothing left to refer to.
  if (prev.endIndex < 0 || totalItems < prev.endIndex) return { endIndex: totalItems, count: 0 };
  return { endIndex: totalItems, count: prev.count + (totalItems - prev.endIndex) };
}

/** The badge text, kept to three characters so the button stays a button. */
export function unreadLabel(count: number): string {
  return count > 99 ? "99+" : String(count);
}

/**
 * Element-based anchor captured before a sliding-window prepend (tail trim) or
 * append (head trim), so `scrollTop` can be shifted by the exact delta of a
 * surviving row even when items are added at one end and trimmed from the other
 * in the same React commit.
 */
export interface ViewportAnchor {
  /** Which attribute identifies the anchored element (`data-ti` or `data-ti-group`). */
  kind: "item" | "group";
  /** Absolute transcript index carried by that element. */
  index: number;
  /** `anchor.getBoundingClientRect().top - scroller.getBoundingClientRect().top` before commit. */
  offsetTop: number;
  /** `true` when layout geometry was non-zero; `false` in headless/jsdom tests. */
  hasLayout: boolean;
  /** Window bounds and `scrollHeight` at capture time (used for detection & jsdom fallback). */
  startIndex: number;
  endIndex: number;
  scrollHeight: number;
}

/**
 * Capture a visible row inside `rows` to hold steady across a window shift.
 *
 * - `edge === "top"` (before `loadEarlier` / tail trim): picks the topmost
 *   visible laid-out row, preferring an index strictly after `startIndex` so
 *   a boundary step-group merge cannot shift its key.
 * - `edge === "bottom"` (before `loadLater` / head trim): picks the bottommost
 *   visible laid-out row, which is guaranteed to remain inside the window after
 *   older items at the head are trimmed away.
 */
export function captureViewportAnchor(
  scroller: HTMLElement,
  rows: HTMLElement | null,
  edge: "top" | "bottom",
  bounds: { startIndex: number; endIndex: number },
): ViewportAnchor {
  const scrollerRect = scroller.getBoundingClientRect();
  const hasLayout = scrollerRect.height > 0 || scroller.clientHeight > 0;
  let chosen: { kind: "item" | "group"; index: number; offsetTop: number } | null = null;
  let fallback: { kind: "item" | "group"; index: number; offsetTop: number } | null = null;
  if (rows && hasLayout) {
    // `[data-ti]` rows stack monotonically top-to-bottom; collapsed `<StepGroup>`
    // children have 0-height rects and resolve to their enclosing `[data-ti-group]`
    // `<details>` box, which is also monotonic. Binary-search in O(log N) layout
    // reads instead of scanning from the top of an 800-item window.
    const candidates = rows.querySelectorAll<HTMLElement>("[data-ti]");
    const topEdge = scrollerRect.top + 1;
    const bottomEdge = scrollerRect.bottom - 1;
    type BoxHit = {
      kind: "item" | "group";
      index: number;
      rect: { top: number; bottom: number; height: number };
      offsetTop: number;
      boundary: boolean;
    };
    const boxAt = (i: number): BoxHit | null => {
      const el = candidates[i]!;
      const rect = el.getBoundingClientRect();
      if (rect.height > 0) {
        const index = Number(el.getAttribute("data-ti"));
        if (!Number.isInteger(index)) return null;
        return {
          kind: "item",
          index,
          rect,
          offsetTop: rect.top - scrollerRect.top,
          boundary: edge === "top" ? index <= bounds.startIndex : index >= bounds.endIndex - 1,
        };
      }
      const group = el.closest<HTMLElement>("[data-ti-group]");
      if (group && !(group as HTMLDetailsElement).open) {
        const gRect = group.getBoundingClientRect();
        if (gRect.height > 0) {
          const gIdx = Number(group.getAttribute("data-ti-group"));
          if (!Number.isInteger(gIdx)) return null;
          return {
            kind: "group",
            index: gIdx,
            rect: gRect,
            offsetTop: gRect.top - scrollerRect.top,
            boundary: edge === "top" ? gIdx <= bounds.startIndex : gIdx >= bounds.endIndex - 1,
          };
        }
      }
      return null;
    };

    if (edge === "top") {
      let lo = 0;
      let hi = candidates.length - 1;
      let hitPos = -1;
      let hitBox: BoxHit | null = null;
      while (lo <= hi) {
        const mid = (lo + hi) >>> 1;
        let probe = mid;
        let box: BoxHit | null = null;
        while (probe <= hi) {
          box = boxAt(probe);
          if (box !== null) break;
          probe++;
        }
        if (box === null) {
          hi = mid - 1;
        } else if (box.rect.bottom <= topEdge) {
          lo = probe + 1;
        } else {
          hitPos = probe;
          hitBox = box;
          hi = mid - 1;
        }
      }
      if (hitBox && hitBox.rect.top < bottomEdge) {
        fallback = hitBox;
        if (!hitBox.boundary) {
          chosen = hitBox;
        } else {
          // Prefer the next visible non-boundary row (bounded peek) so a boundary
          // step-group merge cannot shift the anchor key.
          for (let j = hitPos + 1; j < candidates.length && j <= hitPos + 16; j++) {
            const next = boxAt(j);
            if (!next) continue;
            if (next.rect.top >= bottomEdge) break;
            if (!next.boundary) {
              chosen = next;
              break;
            }
          }
        }
      }
    } else {
      let lo = 0;
      let hi = candidates.length - 1;
      let hitPos = -1;
      let hitBox: BoxHit | null = null;
      while (lo <= hi) {
        const mid = (lo + hi) >>> 1;
        let probe = mid;
        let box: BoxHit | null = null;
        while (probe >= lo) {
          box = boxAt(probe);
          if (box !== null) break;
          probe--;
        }
        if (box === null) {
          lo = mid + 1;
        } else if (box.rect.top >= bottomEdge) {
          hi = probe - 1;
        } else {
          hitPos = probe;
          hitBox = box;
          lo = mid + 1;
        }
      }
      if (hitBox && hitBox.rect.bottom > topEdge) {
        fallback = hitBox;
        if (!hitBox.boundary) {
          chosen = hitBox;
        } else {
          for (let j = hitPos - 1; j >= 0 && j >= hitPos - 16; j--) {
            const prev = boxAt(j);
            if (!prev) continue;
            if (prev.rect.bottom <= topEdge) break;
            if (!prev.boundary) {
              chosen = prev;
              break;
            }
          }
        }
      }
    }
  }
  const picked = chosen ?? fallback;
  return {
    kind: picked?.kind ?? "item",
    index: picked?.index ?? (edge === "top" ? bounds.startIndex : Math.max(bounds.startIndex, bounds.endIndex - 1)),
    offsetTop: picked?.offsetTop ?? 0,
    hasLayout: picked !== null,
    startIndex: bounds.startIndex,
    endIndex: bounds.endIndex,
    scrollHeight: scroller.scrollHeight,
  };
}

/**
 * Compute how many pixels `scroller.scrollTop` must move so `anchor` stays at
 * the exact same viewport offset after a window commit, or `null` when layout
 * geometry is unavailable (e.g. jsdom) or the anchored row is no longer present.
 */
export function anchorScrollDelta(
  scroller: HTMLElement,
  rows: HTMLElement | null,
  anchor: ViewportAnchor,
): number | null {
  if (!anchor.hasLayout || !rows) return null;
  let target: HTMLElement | null =
    anchor.kind === "group"
      ? rows.querySelector<HTMLElement>(`[data-ti-group="${anchor.index}"]`)
      : rows.querySelector<HTMLElement>(`[data-ti="${anchor.index}"]`);
  // If a boundary step-group merged with prepended steps, its `data-ti-group`
  // base shifted earlier, while `[data-ti="${anchor.index}"]` still lives inside it.
  if (!target && anchor.kind === "group") {
    target = rows.querySelector<HTMLElement>(`[data-ti="${anchor.index}"]`)?.closest<HTMLElement>("[data-ti-group]") ?? null;
  }
  if (!target) return null;
  let rect = target.getBoundingClientRect();
  // When an anchored item was folded into a collapsed StepGroup (e.g. a head-trim
  // remounted the enclosing group collapsed), fall back to the group's summary row.
  if (rect.height <= 0 && anchor.kind === "item") {
    const group = target.closest<HTMLElement>("[data-ti-group]");
    if (group) {
      target = group;
      rect = group.getBoundingClientRect();
    }
  }
  if (rect.height <= 0) return null;
  const newOffset = rect.top - scroller.getBoundingClientRect().top;
  return newOffset - anchor.offsetTop;
}
