// The transcript's pin: what keeps it on the newest row, what takes it off,
// and what the floating jump control says while it is off.
import assert from "node:assert/strict";
import test from "node:test";
import {
  BOTTOM_SLACK_PX,
  REPIN_GAP_PX,
  ROW_SNAP_MAX_CUT_PX,
  anchorScrollDelta,
  bindTranscriptScrollInput,
  bottomGap,
  captureViewportAnchor,
  clampScrollToBottomIfDrifted,
  compensateUnpinnedHeadShift,
  createBottomClampGuard,
  handleJumpClick,
  handleJumpPointerCancel,
  handleJumpPointerDown,
  handleJumpPointerUp,
  type JumpTouchOrigin,
  holdBottomEdge,
  isAtBottom,
  isDeliberateHistoryBrowse,
  isUpwardWheel,
  lastContentBottom,
  maxScrollTop,
  NO_UNREAD,
  pinAfterScroll,
  pinOnSettle,
  rowStartAtTop,
  scrollToBottom,
  scrollTopForGap,
  shouldRestoreSavedScroll,
  shouldTopUpHistory,
  showJumpToBottom,
  trackUnread,
  unreadLabel,
  type ScrollBox,
} from "../src/features/sessions/transcript-scroll.js";
import {
  LIVE_WINDOW_CAP,
  LIVE_WINDOW_SLACK,
} from "../src/features/sessions/session-feed-state.js";

function box(scrollTop: number, scrollHeight: number, clientHeight = 800): ScrollBox {
  return { scrollTop, scrollHeight, clientHeight };
}

test("the gap is the distance from the last row to the bottom edge", () => {
  assert.equal(bottomGap(box(1000, 2000)), 200);
  assert.equal(bottomGap(box(1200, 2000)), 0);
  // Overscroll bounce on iOS reports a scrollTop past the end.
  assert.equal(bottomGap(box(1300, 2000)), 0);
  assert.ok(isAtBottom(box(1200 - (BOTTOM_SLACK_PX - 1), 2000)));
  assert.ok(!isAtBottom(box(1200 - (BOTTOM_SLACK_PX + 1), 2000)));
});

// The regression this whole module exists for. A transcript is pinned against
// whatever `scrollHeight` said at the time, and that height keeps moving — an
// image decodes, a fold opens, the socket delivers. Reading the growth
// underneath a still view as "the user scrolled up" left every session parked
// in the middle.
test("the keyboard resizing the box keeps its bottom edge where it was", () => {
  // Pinned (gap 0): the keyboard takes 336px off an 800px box, and the view
  // is still on the newest row.
  assert.equal(scrollTopForGap(0, { scrollHeight: 5000, clientHeight: 464 }), 4536);
  // A reader 300px up keeps reading the same lines above the composer, with
  // the keyboard opening and with it closing again.
  const reading = box(3900, 5000);
  const gap = bottomGap(reading);
  assert.equal(gap, 300);
  const up = scrollTopForGap(gap, { scrollHeight: 5000, clientHeight: 464 });
  assert.equal(up, 4236);
  assert.equal(bottomGap(box(up, 5000, 464)), 300);
  assert.equal(scrollTopForGap(gap, { scrollHeight: 5000, clientHeight: 800 }), 3900);
  // A transcript shorter than the box stays at the top.
  assert.equal(scrollTopForGap(0, { scrollHeight: 300, clientHeight: 464 }), 0);
  assert.equal(scrollTopForGap(900, { scrollHeight: 1200, clientHeight: 464 }), 0);
});

/** A scroll box that clamps `scrollTop` the way a browser does, including when it is resized. */
class ClampingScroller implements ScrollBox {
  private top = 0;
  constructor(
    public scrollHeight: number,
    public clientHeight: number,
  ) {}
  get scrollTop(): number {
    return this.top;
  }
  set scrollTop(v: number) {
    this.top = Math.min(Math.max(0, v), Math.max(0, this.scrollHeight - this.clientHeight));
  }
  resize(clientHeight: number) {
    this.clientHeight = clientHeight;
    this.scrollTop = this.top;
  }
}

test("holding the bottom edge across the keyboard: the scroll event it causes is not the reader moving", () => {
  // The order session-detail.tsx keeps: measure, resize, settle, record the
  // returned position as the last seen one — then the queued scroll event.
  const keyboard = (el: ClampingScroller, pinned: boolean, clientHeight: number) => {
    const settle = holdBottomEdge(el, pinned);
    el.resize(clientHeight);
    const lastTop = settle();
    assert.equal(lastTop, el.scrollTop);
    return pinAfterScroll(pinned, el, lastTop);
  };

  // Pinned: on the newest row with the keyboard up, and again once it is down.
  const pinnedView = new ClampingScroller(5000, 800);
  pinnedView.scrollTop = 4200;
  assert.equal(keyboard(pinnedView, true, 464), true);
  assert.equal(bottomGap(pinnedView), 0);
  assert.equal(keyboard(pinnedView, true, 800), true);
  assert.equal(bottomGap(pinnedView), 0);

  // A reader 300px up stays 300px up and unpinned, both ways — including the
  // keyboard going down, where the browser first clamps the grown box onto
  // the bottom and the hold then takes it back up.
  const reader = new ClampingScroller(5000, 800);
  reader.scrollTop = 3900;
  assert.equal(keyboard(reader, false, 464), false);
  assert.equal(bottomGap(reader), 300);
  assert.equal(keyboard(reader, false, 800), false);
  assert.equal(bottomGap(reader), 300);
  assert.equal(reader.scrollTop, 3900);
  assert.equal(showJumpToBottom(false, reader), true);
});

test("a bottom that runs away downwards keeps the pin", () => {
  const pinnedAt = box(1200, 2000);
  assert.ok(pinAfterScroll(true, pinnedAt, 1200));
  // Same scrollTop, height corrected upwards by the real row heights.
  const grown = box(1200, 5000);
  assert.ok(!isAtBottom(grown));
  assert.ok(pinAfterScroll(true, grown, 1200));
});

