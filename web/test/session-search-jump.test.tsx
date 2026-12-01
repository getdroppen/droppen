// The jump to an item further back than the window, through the hook itself
// (`useSessionSearch` in `session-search-view.tsx`): how many history requests
// it makes and what each asks for, what it says of its progress, and the row
// it lands on — against a server that answers a range in one go, and one that
// answers a page at a time. The view around it is a stand-in that renders a
// row per item and folds a tool result into its call's card the way the
// transcript does (`pairToolResults`); jsdom has no layout, so where the row
// ends up on screen is not what is checked here, only which row it is and
// how many items the window holds above it.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, type TestContext } from "node:test";
import { installJsdom } from "./jsdom.js";
import { transcriptItem } from "./session-fixtures.js";

const { window, container } = installJsdom();
// No layout in jsdom: a range measures as the empty box an element does.
(window as unknown as { Range: { prototype: Record<string, unknown> } }).Range.prototype.getBoundingClientRect = () =>
  ({ top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, x: 0, y: 0 }) as DOMRect;
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

/**
 * The search's typed client builds a `Request` from a root-relative URL, which
 * Node's own `Request` refuses to parse, and reads `Request` and `fetch` once,
 * when it is first imported: both are stubbed before anything loads it, and
 * the server's answer is whatever the test puts in `answer`.
 */
class StubRequest {
  readonly url: string;
  readonly method: string;
  readonly headers: Headers;
  constructor(url: string, init: RequestInit = {}) {
    this.url = url;
    this.method = init.method ?? "GET";
    this.headers = new Headers(init.headers ?? {});
  }
}
let answer: (url: string) => unknown = () => null;
globalThis.Request = StubRequest as unknown as typeof Request;
globalThis.fetch = (async (request: StubRequest) =>
  new Response(JSON.stringify(answer(request.url)), {
    status: 200,
    headers: { "content-type": "application/json" },
  })) as unknown as typeof fetch;

const { act } = await import("react");
const { createRoot } = await import("react-dom/client");
const { I18nextProvider } = await import("react-i18next");
const { useSessionSearch } = await import("../src/features/sessions/session-search-view.js");
const { useFirstUnread } = await import("../src/features/sessions/first-unread-view.js");
const { JUMP_MARGIN } = await import("../src/features/sessions/session-search.js");
const { prependHistoryPage, scrollTopAfterPrepend, MAX_HISTORY_ITEMS } = await import("../src/features/sessions/session-feed-state.js");
const { createSessionFeedPool } = await import("../src/features/sessions/session-feed-pool.js");
const { pinAfterScroll, pinOnSettle } = await import("../src/features/sessions/transcript-scroll.js");
const { pairToolResults } = await import("../src/features/sessions/transcript-groups.js");
const { PairingContext } = await import("../src/features/sessions/transcript-context.js");
const { StepGroup } = await import("../src/features/sessions/transcript-rows.js");
const { makeI18n } = await import("./render.js");
type TranscriptItem = import("../src/features/sessions/session-feed-state.js").TranscriptItem;
type TranscriptWindow = import("../src/features/sessions/session-feed-state.js").TranscriptWindow;
type SessionSearch = import("../src/features/sessions/session-search-view.js").SessionSearch;
type JumpOutcome = import("../src/features/sessions/session-search-view.js").JumpOutcome;
type FeedPoolDeps = import("../src/features/sessions/session-feed-pool.js").FeedPoolDeps;
type FeedSocket = import("../src/features/sessions/session-feed-pool.js").FeedSocket;
type SessionFeed = import("../src/features/sessions/session-feed-pool.js").SessionFeed;

const PAGE = 200;

/** `n` items, with a tool call at `call` and its result, holding `output`, right after it. */
function transcript(n: number, call: number, output: string): TranscriptItem[] {
  return Array.from({ length: n }, (_, i) =>
    i === call
      ? transcriptItem({ kind: "tool_use", toolName: "Bash", toolUseId: "call-1", text: "run it" })
      : i === call + 1
        ? transcriptItem({ kind: "tool_result", resultOf: "call-1", text: output })
        : transcriptItem({ text: `item ${i}` }),
  );
}

/** The window a snapshot hands over: the last page. */
function lastPage(all: TranscriptItem[]): TranscriptWindow {
  const start = all.length - PAGE;
  return {
    sig: "v1",
    items: all.slice(start),
    startIndex: start,
    endIndex: all.length,
    totalItems: all.length,
    hasMoreBefore: start > 0,
    prefixFp: "pfx",
    startFp: `start@${start}`,
  };
}

/**
 * The server's `GET …/history`: the page before `before`, or with `from` the
 * range back to it, `cap` items at most — a page, for a server that predates
 * ranges.
 */
function serve(all: TranscriptItem[], before: number, from: number | undefined, cap: number) {
  const page = Math.max(0, before - PAGE);
  const startIndex = from === undefined ? page : Math.min(page, Math.max(from, before - cap));
  return {
    sig: "v1",
    items: all.slice(startIndex, before),
    startIndex,
    endIndex: before,
    totalItems: all.length,
    hasMoreBefore: startIndex > 0,
    startFp: `start@${startIndex}`,
  };
}

