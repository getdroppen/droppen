/**
 * Floating navigation overlays anchored inside the transcript container:
 *
 * - {@link FirstUnreadOverlay}: centred 8px below the top of the transcript
 *   (beneath the search bar and background-task strip, never covering them).
 *   It appears while the reader is at the newest messages and points upward,
 *   so placing it at the top guarantees no floating control ever covers the
 *   newest row at the bottom.
 * - {@link JumpToNewestOverlay}: bottom-right corner, 8px above the composer
 *   and right-aligned with the composer card (`16px` desktop, `8px` mobile).
 *   It only appears while scrolled away from the newest row, so at the bottom
 *   it is unmounted completely. Its `pointer-events: none` wrapper sits flush
 *   against the composer (`[data-composer-band]`) so floating toasts and
 *   download progress lift cleanly above it whenever it is visible.
 */
import { ArrowDownIcon } from "@phosphor-icons/react";
import type { MutableRefObject } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";
import { FirstUnreadButton, type FirstUnreadJump } from "./first-unread-view";
import { handleJumpClick, handleJumpPointerDown, unreadLabel } from "./transcript-scroll";

/** Floating "jump to the first unread message" pill over the top of the transcript. */
export function FirstUnreadOverlay({
  firstUnread,
}: {
  firstUnread: Pick<FirstUnreadJump, "view" | "paging" | "jump" | "cancel">;
}) {
  if (firstUnread.view === null) return null;
  return (
    <div
      data-first-unread-overlay=""
      className="pointer-events-none absolute inset-x-0 top-2 z-10 flex justify-center px-3"
    >
      <FirstUnreadButton
        view={firstUnread.view}
        paging={firstUnread.paging}
        onJump={firstUnread.jump}
        onCancel={firstUnread.cancel}
        className="pointer-events-auto shadow-popover"
      />
    </div>
  );
}

/** Floating "jump to the newest messages" button over the bottom-right corner of the transcript. */
export function JumpToNewestOverlay({
  shown,
  unread,
  pendingRef,
  onJump,
}: {
  shown: boolean;
  unread: number;
  pendingRef: MutableRefObject<boolean>;
  onJump: () => void;
}) {
  const { t } = useTranslation();
  if (!shown) return null;
  const label = t("jump to the newest messages");
  return (
    <div
      data-composer-band=""
      className="pointer-events-none absolute inset-x-0 bottom-0 z-10 flex justify-end pr-4 pb-2 max-md:pr-2"
    >
      <button
        type="button"
        data-testid="jump-to-newest"
        aria-label={label}
        title={label}
        onPointerDown={(e) => handleJumpPointerDown(e, pendingRef, onJump)}
        onClick={(e) => handleJumpClick(e, pendingRef, onJump)}
        className={cn(
          "pointer-events-auto relative flex h-7 min-w-7 cursor-pointer items-center justify-center gap-1 rounded-md border border-border-pop bg-pop text-muted shadow-popover hover:border-border-strong hover:text-fg",
          "pointer-coarse:h-9 pointer-coarse:min-w-9 pointer-coarse:after:absolute pointer-coarse:after:-inset-[5px] pointer-coarse:after:content-['']",
          unread > 0 && "px-2 pointer-coarse:px-2.5",
        )}
      >
        <ArrowDownIcon className="size-4 shrink-0" />
        {/* What arrived while you were reading history — the reason to press it. */}
        {unread > 0 && (
          <span className="font-mono text-2xs tabular-nums text-accent">{unreadLabel(unread)}</span>
        )}
      </button>
    </div>
  );
}

/** Both floating transcript controls, rendered inside the transcript's `relative` wrapper. */
export function TranscriptOverlays({
  firstUnread,
  jumpShown,
  unread,
  jumpPointerPendingRef,
  onJump,
}: {
  firstUnread: Pick<FirstUnreadJump, "view" | "paging" | "jump" | "cancel">;
  jumpShown: boolean;
  unread: number;
  jumpPointerPendingRef: MutableRefObject<boolean>;
  onJump: () => void;
}) {
  return (
    <>
      <FirstUnreadOverlay firstUnread={firstUnread} />
      <JumpToNewestOverlay
        shown={jumpShown}
        unread={unread}
        pendingRef={jumpPointerPendingRef}
        onJump={onJump}
      />
    </>
  );
}