test("scrolling up surrenders the pin, scrolling back to the bottom takes it again", () => {
  assert.ok(!pinAfterScroll(true, box(400, 5000), 1200));
  // Still unpinned wherever the user stops, however the height moves.
  assert.ok(!pinAfterScroll(false, box(400, 9000), 400));
  assert.ok(!pinAfterScroll(false, box(3000, 5000), 400));
  // Back within REPIN_GAP_PX of the bottom while moving downwards: following resumes.
  assert.ok(!pinAfterScroll(false, box(4150, 5000), 3000), "50px gap must not magnetically re-pin");
  assert.ok(pinAfterScroll(false, box(4200 - REPIN_GAP_PX, 5000), 3000), "scrolling down within REPIN_GAP_PX re-pins");
});

test("sub-pixel drift is not a user scrolling up", () => {
  assert.ok(pinAfterScroll(true, box(1199.5, 5000), 1200));
  assert.ok(!pinAfterScroll(true, box(1150, 5000), 1200));
});

test("content shrinking under a pinned view keeps it pinned", () => {
  // A fold closing shortens the transcript and the browser clamps scrollTop,
  // which moves the view up without anyone having touched it — but it lands
  // exactly on the bottom, which is what clamping means.
  assert.ok(pinAfterScroll(true, box(700, 1500), 1200));
});

// The jitter fix: the observer re-sticks a pinned view on every resize, so a
// drag that has not yet cleared the bottom slack must not still count as
// pinned, or the first tenth of a second of every upward swipe is a tug of war
// between the finger and `scrollTop = scrollHeight`.
test("an upward drag inside the bottom slack surrenders the pin", () => {
  // 30px off the bottom, which `isAtBottom` would happily call "at the newest".
  const dragged = box(4170, 5000);
  assert.ok(isAtBottom(dragged));
  assert.ok(!pinAfterScroll(true, dragged, 4200));
  // Carrying on up keeps it off, still inside the slack.
  assert.ok(!pinAfterScroll(false, box(4150, 5000), 4170));
});

test("a drag back down onto the bottom re-pins", () => {
  assert.ok(pinAfterScroll(false, box(4200, 5000), 4170));
});

test("the jump button appears only while the newest row is off screen", () => {
  assert.ok(showJumpToBottom(false, box(400, 5000)));
  // A pinned view chasing a height that just changed must not blink it on.
  assert.ok(!showJumpToBottom(true, box(400, 5000)));
  // Unpinned but the bottom is right there: nothing to jump to.
  assert.ok(!showJumpToBottom(false, box(4180, 5000)));
});

/** A scroller with a fixed top edge and rows at given bottoms. */
function scroller(top: number, rows: { text: string; bottom: number }[]) {
  return {
    getBoundingClientRect: () => ({ top }),
    querySelectorAll: () =>
      rows.map((row) => ({ textContent: row.text, getBoundingClientRect: () => ({ bottom: row.bottom }) })),
  };
}

test("the empty rows a consumed result leaves are not something to jump to", () => {
  // The viewport (scrollTop 1000, 800 tall) ends at 1800; 200px of empty rows
  // sit below it, so the box alone would read a gap of 200 and park the button
  // over a line that is already fully in view. The last row with text ends
  // exactly on the bottom edge, which is a gap of none.
  const trailing = box(1000, 2000);
  assert.equal(bottomGap(trailing), 200);
  const flush = lastContentBottom(scroller(0, [{ text: "a line", bottom: 800 }, { text: "  ", bottom: 900 }]), 1000);
  assert.equal(flush, 1800);
  assert.ok(!showJumpToBottom(false, trailing, flush));

  // And a newest line properly below the edge still offers the button.
  const below = lastContentBottom(scroller(0, [{ text: "a line", bottom: 900 }]), 1000);
  assert.equal(below, 1900);
  assert.ok(showJumpToBottom(false, trailing, below));
});

test("a window with nothing readable in its last rows falls back to the box", () => {
  const empty = scroller(0, Array.from({ length: 20 }, () => ({ text: "", bottom: 500 })));
  assert.equal(lastContentBottom(empty, 0), null);
  assert.ok(showJumpToBottom(false, box(400, 5000), null));
});

test("unread counts what arrived below the viewport while the user was away", () => {
  // The first window seen is adopted, never counted.
  let cursor = trackUnread(NO_UNREAD, 200, false);
  assert.deepEqual(cursor, { endIndex: 200, count: 0 });

  cursor = trackUnread(cursor, 203, false);
  assert.equal(cursor.count, 3);
  cursor = trackUnread(cursor, 205, false);
  assert.equal(cursor.count, 5);

  // Earlier history prepends: startIndex moves, the end does not, nothing is new.
  cursor = trackUnread(cursor, 205, false);
  assert.equal(cursor.count, 5);

  // Back at the bottom, the count is spent.
  cursor = trackUnread(cursor, 205, true);
  assert.deepEqual(cursor, { endIndex: 205, count: 0 });
});

test("a window replaced by a reconnect does not carry a stale count", () => {
  const cursor = trackUnread({ endIndex: 400, count: 7 }, 210, false);
  assert.deepEqual(cursor, { endIndex: 210, count: 0 });
});

test("the badge stays three characters wide", () => {
  assert.equal(unreadLabel(1), "1");
  assert.equal(unreadLabel(99), "99");
  assert.equal(unreadLabel(100), "99+");
});

// The automatic top-up: a loaded window shorter than its own viewport has
// nothing to scroll, so the reader cannot ask for the rest and the transcript
// asks for them itself.
const TOP_UP = {
  hasMoreBefore: true,
  loading: false,
  failed: false,
  startIndex: 400,
  alreadyLoadedFrom: -1,
  loadedItems: 200,
  box: box(0, 300, 800),
};

