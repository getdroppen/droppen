import { useEffect, useRef, useState, type ComponentType } from "react";
import { useTranslation } from "react-i18next";
import { LazyChunk } from "@/components/lazy-boundary";
import { LiveDot } from "@/components/live-dot";
import { useShowingCopy } from "@/features/machines/copy-mode";
import { canClaimTerminalFocus } from "@/features/terminals/focus";
import {
  createEarlyInputGate,
  EARLY_INPUT_MAX_AGE_MS,
  EARLY_INPUT_MAX_BYTES,
  PARTIAL_COMMAND_IDLE_MS,
  RECENT_SEND_DISCONNECT_MS,
  type PreMountInputRecord,
  type PreMountInputTracker,
} from "@/features/terminals/early-input";
import { isTerminalGoneFrame, RECONNECT_STABLE_MS, reconnectDelay, terminalInput } from "@/features/terminals/reconnect";
import { useEnsureLive, useMachineRuntime } from "@/lib/machines/context";
import { usePaneTreeVisible } from "@/lib/pane-visibility";
import type { SocketLike, Transport } from "@/lib/transport";
import { noteWsFailure } from "@/lib/ws-url";
import { holdInView } from "@/lib/kb-native";

/** Terminals stay dark in both themes, like most embedded terminals. */
const XTERM_THEME = {
  background: "#0f1115",
  foreground: "#e9ebee",
  cursor: "#e9ebee",
  cursorAccent: "#0f1115",
  // Inverted ink, like the app's own text selection.
  selectionBackground: "#5c6470",
  green: "#3ed273",
  brightGreen: "#6ae397",
  yellow: "#f4b13a",
  brightYellow: "#ffc95c",
  red: "#ff665b",
  brightRed: "#ff8a80",
};

/** What the pane's socket is doing, as far as the user needs to care. */
export type LinkState = "connecting" | "attached" | "reconnecting" | "gone";

/** `WebSocket.OPEN`. */
const OPEN = 1;

export { EARLY_INPUT_MAX_AGE_MS, EARLY_INPUT_MAX_BYTES, PARTIAL_COMMAND_IDLE_MS, RECENT_SEND_DISCONNECT_MS };

/** What {@link linkTerminal} draws on: the pane's xterm. */
export interface TerminalScreen {
  readonly cols: number;
  readonly rows: number;
  reset(): void;
  write(data: string): void;
  /** Write an attach's replay (`terminalInput`'s `writeReplay`), calling `onDone` once parsed. */
  writeReplay(data: string, onDone: () => void): void;
}

/**
 * How long the page has to have been out of sight before a terminal's socket
 * is doubted when it comes back: a phone asleep that long may have lost it
 * without a word. Long enough that a look at another tab costs no repaint.
 */
export const AWAY_MS = 30_000;

/**
 * How long a direct dial has, from asking for its ticket to the attach's
 * first frame, before it is given up: a handshake that went through on a
 * network the phone has since left can sit open with neither a byte nor a
 * close, and a ticket's request can hang the same way. Doubled for each dial
 * given up in a row, up to {@link ATTACH_MAX_MS}, so a slow link's whole
 * replay still gets through; back to this once one attaches.
 */
export const ATTACH_MS = 20_000;
const ATTACH_MAX_MS = 120_000;

/**
 * The signals of one return (online, then the network change; back in view,
 * and shown from the back-forward cache) come within this of the first, on
 * the wall clock and the monotonic one alike: the dial the first set off is
 * left to finish, or to stay attached.
 */
export const BURST_MS = 1_000;

type Listening = {
  addEventListener?: (type: string, fn: (event?: unknown) => void) => void;
  removeEventListener?: (type: string, fn: (event?: unknown) => void) => void;
};

/** A clock no setting moves, for short spans: `performance.now`. */
const monotonic = () => performance.now();

/** Where {@link watchStale} hears the page; the page's own unless a test says otherwise. */
export interface StaleSources {
  document?: Listening & { visibilityState?: string };
  window?: Listening;
  connection?: Listening;
  /** The wall clock (default `Date.now`). */
  now?: () => number;
  /** A clock no setting moves (default `performance.now`). */
  monotonic?: () => number;
}

