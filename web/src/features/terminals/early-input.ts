/**
 * Initial-connect keystroke buffering, pre-mount page key tracking, and
 * partial-command / residual-line suppression for a terminal pane, kept apart
 * from socket lifecycle so both can be reasoned about independently.
 *
 * Core invariant: input typed while a terminal is opening or reconnecting is
 * delivered whole or not at all, and never spliced onto an unfinished or
 * unconfirmed line on the shell.
 *
 * 1. Keys dropped while disconnected or pre-mount never clear by pausing
 *    offline. Once attached and replay finishes, a {@link PARTIAL_COMMAND_IDLE_MS}
 *    pause clears suppression, measured from the later of attach-replay
 *    completion and the last dropped key (or from attach-replay completion
 *    alone when residual-line suppression was entered with no dropped keys).
 * 2. Residual-line suppression (shell may still hold a partial line or recent
 *    writes may have been lost) is entered when:
 *    (a) a disconnect occurs within {@link RECENT_SEND_DISCONNECT_MS} of the
 *        last sent user input (on either clock, or if either clock moved back)
 *        or with no live terminal output received since that send;
 *    (b) user input is dropped while disconnected after sending a half-line;
 *    (c) {@link EarlyInputGate.applyPreMount} runs while the last sent user
 *        input stopped mid-line.
 * 3. While in residual-line suppression: Enter stays dropped and does not
 *    clear; Ctrl-C stays dropped while disconnected and sends + clears once
 *    attached; a {@link PARTIAL_COMMAND_IDLE_MS} attached pause clears. Replay
 *    and subsequent output never clear it; disconnecting again keeps it;
 *    repeated `onDisconnect` calls are idempotent. Nothing is auto-sent.
 * 4. Outside residual-line suppression (initial connect up to
 *    {@link EARLY_INPUT_MAX_BYTES} / {@link EARLY_INPUT_MAX_AGE_MS}, or
 *    reconnect after a confirmed finished line), Enter or Ctrl-C ends and
 *    clears the dropped line.
 * 5. Only sends while attached with an OPEN socket count as sent; mouse
 *    reports and terminal query answers (`isUserInput = false`) never count as
 *    user input. On a direct socket without app-level heartbeats, a drop
 *    detected late after delayed stale echo cannot be distinguished without
 *    server-side input acknowledgments.
 */

import { hasBlockingOverlay, isMacPlatform } from "@/features/terminals/focus";

/** Maximum UTF-8 bytes held during the initial connect before discarding the whole buffer. */
export const EARLY_INPUT_MAX_BYTES = 4_096;

/** Maximum wall-clock age (from the first buffered keystroke) before discarding the whole buffer. */
export const EARLY_INPUT_MAX_AGE_MS = 5_000;

/** Typing pause duration that clears partial-command and residual-line suppression once attached. */
export const PARTIAL_COMMAND_IDLE_MS = 1_000;

/**
 * Window after the last sent user input during which a disconnect enters
 * residual-line suppression even if terminal output arrived in between.
 * Tunneled paths probe every 5 s and declare a silent peer down after 10 s
 * (up to 15 s after the last received frame); 30 s adds margin so recent keys
 * lost into a half-open connection cannot cause spliced commands on reconnect.
 */
export const RECENT_SEND_DISCONNECT_MS = 30_000;

const utf8Encoder = new TextEncoder();