interface Probe {
  search: SessionSearch | null;
  window: TranscriptWindow | null;
  /** The `from` of every history request, in order. */
  asked: (number | undefined)[];
  /** Every progress the jump reported, in order, each once. */
  paging: string[];
}

/**
 * A session view, as far as the jump sees it. `fails` says which of its
 * history requests (the first is 1) do not come back: the window stays as it
 * was and the view says why, as the feed does (`SessionFeed.loadEarlier`).
 */
function Session({ all, cap, probe, fails }: { all: TranscriptItem[]; cap: number; probe: Probe; fails?: (request: number) => boolean }) {
  const [win, setWin] = React.useState(() => lastPage(all));
  const [loading, setLoading] = React.useState(false);
  const [historyError, setHistoryError] = React.useState<string | null>(null);
  const busy = React.useRef(false);
  const scrollRef = React.useRef<HTMLDivElement>(null);
  const rowsRef = React.useRef<HTMLDivElement>(null);
  const loadEarlier = (from?: number) => {
    if (busy.current || !win.hasMoreBefore) return null;
    busy.current = true;
    setLoading(true);
    setHistoryError(null);
    probe.asked.push(from);
    const failed = fails?.(probe.asked.length) ?? false;
    const before = win.startIndex;
    return new Promise((resolve) => setTimeout(resolve, 0))
      .then(() => {
        if (failed) setHistoryError("history failed");
        else setWin((prev) => prependHistoryPage(prev, serve(all, before, from, cap)));
      })
      .finally(() => {
        busy.current = false;
        setLoading(false);
      });
  };
  const search = useSessionSearch({
    source: "claude",
    id: "a",
    window: win,
    isLoadingEarlier: loading,
    historyError,
    loadEarlier,
    scrollRef,
    rowsRef,
    unpin: () => undefined,
  });
  probe.search = search;
  probe.window = win;
  const paging = search.paging ?? search.itemPaging;
  const said = paging ? `${paging.loaded}/${paging.total}` : null;
  if (said && probe.paging.at(-1) !== said) probe.paging.push(said);
  // A result whose call is in the window is drawn in the call's card, folded;
  // one whose call is not is a row of its own.
  const pairing = pairToolResults(win.items);
  return (
    <div ref={scrollRef}>
      <div ref={rowsRef}>
        {win.items.map((item, i) => {
          const index = win.startIndex + i;
          if (pairing.consumed.has(item)) return <div key={index} data-ti={index} />;
          const result = item.kind === "tool_use" && item.toolUseId ? pairing.resultFor.get(item.toolUseId) : undefined;
          return (
            <div key={index} data-ti={index}>
              {item.kind === "tool_use" ? (
                <details>
                  <summary>{item.toolName}</summary>
                  <pre>{result?.text ?? ""}</pre>
                </details>
              ) : (
                <p>{item.text}</p>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}

/** A view of its own for the test, taken down when the test ends however it ends. */
async function mount(t: TestContext, all: TranscriptItem[], cap: number, fails?: (request: number) => boolean) {
  const probe: Probe = { search: null, window: null, asked: [], paging: [] };
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<Session all={all} cap={cap} probe={probe} fails={fails} />));
  const flashed = () => [...host.querySelectorAll(".rh-search-flash")].map((el) => Number(el.getAttribute("data-ti")));
  return { probe, host, flashed };
}

/** Let the requests answer and the jump re-plan, until it has said how it ended. */
async function settled(outcomes: JumpOutcome[], probe: Probe) {
  for (let i = 0; i < 200 && outcomes.length === 0 && !probe.search?.jumpFailed; i++) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}

test("a search hit in a tool's output far back is one request, lands on its call's card, and opens it", async (t) => {
  // The output sits 1500 items above the window, its call just before it.
  const all = transcript(10_000, 8299, "the needle is here");
  const hit = 8300;
  const searched: string[] = [];
  answer = (url) => {
    searched.push(url);
    return {
      matches: [{ index: hit, role: "assistant", kind: "tool_result", field: "detail", snippet: "the needle is here", ranges: [[4, 10]], timestamp: null }],
      total: 1,
      truncated: false,
    };
  };
  try {
    const { probe, host, flashed } = await mount(t, all, MAX_HISTORY_ITEMS);
    await act(async () => probe.search!.openBar());
    await act(async () => probe.search!.setText("needle", false));
    await act(async () => probe.search!.enter(false));
    for (let i = 0; i < 200 && flashed().length === 0 && !probe.search!.jumpFailed; i++) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 0));
      });
    }
    assert.deepEqual([probe.search!.error, probe.search!.result?.total, probe.search!.jumpFailed], [null, 1, false]);
    assert.deepEqual(probe.asked, [hit - JUMP_MARGIN], "one request, reaching a page above the hit");
    assert.ok(hit - probe.window!.startIndex >= JUMP_MARGIN, "rows above it to centre it by, clear of the scroll-top load");
    assert.deepEqual(flashed(), [hit - 1], "the call's card, which draws the output");
    const card = host.querySelector<HTMLElement>(`[data-ti="${hit - 1}"]`)!;
    assert.equal(card.querySelector("details")!.open, true, "opened to the hit");
    assert.equal(host.querySelector(`[data-ti="${hit}"]`)!.textContent, "", "not a row of its own");
    assert.deepEqual(probe.paging, ["1/1"], "one request, which the bar draws without a count");
    assert.deepEqual(searched, ["/api/sessions/claude/a/search?q=needle&limit=200"]);
  } finally {
    answer = () => null;
  }
});