/**
 * Call `onStale` when the page comes back from long enough away to doubt a
 * socket it had: in view again after {@link AWAY_MS} out of sight at least,
 * shown again from the back-forward cache (`pageshow`, `persisted`), or online
 * again or on another network (`navigator.connection`'s change) — a socket
 * that slept through any of these can still be called open, with nothing it
 * sends arriving. A focus, or a look at another tab, is not. Told once the
 * page is in view; back in view and shown from the cache in one return, once.
 * Each telling comes with its return's number: the same as the one before
 * while it is still the same return — in view since, and within
 * {@link BURST_MS} on both clocks — and the next one otherwise. Returns the
 * stop.
 *
 * How long the page was away is read on both clocks, and either saying long
 * enough is enough: the monotonic one may stand still while the device
 * sleeps, and the wall clock may be set while it does — set back, it says
 * nothing of how long, and is doubted all the same.
 *
 * The events `lib/page-resume.ts` hears for the same reason, heard here: that
 * module is cloud mode's, which the local app's boot, the pane among it, may
 * not hold (`build/local-boot.ts`), and the pane's one lazy chunk is xterm's
 * own (`test/terminal-chunk-stability.test.ts`).
 */
export function watchStale(onStale: (batch: number) => void, sources: StaleSources = {}): () => void {
  const g = globalThis as { document?: StaleSources["document"]; navigator?: { connection?: Listening } };
  const doc = sources.document ?? g.document;
  const win = sources.window ?? (globalThis as Listening);
  const connection = sources.connection ?? g.navigator?.connection;
  const wall = sources.now ?? Date.now;
  const mono = sources.monotonic ?? monotonic;
  type Instant = { wall: number; mono: number };
  const instant = (): Instant => ({ wall: wall(), mono: mono() });
  /** How long since `then`, as the clocks say: at least `ms` on either, or the wall clock set back. */
  const since = (then: Instant, ms: number) => wall() < then.wall || wall() - then.wall >= ms || mono() - then.mono >= ms;
  /** When the page went out of sight. */
  let hiddenAt: Instant | null = null;
  /** When it was last told, in view since. */
  let toldAt: Instant | null = null;
  const hide = () => {
    hiddenAt ??= instant();
    toldAt = null;
  };
  if (doc?.visibilityState === "hidden") hide();
  let moved = false;
  let restored = false;
  /** The return the last telling was of. */
  let batch = 0;
  const check = () => {
    if (doc?.visibilityState === "hidden") return;
    const away = hiddenAt !== null && since(hiddenAt, AWAY_MS);
    hiddenAt = null;
    const back = away || restored;
    restored = false;
    // Back in view and shown from the cache, one after the other: one return.
    if (!moved && (!back || (toldAt !== null && !since(toldAt, BURST_MS)))) return;
    moved = false;
    if (toldAt === null || since(toldAt, BURST_MS)) batch += 1;
    toldAt = instant();
    onStale(batch);
  };
  const visibility = () => {
    if (doc?.visibilityState === "hidden") hide();
    else check();
  };
  const pageshow = (event?: unknown) => {
    if (!(event as { persisted?: boolean } | undefined)?.persisted) return;
    restored = true;
    check();
  };
  const network = () => {
    moved = true;
    check();
  };
  doc?.addEventListener?.("visibilitychange", visibility);
  win.addEventListener?.("pageshow", pageshow);
  win.addEventListener?.("online", network);
  connection?.addEventListener?.("change", network);
  return () => {
    doc?.removeEventListener?.("visibilitychange", visibility);
    win.removeEventListener?.("pageshow", pageshow);
    win.removeEventListener?.("online", network);
    connection?.removeEventListener?.("change", network);
  };
}

function watchForeground(onChange: (isForeground: boolean) => void): () => void {
  const doc = (globalThis as { document?: StaleSources["document"] }).document;
  if (!doc) return () => undefined;
  const notify = () => onChange(doc.visibilityState !== "hidden");
  notify();
  doc.addEventListener?.("visibilitychange", notify);
  return () => doc.removeEventListener?.("visibilitychange", notify);
}