test("a window that does not fill its viewport tops itself up", () => {
  assert.ok(shouldTopUpHistory(TOP_UP));
  // Taller than the box: there is something to scroll, so the reader asks.
  assert.ok(!shouldTopUpHistory({ ...TOP_UP, box: box(0, 4000, 800) }));
  // Nothing older to ask for, a request already out, or a failure on screen.
  assert.ok(!shouldTopUpHistory({ ...TOP_UP, hasMoreBefore: false }));
  assert.ok(!shouldTopUpHistory({ ...TOP_UP, loading: true }));
  assert.ok(!shouldTopUpHistory({ ...TOP_UP, failed: true }));
});

// The incident this guard exists for. A session pane inside a screen the user
// has switched away from stays mounted and is `display: none`, and a box with
// no layout reports every scroll metric as 0 — which read as "shorter than the
// viewport" and stayed true however many pages landed, so the pane walked the
// whole transcript into memory and into the DOM behind a hidden div.
test("a scroller with no layout box is not a short transcript", () => {
  assert.ok(!shouldTopUpHistory({ ...TOP_UP, box: box(0, 0, 0) }));
  // And it stays no, page after page: a hidden box never gets taller.
  assert.ok(!shouldTopUpHistory({ ...TOP_UP, startIndex: 200, box: box(0, 0, 0) }));
  assert.ok(!shouldTopUpHistory({ ...TOP_UP, startIndex: 0, box: box(0, 0, 0) }));
});

// `prependHistoryPage` refuses a page whose range no longer meets the window,
// which a live session produces routinely — a delta lands while the request is
// out. The refusal changes nothing and raises no error, so without a memory of
// what was already asked for the same page is requested for ever.
test("a window that did not move is not asked for twice", () => {
  assert.ok(!shouldTopUpHistory({ ...TOP_UP, alreadyLoadedFrom: 400 }));
  // A page that really landed moved `startIndex`, so the next one is allowed.
  assert.ok(shouldTopUpHistory({ ...TOP_UP, startIndex: 200, alreadyLoadedFrom: 400 }));
});

// The loop the cap would otherwise create. `trimLiveWindow` drops the oldest
// items to keep a live pane bounded; the top-up fetches the page *before* the
// oldest item. Left to themselves they undo each other for ever — trim, shrink,
// top up, re-grow, trim — at whatever rate the server serves history, and none
// of the guards above notice, because every one of those fetches is a genuinely
// new `startIndex` that was genuinely accepted.
test("a window that has been trimmed is never topped up again", () => {
  // Exactly what a trim leaves behind, in a box reporting nothing (the worst
  // case: a hidden pane, or a height that has not settled).
  const trimmed = { ...TOP_UP, loadedItems: LIVE_WINDOW_CAP, box: box(0, 0, 0) };
  assert.ok(!shouldTopUpHistory(trimmed));
  // And with a box that really does say "shorter than the viewport", which is
  // the only condition the top-up was ever looking for.
  assert.ok(!shouldTopUpHistory({ ...trimmed, box: box(0, 300, 800) }));
  // A window sitting between the cap and the trim point is the same answer.
  assert.ok(
    !shouldTopUpHistory({ ...TOP_UP, loadedItems: LIVE_WINDOW_CAP + LIVE_WINDOW_SLACK }),
  );
  // A user who asked for earlier history by hand has a longer window still, and
  // must not have the automatic fetch start up underneath them either.
  assert.ok(
    !shouldTopUpHistory({ ...TOP_UP, startIndex: 0, loadedItems: LIVE_WINDOW_CAP + 400 }),
  );
  // One item under the cap is a window no trim has ever touched — a fresh
  // attach, or a short session — and it tops up exactly as it always did.
  assert.ok(shouldTopUpHistory({ ...TOP_UP, loadedItems: LIVE_WINDOW_CAP - 1 }));
});

test("a search or a history page that settles at the bottom takes the pin back", () => {
  // The bug: on a transcript too short to scroll, a search jump unpinned the
  // view and nothing could re-pin it — no scroll event, no jump button — so the
  // session could never be marked read again until it was reopened.
  assert.equal(pinOnSettle(false, box(0, 600)), true, "nothing to scroll: it is at the newest row");
  assert.equal(pinOnSettle(false, box(1200, 2000)), true, "settled right at the bottom");
  assert.equal(pinOnSettle(false, box(400, 4000)), false, "a reader left in the middle stays there");
  assert.equal(pinOnSettle(true, box(400, 4000)), true, "and a pinned view is never unpinned by it");
});

/** A scroller whose top edge is at `edge`, with rows at the given tops. */
function stack(edge: number, scrollTop: number, rows: { top: number; height: number }[]) {
  return {
    scrollTop,
    getBoundingClientRect: () => ({ top: edge }),
    querySelectorAll: () =>
      rows.map((row) => ({
        getClientRects: () => (row.height > 0 ? [{}] : []),
        getBoundingClientRect: () => ({ top: row.top, bottom: row.top + row.height, height: row.height }),
      })),
  };
}

test("a landing part-way through a row is brought back to its start", () => {
  // Rows 0 and 1 are above the edge, row 1 being the one it cuts through.
  const view = stack(100, 700, [
    { top: 40, height: 20 },
    { top: 60, height: 90 },
    { top: 150, height: 60 },
  ]);
  assert.equal(rowStartAtTop(view), 660, "the cut is taken off the scroll position");
});

test("a landing already on a row's start is left alone", () => {
  assert.equal(rowStartAtTop(stack(100, 700, [{ top: 100, height: 40 }])), null);
});

test("the least sliver of a clipped line is still worth lining up", () => {
  // Half a line's top edge is a clipped line, however few pixels that is.
  assert.equal(rowStartAtTop(stack(100, 700, [{ top: 95, height: 40 }])), 695);
});