test("a jump within the cap is one request and lands with a page above it", async (t) => {
  const all = transcript(10_000, 10, "x");
  const { probe, flashed } = await mount(t, all, MAX_HISTORY_ITEMS);
  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8000, (outcome) => outcomes.push(outcome)));
  await settled(outcomes, probe);
  assert.deepEqual(outcomes, ["landed"]);
  assert.deepEqual(probe.asked, [8000 - JUMP_MARGIN]);
  assert.equal(probe.window!.startIndex, 8000 - JUMP_MARGIN);
  assert.deepEqual(flashed(), [8000]);
  assert.deepEqual(probe.paging, ["1/1"], "said as one request, which the view draws without a count");
});

test("against a server that answers a page at a time, the count follows what each answer brought", async (t) => {
  const all = transcript(10_000, 10, "x");
  const { probe, flashed } = await mount(t, all, PAGE);
  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8437, (outcome) => outcomes.push(outcome)));
  await settled(outcomes, probe);
  assert.deepEqual(outcomes, ["landed"]);
  // 9800 → 9600 → … → 8400, which holds the item, → 8200, which holds a page above it.
  assert.equal(probe.asked.length, 8);
  assert.ok(probe.asked.every((from) => from === 8437 - JUMP_MARGIN));
  assert.equal(probe.window!.startIndex, 8200);
  // The first request is estimated at the server's cap; its answer of a page
  // is what the rest are estimated at.
  assert.deepEqual(probe.paging, ["1/1", "2/8", "3/8", "4/8", "5/8", "6/8", "7/8", "8/8"]);
  assert.deepEqual(flashed(), [8437]);
});

test("an item the window already holds is landed on at once, with no request", async (t) => {
  const all = transcript(10_000, 10, "x");
  const { probe, flashed } = await mount(t, all, MAX_HISTORY_ITEMS);
  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(9805, (outcome) => outcomes.push(outcome)));
  await settled(outcomes, probe);
  assert.deepEqual(outcomes, ["landed"]);
  assert.deepEqual(probe.asked, []);
  assert.deepEqual(flashed(), [9805]);
});

test("a request for the rows above an item already brought in that fails still lands on the item", async (t) => {
  const all = transcript(10_000, 10, "x");
  // A page at a time: the first answer brings the item in 37 rows from the
  // top, and the second, for the rows above it, does not come back.
  const { probe, flashed } = await mount(t, all, PAGE, (request) => request === 2);
  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(9637, (outcome) => outcomes.push(outcome)));
  await settled(outcomes, probe);
  assert.deepEqual(probe.asked, [9437, 9437]);
  assert.equal(probe.window!.startIndex, 9600);
  assert.deepEqual(outcomes, ["landed"]);
  assert.deepEqual(flashed(), [9637]);
});

test("a request that fails before the item is in fails the jump", async (t) => {
  const all = transcript(10_000, 10, "x");
  const { probe, flashed } = await mount(t, all, MAX_HISTORY_ITEMS, () => true);
  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8000, (outcome) => outcomes.push(outcome)));
  await settled(outcomes, probe);
  assert.deepEqual(probe.asked, [7800]);
  assert.deepEqual(outcomes, ["failed"]);
  assert.deepEqual(flashed(), []);
});

// ---------------------------------------------------------------------------
// Regression tests: feed integration, pin settling, timeout/cancel, 409, StepGroup