const SGR_MOUSE_BODY = /^\[<\d+;\d+;\d+[Mm]$/;

function isMouseReport(data: string): boolean {
  if (data.charCodeAt(0) !== 0x1b) return false;
  // Legacy X10 / VT200 mouse report: ESC [ M + 3 payload characters.
  if (data.length === 6 && data.charCodeAt(1) === 0x5b && data.charCodeAt(2) === 0x4d) {
    return true;
  }
  // SGR mouse report: ESC [ < button ; col ; row M|m.
  return SGR_MOUSE_BODY.test(data.slice(1));
}

function isMultiCharWithLineBreak(data: string): boolean {
  return data.length > 1 && (data.includes("\r") || data.includes("\n"));
}

function endsWithCommandTerminator(data: string): boolean {
  if (data.length === 0) return false;
  const last = data.charCodeAt(data.length - 1);
  // Ctrl-C (ETX, \x03) always ends the line.
  if (last === 0x03) return true;
  // CR (\r) or LF (\n), except Alt+Enter (ESC \r / ESC \n) which inserts a newline without submitting.
  if (last === 0x0d || last === 0x0a) {
    return !(data.length >= 2 && data.charCodeAt(data.length - 2) === 0x1b);
  }
  return false;
}

export interface PreMountInputRecord {
  /** Monotonic timestamp (`performance.now`) of the last input-producing key. */
  readonly lastMono: number;
  /** Wall-clock timestamp (`Date.now`) of the last input-producing key. */
  readonly lastWall: number;
  /** Whether the last input-producing key ended the line (Enter or Ctrl-C). */
  readonly ended: boolean;
}

export interface PreMountKeyEvent {
  readonly key: string;
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly altKey: boolean;
  readonly shiftKey: boolean;
  readonly defaultPrevented?: boolean;
  readonly isComposing?: boolean;
  readonly keyCode?: number;
}

export type PreMountKeyKind = "none" | "input" | "terminator";

/**
 * Classify a page-level `keydown` event fired while a terminal is being
 * created or lazily loaded.
 *
 * Only input-producing keys count (printable characters, Enter, Backspace,
 * Delete, Ctrl-C, IME/dead keys); standalone modifiers, page/browser shortcuts,
 * navigation keys, and already-handled (`defaultPrevented`) events return
 * `"none"`. No typed text is stored.
 */
export function classifyPreMountKey(event: PreMountKeyEvent, isMac = isMacPlatform()): PreMountKeyKind {
  if (event.defaultPrevented || event.metaKey) return "none";

  // Ctrl combinations (excluding AltGr, which sets both ctrlKey and altKey).
  if (event.ctrlKey && !event.altKey) {
    if (!event.shiftKey && (event.key === "c" || event.key === "C")) {
      return "terminator";
    }
    return "none";
  }

  // Alt combinations (excluding AltGr).
  if (event.altKey && !event.ctrlKey) {
    // Alt+Enter inserts a newline without submitting (matching `endsWithCommandTerminator`).
    if (event.key === "Enter") return "input";
    // On macOS, Option+key produces printable characters (~, |, @, {, …) and Dead keys.
    if (isMac && (event.key === "Dead" || [...event.key].length === 1)) return "input";
    return "none";
  }

  // AltGr (ctrlKey && altKey on European layouts): single printable characters only.
  if (event.ctrlKey && event.altKey) {
    return [...event.key].length === 1 ? "input" : "none";
  }

  // IME composition / dead keys indicate active typing, never a completed line.
  if (event.isComposing || event.key === "Process" || event.key === "Dead" || event.keyCode === 229) {
    return "input";
  }

  if (event.key === "Enter") return "terminator";
  if (event.key === "Backspace" || event.key === "Delete") return "input";
  if ([...event.key].length === 1) return "input";

  return "none";
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as {
    nodeType?: number;
    tagName?: string;
    isContentEditable?: boolean;
    getAttribute?: (name: string) => string | null;
    closest?: (selector: string) => unknown;
  };
  if (el.nodeType !== 1) return false;
  const tag = el.tagName?.toUpperCase();
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  if (el.isContentEditable === true) return true;
  const role = el.getAttribute?.("role");
  if (role === "textbox" || role === "searchbox" || role === "combobox") return true;
  if (
    typeof el.closest === "function" &&
    el.closest('[contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"]')
  ) {
    return true;
  }
  return false;
}

function isPageRoot(el: Element | null, doc: Pick<Document, "body" | "documentElement">): boolean {
  return !el || el === doc.body || el === doc.documentElement;
}

export interface PreMountInputTracker {
  /**
   * Stop listening and return the frozen pre-mount record (if any).
   * Idempotent so React StrictMode remounts see the same snapshot while
   * listeners remain detached after the first call.
   */
  take(): PreMountInputRecord | null;
  /** Stop listening and discard any recorded pre-mount state. */
  cancel(): void;
  /**
   * Whether this tracker was cancelled (e.g. focus moved into another input or
   * the user navigated away / picked another terminal), in which case the new
   * terminal should not automatically claim keyboard focus.
   */
  isCancelled(): boolean;
}

export interface PreMountInputTrackerOptions {
  window?: Pick<Window, "addEventListener" | "removeEventListener">;
  document?: Pick<
    Document,
    | "activeElement"
    | "body"
    | "documentElement"
    | "visibilityState"
    | "addEventListener"
    | "removeEventListener"
    | "querySelectorAll"
  >;
  hasBlockingOverlay?: () => boolean;
  isMac?: boolean;
  now?: () => number;
  wall?: () => number;
}

/**
 * Watch for input-producing keystrokes typed on the page root between clicking
 * "+" (or selecting a terminal) and the terminal pane taking focus.
 *
 * Records only the timestamp of the last input key and whether the line ended
 * with Enter or Ctrl-C — never the key text — and never prevents default
 * behavior or interferes with shortcuts. Automatically cancels if focus moves
 * into another input control.
 */
export function createPreMountInputTracker(
  options: PreMountInputTrackerOptions = {},
): PreMountInputTracker {
  const win = options.window ?? (typeof window !== "undefined" ? window : undefined);
  const doc = options.document ?? (typeof document !== "undefined" ? document : undefined);
  const now = options.now ?? (() => performance.now());
  const wall = options.wall ?? Date.now;
  const isMac = options.isMac ?? isMacPlatform();
  const blocked = options.hasBlockingOverlay ?? (() => hasBlockingOverlay(doc as Document | undefined));

  let record: PreMountInputRecord | null = null;
  let cancelled = false;
  let active = Boolean(win && doc);

  const detach = () => {
    if (!active) return;
    active = false;
    win?.removeEventListener("keydown", onKeyDown);
    doc?.removeEventListener("focusin", onFocusIn, true);
  };

  const cancel = () => {
    cancelled = true;
    record = null;
    detach();
  };

  const onFocusIn = (event: Event) => {
    if (!active) return;
    if (isEditableTarget(event.target)) {
      cancel();
    }
  };

  const onKeyDown = (event: Event) => {
    if (!active || !doc) return;
    const keyEvent = event as KeyboardEvent;
    if (isEditableTarget(keyEvent.target) || isEditableTarget(doc.activeElement)) {
      cancel();
      return;
    }
    if (doc.visibilityState === "hidden" || blocked()) return;
    if (!isPageRoot(doc.activeElement, doc)) return;

    const kind = classifyPreMountKey(keyEvent, isMac);
    if (kind === "none") return;

    record = {
      lastMono: now(),
      lastWall: wall(),
      ended: kind === "terminator",
    };
  };

  if (active && doc) {
    if (isEditableTarget(doc.activeElement)) {
      cancelled = true;
      active = false;
    } else {
      win!.addEventListener("keydown", onKeyDown);
      doc.addEventListener("focusin", onFocusIn, true);
    }
  }

  return {
    take() {
      detach();
      return record;
    },
    cancel,
    isCancelled() {
      return cancelled;
    },
  };
}

export interface EarlyInputGateOptions {
  /** Whether early buffering is allowed (false when xterm cannot distinguish user input from query answers). */
  canBuffer?: boolean;
  /** Whether the pane is currently visible for early input. */
  visible?: boolean;
  /** Whether the browser tab is currently in the foreground. */
  foreground?: boolean;
  /** Monotonic clock for typing-pause checks (default `performance.now`). */
  now?: () => number;
  /** Wall clock for 5 s buffer expiry and sleep detection (default `Date.now`). */
  wall?: () => number;
}

export interface EarlyInputGate {
  /**
   * Handle one piece of terminal output (`onData`).
   * Returns `"send"` if the caller should send `data` now, or `"drop"` if it
   * was buffered or suppressed.
   */
  receive(data: string, attached: boolean, isUserInput: boolean): "send" | "drop";
  /**
   * Called when an attach finishes parsing its replay.
   * Records the attach-replay completion timestamp, closes the initial-connect
   * buffering window permanently, and returns any buffered initial-connect
   * string to flush once (or `null`).
   */
  takeFlush(): string | null;
  /**
   * Called when live terminal output (non-empty, post-replay) arrives on the
   * attached socket. Clears the unconfirmed-send flag without clearing
   * partial-command or residual-line suppression.
   */
  onTerminalOutput(): void;
  /**
   * Called when the active socket disconnects or is dropped for a redial.
   * Clears the attach-replay anchor and enters residual-line suppression if
   * user input was sent recently (within {@link RECENT_SEND_DISCONNECT_MS} on
   * either clock, or if either clock moved back) or without subsequent
   * terminal output. Idempotent on repeated calls.
   */
  onDisconnect(): void;
  /**
   * Called when the first dial fails, times out, is replaced by a redial, or
   * the terminal is gone. Closes initial buffering permanently; if anything
   * was buffered, enters the partial-command state.
   */
  failInitialDial(): void;
  /**
   * Update pane visibility (`visible && paneTreeVisible`). Hiding clears any
   * buffered keys (entering partial-command state if non-empty); showing
   * re-opens an empty buffer if still on the initial dial.
   */
  setVisible(next: boolean): void;
  /**
   * Update page foreground state (`document.visibilityState !== "hidden"`).
   * Going to background clears any buffered keys (entering partial-command
   * state if non-empty).
   */
  setForeground(next: boolean): void;
  /**
   * Seed partial-command state from keys typed on the page before the terminal
   * pane took over: unfinished input within {@link PARTIAL_COMMAND_IDLE_MS}
   * enters partial-command suppression anchored at `record.lastMono`/`lastWall`;
   * ended input or input older than {@link PARTIAL_COMMAND_IDLE_MS} starts clean.
   */
  applyPreMount(record: PreMountInputRecord | null): void;
  /** Dispose / unmount: clear buffered keys without flushing. */
  dispose(): void;
}

export function createEarlyInputGate({
  canBuffer = true,
  visible = true,
  foreground = true,
  now = () => performance.now(),
  wall = Date.now,
}: EarlyInputGateOptions = {}): EarlyInputGate {
  /** Still on the pane's very first dial (never attached, never failed/redialed/overflowed/expired/rejected). */
  let initialDial = true;
  let paneVisible = visible;
  let pageForeground = foreground;

  let buffer: string[] = [];
  let bufferedBytes = 0;
  let firstBufferedWall: number | null = null;
  let lastBufferedMono: number | null = null;
  let lastBufferedWall: number | null = null;

  /** True after any user input was dropped (or on unconfirmed disconnect) until cleared. */
  let partial = false;
  /** True when the shell may hold an unfinished or unconfirmed line across disconnect or pre-mount gap. */
  let residualLine = false;
  /** Whether the last user input actually sent to the shell stopped mid-line (no trailing Enter or Ctrl-C). */
  let sentMidLine = false;
  /** Timestamps of the last user input actually sent to the shell (null until first user send). */
  let lastSentMono: number | null = null;
  let lastSentWall: number | null = null;
  /** True after a user send until non-empty live terminal output arrives on the attached socket. */
  let unackedUserSend = false;
  let lastDroppedMono: number | null = null;
  let lastDroppedWall: number | null = null;
  let lastAttachedMono: number | null = null;
  let lastAttachedWall: number | null = null;

  const isExpired = (w: number): boolean =>
    firstBufferedWall !== null && (w < firstBufferedWall || w - firstBufferedWall >= EARLY_INPUT_MAX_AGE_MS);

  /**
   * Whether the last sent user input was recent enough (or either clock moved
   * backward) that a disconnect must conservatively enter residual-line state.
   */
  const isRecentlySent = (m: number, w: number): boolean =>
    lastSentMono !== null &&
    lastSentWall !== null &&
    (m - lastSentMono < RECENT_SEND_DISCONNECT_MS || w - lastSentWall < RECENT_SEND_DISCONNECT_MS);

  /**
   * Whether the 1 s attached idle window has elapsed. Always anchored to the
   * later of attach-replay completion and the last dropped key — or to
   * attach-replay completion alone when residual-line suppression was entered
   * directly on disconnect with zero dropped keys.
   */
  const isIdlePast = (m: number, w: number): boolean => {
    let anchorMono: number | null = null;
    let anchorWall: number | null = null;
    if (lastDroppedMono !== null && lastDroppedWall !== null) {
      anchorMono = lastAttachedMono !== null ? Math.max(lastDroppedMono, lastAttachedMono) : lastDroppedMono;
      anchorWall = lastAttachedWall !== null ? Math.max(lastDroppedWall, lastAttachedWall) : lastDroppedWall;
    } else if (lastAttachedMono !== null && lastAttachedWall !== null) {
      anchorMono = lastAttachedMono;
      anchorWall = lastAttachedWall;
    }
    if (anchorMono === null || anchorWall === null) return false;
    return m - anchorMono >= PARTIAL_COMMAND_IDLE_MS || w - anchorWall >= PARTIAL_COMMAND_IDLE_MS;
  };

  const recordUserSend = (data: string, m: number, w: number) => {
    sentMidLine = !endsWithCommandTerminator(data);
    lastSentMono = m;
    lastSentWall = w;
    unackedUserSend = true;
  };

  const clearBuffer = () => {
    buffer = [];
    bufferedBytes = 0;
    firstBufferedWall = null;
    lastBufferedMono = null;
    lastBufferedWall = null;
  };

  const markPartial = (mono: number, w: number) => {
    partial = true;
    lastDroppedMono = mono;
    lastDroppedWall = w;
  };

  const clearPartial = () => {
    partial = false;
    residualLine = false;
    lastDroppedMono = null;
    lastDroppedWall = null;
  };

  /**
   * Discard buffered keys; if non-empty and not already ended by Enter or
   * Ctrl-C, anchor partial-command state to the last buffered keystroke.
   */
  const discardBuffered = () => {
    if (buffer.length === 0) return;
    const ended = endsWithCommandTerminator(buffer[buffer.length - 1]!);
    const mono = lastBufferedMono ?? now();
    const w = lastBufferedWall ?? wall();
    clearBuffer();
    if (!ended) markPartial(mono, w);
  };

  const maybeExpire = (w: number) => {
    if (buffer.length > 0 && isExpired(w)) {
      initialDial = false;
      discardBuffered();
    }
  };

  return {
    receive(data, attached, isUserInput) {
      if (data.length === 0) return "drop";

      // Terminal query answers and mouse reports never enter the early buffer or
      // partial-command guard, and never reset the idle timer.
      if (!isUserInput || isMouseReport(data)) {
        return attached ? "send" : "drop";
      }

      const m = now();
      const w = wall();

      if (attached) {
        if (residualLine) {
          if (data === "\x03") {
            clearPartial();
            recordUserSend(data, m, w);
            return "send";
          }
          if (isIdlePast(m, w)) {
            clearPartial();
            recordUserSend(data, m, w);
            return "send";
          }
          markPartial(m, w);
          return "drop";
        }
        if (!partial) {
          recordUserSend(data, m, w);
          return "send";
        }
        if (isIdlePast(m, w)) {
          clearPartial();
          recordUserSend(data, m, w);
          return "send";
        }
        if (endsWithCommandTerminator(data)) {
          clearPartial();
        } else {
          markPartial(m, w);
        }
        return "drop";
      }

      // Not attached yet (initial dial, reconnect, or mid-replay).
      // Pausing offline never clears partial-command or residual-line suppression.
      maybeExpire(w);

      if (residualLine) {
        markPartial(m, w);
        return "drop";
      }

      if (partial) {
        if (sentMidLine) {
          residualLine = true;
          markPartial(m, w);
          return "drop";
        }
        if (endsWithCommandTerminator(data)) {
          clearPartial();
        } else {
          markPartial(m, w);
        }
        return "drop";
      }

      // Multi-char input containing CR/LF before attach (unbracketed paste risk): discard whole and enter partial state.
      if (isMultiCharWithLineBreak(data)) {
        initialDial = false;
        clearBuffer();
        if (sentMidLine) residualLine = true;
        markPartial(m, w);
        return "drop";
      }

      // Buffering is only allowed on an active, visible, foreground initial dial with xterm's user-input signal.
      if (!canBuffer || !initialDial || !paneVisible || !pageForeground) {
        clearBuffer();
        if (sentMidLine) {
          residualLine = true;
          markPartial(m, w);
          return "drop";
        }
        if (endsWithCommandTerminator(data)) {
          clearPartial();
        } else {
          markPartial(m, w);
        }
        return "drop";
      }

      const bytes = utf8Encoder.encode(data).byteLength;
      if (bufferedBytes + bytes > EARLY_INPUT_MAX_BYTES) {
        initialDial = false;
        clearBuffer();
        markPartial(m, w);
        return "drop";
      }

      if (buffer.length === 0) firstBufferedWall = w;
      buffer.push(data);
      bufferedBytes += bytes;
      lastBufferedMono = m;
      lastBufferedWall = w;
      return "drop";
    },

    takeFlush() {
      initialDial = false;
      const m = now();
      const w = wall();
      lastAttachedMono = m;
      lastAttachedWall = w;
      maybeExpire(w);
      if (buffer.length === 0) return null;
      if (!canBuffer || !paneVisible || !pageForeground) {
        discardBuffered();
        return null;
      }
      const joined = buffer.join("");
      clearBuffer();
      recordUserSend(joined, m, w);
      return joined;
    },

    onTerminalOutput() {
      unackedUserSend = false;
    },

    onDisconnect() {
      lastAttachedMono = null;
      lastAttachedWall = null;
      if (lastSentMono === null || lastSentWall === null) return;
      const m = now();
      const w = wall();
      if (unackedUserSend || isRecentlySent(m, w)) {
        unackedUserSend = false;
        residualLine = true;
        partial = true;
      }
    },

    failInitialDial() {
      initialDial = false;
      discardBuffered();
    },

    setVisible(next) {
      if (next === paneVisible) return;
      paneVisible = next;
      if (!next) discardBuffered();
    },

    setForeground(next) {
      if (next === pageForeground) return;
      pageForeground = next;
      if (!next) discardBuffered();
    },

    applyPreMount(record) {
      if (!record) return;
      if (record.ended && !sentMidLine) return;
      if (lastAttachedMono !== null && lastAttachedWall !== null) {
        const m = now();
        const w = wall();
        const anchorMono = Math.max(record.lastMono, lastAttachedMono);
        const anchorWall = Math.max(record.lastWall, lastAttachedWall);
        if (m - anchorMono >= PARTIAL_COMMAND_IDLE_MS || w - anchorWall >= PARTIAL_COMMAND_IDLE_MS) {
          return;
        }
      }
      if (sentMidLine) residualLine = true;
      if (partial && lastDroppedMono !== null && lastDroppedWall !== null) {
        markPartial(Math.max(lastDroppedMono, record.lastMono), Math.max(lastDroppedWall, record.lastWall));
      } else {
        markPartial(record.lastMono, record.lastWall);
      }
    },

    dispose() {
      initialDial = false;
      sentMidLine = false;
      lastSentMono = null;
      lastSentWall = null;
      unackedUserSend = false;
      lastAttachedMono = null;
      lastAttachedWall = null;
      clearBuffer();
      clearPartial();
    },
  };
}