test("an empty row at the edge is passed over for the one below it", () => {
  const view = stack(100, 700, [
    { top: 80, height: 0 },
    { top: 80, height: 90 },
  ]);
  assert.equal(rowStartAtTop(view), 680);
});

test("rowStartAtTop binary-searches tall stacks in O(log N) layout reads", () => {
  let rectReads = 0;
  const rows = Array.from({ length: 800 }, (_, i) => {
    const top = -39_000 + i * 50;
    return {
      getClientRects: () => [{}],
      getBoundingClientRect: () => {
        rectReads++;
        return { top, bottom: top + 50, height: 50 };
      },
    };
  });
  // Row 781 spans [-39000 + 39050 = 50, 100]; row 782 spans [100, 150]; edge at 120 cuts row 782 by 20px.
  const view = {
    scrollTop: 39_120,
    getBoundingClientRect: () => ({ top: 120 }),
    querySelectorAll: () => rows,
  };
  assert.equal(rowStartAtTop(view), 39_100);
  assert.ok(rectReads <= 20, `expected O(log N) rect reads on 800 rows, got ${rectReads}`);
});

test("rowStartAtTop matches linear scan across collapsed runs and boundary shapes", () => {
  const linearReference = (edge: number, scrollTop: number, rows: { top: number; height: number }[]): number | null => {
    for (const row of rows) {
      if (row.height <= 0) continue;
      if (row.top + row.height <= edge) continue;
      const cut = edge - row.top;
      return cut >= 1 ? Math.max(0, scrollTop - cut) : null;
    }
    return null;
  };
  const cases: { name: string; edge: number; scrollTop: number; rows: { top: number; height: number }[] }[] = [
    { name: "empty list", edge: 100, scrollTop: 0, rows: [] },
    { name: "all collapsed", edge: 100, scrollTop: 500, rows: Array.from({ length: 20 }, () => ({ top: 0, height: 0 })) },
    { name: "all above edge", edge: 100, scrollTop: 500, rows: [{ top: -200, height: 50 }, { top: -150, height: 50 }] },
    { name: "first row below edge", edge: 100, scrollTop: 500, rows: [{ top: 100, height: 40 }, { top: 140, height: 40 }] },
    { name: "first row cut", edge: 100, scrollTop: 500, rows: [{ top: 80, height: 40 }, { top: 120, height: 40 }] },
    { name: "last row cut after collapsed tail", edge: 100, scrollTop: 500, rows: [{ top: 0, height: 40 }, { top: 0, height: 0 }, { top: 0, height: 0 }, { top: 75, height: 60 }, { top: 0, height: 0 }] },
    {
      name: "interspersed collapsed StepGroups around the viewport edge",
      edge: 120,
      scrollTop: 5000,
      rows: Array.from({ length: 120 }, (_, i) => {
        // Every 3rd..8th row inside a 10-row group simulates collapsed <details> items reporting {top:0, height:0}
        if (i % 10 >= 2 && i % 10 <= 7) return { top: 0, height: 0 };
        const top = -2000 + i * 25;
        return { top, height: 40 };
      }),
    },
  ];
  for (const tc of cases) {
    assert.equal(
      rowStartAtTop(stack(tc.edge, tc.scrollTop, tc.rows)),
      linearReference(tc.edge, tc.scrollTop, tc.rows),
      tc.name,
    );
  }
});

/** A scroller with explicit scrollHeight and clientHeight for bounded rowStartAtTop tests. */
function sizedStack(
  edge: number,
  scrollTop: number,
  scrollHeight: number,
  clientHeight: number,
  rows: { top: number; height: number }[],
) {
  return {
    scrollTop,
    scrollHeight,
    clientHeight,
    getBoundingClientRect: () => ({ top: edge }),
    querySelectorAll: () =>
      rows.map((row) => ({
        getClientRects: () => (row.height > 0 ? [{}] : []),
        getBoundingClientRect: () => ({ top: row.top, bottom: row.top + row.height, height: row.height }),
      })),
  };
}

test("rowStartAtTop bounds upward pull on mobile viewports so tall messages never break isAtBottom", () => {
  // Mobile viewport (clientHeight = 450): collapsed StepGroups followed by a 700px tall
  // concluding message cut by 250px at the top edge. Pulling to its start would leave
  // bottomGap = 250px (far past BOTTOM_SLACK_PX = 80), so rowStartAtTop must decline.
  const tallMobile = sizedStack(100, 650, 1100, 450, [
    { top: 0, height: 0 },
    { top: 0, height: 0 },
    { top: -150, height: 700 },
  ]);
  assert.equal(rowStartAtTop(tallMobile), null, "tall message cut by 250px must not yank off bottom");

  // Compact viewport (clientHeight = 240 -> 20% cap = 48px): cut=55px rejected, cut=40px accepted.
  const compactTooBig = sizedStack(100, 560, 800, 240, [{ top: 45, height: 260 }]);
  assert.equal(rowStartAtTop(compactTooBig), null, "cut above 20% of compact viewport is rejected");
  const compactSmall = sizedStack(100, 560, 800, 240, [{ top: 60, height: 260 }]);
  const snappedCompact = rowStartAtTop(compactSmall);
  assert.equal(snappedCompact, 520);
  assert.ok(isAtBottom(box(snappedCompact!, 800, 240)), "accepted snap still satisfies isAtBottom");

  // Even a small cut (40px <= ROW_SNAP_MAX_CUT_PX) is declined if the scroller is already
  // 50px off the bottom, because pulling another 40px would push bottomGap to 90 >= 80.
  const alreadyOffBottom = sizedStack(100, 500, 1000, 450, [{ top: 60, height: 120 }]);
  assert.equal(bottomGap(box(500, 1000, 450)), 50);
  assert.equal(rowStartAtTop(alreadyOffBottom), null, "snap must never push bottomGap >= BOTTOM_SLACK_PX");

  // Normal small clip right at the bottom (cut = 24px <= ROW_SNAP_MAX_CUT_PX) still snaps cleanly.
  const smallClip = sizedStack(100, 550, 1000, 450, [{ top: 76, height: 120 }]);
  const snappedSmall = rowStartAtTop(smallClip);
  assert.equal(snappedSmall, 526);
  assert.ok(bottomGap(box(snappedSmall!, 1000, 450)) < BOTTOM_SLACK_PX);
  assert.ok(ROW_SNAP_MAX_CUT_PX < BOTTOM_SLACK_PX);
});