class FakeFeedSocket implements FeedSocket {
  readyState = 0;
  closed = false;
  sent: string[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  send(data: string) {
    this.sent.push(data);
  }
  close() {
    if (this.closed) return;
    this.closed = true;
    this.readyState = 3;
    this.onclose?.({});
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  frame(value: unknown) {
    this.onmessage?.({ data: JSON.stringify(value) });
  }
}

function makeFeedPool(
  t: TestContext,
  fetchHistory: FeedPoolDeps["fetchHistory"],
  options?: Parameters<typeof createSessionFeedPool>[1],
) {
  const sockets: FakeFeedSocket[] = [];
  const pool = createSessionFeedPool(
    {
      socketUrl: async (path) => path,
      openSocket: () => {
        const ws = new FakeFeedSocket();
        sockets.push(ws);
        return ws;
      },
      noteFailure: () => undefined,
      fetchHistory,
      fetchState: async () => null,
    },
    { cached: 4, idleSockets: 2, idleMs: 60_000, ...options },
  );
  t.after(() => pool.dispose());
  return { pool, sockets };
}

function snapshotFrame(all: TranscriptItem[], sig = "v1", fpSuffix = "") {
  const start = all.length - PAGE;
  return {
    type: "snapshot",
    sig,
    summary: { id: "a", source: "claude", title: "a", status: "idle" },
    items: all.slice(start),
    startIndex: start,
    endIndex: all.length,
    totalItems: all.length,
    hasMoreBefore: start > 0,
    prefixFp: `pfx@${all.length}${fpSuffix}`,
    startFp: `start@${start}${fpSuffix}`,
  };
}

function FeedBackedSession({
  feed,
  pinnedRef,
  scrollBox,
  probe,
  sessionId = "a",
}: {
  feed: SessionFeed;
  pinnedRef: React.RefObject<boolean>;
  scrollBox?: { scrollTop: number; scrollHeight: number; clientHeight: number };
  probe: { search: SessionSearch | null; pinHistory: boolean[]; scroller?: HTMLDivElement | null };
  sessionId?: string;
}) {
  const view = React.useSyncExternalStore(feed.subscribe, feed.getView, feed.getView);
  const scrollRef = React.useRef<HTMLDivElement>(null);
  const rowsRef = React.useRef<HTMLDivElement>(null);
  const loadingWas = React.useRef(false);
  const jumpWasActive = React.useRef(false);
  const lastScrollTop = React.useRef(scrollBox?.scrollTop ?? 0);
  const prependAnchor = React.useRef<{ startIndex: number; scrollHeight: number } | null>(null);

  const setPin = React.useCallback(
    (next: boolean) => {
      pinnedRef.current = next;
      probe.pinHistory.push(next);
    },
    [pinnedRef, probe],
  );

  const isBusy = React.useCallback(() => {
    const current = feed.getView();
    return current.isLoadingEarlier || current.isResyncing;
  }, [feed]);

  const loadEarlier = React.useCallback(
    (from?: number) => {
      if (!view.data?.hasMoreBefore || view.isLoadingEarlier || view.isResyncing || isBusy()) return null;
      const request = feed.loadEarlier(from);
      setPin(false);
      prependAnchor.current = {
        startIndex: view.data.startIndex,
        scrollHeight: scrollBox?.scrollHeight ?? scrollRef.current?.scrollHeight ?? 0,
      };
      return request;
    },
    [feed, isBusy, scrollBox, setPin, view.data?.hasMoreBefore, view.data?.startIndex, view.isLoadingEarlier, view.isResyncing],
  );

  const cancelLoadEarlier = React.useCallback(() => feed.cancelLoadEarlier(), [feed]);
  const unpin = React.useCallback(() => setPin(false), [setPin]);

  const search = useSessionSearch({
    source: "claude",
    id: sessionId,
    window: view.data,
    isLoadingEarlier: view.isLoadingEarlier,
    isResyncing: view.isResyncing,
    historyError: view.historyError,
    loadEarlier,
    cancelLoadEarlier,
    isBusy,
    scrollRef,
    rowsRef,
    unpin,
  });
  probe.search = search;

  const settlePin = React.useCallback(() => {
    const el = scrollRef.current;
    if (!el || pinnedRef.current) return;
    const box = scrollBox ?? { scrollTop: el.scrollTop, scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
    if (pinOnSettle(false, box)) setPin(true);
  }, [pinnedRef, scrollBox, setPin]);

  React.useLayoutEffect(() => {
    probe.scroller = scrollRef.current;
    const anchor = prependAnchor.current;
    if (!pinnedRef.current && anchor && view.data && view.data.startIndex < anchor.startIndex) {
      if (scrollBox) {
        const added = (anchor.startIndex - view.data.startIndex) * 20;
        const nextHeight = scrollBox.scrollHeight + added;
        scrollBox.scrollTop = scrollTopAfterPrepend(scrollBox.scrollTop, anchor.scrollHeight, nextHeight);
        scrollBox.scrollHeight = nextHeight;
        lastScrollTop.current = scrollBox.scrollTop;
      }
      prependAnchor.current = null;
    }
    if (loadingWas.current && !view.isLoadingEarlier && !search.jumping) settlePin();
    loadingWas.current = view.isLoadingEarlier;
  }, [probe, pinnedRef, scrollBox, view.data, view.isLoadingEarlier, search.jumping, settlePin]);

  React.useEffect(() => {
    if (jumpWasActive.current && !search.jumping) settlePin();
    jumpWasActive.current = search.jumping;
  }, [search.jumping, settlePin]);

  return (
    <div
      ref={scrollRef}
      onScroll={() => {
        const el = scrollRef.current;
        if (!el) return;
        const box = scrollBox ?? { scrollTop: el.scrollTop, scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
        const pinned = search.jumping ? false : pinAfterScroll(pinnedRef.current, box, lastScrollTop.current);
        lastScrollTop.current = box.scrollTop;
        setPin(pinned);
        if (!pinned && !search.jumping && box.scrollTop < 120) loadEarlier();
      }}
    >
      <div ref={rowsRef}>
        {view.data?.items.map((item, i) => {
          const index = view.data!.startIndex + i;
          return (
            <div key={index} data-ti={index}>
              <p>{item.text}</p>
            </div>
          );
        })}
      </div>
    </div>
  );
}

test("mid-jump history landing from the bottom does not re-pin or let a live delta trim loaded history", async (t) => {
  const all = transcript(10_000, 10, "x");
  let resolvePage: (() => void) | undefined;
  const { pool, sockets } = makeFeedPool(t, async (_source, _id, query) => {
    await new Promise<void>((resolve) => {
      resolvePage = resolve;
    });
    // Return 1200 items first so the window exceeds LIVE_WINDOW_CAP + LIVE_WINDOW_SLACK (1000)
    // while still needing one more request to reach item 7800.
    return { status: 200, page: serve(all, query.before, query.from, 1200) };
  });
  const feed = pool.feed("claude", "a");
  const pinnedRef = { current: true };
  pool.acquire(feed, pinnedRef);
  await new Promise((resolve) => setTimeout(resolve, 0));
  sockets[0]!.open();
  sockets[0]!.frame(snapshotFrame(all));

  // Simulate being at the bottom of the scroller when the jump starts.
  const scrollBox = { scrollTop: 5000, scrollHeight: 5800, clientHeight: 800 };
  const probe: { search: SessionSearch | null; pinHistory: boolean[]; scroller?: HTMLDivElement | null } = { search: null, pinHistory: [] };
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<FeedBackedSession feed={feed} pinnedRef={pinnedRef} scrollBox={scrollBox} probe={probe} />));

  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8000, (o) => outcomes.push(o)));
  assert.equal(pinnedRef.current, false, "unpinned when jump starts loading");

  // First page (1200 items, total 1400 > 1000) finishes while jump is still active.
  // Prepend anchor keeps scrollTop at bottom (bottomGap === 0) and queues a scroll event.
  await act(async () => {
    resolvePage?.();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  assert.equal(scrollBox.scrollHeight - scrollBox.scrollTop - scrollBox.clientHeight, 0, "still anchored at bottom after prepend");
  await act(async () => {
    probe.scroller!.dispatchEvent(new Event("scroll"));
  });
  assert.equal(pinnedRef.current, false, "onScroll must NOT re-pin mid-jump even when still at bottom");

  // A live WS delta arrives right now: because pin stayed false, trimLiveWindow must NOT wipe loaded history.
  const liveItem = transcriptItem({ text: "live arrival" });
  await act(async () => {
    sockets[0]!.frame({
      type: "delta",
      sig: "v2",
      fromIndex: all.length,
      items: [liveItem],
      endIndex: all.length + 1,
      totalItems: all.length + 1,
      prefixFp: "pfx@10001",
    });
  });
  assert.equal(feed.getView().data!.startIndex, 8600, "loaded history was NOT trimmed away by live delta");
  assert.equal(feed.getView().data!.items.length, 1401);

  // Second page finishes and jump lands; simulate centerOn moving scrollTop off bottom.
  scrollBox.scrollTop = 400;
  await act(async () => {
    resolvePage?.();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  for (let i = 0; i < 20 && outcomes.length === 0; i++) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
  assert.deepEqual(outcomes, ["landed"]);
  assert.equal(pinnedRef.current, false, "landed jump scrolled up stays unpinned");
  assert.equal(feed.getView().data!.startIndex, 7800);
});

test("cancelling a jump on a short transcript re-pins once jumping transitions to false", async (t) => {
  const all = transcript(10_000, 10, "x");
  const { pool, sockets } = makeFeedPool(t, () => new Promise(() => undefined));
  const feed = pool.feed("claude", "a");
  const pinnedRef = { current: true };
  pool.acquire(feed, pinnedRef);
  await new Promise((resolve) => setTimeout(resolve, 0));
  sockets[0]!.open();
  sockets[0]!.frame(snapshotFrame(all));

  // Short transcript: bottomGap === 0.
  const scrollBox = { scrollTop: 0, scrollHeight: 200, clientHeight: 800 };
  const probe: { search: SessionSearch | null; pinHistory: boolean[] } = { search: null, pinHistory: [] };
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<FeedBackedSession feed={feed} pinnedRef={pinnedRef} scrollBox={scrollBox} probe={probe} />));

  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8000, (o) => outcomes.push(o)));
  assert.equal(pinnedRef.current, false);
  assert.equal(probe.search!.jumping, true);

  await act(async () => probe.search!.cancelJump());
  assert.deepEqual(outcomes, ["cancelled"]);
  assert.equal(probe.search!.jumping, false);
  assert.equal(pinnedRef.current, true, "short transcript at bottom re-pins when jump ends");
});

