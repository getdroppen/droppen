/**
 * The re-attach policy for a terminal socket, kept apart from the pane so it
 * can be reasoned about (and tested) without a DOM.
 *
 * Terminals now outlive the server process, so a dropped socket almost always
 * means "the server is restarting", not "this terminal is gone". The pane keeps
 * retrying until the server says otherwise — the one thing it treats as final
 * is the `[terminal not found]` note the attach route sends for an unknown id
 * (`crates/droppen-server/src/terminals/routes.rs`).
 */
import type { Terminal } from "@xterm/xterm";
import { jitteredBackoff } from "@/lib/backoff";

/** First retry lands inside a second; a server restart is usually done by then. */
export const RECONNECT_BASE_MS = 1_000;
/** Ceiling, so a long outage settles into a slow poll instead of a hot loop. */
export const RECONNECT_MAX_MS = 10_000;
/**
 * How long an attach has to hold before the backoff is forgiven. Without this a
 * server that accepts the socket and drops it right back — restarting, or up but
 * refusing — would reset the backoff on every open and hammer it once a second.
 */
export const RECONNECT_STABLE_MS = 3_000;

/**
 * Backoff for the given retry (0 = the first one after a working attach).
 *
 * Jitter only ever shortens the wait — half the capped delay to all of it — so
 * the ceiling stays honest while a screenful of panes that dropped together
 * stops re-attaching in lockstep.
 */
export function reconnectDelay(attempt: number, random: () => number = Math.random): number {
  return jitteredBackoff(attempt, RECONNECT_BASE_MS, RECONNECT_MAX_MS, random);
}

const TERMINAL_GONE_NOTE = "[terminal not found]";

/**
 * Whether this frame is the server refusing the attach because the terminal is
 * gone. Only ever asked of a connection's *first* frame: further along it is
 * ordinary pty output, where the same text could just be something the shell
 * printed.
 */
export function isTerminalGoneFrame(text: string): boolean {
  return text.trim() === TERMINAL_GONE_NOTE;
}

/** What the pane sends the pty ({@link terminalInput}). */
export interface TerminalInput {
  /** Whether the terminal exposes xterm's user-input signal to separate user input from replay query answers. */
  readonly supportsUserInputSignal: boolean;
  /** Write the attach replay into the terminal; its query answers are not sent. */
  writeReplay(text: string, onDone?: () => void): void;
  dispose(): void;
}

type XtermCoreUserInput = {
  _core?: {
    coreService?: {
      onUserInput?: (listener: () => void) => { dispose(): void };
    };
  };
};

type ReplayTerminal = Pick<Terminal, "onData" | "write"> & XtermCoreUserInput;

/**
 * Send what the terminal produces, keys and its answers to queries alike,
 * except its answers to the attach replay.
 *
 * The replay is output the screen already showed. The programs that asked for
 * the cursor position, the device attributes or the colours in it got their
 * answers when it was new; parsing it again, the terminal answers them all a
 * second time, and that would reach whatever runs now as typed text (zsh:
 * `command not found: 2RR0`).
 *
 * User input (keys, paste, IME) is distinguished via xterm's `onUserInput`
 * signal (which fires synchronously before `onData` only when
 * `triggerDataEvent(..., wasUserInput = true)` runs, never for parser query
 * answers) and passed with `isUserInput = true` so the initial-connect buffer
 * and partial-command guard can protect commands without blocking terminal
 * query responses. When that signal is unavailable, `supportsUserInputSignal`
 * is `false` so callers disable early buffering and fall back to the
 * partial-command guard while keeping all replay-window data suppressed.
 */
export function terminalInput(
  term: ReplayTerminal,
  send: (data: string, isUserInput: boolean) => void,
): TerminalInput {
  let replays = 0;
  let disposed = false;
  let pendingUserInput = false;

  const onUserInput = term._core?.coreService?.onUserInput;
  const supportsUserInputSignal = typeof onUserInput === "function";
  const userInputSub = supportsUserInputSignal
    ? onUserInput(() => {
        pendingUserInput = true;
        queueMicrotask(() => {
          pendingUserInput = false;
        });
      })
    : null;

  const data = term.onData((text) => {
    const fromUser = pendingUserInput;
    pendingUserInput = false;
    if (disposed) return;
    if (replays > 0) {
      if (fromUser) send(text, true);
      return;
    }
    send(text, supportsUserInputSignal ? fromUser : true);
  });

  return {
    supportsUserInputSignal,
    writeReplay(text, onDone) {
      replays += 1;
      term.write(text, () => {
        replays = Math.max(0, replays - 1);
        if (!disposed) onDone?.();
      });
    },
    dispose() {
      disposed = true;
      data.dispose();
      userInputSub?.dispose();
    },
  };
}