test("isDeliberateHistoryBrowse separates tiny touch jitter from intentional upward browsing", () => {
  // 612px mobile viewport -> threshold = max(160, 306) = 306px.
  assert.equal(isDeliberateHistoryBrowse(box(608, 1232, 612)), false, "12px touch jitter is not a history browse");
  assert.equal(isDeliberateHistoryBrowse(box(470, 1232, 612)), false, "150px bounce stays below half-screen threshold");
  assert.equal(isDeliberateHistoryBrowse(box(200, 1232, 612)), true, "420px upward scroll is a deliberate browse");
  // Short viewport (240px) still enforces at least 2 * BOTTOM_SLACK_PX (160px).
  assert.equal(isDeliberateHistoryBrowse(box(640, 1000, 240)), false, "120px gap is below 160px floor");
  assert.equal(isDeliberateHistoryBrowse(box(580, 1000, 240)), true, "180px gap exceeds 160px floor");
});

test("shouldRestoreSavedScroll rejects stale offsets once new items arrive and keeps unchanged sessions", () => {
  assert.equal(shouldRestoreSavedScroll(null, 1350), false);
  assert.equal(shouldRestoreSavedScroll({ stickToBottom: true, endIndex: 1350, totalItems: 1350 }, 1350), false);
  assert.equal(shouldRestoreSavedScroll({ stickToBottom: false, endIndex: 1350, totalItems: 1350 }, 1350), true);
  assert.equal(
    shouldRestoreSavedScroll({ stickToBottom: false, endIndex: 1350, totalItems: 1350 }, 1362),
    false,
    "new messages arrived while away -> discard stale SavedScroll",
  );
  // Detached window (endIndex=1000 < totalItems=2000): unchanged totalItems=2000 restores,
  // growing to 2005 discards.
  assert.equal(shouldRestoreSavedScroll({ stickToBottom: false, endIndex: 1000, totalItems: 2000 }, 2000), true);
  assert.equal(shouldRestoreSavedScroll({ stickToBottom: false, endIndex: 1000, totalItems: 2000 }, 2005), false);
  // Legacy SavedScroll without explicit totalItems falls back to endIndex.
  assert.equal(shouldRestoreSavedScroll({ stickToBottom: false, endIndex: 1000 }, 1000), true);
  assert.equal(shouldRestoreSavedScroll({ stickToBottom: false, endIndex: 1000 }, 1001), false);
});

test("maxScrollTop and scrollToBottom clamp to maxTop, skip redundant writes, and pass maxTop in smooth mode", () => {
  assert.equal(maxScrollTop({ scrollHeight: 5000, clientHeight: 800 }), 4200);
  assert.equal(maxScrollTop({ scrollHeight: 800, clientHeight: 800 }), 0);
  assert.equal(maxScrollTop({ scrollHeight: 300, clientHeight: 800 }), 0);

  let top = 100;
  let writes = 0;
  const smoothCalls: { top: number; behavior?: ScrollBehavior }[] = [];
  const el = {
    scrollHeight: 5000,
    clientHeight: 800,
    get scrollTop() {
      return top;
    },
    set scrollTop(v: number) {
      writes++;
      top = v;
    },
    scrollTo(opts: { top: number; behavior?: ScrollBehavior }) {
      smoothCalls.push(opts);
    },
  };

  // Instant mode writes clamped maxTop (4200), never out-of-bounds scrollHeight (5000).
  assert.equal(scrollToBottom(el), 4200);
  assert.equal(top, 4200);
  assert.equal(writes, 1);

  // Already within ±0.5px of maxTop: skip redundant write.
  top = 4199.6;
  assert.equal(scrollToBottom(el), 4200);
  assert.equal(writes, 1, "within 0.5px of maxTop skips write");

  top = 4200.4;
  assert.equal(scrollToBottom(el), 4200);
  assert.equal(writes, 1, "within +0.5px of maxTop skips write");

  // Drifted past 0.5px below or above: clamps back to maxTop.
  top = 4199.0;
  assert.equal(scrollToBottom(el), 4200);
  assert.equal(top, 4200);
  assert.equal(writes, 2);

  top = 4500;
  assert.equal(scrollToBottom(el), 4200);
  assert.equal(top, 4200);
  assert.equal(writes, 3);

  // Smooth mode passes clamped maxTop to scrollTo, never scrollHeight.
  top = 200;
  assert.equal(scrollToBottom(el, { smooth: true }), 4200);
  assert.deepEqual(smoothCalls, [{ top: 4200, behavior: "smooth" }]);
  assert.equal(writes, 3, "smooth scroll uses scrollTo instead of direct scrollTop write");

  // Custom opts.scrollTo overrides el.scrollTo when supplied.
  const customCalls: { top: number; behavior?: ScrollBehavior }[] = [];
  assert.equal(
    scrollToBottom(el, { smooth: true, scrollTo: (opts) => customCalls.push(opts) }),
    4200,
  );
  assert.deepEqual(customCalls, [{ top: 4200, behavior: "smooth" }]);

  // Short transcript clamps to 0 and is idempotent at 0.
  el.scrollHeight = 400;
  top = 0;
  assert.equal(scrollToBottom(el), 0);
  assert.equal(writes, 3);
});