export interface TerminalLinkOptions {
  id: string;
  /** The machine's transport as it is at each attempt (`lib/machines`). */
  transport: () => Pick<Transport, "socketUrl" | "openSocket" | "tunneled">;
  screen: TerminalScreen;
  setLink: (state: LinkState) => void;
  /** A dial failed, the `streak`-th attempt in a row to (`noteWsFailure`). */
  failed: (streak: number) => void;
  /** Whether the pane is on screen. */
  visible: () => boolean;
  /** Whether the pane is visible for early input (defaults to `visible`). */
  inputVisible?: () => boolean;
  /** Whether early-input buffering is allowed (false when xterm's user-input signal is unavailable). */
  canBufferEarlyInput?: boolean;
  /** Where the page coming back from far enough away is heard, with its return's number (default {@link watchStale}). */
  stale?: (fn: (batch?: number) => void) => () => void;
  /** Where page foreground/background changes are heard (default {@link watchForeground}). */
  foreground?: (fn: (isForeground: boolean) => void) => () => void;
  /** A clock no setting moves (default `performance.now`). */
  now?: () => number;
  /** The wall clock (default `Date.now`): the one that goes on while a device sleeps. */
  wall?: () => number;
}

export interface TerminalLink {
  /**
   * Keys and the terminal's answers, for the pty: buffered only during the
   * initial connect until its replay finishes parsing, dropped during any
   * reconnect or after any failure, and protected by the partial-command guard
   * so a command is either delivered whole or not at all.
   */
  input(data: string, isUserInput?: boolean): void;
  /** Update whether the pane is visible for early input (`visible && paneTreeVisible`). */
  setInputVisible(visible: boolean): void;
  /** Seed partial-command suppression from keys typed on the page before mount. */
  applyPreMountInput(record: PreMountInputRecord | null): void;
  resize(cols: number, rows: number): void;
  /** The pane is on screen again. */
  shown(): void;
  dispose(): void;
}

/**
 * The pane's socket to terminal `id`: attached, re-attached with a backoff
 * whenever it drops, until the server says the terminal is gone.
 *
 * Attached means the server has sent the attach's first frame (its replay,
 * sent on every attach: `crates/droppen-workbench/src/terminals/routes.rs`)
 * and the terminal has finished parsing it, not just that the handshake went
 * through: a socket the browser still calls open may be one a phone slept
 * through.
 *
 * On the pane's very first dial (before any attach has succeeded and before
 * that dial fails, times out, is replaced, goes hidden, or overflows
 * {@link EARLY_INPUT_MAX_BYTES}), keystrokes typed while connecting or while
 * the initial replay parses are held in memory (never logged or persisted) and
 * flushed once in order as soon as that replay finishes. During any reconnect,
 * or after any first-dial failure, keys typed before attach finishes are
 * dropped, never kept for later, since the shell they would land in may no
 * longer be the one they were typed at. A direct dial with no first frame
 * within {@link ATTACH_MS} is given up.
 *
 * Every dial has its number, and only the current one's ticket and socket
 * are heard: one let go of, or given up, says nothing more to the pane, and
 * its ticket's request, if still on its way, is aborted.
 *
 * And when the page comes back from far enough away ({@link watchStale}),
 * a direct socket is re-attached at once rather than trusted, whatever dial
 * was under way: on screen now; off screen, let go of at once and dialed
 * once the pane is shown, unless a dial after the return attached meanwhile.
 * The rest of the same return — the same return's number, and within
 * {@link BURST_MS} of that dial on both clocks, so a sleep between them is
 * never taken for a moment — leaves the dial the first signal set off alone,
 * attached or not. One reached through the machine's
 * channel (`tunneled`) is left to that channel, which has its own way back.
 */