test("a hung history fetch times out and settles the jump as failed", async (t) => {
  const all = transcript(10_000, 10, "x");
  let seenSignal: AbortSignal | undefined;
  const { pool, sockets } = makeFeedPool(
    t,
    (_source, _id, _query, signal) => {
      seenSignal = signal;
      return new Promise(() => undefined);
    },
    { historyTimeoutMs: 25 },
  );
  const feed = pool.feed("claude", "a");
  const pinnedRef = { current: true };
  pool.acquire(feed, pinnedRef);
  await new Promise((resolve) => setTimeout(resolve, 0));
  sockets[0]!.open();
  sockets[0]!.frame(snapshotFrame(all));

  const probe: { search: SessionSearch | null; pinHistory: boolean[] } = { search: null, pinHistory: [] };
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<FeedBackedSession feed={feed} pinnedRef={pinnedRef} probe={probe} />));

  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8000, (o) => outcomes.push(o)));
  assert.equal(probe.search!.jumping, true);

  for (let i = 0; i < 40 && outcomes.length === 0; i++) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
  }
  assert.equal(seenSignal?.aborted, true);
  assert.deepEqual(outcomes, ["failed"]);
  assert.equal(feed.getView().isLoadingEarlier, false);
  assert.equal(feed.getView().historyError, "loading history timed out");
  assert.equal(probe.search!.jumping, false);
});

