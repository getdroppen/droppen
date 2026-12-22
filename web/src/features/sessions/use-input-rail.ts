/**
 * The inputs of the session a view shows, for its rail and its list: asked of
 * the server once the view is live (`GET …/inputs`, the whole transcript),
 * kept up with what the window adds after, and the jump to one of them.
 *
 * What it never does, which is most of what it is careful about:
 * - It asks nothing while the view draws the device's copy waiting for the
 *   live feed (`ready` false): no request, and no dot can be taken.
 * - It asks nothing because of a scroll. The index is asked for when the view
 *   goes live, when the reader switches origin or pages back in the list, and
 *   again when the window shrank (the transcript was rewritten), once when a
 *   jump landed on a row that is no input, and, no sooner than `REASK_MS`
 *   after the last request, when the list opens over a transcript that grew
 *   past the window, when the feed comes back, and once after a request that
 *   failed in a way that may pass while the view stays live.
 * - It never reports anything seen and never touches a read mark. A jump is
 *   the in-session search's (`jumpToItem`), which pages the target in and
 *   lands on it without re-pinning, so nothing below it is marked read.
 * - A server that does not have the route (an older one's 404), an agent that
 *   does not offer it (403 `not_offered`), an offline copy that cannot answer
 *   (503) or any other failure, the route's own 404 for a transcript not
 *   there yet included, leaves the list to what the window holds: no error
 *   shown. The first two mark the server's run (`inputs-failure.ts`): none of
 *   its sessions is asked again until the machine's feed names another run,
 *   which every reconnect to a restarted server does — an upgrade, a crash,
 *   with or without a `closed` frame — and then once.
 *
 * The current input — the one the reader is in — is worked out from the row
 * at the top of the view (`captureViewportAnchor`), at most once a frame and
 * only while the rail is drawn; the list works it out once when it opens.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import { useMediaQuery } from "usehooks-ts";
import { useMachineFeedSelector } from "@/app/global-feed";
import { useApi, useMachine } from "@/lib/machines/context";
import { sessionKey } from "@/lib/machines/key";
import { usePaneVisible } from "@/lib/pane-visibility";
import {
  autoOrigin,
  canSwitch,
  countsOf,
  inputOriginOf,
  inputRunsOf,
  listWith,
  MIN_SHOWN,
  positionAt,
  windowList,
  type HeldWindow,
  type InputCounts,
  type InputList,
  type InputOrigin,
  type InputPage,
  type SessionInput,
  type SessionInputs,
} from "./input-index";
import { hasNoList, inputsFailureOf, markNoList, selectServerRun, type InputsFailure } from "./inputs-failure";
import { isSessionSource } from "./new-session-flow";
import { windowHasMoreAfter, type TranscriptWindow } from "./session-feed-state";
import type { JumpOutcome } from "./session-search-view";
import { captureViewportAnchor, isAtBottom } from "./transcript-scroll";

/** The narrowest view a rail is drawn in; narrower, the header's button opens the list. */
export const RAIL_MIN_WIDTH = 480;
/** The least time between two requests the reader did not ask for. */
export const REASK_MS = 10_000;
/**
 * Minimum interval between automatic index backfills when a trailing window
 * trims past `page.upTo`; matches `REASK_MS` so steady-state trims backfill
 * immediately while rapid bursts coalesce onto the same single timer.
 */
export const BACKFILL_MS = REASK_MS;
/** How long a jump that could not get there says so. */
export const FAILED_MS = 3000;

/** What a view hands the rail. */
export interface InputRailHost {
  source: string;
  id: string;
  /** The window the feed holds, `null` before its first frame. */
  window: TranscriptWindow | null;
  /** Live, not the device's copy waiting for the feed: the index is asked for, and a dot taken, only then. */
  ready: boolean;
  scrollRef: RefObject<HTMLDivElement | null>;
  rowsRef: RefObject<HTMLDivElement | null>;
  /**
   * Outer row containing both `<InputRail>` and the transcript column, so
   * measuring pane width is unaffected by the rail's own width. Falls back to
   * `scrollRef.current?.parentElement` when omitted.
   */
  paneRef?: RefObject<HTMLDivElement | null>;
  /** The in-session search's jump (`useSessionSearch`). */
  search: {
    jumpToItem: (index: number, onSettled?: (outcome: JumpOutcome) => void) => void;
    cancelJump: () => void;
    itemPaging: { loaded: number; total: number } | null;
  };
}