export function linkTerminal({
  id,
  transport,
  screen,
  setLink,
  failed,
  visible,
  inputVisible = visible,
  canBufferEarlyInput = true,
  stale = watchStale,
  foreground = watchForeground,
  now = monotonic,
  wall = Date.now,
}: TerminalLinkOptions): TerminalLink {
  let socket: SocketLike | null = null;
  /** Whether {@link socket} has painted the attach: keys go out on it. */
  let attached = false;
  let disposed = false;
  /** The server said the terminal is gone: nothing more to dial. */
  let ended = false;
  let attempt = 0;
  /** The backoff's next dial. */
  let timer: ReturnType<typeof setTimeout> | undefined;
  /** The current dial's end, if it has no first frame by then ({@link ATTACH_MS}). */
  let deadline: ReturnType<typeof setTimeout> | undefined;
  let patience = ATTACH_MS;
  /** Which dial is the current one: an earlier one's ticket and socket are not heard. */
  let dial = 0;
  /** The current dial's ticket request, while it is on its way. */
  let ticket: AbortController | null = null;
  /** The dial the page's last return set off: which return, and when on both clocks. */
  let burst: { dial: number; batch: number | undefined; wall: number; mono: number } | null = null;
  /** The page came back while the pane was off screen, as of dial `doubtedAt` (return `doubtedBatch`): re-attach once it is shown. */
  let doubted = false;
  let doubtedAt = 0;
  let doubtedBatch: number | undefined;
  /** Set by the first successful attach: a later one is re-attaching. */
  let attachedBefore = false;
  const early = createEarlyInputGate({
    canBuffer: canBufferEarlyInput,
    visible: inputVisible(),
    now,
    wall,
  });

  const send = (message: unknown) => {
    if (socket?.readyState === OPEN) socket.send(JSON.stringify(message));
  };

  /** Let go of `ws`: nothing it says from here on reaches the pane. */
  const retire = (ws: SocketLike) => {
    ws.onopen = null;
    ws.onmessage = null;
    ws.onclose = null;
    ws.close();
  };

  const unwait = () => {
    clearTimeout(deadline);
    deadline = undefined;
  };

  /** Let go of the current dial, wherever it is: its ticket and its socket are heard no more. */
  const drop = () => {
    early.failInitialDial();
    early.onDisconnect();
    dial += 1;
    ticket?.abort();
    ticket = null;
    unwait();
    if (socket) retire(socket);
    socket = null;
    attached = false;
  };

  const retry = () => {
    timer = setTimeout(() => connect(), reconnectDelay(attempt++));
  };

  /** Dial `mine` had no first frame in time: let it go, and try again after the backoff. */
  const giveUp = (mine: number) => {
    if (disposed || mine !== dial) return;
    drop();
    patience = Math.min(patience * 2, ATTACH_MAX_MS);
    setLink("reconnecting");
    failed(attempt + 1);
    retry();
  };

  /** Dial again: `resumed`, for the page's return numbered `batch`. */
  const connect = (resumed = false, batch?: number) => {
    clearTimeout(timer);
    timer = undefined;
    unwait();
    ticket?.abort();
    const mine = ++dial;
    if (resumed) burst = { dial: mine, batch, wall: wall(), mono: now() };
    if (!transport().tunneled) deadline = setTimeout(() => giveUp(mine), patience);
    // A login-protected server wants a one-shot ticket in the URL, which is a
    // round-trip; the pane may be gone by the time it lands, or have dialed
    // again — then it is aborted, and its answer unheard either way. Through
    // the machine's transport as it is at each attempt (`lib/machines`).
    const asked = new AbortController();
    ticket = asked;
    void transport()
      .socketUrl(`/api/terminals/${id}/ws`, { signal: asked.signal })
      .then(
        (url) => {
          if (ticket === asked) ticket = null;
          if (!disposed && mine === dial) attach(url, mine);
        },
        () => {
          if (ticket === asked) ticket = null;
          // No ticket, no attach: keep the same escalating backoff.
          if (disposed || mine !== dial) return;
          early.failInitialDial();
          unwait();
          setLink("reconnecting");
          retry();
        },
      );
  };

  const attach = (url: string, mine: number) => {
    let ws: SocketLike;
    try {
      ws = transport().openSocket(url);
    } catch {
      // No socket to be had (the machine closed on the page as this
      // landed): a failed attempt, not an error left unhandled.
      early.failInitialDial();
      unwait();
      setLink("reconnecting");
      retry();
      return;
    }
    socket = ws;
    attached = false;
    const current = () => !disposed && mine === dial && socket === ws;
    let firstFrame = true;
    let gone = false;
    let openedAt: number | null = null;
    // A re-attach opens with a full-screen repaint, so the rows left over from
    // the dropped connection have to go — but not before the repaint arrives,
    // or the pane blinks empty for the whole outage. The first attach paints
    // into an already empty terminal and needs no reset at all.
    //
    // What makes "not before the repaint arrives" safe is that the server
    // sends a frame on every attach, empty replay and all. Without that
    // promise a terminal with nothing buffered left this armed until the
    // user's next keystroke produced output, and the reset then wiped a
    // screen they were reading.
    const pendingReset = attachedBefore;

    ws.onopen = () => {
      if (!current()) return;
      openedAt = now();
      // Re-assert the grid only while on screen: a hidden pane reconnecting
      // must not overwrite the PTY size owned by a visible pane.
      if (visible()) ws.send(JSON.stringify({ type: "resize", cols: screen.cols, rows: screen.rows }));
    };
    ws.onmessage = (e) => {
      if (!current() || typeof e.data !== "string") return;
      if (!firstFrame) {
        if (attached && e.data.length > 0) early.onTerminalOutput();
        screen.write(e.data);
        return;
      }
      firstFrame = false;
      unwait();
      if (isTerminalGoneFrame(e.data)) {
        // End of the line for this terminal. Leave the last output on
        // screen — unreset — and let the note land under it.
        early.failInitialDial();
        gone = true;
        ended = true;
        setLink("gone");
        screen.write(e.data);
        return;
      }
      attachedBefore = true;
      patience = ATTACH_MS;
      // Dialed since the page came back: as fresh as a re-attach would be.
      if (mine > doubtedAt) doubted = false;
      setLink("attached");
      if (pendingReset) screen.reset();
      screen.writeReplay(e.data, () => {
        if (!current()) return;
        if (socket?.readyState !== OPEN) {
          early.failInitialDial();
          return;
        }
        early.setVisible(inputVisible());
        attached = true;
        const flushed = early.takeFlush();
        if (flushed) send({ type: "input", data: flushed });
      });
    };
    ws.onclose = () => {
      if (!current()) return;
      early.failInitialDial();
      early.onDisconnect();
      socket = null;
      attached = false;
      unwait();
      if (gone) return;
      // An attach that held for a while earns a fresh backoff; one that was
      // dropped straight away keeps escalating.
      if (openedAt !== null && now() - openedAt >= RECONNECT_STABLE_MS) attempt = 0;
      setLink("reconnecting");
      // A handshake refused for want of a ticket looks exactly like this, so
      // a run of them asks whether this browser is still logged in.
      failed(attempt + 1);
      retry();
    };
  };

  /** Whether `at` was a moment ago on both clocks (neither set back nor gone on). */
  const lately = (at: { wall: number; mono: number }) => {
    const w = wall() - at.wall;
    const m = now() - at.mono;
    return w >= 0 && w < BURST_MS && m >= 0 && m < BURST_MS;
  };

  /** The page is back from far enough away (its return numbered `batch`): dial again, rather than trust what it had. */
  const redial = (batch?: number) => {
    if (disposed || ended || transport().tunneled) return;
    // Another signal of the return that dialed: that dial is the fresh one,
    // whether or not the pane has been switched away from since.
    if (!doubted && timer === undefined && burst !== null && dial === burst.dial && batch === burst.batch && lately(burst)) return;
    if (!visible()) {
      // Nothing goes out on what it had from now on; dialed once shown. A
      // backoff already counting down is left to: its dial comes after this.
      drop();
      doubted = true;
      doubtedAt = dial;
      doubtedBatch = batch;
      setLink("reconnecting");
      return;
    }
    doubted = false;
    drop();
    attempt = 0;
    setLink("reconnecting");
    connect(true, batch);
  };

  connect();
  const unwatch = stale(redial);
  const unwatchForeground = foreground((isForeground) => early.setForeground(isForeground));

  return {
    input: (data, isUserInput = true) => {
      const liveAttached = attached && socket?.readyState === OPEN;
      if (!liveAttached) early.setVisible(inputVisible());
      if (early.receive(data, liveAttached, isUserInput) === "send") {
        send({ type: "input", data });
      }
    },
    setInputVisible: (next) => {
      early.setVisible(next);
    },
    applyPreMountInput: (record) => {
      early.applyPreMount(record);
    },
    resize: (cols, rows) => {
      if (visible()) send({ type: "resize", cols, rows });
    },
    shown: () => {
      early.setVisible(inputVisible());
      if (doubted) redial(doubtedBatch);
    },
    dispose() {
      disposed = true;
      early.dispose();
      unwatchForeground();
      unwatch();
      clearTimeout(timer);
      drop();
    },
  };
}