test("cancelling mid-jump aborts fetchHistory without error, session switch aborts only the outgoing feed, and idle cancelJump leaves manual loads alone", async (t) => {
  const all = transcript(10_000, 10, "x");
  const signalsById = new Map<string, AbortSignal[]>();
  const { pool, sockets } = makeFeedPool(t, (_source, id, _query, signal) => {
    if (signal) {
      const list = signalsById.get(id) ?? [];
      list.push(signal);
      signalsById.set(id, list);
    }
    return new Promise(() => undefined);
  });
  const feedA = pool.feed("claude", "a");
  const feedB = pool.feed("claude", "b");
  const pinnedRef = { current: true };
  pool.acquire(feedA, pinnedRef);
  pool.acquire(feedB, { current: true });
  await new Promise((resolve) => setTimeout(resolve, 0));
  sockets[0]!.open();
  sockets[0]!.frame(snapshotFrame(all));
  sockets[1]!.open();
  sockets[1]!.frame({ ...snapshotFrame(all), summary: { id: "b", source: "claude", title: "b", status: "idle" } });

  const probe: { search: SessionSearch | null; pinHistory: boolean[] } = { search: null, pinHistory: [] };
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<FeedBackedSession feed={feedA} pinnedRef={pinnedRef} probe={probe} sessionId="a" />));

  // Cancel active jump aborts Feed A's request without setting historyError.
  const outcomes1: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8000, (o) => outcomes1.push(o)));
  assert.equal(signalsById.get("a")?.length, 1);
  assert.equal(signalsById.get("a")![0]!.aborted, false);

  await act(async () => probe.search!.cancelJump());
  assert.equal(signalsById.get("a")![0]!.aborted, true, "cancelJump aborts in-flight fetchHistory");
  assert.equal(feedA.getView().isLoadingEarlier, false);
  assert.equal(feedA.getView().historyError, null);
  assert.deepEqual(outcomes1, ["cancelled"]);

  // An unrelated manual loadEarlier is NOT aborted by cancelJump()/close() when no jump owns it.
  await act(async () => {
    void feedA.loadEarlier();
  });
  assert.equal(signalsById.get("a")?.length, 2);
  assert.equal(feedA.getView().isLoadingEarlier, true);
  await act(async () => probe.search!.close());
  assert.equal(signalsById.get("a")![1]!.aborted, false, "close/cancelJump without active jump must not abort manual loadEarlier");
  await act(async () => feedA.cancelLoadEarlier());

  // Start a jump on Feed A AND an independent fetch on Feed B, then switch to Feed B:
  // only the outgoing Feed A's request is aborted; Feed B's stays intact.
  const outcomes2: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8000, (o) => outcomes2.push(o)));
  assert.equal(signalsById.get("a")?.length, 3);
  await act(async () => {
    void feedB.loadEarlier();
  });
  assert.equal(signalsById.get("b")?.length, 1);
  assert.equal(signalsById.get("b")![0]!.aborted, false);

  await act(async () => root.render(<FeedBackedSession feed={feedB} pinnedRef={pinnedRef} probe={probe} sessionId="b" />));
  assert.equal(signalsById.get("a")![2]!.aborted, true, "session switch aborts outgoing Feed A's fetchHistory");
  assert.equal(signalsById.get("b")![0]!.aborted, false, "session switch must NOT abort incoming Feed B's fetchHistory");
  assert.deepEqual(outcomes2, ["cancelled"]);
  assert.equal(probe.search!.jumping, false);
});