/** The rail's and the list's view of a session's inputs. */
export interface InputRailView {
  /** The inputs of the origin shown; `null` before anything is known. */
  list: InputList | null;
  /** How many of each origin there are, as far as is known. */
  counts: InputCounts;
  origin: InputOrigin;
  /** Both origins have enough to show: the list offers the other. */
  switchable: boolean;
  setOrigin: (origin: InputOrigin) => void;
  /** Whether a dot can be taken now. */
  ready: boolean;
  /** The server could not be asked: only what the window holds is listed. */
  windowOnly: boolean;
  /** The gutter rail is drawn (a wide view, a fine pointer, enough inputs). */
  railShown: boolean;
  /** The header's button is drawn instead (a narrow view or a touch screen). */
  buttonShown: boolean;
  /** Open the list as a bottom sheet (a touch screen) rather than a popover. */
  sheet: boolean;
  /** Position in `list.inputs` of the input the reader is in; -1 for none. */
  current: number;
  /** The index being jumped to, and the one a jump could not reach. */
  jumping: number | null;
  failed: number | null;
  /** History requests the jump has made, of about `total`. */
  paging: { loaded: number; total: number } | null;
  jump: (input: SessionInput) => void;
  cancel: () => void;
  /** Earlier inputs of the origin shown are being asked for. */
  loadingEarlier: boolean;
  loadEarlier: () => void;
  /** The list opened: work out the current input, and ask again if what is known went stale. */
  opened: () => void;
}

interface Known {
  /** The newest answer's counts and the transcript length it was read at. */
  counts: InputCounts | null;
  upTo: number;
  pages: Partial<Record<InputOrigin, InputPage>>;
  failure: InputsFailure | null;
}

const NOTHING: Known = { counts: null, upTo: 0, pages: {}, failure: null };
const NO_COUNTS: InputCounts = { person: 0, peer: 0 };