test("clampScrollToBottomIfDrifted clamps any overshoot past maxTop and drift > 0.5px", () => {
  const el = { scrollTop: 4199.7, scrollHeight: 5000, clientHeight: 800 };
  assert.equal(clampScrollToBottomIfDrifted(el), false);
  assert.equal(el.scrollTop, 4199.7);

  // Even sub-pixel overshoot past maxTop is clamped.
  el.scrollTop = 4200.2;
  assert.equal(clampScrollToBottomIfDrifted(el), true);
  assert.equal(el.scrollTop, 4200);

  // Drift below maxTop - 0.5px is clamped.
  el.scrollTop = 4198;
  assert.equal(clampScrollToBottomIfDrifted(el), true);
  assert.equal(el.scrollTop, 4200);
});

test("createBottomClampGuard schedules a single cancellable rAF and replaces prior pending frames", () => {
  const origRaf = globalThis.requestAnimationFrame;
  const origCaf = globalThis.cancelAnimationFrame;
  let nextId = 1;
  const pending = new Map<number, FrameRequestCallback>();
  const cancelled: number[] = [];
  globalThis.requestAnimationFrame = (cb) => {
    const id = nextId++;
    pending.set(id, cb);
    return id;
  };
  globalThis.cancelAnimationFrame = (id) => {
    cancelled.push(id);
    pending.delete(id);
  };
  try {
    const guard = createBottomClampGuard();
    const calls: string[] = [];
    guard.schedule(() => calls.push("first"));
    guard.schedule(() => calls.push("second"));
    assert.deepEqual(cancelled, [1], "scheduling again cancels the prior pending frame");
    assert.equal(pending.size, 1);

    // Fire the active frame.
    for (const [id, cb] of [...pending.entries()]) {
      pending.delete(id);
      cb(16);
    }
    assert.deepEqual(calls, ["second"]);

    // Scheduling then cancelling before the frame runs never invokes the callback.
    guard.schedule(() => calls.push("third"));
    guard.cancel();
    assert.equal(pending.size, 0);
    assert.deepEqual(calls, ["second"]);
  } finally {
    globalThis.requestAnimationFrame = origRaf;
    globalThis.cancelAnimationFrame = origCaf;
  }
});

test("pinAfterScroll never silently re-pins an unpinned reader on shrink clamp, -1px upward wheel, or near-bottom micro-jitter", () => {
  // S1: Unpinned reader parked above bottom while content shrinks and browser clamps scrollTop to bottomGap = 0.
  assert.equal(
    pinAfterScroll(false, box(3200, 4000, 800), 3500),
    false,
    "content shrink clamp must not silently re-pin an unpinned reader",
  );
  // S3a: Pinned reader starting a slow trackpad scroll up by -1px immediately unpins.
  assert.equal(
    pinAfterScroll(true, box(4199, 5000, 800), 4200),
    false,
    "-1px upward scroll from exact bottom must surrender pin",
  );
  // S3b: Unpinned reader 64px off bottom experiencing a +2px downward jitter stays unpinned.
  assert.equal(
    pinAfterScroll(false, box(4138, 5000, 800), 4136),
    false,
    "small downward jitter at 62px bottomGap must not magnetically re-pin",
  );
  // Explicit downward scroll reaching within REPIN_GAP_PX re-pins.
  assert.equal(
    pinAfterScroll(false, box(4194, 5000, 800), 4138),
    true,
    "scrolling downwards to 6px from bottom re-pins",
  );
});

test("captureViewportAnchor skips zero-height rows inside open StepGroups and anchorScrollDelta falls back to collapsed StepGroup", async () => {
  const { createJsdom } = await import("./jsdom.js");
  const dom = createJsdom("<!doctype html><div id='scroller'><div id='rows'></div></div>");
  const doc = dom.window.document;
  const scroller = doc.getElementById("scroller") as HTMLElement;
  const rows = doc.getElementById("rows") as HTMLElement;
  Object.defineProperty(scroller, "clientHeight", { value: 600, configurable: true });
  Object.defineProperty(scroller, "scrollHeight", { value: 4000, configurable: true });
  scroller.getBoundingClientRect = () =>
    ({ top: 0, bottom: 600, left: 0, right: 400, width: 400, height: 600, x: 0, y: 0 }) as DOMRect;

  // Expanded StepGroup(base=180) with alternating visible tool_use and 0-height consumed tool_result rows.
  const details = doc.createElement("details");
  details.open = true;
  details.setAttribute("data-ti-group", "180");
  details.getBoundingClientRect = () =>
    ({ top: -1500, bottom: 1500, left: 0, right: 400, width: 400, height: 3000, x: 0, y: -1500 }) as DOMRect;
  rows.appendChild(details);

  const itemEls: HTMLElement[] = [];
  for (let idx = 180; idx < 260; idx++) {
    const el = doc.createElement("div");
    el.setAttribute("data-ti", String(idx));
    const isConsumedResult = idx % 2 === 1;
    const top = -1450 + (idx - 180) * 36;
    el.getBoundingClientRect = () =>
      isConsumedResult
        ? ({ top: 0, bottom: 0, left: 0, right: 0, width: 0, height: 0, x: 0, y: 0 }) as DOMRect
        : ({ top, bottom: top + 30, left: 0, right: 400, width: 400, height: 30, x: 0, y: top }) as DOMRect;
    details.appendChild(el);
    itemEls.push(el);
  }

  // S6: Binary search must skip 0-height consumed tool_result rows inside open StepGroup
  // and land on the visible item near top=0 (idx ~ 220), NOT mis-map to group 180.
  const anchor = captureViewportAnchor(scroller, rows, "top", { startIndex: 0, endIndex: 800 });
  assert.equal(anchor.kind, "item");
  assert.ok(anchor.index >= 218 && anchor.index <= 224, `expected visible item near 220, got ${anchor.index}`);

  // S4: Now simulate head-trim remounting the enclosing StepGroup collapsed at base=202:
  // `[data-ti="${anchor.index}"]` has height=0, while `[data-ti-group="202"]` has summary height=27.
  details.open = false;
  details.setAttribute("data-ti-group", "202");
  details.getBoundingClientRect = () =>
    ({ top: 140, bottom: 167, left: 0, right: 400, width: 400, height: 27, x: 0, y: 140 }) as DOMRect;
  for (const el of itemEls) {
    el.getBoundingClientRect = () =>
      ({ top: 0, bottom: 0, left: 0, right: 0, width: 0, height: 0, x: 0, y: 0 }) as DOMRect;
  }

  const delta = anchorScrollDelta(scroller, rows, anchor);
  assert.equal(delta, 140 - anchor.offsetTop, "item anchor inside collapsed StepGroup falls back to group summary rect");

  // S4 fallback: when delta is null and fallBackToBottom is false, unpinned reader is never kicked to bottom.
  let top = 1200;
  Object.defineProperty(scroller, "scrollTop", {
    get: () => top,
    set: (v: number) => { top = v; },
    configurable: true,
  });
  const outcome = compensateUnpinnedHeadShift(scroller, rows, {
    anchor: null,
    windowStart: 202,
    windowEnd: 802,
    prevHeight: 4500,
    fallBackToBottom: false,
  });
  assert.equal(outcome, "preserved");
  assert.equal(top, 700, "preserves reading offset by height delta when anchor is null");

  // L1: when the captured anchor was evicted ahead of windowStart, land at window top (0)
  // rather than applying a distorted net height difference.
  top = 1200;
  const evictedOutcome = compensateUnpinnedHeadShift(scroller, rows, {
    anchor: { ...anchor, index: 120 },
    windowStart: 202,
    windowEnd: 802,
    prevHeight: 4500,
    fallBackToBottom: false,
  });
  assert.equal(evictedOutcome, "preserved");
  assert.equal(top, 0, "evicted anchor (< windowStart) lands cleanly at surviving window top");
  dom.window.close();
});