test("useFirstUnread cancel always exits jumping even if cancelJump is a no-op", async (t) => {
  let cancelCalls = 0;
  let captured: ReturnType<typeof useFirstUnread> | null = null;
  answer = () => ({ index: 12, count: 4 });
  function Harness() {
    const scrollRef = React.useRef<HTMLDivElement>(null);
    const rowsRef = React.useRef<HTMLDivElement>(null);
    const firstUnread = useFirstUnread({
      source: "claude",
      id: "u1",
      scrollRef,
      rowsRef,
      // Intentionally never settles and cancelJump does not invoke onSettled
      // (simulating jumpRef.current already being null).
      jumpToItem: () => undefined,
      cancelJump: () => {
        cancelCalls += 1;
      },
      itemPaging: null,
      window: null,
    });
    captured = firstUnread;
    return (
      <div ref={scrollRef}>
        <div ref={rowsRef} />
      </div>
    );
  }
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    answer = () => null;
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<Harness />));
  await act(async () => {
    captured!.onArrival("2026-10-10T09:00:00.000Z");
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  assert.deepEqual(captured!.view, { kind: "offer", target: { index: 12, count: 4 } });

  await act(async () => captured!.jump());
  assert.deepEqual(captured!.view, { kind: "jumping", target: { index: 12, count: 4 } });

  await act(async () => captured!.cancel());
  assert.equal(cancelCalls, 1);
  assert.equal(captured!.view, null, "cancel exits jumping even when jumpRef was already null");
});

test("host.loadEarlier returning null while idle fails the jump, but waits if store is busy ahead of render", async (t) => {
  const all = transcript(10_000, 10, "x");
  let captured: SessionSearch | null = null;
  let busyFlag = false;
  function NullHost() {
    const scrollRef = React.useRef<HTMLDivElement>(null);
    const rowsRef = React.useRef<HTMLDivElement>(null);
    captured = useSessionSearch({
      source: "claude",
      id: "a",
      window: lastPage(all),
      isLoadingEarlier: false,
      isResyncing: false,
      isBusy: () => busyFlag,
      historyError: null,
      loadEarlier: () => null,
      scrollRef,
      rowsRef,
      unpin: () => undefined,
    });
    return (
      <div ref={scrollRef}>
        <div ref={rowsRef} />
      </div>
    );
  }
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<NullHost />));

  // Truly idle: fails cleanly instead of hanging.
  const outcomes1: JumpOutcome[] = [];
  await act(async () => captured!.jumpToItem(8000, (o) => outcomes1.push(o)));
  assert.deepEqual(outcomes1, ["failed"]);
  assert.equal(captured!.jumping, false);

  // Store is busy ahead of render: waits for the queued re-render instead of spuriously failing.
  busyFlag = true;
  const outcomes2: JumpOutcome[] = [];
  await act(async () => captured!.jumpToItem(8000, (o) => outcomes2.push(o)));
  assert.deepEqual(outcomes2, [], "does not spuriously fail when store is busy ahead of render");
  assert.equal(captured!.jumping, true);
  await act(async () => captured!.cancelJump());
});

test("409 transcript_changed waits during isResyncing (even across queued live deltas) until reset arrives, then lands", async (t) => {
  const all = transcript(10_000, 10, "x");
  let calls = 0;
  const { pool, sockets } = makeFeedPool(t, async (_source, _id, query) => {
    calls += 1;
    await new Promise((resolve) => setTimeout(resolve, 0));
    if (query.fp !== `start@${query.before}v2`) {
      return { status: 409, error: "transcript_changed" };
    }
    return { status: 200, page: serve(all, query.before, query.from, MAX_HISTORY_ITEMS) };
  });
  const feed = pool.feed("claude", "a");
  const pinnedRef = { current: true };
  pool.acquire(feed, pinnedRef);
  await new Promise((resolve) => setTimeout(resolve, 0));
  sockets[0]!.open();
  sockets[0]!.frame(snapshotFrame(all, "v1", ""));

  const probe: { search: SessionSearch | null; pinHistory: boolean[] } = { search: null, pinHistory: [] };
  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<FeedBackedSession feed={feed} pinnedRef={pinnedRef} probe={probe} />));

  const outcomes: JumpOutcome[] = [];
  await act(async () => probe.search!.jumpToItem(8000, (o) => outcomes.push(o)));
  for (let i = 0; i < 5; i++) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
  assert.equal(calls, 1, "does not spam duplicate 409 requests while resyncing");
  assert.equal(feed.getView().isResyncing, true);
  assert.equal(outcomes.length, 0);

  // A queued live tail delta arrives before reset: isResyncing must stay true and no duplicate 409 fires.
  await act(async () => {
    sockets[0]!.frame({
      type: "delta",
      sig: "v1b",
      fromIndex: all.length,
      items: [transcriptItem({ text: "queued live item" })],
      endIndex: all.length + 1,
      totalItems: all.length + 1,
      prefixFp: "pfx@10001",
    });
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  assert.equal(feed.getView().isResyncing, true, "tail delta does not prematurely clear 409 resync");
  assert.equal(calls, 1, "still no duplicate 409 request after queued tail delta");

  // Server answers the resync with a fresh window.
  await act(async () => {
    sockets[0]!.frame({ ...snapshotFrame(all, "v2", "v2"), type: "reset" });
  });
  for (let i = 0; i < 20 && outcomes.length === 0; i++) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
  assert.equal(calls, 2, "fires exactly one retry after reset");
  assert.deepEqual(outcomes, ["landed"]);
  assert.equal(feed.getView().isResyncing, false);
  assert.equal(host.querySelector(".rh-search-flash")?.getAttribute("data-ti"), "8000");
});