export function useInputRail(host: InputRailHost): InputRailView {
  const api = useApi();
  const machine = useMachine();
  const { source, id, window: held, ready, scrollRef, rowsRef, paneRef } = host;
  const { jumpToItem, cancelJump, itemPaging } = host.search;
  const key = sessionKey({ machine, source, id });
  const paneVisible = usePaneVisible();
  const coarse = useMediaQuery("(pointer: coarse)", { defaultValue: false, initializeWithValue: true });

  const [known, setKnown] = useState<Known>(NOTHING);
  const [chosen, setChosen] = useState<InputOrigin | null>(null);
  const [loadingEarlier, setLoadingEarlier] = useState(false);
  const [jumping, setJumping] = useState<number | null>(null);
  const [failed, setFailed] = useState<number | null>(null);
  const [top, setTop] = useState<number>(Number.POSITIVE_INFINITY);
  const [wide, setWide] = useState(false);

  // Read by callbacks that must not be re-created for every frame.
  const knownRef = useRef(known);
  knownRef.current = known;
  const heldRef = useRef(held);
  heldRef.current = held;
  const readyRef = useRef(ready);
  readyRef.current = ready;
  const chosenRef = useRef(chosen);
  chosenRef.current = chosen;
  const run = useMachineFeedSelector(machine, selectServerRun);
  const runRef = useRef(run);
  runRef.current = run;
  const asking = useRef<AbortController | null>(null);
  const askedAt = useRef(0);
  const verified = useRef(false);
  // The one request waiting for `REASK_MS` to pass, and whether a failure has
  // had its one more try since the last answer or the feed's last return.
  const later = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const retried = useRef(false);
  const cancelLater = useCallback(() => {
    clearTimeout(later.current);
    later.current = undefined;
  }, []);

  // Another session in the same view: nothing known is about it.
  const lastKey = useRef(key);
  useLayoutEffect(() => {
    if (lastKey.current === key) return;
    lastKey.current = key;
    asking.current?.abort();
    asking.current = null;
    askedAt.current = 0;
    verified.current = false;
    cancelLater();
    retried.current = false;
    // Now, not at the next render: this commit's effects must not read the last session's.
    knownRef.current = NOTHING;
    setKnown(NOTHING);
    setChosen(null);
    setLoadingEarlier(false);
    setJumping(null);
    setFailed(null);
    setTop(Number.POSITIVE_INFINITY);
  }, [key, cancelLater]);
  useEffect(
    () => () => {
      asking.current?.abort();
      cancelLater();
    },
    [cancelLater],
  );

  /** One request: its answer, why there is none, or `null` when it was called off. */
  const ask = useCallback(
    async (origin: InputOrigin | null, before: number | null, signal: AbortSignal): Promise<SessionInputs | InputsFailure | null> => {
      if (!isSessionSource(source)) return "absent";
      try {
        const query = { ...(origin ? { origin } : {}), ...(before !== null ? { before } : {}) };
        const res = await api.GET("/api/sessions/{source}/{id}/inputs", { params: { path: { source, id }, query }, signal });
        if (signal.aborted) return null;
        return res.data ?? inputsFailureOf(res.response.status, res.error);
      } catch {
        return signal.aborted ? null : "error";
      }
    },
    [api, source, id],
  );

  /** Ask for the newest inputs of `origin` (the server's choice when `null`). */
  const fetchIndex = useCallback(
    (origin: InputOrigin | null) => {
      if (!readyRef.current) return;
      if (hasNoList(machine, runRef.current) || !isSessionSource(source)) {
        setKnown((prev) => (prev.failure === "absent" ? prev : { ...prev, failure: "absent" }));
        return;
      }
      cancelLater();
      asking.current?.abort();
      const controller = new AbortController();
      asking.current = controller;
      askedAt.current = Date.now();
      void ask(origin, null, controller.signal).then((answer) => {
        if (answer === null || controller.signal.aborted) return;
        asking.current = null;
        if (typeof answer === "string") {
          if (answer === "absent") markNoList(machine, runRef.current);
          setKnown((prev) => ({ ...prev, failure: answer }));
          return;
        }
        const page: InputPage = { inputs: answer.inputs, count: answer.counts[answer.origin], truncated: answer.truncated, upTo: answer.totalItems };
        setKnown((prev) => {
          // The other origin's page stays while it is about no longer a transcript.
          const pages = prev.upTo <= answer.totalItems ? { ...prev.pages } : {};
          pages[answer.origin] = page;
          return { counts: answer.counts, upTo: answer.totalItems, pages, failure: null };
        });
      });
    },
    [ask, machine, source, cancelLater],
  );

  /** Ask again once `intervalMs` has passed since the last request: now, or with one timer. */
  const reask = useCallback(
    (intervalMs = REASK_MS) => {
      if (later.current !== undefined) return;
      const askOrigin = () => (knownRef.current.counts !== null ? originRef.current : chosenRef.current);
      const wait = askedAt.current + intervalMs - Date.now();
      if (wait <= 0) fetchIndex(askOrigin());
      else
        later.current = setTimeout(() => {
          later.current = undefined;
          fetchIndex(askOrigin());
        }, wait);
    },
    [fetchIndex],
  );

  // Once the view is live, the first answer.
  const hasAnswer = known.counts !== null;
  useEffect(() => {
    if (ready && !hasAnswer && known.failure === null) fetchIndex(null);
  }, [ready, hasAnswer, known.failure, fetchIndex]);

  // The feed back after it was away: ask again. A server without the list is
  // the next effect's, whose run alone says whether it may have it now.
  const wasReady = useRef(ready);
  useEffect(() => {
    const back = ready && !wasReady.current;
    wasReady.current = ready;
    if (!ready) {
      cancelLater();
      retried.current = false;
      return;
    }
    const at = knownRef.current;
    if (!back || at.failure === "absent" || (at.counts === null && at.failure === null)) return;
    reask();
  }, [ready, reask, cancelLater]);

  // The server started again, whether the view left live or not: one that had
  // no list may have been upgraded.
  useEffect(() => {
    if (ready && knownRef.current.failure === "absent" && !hasNoList(machine, run)) reask();
  }, [ready, run, machine, reask]);

  // A failure that may pass (an offline copy, a refused or lost request) while
  // the view stays live: asked again once, never in a loop. An answer, or the
  // feed's next return, allows one more.
  useEffect(() => {
    if (known.failure === null) retried.current = false;
    if (!ready || retried.current || asking.current || later.current !== undefined) return;
    if (known.failure !== "offline" && known.failure !== "error") return;
    retried.current = true;
    reask();
  }, [ready, known.failure, reask]);

  // The window shrank: the transcript was rewritten, and what the answer says
  // is about other items. Its own earlier length, never the answer's — the
  // server is often a few items ahead of the feed.
  const total = held?.totalItems ?? 0;
  const lastTotal = useRef(total);
  useEffect(() => {
    const shrank = total < lastTotal.current;
    lastTotal.current = total;
    if (shrank && ready && knownRef.current.counts !== null) setKnown(NOTHING);
  }, [total, ready]);

  const heldWindow = useMemo<HeldWindow | null>(
    () => (held ? { items: held.items, startIndex: held.startIndex } : null),
    [held?.items, held?.startIndex],
  );

  const windowRuns = useMemo(
    () => (heldWindow ? inputRunsOf(heldWindow.items, heldWindow.startIndex) : null),
    [heldWindow],
  );

  /** How many of each origin there are: the answer's and those the window added after it, or the window's own. */
  const counts = useMemo<InputCounts>(() => {
    if (!windowRuns) return known.counts ?? NO_COUNTS;
    if (known.counts === null) return countsOf(windowRuns);
    const later = countsOf(windowRuns.filter((run) => run.first >= known.upTo));
    return { person: known.counts.person + later.person, peer: known.counts.peer + later.peer };
  }, [windowRuns, known.counts, known.upTo]);

  const origin = chosen ?? autoOrigin(counts);
  const originRef = useRef(origin);
  originRef.current = origin;

  // The answer was about the other origin, or the reader switched: ask for this one.
  const page = known.pages[origin];
  useEffect(() => {
    if (ready && hasAnswer && known.failure === null && !page) fetchIndex(origin);
  }, [ready, hasAnswer, known.failure, page, origin, fetchIndex]);

  // The trailing window moved past what `page` covered: inputs in
  // `[page.upTo, held.startIndex)` are missing from both `page` and the window,
  // so throttle a backfill through the existing `later` timer.
  const behind = ready && known.failure === null && held !== null && page !== undefined && held.startIndex > page.upTo;
  useEffect(() => {
    if (!behind || asking.current) return;
    reask(BACKFILL_MS);
  }, [behind, origin, held?.startIndex, page?.upTo, reask]);

  const list = useMemo<InputList | null>(() => {
    if (page && known.failure === null) return listWith(origin, page, heldWindow, windowRuns ?? undefined);
    return heldWindow ? windowList(origin, heldWindow, windowRuns ?? undefined) : null;
  }, [page, known.failure, origin, heldWindow, windowRuns]);

  // The width of the view the rail would stand in: the outer row enclosing
  // both the rail and the transcript column, whose width the rail does not change.
  const hasWindow = held !== null;
  useEffect(() => {
    const box = paneRef?.current ?? scrollRef.current?.parentElement;
    if (!box) return;
    const measureWidth = () => setWide(box.clientWidth >= RAIL_MIN_WIDTH);
    measureWidth();
    const observer = new ResizeObserver(measureWidth);
    observer.observe(box);
    return () => observer.disconnect();
  }, [paneRef, scrollRef, hasWindow]);

  const enough = (list?.total ?? 0) >= MIN_SHOWN;
  const railShown = enough && !coarse && wide;

  /** Where the reader is: the item at the top of the view, or past every item at the newest rows. */
  const measure = useCallback(() => {
    const el = scrollRef.current;
    const win = heldRef.current;
    if (!el || !win || el.clientHeight === 0) return;
    if (!windowHasMoreAfter(win) && isAtBottom({ scrollTop: el.scrollTop, scrollHeight: el.scrollHeight, clientHeight: el.clientHeight })) {
      setTop(Number.POSITIVE_INFINITY);
      return;
    }
    const anchor = captureViewportAnchor(el, rowsRef.current, "top", { startIndex: win.startIndex, endIndex: win.endIndex });
    if (anchor.hasLayout) setTop(anchor.index);
  }, [scrollRef, rowsRef]);

  // While the rail is drawn: at most once a frame, on the scroller's own
  // scrolls and when the rows change under it. Never a request.
  const tracking = railShown && paneVisible;
  const frame = useRef(0);
  const schedule = useCallback(() => {
    if (frame.current) return;
    frame.current = requestAnimationFrame(() => {
      frame.current = 0;
      measure();
    });
  }, [measure]);
  useEffect(() => {
    const el = scrollRef.current;
    if (!tracking || !el) return;
    el.addEventListener("scroll", schedule, { passive: true });
    schedule();
    return () => {
      el.removeEventListener("scroll", schedule);
      if (frame.current) cancelAnimationFrame(frame.current);
      frame.current = 0;
    };
  }, [tracking, scrollRef, schedule]);
  useEffect(() => {
    if (tracking) schedule();
  }, [tracking, held?.items, schedule]);

  const current = list ? (top === Number.POSITIVE_INFINITY ? list.inputs.length - 1 : positionAt(list.inputs, top)) : -1;

  useEffect(() => {
    if (failed === null) return;
    const timer = setTimeout(() => setFailed(null), FAILED_MS);
    return () => clearTimeout(timer);
  }, [failed]);

  const jump = useCallback(
    (input: SessionInput) => {
      if (!readyRef.current) return;
      const target = input.index;
      const wanted = originRef.current;
      setFailed(null);
      setJumping(target);
      jumpToItem(target, (outcome) => {
        setJumping((at) => (at === target ? null : at));
        if (outcome === "failed") setFailed(target);
        if (outcome !== "landed" || verified.current || knownRef.current.counts === null) return;
        // Landed on a row that is no input of the kind asked for: the transcript
        // was rewritten since the answer. Asked again once, never in a loop.
        const win = heldRef.current;
        const item = win && target >= win.startIndex && target < win.endIndex ? win.items[target - win.startIndex] : undefined;
        if (item && inputOriginOf(item) !== wanted) {
          verified.current = true;
          fetchIndex(chosenRef.current);
        }
      });
    },
    [jumpToItem, fetchIndex],
  );

  const cancel = useCallback(() => {
    cancelJump();
    setJumping(null);
  }, [cancelJump]);

  const loadEarlier = useCallback(() => {
    const at = knownRef.current;
    const wanted = originRef.current;
    const shown = at.pages[wanted];
    if (!readyRef.current || at.failure !== null || !shown?.truncated || shown.inputs.length === 0 || loadingEarlier) return;
    const before = shown.inputs[0]!.index;
    setLoadingEarlier(true);
    void ask(wanted, before, new AbortController().signal).then((answer) => {
      setLoadingEarlier(false);
      if (answer === null || typeof answer === "string") return;
      setKnown((prev) => {
        const mine = prev.pages[wanted];
        // Only onto the page it was asked after: a fresh answer since replaced it.
        if (!mine || mine.inputs[0]?.index !== before) return prev;
        return { ...prev, pages: { ...prev.pages, [wanted]: { ...mine, inputs: [...answer.inputs, ...mine.inputs], truncated: answer.truncated } } };
      });
    });
  }, [ask, loadingEarlier]);

  const opened = useCallback(() => {
    measure();
    const at = knownRef.current;
    const win = heldRef.current;
    if (!readyRef.current || Date.now() - askedAt.current < REASK_MS) return;
    // Items the window does not hold arrived since the answer: their inputs are not known.
    const stale = at.counts !== null && win !== null && win.totalItems > at.upTo && (win.startIndex > at.upTo || windowHasMoreAfter(win));
    if (stale || at.failure !== null) fetchIndex(chosenRef.current);
  }, [measure, fetchIndex]);

  return {
    list,
    counts,
    origin,
    switchable: canSwitch(counts),
    setOrigin: setChosen,
    ready,
    windowOnly: known.failure !== null,
    railShown,
    buttonShown: enough && !railShown,
    sheet: coarse,
    current,
    jumping,
    failed,
    paging: jumping !== null ? itemPaging : null,
    jump,
    cancel,
    loadingEarlier,
    loadEarlier,
    opened,
  };
}