test("jump button helpers trigger on pointerdown, suppress follow-up click-through, and filter wheel gestures", async () => {
  const { createJsdom } = await import("./jsdom.js");
  const dom = createJsdom("<!doctype html><div id='scroller'><pre id='code'></pre></div><button id='jump'></button><details id='row'><summary id='sum'>tool</summary></details>");
  const doc = dom.window.document;
  const jumpBtn = doc.getElementById("jump")!;
  const summary = doc.getElementById("sum")!;
  const scroller = doc.getElementById("scroller") as HTMLElement;
  const code = doc.getElementById("code") as HTMLElement;

  let jumps = 0;
  const pending = { current: false };
  const touchOrigin: { current: JumpTouchOrigin | null } = { current: null };
  let prevented = false;

  // Mouse right-click ignored.
  handleJumpPointerDown(
    { pointerType: "mouse", button: 2, preventDefault: () => { prevented = true; } },
    pending,
    () => { jumps++; },
    touchOrigin,
  );
  assert.equal(jumps, 0);
  assert.equal(prevented, false);

  // Mouse left-click fires immediately on pointerdown; capture suppressor swallows click-through on exposed <summary>.
  let summaryClicks = 0;
  summary.addEventListener("click", () => { summaryClicks++; });
  handleJumpPointerDown(
    { pointerType: "mouse", button: 0, preventDefault: () => { prevented = true; }, currentTarget: jumpBtn },
    pending,
    () => { jumps++; },
    touchOrigin,
  );
  assert.equal(jumps, 1);
  assert.equal(prevented, true);

  // Synthesized follow-up click landing on exposed <summary> is swallowed and resets pending.
  summary.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  assert.equal(summaryClicks, 0, "follow-up mouse click-through onto exposed summary must be suppressed");
  assert.equal(pending.current, false, "pending flag resets after follow-up click");

  // Slow 500ms mouse press (pointerdown -> 500ms hold -> pointerup -> click) still suppresses click-through.
  handleJumpPointerDown(
    { pointerType: "mouse", button: 0, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    () => { jumps++; },
    touchOrigin,
  );
  await new Promise((r) => setTimeout(r, 500));
  dom.window.dispatchEvent(new dom.window.Event("pointerup"));
  summary.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  assert.equal(summaryClicks, 0, "slow 500ms press still swallows follow-up click after pointerup");
  assert.equal(pending.current, false);

  // Touch drag (40px movement before pointerup) must NOT jump (nor via follow-up click).
  handleJumpPointerDown(
    { pointerType: "touch", button: 0, pointerId: 11, clientX: 350, clientY: 720, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    () => { jumps++; },
    touchOrigin,
  );
  assert.equal(jumps, 2, "touch pointerdown records origin without jumping immediately");
  handleJumpPointerUp(
    { pointerType: "touch", pointerId: 11, clientX: 350, clientY: 680, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    touchOrigin,
    () => { jumps++; },
  );
  handleJumpClick({ detail: 1 }, pending, () => { jumps++; });
  assert.equal(jumps, 2, "40px touch drag must not trigger jump on pointerup or follow-up click");

  // Touch pointercancel aborts gesture without jumping.
  handleJumpPointerDown(
    { pointerType: "touch", button: 0, pointerId: 12, clientX: 350, clientY: 720, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    () => { jumps++; },
    touchOrigin,
  );
  handleJumpPointerCancel({ pointerId: 12 }, touchOrigin);
  handleJumpPointerUp(
    { pointerType: "touch", pointerId: 12, clientX: 350, clientY: 720, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    touchOrigin,
    () => { jumps++; },
  );
  assert.equal(jumps, 2, "pointercancel must clear touch origin and not jump");

  // Touch in-place tap (<10px) jumps once on pointerup and intercepts follow-up click-through onto exposed <summary>.
  handleJumpPointerDown(
    { pointerType: "touch", button: 0, pointerId: 13, clientX: 350, clientY: 720, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    () => { jumps++; },
    touchOrigin,
  );
  assert.equal(jumps, 2, "touch tap does not jump on pointerdown");
  handleJumpPointerUp(
    { pointerType: "touch", pointerId: 13, clientX: 352, clientY: 724, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    touchOrigin,
    () => { jumps++; },
  );
  assert.equal(jumps, 3, "touch tap within 10px jumps once on pointerup");
  summary.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  assert.equal(summaryClicks, 0, "follow-up touch click-through onto exposed summary must be suppressed");
  assert.equal(pending.current, false);

  // Pen in-place tap (<10px) also defers to pointerup and jumps once.
  handleJumpPointerDown(
    { pointerType: "pen", button: 0, pointerId: 14, clientX: 350, clientY: 720, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    () => { jumps++; },
    touchOrigin,
  );
  assert.equal(jumps, 3);
  handleJumpPointerUp(
    { pointerType: "pen", pointerId: 14, clientX: 350, clientY: 723, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    touchOrigin,
    () => { jumps++; },
  );
  assert.equal(jumps, 4);
  summary.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  assert.equal(summaryClicks, 0);

  // Subsequent deliberate click on <summary> works normally.
  summary.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  assert.equal(summaryClicks, 1, "subsequent deliberate click on summary reaches handler");

  // Keyboard activation (detail=0) always triggers jump.
  handleJumpClick({ detail: 0 }, pending, () => { jumps++; });
  assert.equal(jumps, 5, "keyboard Enter/Space triggers jump");

  // Slow synchronous jump (>120ms) starts the post-release click-suppression timer AFTER jump() returns.
  handleJumpPointerDown(
    { pointerType: "touch", button: 0, pointerId: 15, clientX: 350, clientY: 720, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    () => { jumps++; },
    touchOrigin,
  );
  handleJumpPointerUp(
    { pointerType: "touch", pointerId: 15, clientX: 350, clientY: 720, preventDefault() {}, currentTarget: jumpBtn },
    pending,
    touchOrigin,
    () => {
      jumps++;
      const end = Date.now() + 150;
      while (Date.now() < end) {
        // Simulate a 150ms synchronous scroll/layout flush on a slow phone.
      }
    },
  );
  assert.equal(jumps, 6);
  await new Promise((r) => setTimeout(r, 20));
  summary.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  assert.equal(summaryClicks, 1, "synthesized click arriving after a >120ms synchronous jump must still be suppressed");

  // R2-L3: bindTranscriptScrollInput keydown cancellation only honors upward keys scoped to el/body.
  const otherPane = doc.createElement("div");
  const otherChild = doc.createElement("div");
  otherPane.appendChild(otherChild);
  doc.body.appendChild(otherPane);
  let cancelledCount = 0;
  const unbind = bindTranscriptScrollInput(scroller, {
    inJumpGrace: () => false,
    isWaitingTailResync: () => true,
    onGraceInput: () => {},
    onClearLanding: (cancelPending) => {
      if (cancelPending) cancelledCount++;
    },
    onExplicitPointerDown: () => {},
    onUpwardWheel: () => {},
  });
  for (const key of ["ArrowDown", "PageDown", "End", " "]) {
    doc.body.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key, bubbles: true }));
  }
  assert.equal(cancelledCount, 0, "downward keys and Space must not cancel pending tail jump");
  for (const key of ["ArrowUp", "PageUp", "Home"]) {
    otherChild.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key, bubbles: true }));
  }
  assert.equal(cancelledCount, 0, "upward keys in a sibling split pane must not cancel this pane's tail jump");
  code.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true }));
  doc.body.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "PageUp", bubbles: true }));
  assert.equal(cancelledCount, 2, "upward keys inside scroller or on document.body cancel pending tail jump");
  unbind();

  // L3: isUpwardWheel ignores ctrlKey pinch-zoom and scrollable inner containers with scrollTop > 0.
  assert.equal(isUpwardWheel({ deltaY: -1, deltaX: 0 } as unknown as Event), true);
  assert.equal(isUpwardWheel({ deltaY: -10, deltaX: 0, ctrlKey: true } as unknown as Event, scroller), false, "ignores pinch-zoom ctrlKey");
  assert.equal(isUpwardWheel({ deltaY: 10, deltaX: 0 } as unknown as Event, scroller), false);
  assert.equal(isUpwardWheel({ deltaY: -1, deltaX: 20 } as unknown as Event, scroller), false);
  assert.equal(isUpwardWheel({} as Event, scroller), false);

  code.style.overflowY = "auto";
  let codeTop = 40;
  Object.defineProperty(code, "scrollHeight", { value: 600, configurable: true });
  Object.defineProperty(code, "clientHeight", { value: 200, configurable: true });
  Object.defineProperty(code, "scrollTop", {
    get: () => codeTop,
    set: (v: number) => { codeTop = v; },
    configurable: true,
  });
  // Preserve global Element/HTMLElement compatibility in jsdom test by passing real dom nodes.
  const origElement = globalThis.Element;
  const origHTMLElement = globalThis.HTMLElement;
  globalThis.Element = dom.window.Element;
  globalThis.HTMLElement = dom.window.HTMLElement;
  try {
    assert.equal(
      isUpwardWheel({ deltaY: -10, deltaX: 0, target: code } as unknown as Event, scroller),
      false,
      "wheel inside nested scrollable <pre> with scrollTop > 0 must not unpin transcript",
    );
    codeTop = 0;
    assert.equal(
      isUpwardWheel({ deltaY: -10, deltaX: 0, target: code } as unknown as Event, scroller),
      true,
      "wheel inside nested <pre> already at scrollTop === 0 chains up and unpins transcript",
    );
  } finally {
    globalThis.Element = origElement;
    globalThis.HTMLElement = origHTMLElement;
    dom.window.close();
  }
});