test("jumping to a search hit inside a collapsed lazy-mounted StepGroup opens it, mounts ItemBlock, opens inner details, and centers", async (t) => {
  const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
  const groupItems: TranscriptItem[] = [
    transcriptItem({ kind: "tool_use", toolName: "Read", toolUseId: "g1", text: "a.ts" }),
    transcriptItem({ kind: "tool_result", resultOf: "g1", text: "ok", detail: "file a" }),
    transcriptItem({ kind: "tool_use", toolName: "Bash", toolUseId: "g2", text: "run check" }),
    transcriptItem({ kind: "tool_result", resultOf: "g2", text: "done", detail: "the hidden needle is in here" }),
    transcriptItem({ kind: "tool_use", toolName: "Read", toolUseId: "g3", text: "b.ts" }),
    transcriptItem({ kind: "tool_result", resultOf: "g3", text: "ok", detail: "file b" }),
  ];
  const win: TranscriptWindow = {
    sig: "v1",
    items: groupItems,
    startIndex: 0,
    endIndex: groupItems.length,
    totalItems: groupItems.length,
    hasMoreBefore: false,
    prefixFp: "pfx",
    startFp: "start@0",
  };

  let captured: SessionSearch | null = null;
  let scrollEl: HTMLDivElement | null = null;
  function StepGroupView() {
    const scrollRef = React.useRef<HTMLDivElement>(null);
    const rowsRef = React.useRef<HTMLDivElement>(null);
    const pairing = React.useMemo(() => pairToolResults(win.items), []);
    captured = useSessionSearch({
      source: "claude",
      id: "sg",
      window: win,
      isLoadingEarlier: false,
      historyError: null,
      loadEarlier: () => null,
      scrollRef,
      rowsRef,
      unpin: () => undefined,
    });
    React.useLayoutEffect(() => {
      scrollEl = scrollRef.current;
    });
    return (
      <I18nextProvider i18n={i18n}>
        <PairingContext.Provider value={pairing}>
          <div ref={scrollRef}>
            <div ref={rowsRef}>
              <StepGroup items={win.items} base={0} />
            </div>
          </div>
        </PairingContext.Provider>
      </I18nextProvider>
    );
  }

  answer = () => ({
    matches: [
      {
        index: 3, // tool_result for g2 -> renderedIndexFor maps to call index 2
        role: "assistant",
        kind: "tool_result",
        field: "detail",
        snippet: "the hidden needle is in here",
        ranges: [[4, 17]],
        timestamp: null,
      },
    ],
    total: 1,
    truncated: false,
  });

  const host = container.appendChild(window.document.createElement("div"));
  const root = createRoot(host);
  t.after(async () => {
    answer = () => null;
    await act(async () => root.unmount());
    host.remove();
  });
  await act(async () => root.render(<StepGroupView />));

  const groupDetails = host.querySelector<HTMLDetailsElement>("details.group\\/steps")!;
  const targetRow = host.querySelector<HTMLElement>('[data-ti="2"]')!;
  assert.equal(groupDetails.open, false, "StepGroup starts collapsed");
  assert.equal(targetRow.childElementCount, 0, "StepGroup lazy-mounts ItemBlock only when opened");

  // Give scroller and target row mock geometry so centering is observable once mounted.
  Object.defineProperty(scrollEl!, "clientHeight", { value: 400, configurable: true });
  Object.defineProperty(scrollEl!, "scrollHeight", { value: 2000, configurable: true });
  scrollEl!.getBoundingClientRect = () => ({ top: 0, left: 0, right: 800, bottom: 400, width: 800, height: 400, x: 0, y: 0 }) as DOMRect;
  targetRow.getBoundingClientRect = () =>
    (targetRow.childElementCount > 0
      ? { top: 900, left: 0, right: 800, bottom: 940, width: 800, height: 40, x: 0, y: 900 }
      : { top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, x: 0, y: 0 }) as DOMRect;

  await act(async () => captured!.openBar());
  await act(async () => captured!.setText("hidden needle", false));
  await act(async () => captured!.enter(false));
  // Wait for search response, StepGroup React commit, and follow-up requestAnimationFrame.
  for (let i = 0; i < 20; i++) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    const inner = targetRow.querySelector("details");
    if (groupDetails.open && targetRow.childElementCount > 0 && inner?.open && scrollEl!.scrollTop > 0) break;
  }

  assert.equal(groupDetails.open, true, "StepGroup opened");
  assert.ok(targetRow.childElementCount > 0, "ItemBlock mounted inside StepGroup");
  const innerDetails = targetRow.querySelector("details");
  assert.ok(innerDetails, "inner tool details mounted");
  assert.equal(innerDetails.open, true, "inner tool details opened on follow-up pass");
  assert.equal(targetRow.classList.contains("rh-search-flash"), true, "target row flashed");
  assert.equal(scrollEl!.scrollTop, 720, "scroller centered on the mounted row (900 - (400 - 40) / 2)");
});