type XtermKit = typeof import("./xterm-kit");
export type XtermPaneProps = {
  id: string;
  visible: boolean;
  /** Monotonic one-shot token requesting keyboard focus once the terminal is open and visible. */
  focusToken?: number;
  /** Pre-mount page keystroke tracker handed off when `focusToken` claims focus. */
  preMountInput?: PreMountInputTracker;
  /** Called once `focusToken` has been consumed (whether focused or declined). */
  onFocusHandled?: (token: number) => void;
};

function XtermCanvas({ id, visible, focusToken, preMountInput, onFocusHandled, kit }: XtermPaneProps & { kit: XtermKit }) {
  const { t: tr } = useTranslation();
  const containerRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<InstanceType<XtermKit["Terminal"]> | null>(null);
  const fitRef = useRef<InstanceType<XtermKit["FitAddon"]> | null>(null);
  const [link, setLink] = useState<LinkState>("connecting");
  // In cloud mode with the machine away the page runs on its offline copy,
  // and a terminal is the one thing a copy cannot be: say that, rather than
  // an endless "reconnecting…".
  const machineAway = useShowingCopy();
  const runtime = useMachineRuntime();
  const paneTreeVisible = usePaneTreeVisible();
  // A terminal is the machine itself in use: live, never its copy.
  useEnsureLive();
  const linkRef = useRef<TerminalLink | null>(null);
  const visibleRef = useRef(visible);
  visibleRef.current = visible;
  const paneTreeVisibleRef = useRef(paneTreeVisible);
  paneTreeVisibleRef.current = paneTreeVisible;
  const wasHiddenRef = useRef(!visible);
  const handledFocusRef = useRef<{ term: InstanceType<XtermKit["Terminal"]>; token: number } | null>(null);
  const preMountInputRef = useRef(preMountInput);
  preMountInputRef.current = preMountInput;
  const onFocusHandledRef = useRef(onFocusHandled);
  onFocusHandledRef.current = onFocusHandled;

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    setLink("connecting");

    const term = new kit.Terminal({
      fontSize: 12,
      fontFamily: '"SF Mono", ui-monospace, Menlo, monospace',
      theme: XTERM_THEME,
      cursorBlink: true,
      scrollback: 5000,
    });
    const fit = new kit.FitAddon();
    termRef.current = term;
    fitRef.current = fit;
    term.loadAddon(fit);
    term.open(el);
    // WebGL renders heavy output far smoother; on any failure (headless GPU,
    // context limit, addon/core mismatch) the DOM renderer takes over.
    try {
      const webgl = new kit.WebglAddon();
      webgl.onContextLoss(() => webgl.dispose());
      term.loadAddon(webgl);
    } catch {
      // DOM renderer fallback
    }
    fit.fit();
    // The phone keyboard: WebKit never reveals xterm's transparent textarea,
    // so while the terminal has focus it ends where the screen does and the
    // observer below refits it (`lib/kb-native.ts`).
    const unhold = holdInView(el);

    const input = terminalInput(term, (data, isUserInput) => linked.input(data, isUserInput));
    const linked = linkTerminal({
      id,
      transport: () => runtime.transport,
      screen: {
        get cols() {
          return term.cols;
        },
        get rows() {
          return term.rows;
        },
        reset: () => term.reset(),
        write: (data) => term.write(data),
        writeReplay: (data, onDone) => input.writeReplay(data, onDone),
      },
      setLink,
      failed: (streak) => noteWsFailure(streak, runtime.key),
      visible: () => visibleRef.current,
      inputVisible: () => visibleRef.current && paneTreeVisibleRef.current,
      canBufferEarlyInput: input.supportsUserInputSignal,
    });
    linkRef.current = linked;

    const resizeSub = term.onResize(({ cols, rows }) => linked.resize(cols, rows));

    // Coalesce refit into one per frame; split-drag fires the observer rapidly.
    let raf = 0;
    const observer = new ResizeObserver(() => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        if (visibleRef.current && el.offsetParent !== null) fit.fit();
      });
    });
    observer.observe(el);

    return () => {
      termRef.current = null;
      fitRef.current = null;
      linkRef.current = null;
      observer.disconnect();
      cancelAnimationFrame(raf);
      input.dispose();
      resizeSub.dispose();
      linked.dispose();
      unhold();
      term.dispose();
    };
  }, [id, runtime, kit]);

  useEffect(() => {
    visibleRef.current = visible;
    if (!visible) {
      wasHiddenRef.current = true;
      return;
    }
    const returning = wasHiddenRef.current;
    wasHiddenRef.current = false;
    // Back on screen: a re-attach the page coming back asked for while it was off screen.
    linkRef.current?.shown();
    // The pane just became visible; measurements were 0 while hidden.
    // When returning to view at the same size, fit() skips onResize, so
    // re-assert our current grid size in case another pane resized the PTY.
    const raf = requestAnimationFrame(() => {
      const term = termRef.current;
      const cols = term?.cols;
      const rows = term?.rows;
      fitRef.current?.fit();
      if (returning && term && term.cols === cols && term.rows === rows) {
        linkRef.current?.resize(term.cols, term.rows);
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [visible]);

  useEffect(() => {
    paneTreeVisibleRef.current = paneTreeVisible;
    linkRef.current?.setInputVisible(visible && paneTreeVisible);
  }, [visible, paneTreeVisible]);

  // Honor a one-shot focus request once xterm is mounted and on screen, without
  // ever stealing focus from overlays, other controls, touch devices, or hidden panes.
  useEffect(() => {
    if (focusToken === undefined) return;
    const term = termRef.current;
    if (!term) return;
    if (handledFocusRef.current?.token === focusToken && handledFocusRef.current.term === term) return;
    handledFocusRef.current = { term, token: focusToken };
    const tracker = preMountInputRef.current;
    const preMountRecord = tracker?.take() ?? null;
    onFocusHandledRef.current?.(focusToken);
    if (tracker?.isCancelled()) return;
    if (!visible || !paneTreeVisible) return;
    if (!canClaimTerminalFocus(containerRef.current)) return;
    linkRef.current?.applyPreMountInput(preMountRecord);
    term.focus();
  }, [id, runtime, kit, visible, paneTreeVisible, focusToken]);

  const note =
    machineAway && link !== "attached"
      ? tr("the device is offline — terminals need it")
      : link === "reconnecting"
        ? tr("reconnecting…")
        : link === "gone"
          ? tr("terminal not found")
          : null;

  return (
    // The padding lives on the wrapper: FitAddon sizes rows from the mount
    // element's full height, so padding there would overcount by a row and
    // clip the bottom line.
    <div
      data-terminal-pane={id}
      data-visible={visible ? "true" : "false"}
      className={visible ? "relative h-full w-full bg-[#0f1115] p-1.5" : "hidden"}
    >
      <div ref={containerRef} className="h-full w-full" />
      {note && (
        // Hard-coded colors, like the theme above: this badge sits on the
        // terminal, which is dark in both app themes.
        <div className="pointer-events-none absolute right-3 top-2 flex items-center gap-1.5 border border-[#5c6470] bg-[#0f1115] px-1.5 py-0.5 font-mono text-2xs text-[#a4abb5]">
          {/* "gone" is a settled fact and sits still; "reconnecting" is work in
              progress, so it gets the 1 Hz heartbeat instead of an always-on
              CSS pulse — a terminal left open on a flapping link would
              otherwise repaint the whole screen at the refresh rate all day. */}
          {link === "gone" ? (
            <span data-shape="dot" className="size-1.5 rounded-full bg-[#ff5c50]" />
          ) : (
            <LiveDot className="bg-[#f5b031]" />
          )}
          {note}
        </div>
      )}
    </div>
  );
}

let cachedPane: { default: ComponentType<XtermPaneProps> } | null = null;

/**
 * Load only `./xterm-kit` (bundled into `vendor-xterm`) on demand so the
 * dynamically imported chunk keeps its content hash across app deployments.
 */
const loadPane = (): Promise<{ default: ComponentType<XtermPaneProps> }> =>
  cachedPane
    ? Promise.resolve(cachedPane)
    : import("./xterm-kit").then((kit) => {
        cachedPane = {
          default: function LoadedXtermPane(props: XtermPaneProps) {
            return <XtermCanvas {...props} kit={kit} />;
          },
        };
        return cachedPane;
      });

export function XtermPane(props: XtermPaneProps) {
  const { t } = useTranslation();
  return <LazyChunk load={loadPane} errorLabel={t("the terminal could not be loaded")} props={props} />;
}
