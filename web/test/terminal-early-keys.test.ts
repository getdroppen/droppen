// Early keystrokes typed into a newly opened terminal before its first attach
// finishes parsing the server's replay:
// - Core invariant: input typed before attach is delivered whole or not at all.
// - Kept in order during the initial dial (including while the initial replay
//   is being parsed) and flushed once the replay finishes.
// - Terminal query answers produced by parsing the replay stay dropped; live
//   query answers after attach are unaffected even during partial-command suppression.
// - Never buffered or flushed on reconnect, after any first-dial failure, when
//   the terminal is gone, when hidden/backgrounded/unmounted, after 5 s wall
//   age, on multi-line paste, when exceeding 4 KiB, or without xterm's
//   user-input signal.
// - Whenever user input is dropped, partial-command suppression continues to
//   drop user input after attach until Enter / Ctrl-C (dropped too) or a 1 s pause.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { Terminal } from "@xterm/xterm/lib/xterm.mjs";
import {
  classifyPreMountKey,
  createEarlyInputGate,
  createPreMountInputTracker,
} from "../src/features/terminals/early-input.js";
import { terminalInput } from "../src/features/terminals/reconnect.js";
import {
  ATTACH_MS,
  EARLY_INPUT_MAX_AGE_MS,
  EARLY_INPUT_MAX_BYTES,
  linkTerminal,
  PARTIAL_COMMAND_IDLE_MS,
  RECENT_SEND_DISCONNECT_MS,
  type LinkState,
} from "../src/features/terminals/xterm-pane.js";
import type { SocketLike } from "../src/lib/transport/types.js";

class FakeSocket implements SocketLike {
  readyState = 0;
  binaryType = "blob";
  sent: string[] = [];
  closed = false;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;
  send(data: string) {
    this.sent.push(data);
  }
  close() {
    this.closed = true;
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  frame(data: string) {
    this.onmessage?.({ data });
  }
  drop() {
    this.readyState = 3;
    this.onclose?.({});
  }
  keys(): string[] {
    return this.sent
      .map((m) => JSON.parse(m) as { type: string; data?: string })
      .flatMap((m) => (m.type === "input" && typeof m.data === "string" ? [m.data] : []));
  }
}

const settle = () => new Promise<void>((done) => setImmediate(done));

type Ticket = { grant: () => void; refuse: () => void };

/** Ensure `term.paste()` can run headless in Node without opening a DOM container. */
function enableHeadlessPaste(term: Terminal): void {
  const core = term as unknown as { _core?: { textarea?: { value: string } } };
  if (core._core && !core._core.textarea) core._core.textarea = { value: "" };
}

/**
 * Wire a real xterm `Terminal` through `terminalInput` and `linkTerminal` the
 * exact way `XtermCanvas` does, with controllable replay completion, clocks,
 * visibility, and foreground state.
 */
function setupRealTerminal(
  t: TestContext,
  opts: {
    tickets?: "held";
    visible?: boolean;
    tunneled?: boolean;
    throwOnOpen?: boolean;
    holdReplay?: boolean;
    useTimers?: boolean;
  } = {},
) {
  t.mock.timers.reset();
  if (opts.useTimers) {
    t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  }
  const term = new Terminal({ cols: 80, rows: 24 });
  enableHeadlessPaste(term);
  const sockets: FakeSocket[] = [];
  const states: LinkState[] = [];
  const tickets: Ticket[] = [];
  const pendingReplays: Array<() => void> = [];
  let visible = opts.visible ?? true;
  let staleFn: ((batch?: number) => void) | undefined;
  let foregroundFn: ((isForeground: boolean) => void) | undefined;
  let throwOpen = opts.throwOnOpen ?? false;
  const clock = { now: 0, wall: 1_000_000 };

  const input = terminalInput(term, (data, isUserInput) => link.input(data, isUserInput));
  const link = linkTerminal({
    id: "t-early",
    transport: () => ({
      tunneled: opts.tunneled,
      socketUrl: (path: string) =>
        opts.tickets === "held"
          ? new Promise<string>((resolve, reject) => {
              tickets.push({
                grant: () => resolve(`ws://machine.test${path}`),
                refuse: () => reject(new Error("ticket refused")),
              });
            })
          : Promise.resolve(`ws://machine.test${path}`),
      openSocket: () => {
        if (throwOpen) {
          throwOpen = false;
          throw new Error("socket unavailable");
        }
        const ws = new FakeSocket();
        sockets.push(ws);
        return ws;
      },
    }),
    screen: {
      cols: term.cols,
      rows: term.rows,
      reset: () => term.reset(),
      write: (data: string) => term.write(data),
      writeReplay: (data: string, onDone: () => void) => {
        if (opts.holdReplay) {
          const origWrite = term.write.bind(term);
          term.write = ((chunk: string | Uint8Array, cb?: () => void) => {
            pendingReplays.push(() => {
              term.write = origWrite;
              origWrite(chunk, cb);
            });
          }) as typeof term.write;
          input.writeReplay(data, onDone);
          term.write = origWrite;
          return;
        }
        input.writeReplay(data, onDone);
      },
    },
    setLink: (state) => void states.push(state),
    failed: () => undefined,
    visible: () => visible,
    canBufferEarlyInput: input.supportsUserInputSignal,
    stale: (fn) => {
      staleFn = fn;
      return () => undefined;
    },
    foreground: (fn) => {
      foregroundFn = fn;
      fn(true);
      return () => undefined;
    },
    now: () => clock.now,
    wall: () => clock.wall,
  });

  t.after(() => {
    input.dispose();
    link.dispose();
    term.dispose();
  });

  const flushTermWrites = () => new Promise<void>((done) => term.write("", done));

  return {
    term,
    input,
    link,
    sockets,
    states,
    tickets,
    pendingReplays,
    clock,
    hide() {
      visible = false;
      link.setInputVisible(false);
    },
    show() {
      visible = true;
      link.setInputVisible(true);
      link.shown();
    },
    setForeground(next: boolean) {
      foregroundFn?.(next);
    },
    resume: (batch?: number) => staleFn?.(batch),
    wait(ms: number) {
      clock.now += ms;
      clock.wall += ms;
      if (opts.useTimers) t.mock.timers.tick(ms);
    },
    flushTermWrites,
  };
}

test("typing before the first frame, single-line paste during replay, and typing after replay deliver one complete command in order", async (t) => {
  const ctx = setupRealTerminal(t, { tickets: "held", holdReplay: true });

  // 1. Before ticket & socket open: user starts typing immediately.
  ctx.term.input("echo ");
  ctx.term.input("one ");

  // 2. Ticket granted and socket opens, still no first frame: user keeps typing.
  ctx.tickets[0]!.grant();
  await settle();
  const ws = ctx.sockets[0]!;
  ws.open();
  ctx.term.input("two ");
  assert.deepEqual(ws.keys(), [], "nothing sent before the first attach replay finishes");

  // 3. First frame arrives; replay is now mid-parse.
  ws.frame("$ ");
  assert.equal(ctx.pendingReplays.length, 1);
  assert.deepEqual(ws.keys(), [], "still held while the replay is being parsed");

  // Single-line paste (no newline) during replay parsing is preserved in order.
  ctx.term.paste("three > out.txt");
  assert.deepEqual(ws.keys(), [], "mid-replay user input stays ordered behind pre-frame keys");

  // 4. Replay finishes parsing: buffered keys flush once, in order.
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();
  assert.deepEqual(ws.keys(), ["echo one two three > out.txt"], "early keys flush in one ordered frame");

  // 5. Typing Enter after attach sends normally without re-flushing earlier keys.
  ctx.term.input("\r");
  assert.deepEqual(ws.keys(), ["echo one two three > out.txt", "\r"], "early keys flushed once and never duplicated");
});

test("replay queries (CPR, DA1, DA2, OSC color, DECRQM) stay suppressed while user keys before and during replay are sent", async (t) => {
  const ctx = setupRealTerminal(t, { holdReplay: true });
  await settle();
  const ws = ctx.sockets[0]!;
  ws.open();

  ctx.term.input("echo ");
  ws.frame("$ vim\r\n\x1b[6n\x1b[c\x1b[>c\x1b]11;?\x07\x1b[?12$p");
  ctx.term.input("ok");
  ctx.term.input("\r");
  assert.deepEqual(ws.keys(), []);

  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();
  assert.deepEqual(ws.keys(), ["echo ok\r"], "only user keys reach the server; no replay query answers leak");

  // Live query after attach still gets answered normally.
  ws.frame("\x1b[H\x1b[6n");
  await ctx.flushTermWrites();
  assert.equal(ws.keys().at(-1), "\x1b[1;1R");
});

test("typing during an unheld async replay (no prior keys) preserves user keys and drops replay query answers", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const ws = ctx.sockets[0]!;
  ws.open();

  ws.frame("$ \x1b[6n\x1b[c\x1b[>c\x1b]11;?\x07\x1b[?12$p");
  ctx.term.input("echo mid-replay");
  ctx.term.input("\r");
  await ctx.flushTermWrites();
  assert.deepEqual(ws.keys(), ["echo mid-replay\r"]);
});

test("continuous typing across overflow, first-dial failure, or stale redial never sends a partial tail after attach", async (t) => {
  // 1. Overflow (> 4 KiB) + continuous typing across attach.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("a".repeat(EARLY_INPUT_MAX_BYTES + 1));
    ctx.wait(100);
    ctx.term.input("rm -rf ./build");
    ws.frame("$ ");
    await ctx.flushTermWrites();
    ctx.wait(100);
    ctx.term.input("/tmp");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), [], "overflowed command tail and its Enter are dropped");
    // Next command after Enter goes through cleanly.
    ctx.term.input("pwd");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), ["pwd", "\r"]);
  }

  // 2. First dial drops + continuous typing across retry attach.
  {
    const ctx = setupRealTerminal(t, { useTimers: true });
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    ctx.term.input("rm -rf ./bu");
    first.drop();
    ctx.wait(200);
    ctx.term.input("ild");
    ctx.wait(900);
    await settle();
    // Keep typing so the idle timer does not reach 1 s while the second socket attaches.
    ctx.term.input(" ");
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    ctx.wait(50);
    ctx.term.input("/tmp");
    ctx.term.input("\r");
    assert.deepEqual(first.keys(), []);
    assert.deepEqual(second.keys(), [], "tail after first-dial failure is dropped");
    ctx.term.input("ls");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), ["ls", "\r"]);
  }

  // 3. First dial replaced by stale redial + continuous typing across attach.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    ctx.term.input("echo one ");
    ctx.resume(1);
    await settle();
    ctx.wait(100);
    ctx.term.input("two ");
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    await ctx.flushTermWrites();
    ctx.wait(100);
    ctx.term.input("three");
    ctx.term.input("\r");
    assert.deepEqual(first.keys(), []);
    assert.deepEqual(second.keys(), [], "tail after stale redial is dropped");
    ctx.term.input("ok");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), ["ok", "\r"]);
  }
});

test("partial-command suppression clears on Enter, Ctrl-C, or a 1 s pause, and never blocks live terminal query answers", async (t) => {
  // 1. Clearing via 1 s typing pause (still dropped at 999 ms, sent at 1000 ms) + live query answer passes through.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("a".repeat(EARLY_INPUT_MAX_BYTES + 1));
    ws.frame("$ ");
    await ctx.flushTermWrites();

    // Live terminal query while in partial-command state must STILL be answered.
    ws.frame("\x1b[H\x1b[6n");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), ["\x1b[1;1R"], "terminal query answers bypass partial-command guard");

    // 999 ms is still inside the pause window: user input dropped and resets the idle timer.
    ctx.wait(PARTIAL_COMMAND_IDLE_MS - 1);
    ctx.term.input("still-partial");
    assert.deepEqual(ws.keys(), ["\x1b[1;1R"]);

    // Full 1000 ms pause clears partial-command state.
    ctx.wait(PARTIAL_COMMAND_IDLE_MS);
    ctx.term.input("fresh");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), ["\x1b[1;1R", "fresh", "\r"]);
  }

  // 2. Clearing via Ctrl-C (dropped too) lets the next command go out immediately.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("a".repeat(EARLY_INPUT_MAX_BYTES + 1));
    ws.frame("$ ");
    await ctx.flushTermWrites();

    ctx.term.input("abandoned");
    ctx.term.input("\x03"); // Ctrl-C is dropped and clears partial state
    assert.deepEqual(ws.keys(), []);

    ctx.term.input("echo ok");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), ["echo ok", "\r"]);
  }
});

test("first dial failures (ticket refused, openSocket throw, attach timeout) discard early keys", async (t) => {
  // 1. Ticket refused on first dial, then second dial attaches.
  {
    const ctx = setupRealTerminal(t, { tickets: "held", useTimers: true });
    ctx.term.input("echo should-drop-ticket");
    ctx.tickets[0]!.refuse();
    await settle();
    ctx.term.input(" during-backoff");
    ctx.wait(2_000);
    await settle();
    assert.equal(ctx.tickets.length, 2);
    ctx.tickets[1]!.grant();
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ws.frame("$ ");
    ctx.wait(50);
    assert.deepEqual(ws.keys(), []);
  }

  // 2. openSocket throws on first dial, then second dial attaches.
  {
    const ctx = setupRealTerminal(t, { throwOnOpen: true, useTimers: true });
    ctx.term.input("echo should-drop-open");
    await settle();
    ctx.wait(2_000);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ws.frame("$ ");
    ctx.wait(50);
    assert.deepEqual(ws.keys(), []);
  }

  // 3. First dial hits ATTACH_MS deadline without a first frame, then retry attaches.
  {
    const ctx = setupRealTerminal(t, { useTimers: true });
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    ctx.term.input("echo should-drop-timeout");
    ctx.wait(ATTACH_MS);
    ctx.wait(2_000);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    ctx.wait(50);
    assert.deepEqual(first.keys(), []);
    assert.deepEqual(second.keys(), []);
  }
});

test("reconnect drops keys typed before and during reconnect replay and suppresses the remaining tail after attach", async (t) => {
  const ctx = setupRealTerminal(t, { holdReplay: true });
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();

  ctx.term.input("live-before-drop\r");
  assert.deepEqual(first.keys(), ["live-before-drop\r"]);
  first.frame("live-before-drop\r\n$ ");
  await ctx.flushTermWrites();
  ctx.wait(RECENT_SEND_DISCONNECT_MS + 1_000);

  // Reconnect via stale resume while user is typing a command.
  ctx.resume(1);
  ctx.term.input("rm -rf ./bu");
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.wait(100);
  ctx.term.input("ild");
  second.frame("$ \x1b[6n");
  ctx.wait(100);
  ctx.term.input(" ");
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();

  // Immediately continuing to type after reconnect completes: tail is dropped until Enter.
  ctx.wait(100);
  ctx.term.input("/tmp");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), [], "neither reconnect keys nor the post-attach tail reach the shell");

  // Fresh command after Enter goes through normally.
  ctx.term.input("after-reconnect");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), ["after-reconnect", "\r"]);
});

test("hiding clears buffered keys, and re-showing during the initial dial re-opens an empty buffer", async (t) => {
  // 1. Hide with nothing typed -> show -> type full command across attach -> delivered whole.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.hide();
    ctx.show();
    ctx.term.input("echo one ");
    ws.frame("$ ");
    await ctx.flushTermWrites();
    ctx.term.input("two");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), ["echo one ", "two", "\r"]);
  }

  // 2. Mounted hidden -> shown before first frame -> buffers fresh command.
  {
    const ctx = setupRealTerminal(t, { visible: false });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.show();
    ctx.term.input("echo mount-hidden");
    ctx.term.input("\r");
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), ["echo mount-hidden\r"]);
  }

  // 3. Hide WITH buffered keys -> discards them & enters partial state; continuing right away drops the tail,
  //    then after Enter (or 1 s pause) a fresh command buffers cleanly during the same initial dial.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo abandoned ");
    ctx.hide();
    ctx.wait(100);
    ctx.show();
    // Tail of the abandoned command is dropped and Enter clears partial state.
    ctx.term.input("tail");
    ctx.term.input("\r");
    // Fresh command typed before first frame buffers cleanly.
    ctx.term.input("echo fresh");
    ctx.term.input("\r");
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), ["echo fresh\r"]);
  }

  // 4. Hide while the first replay is still parsing -> nothing flushed.
  {
    const ctx = setupRealTerminal(t, { holdReplay: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo hidden-mid-replay");
    ctx.term.input("\r");
    ws.frame("$ ");
    ctx.hide();
    ctx.pendingReplays.shift()!();
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }
});

test("5 s wall-clock expiry (including tunneled sleep) and page backgrounding discard buffered keys", async (t) => {
  // 1. Tunneled pane: wall clock jumps 1 hour (simulating sleep while monotonic clock stands still) -> expired!
  {
    const ctx = setupRealTerminal(t, { tunneled: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("rm -rf x");
    ctx.term.input("\r");
    ctx.clock.wall += 60 * 60_000;
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), [], "stale early input never executes after wall-clock expiry");
    // Because the user paused > 1 s (1 hour), a fresh command after attach works immediately.
    ctx.term.input("ls");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), ["ls", "\r"]);
  }

  // 2. Slow continuous typing crossing the 5 s expiry window enters partial state so the tail is not sent.
  {
    const ctx = setupRealTerminal(t, { tunneled: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("rm -rf ");
    ctx.wait(EARLY_INPUT_MAX_AGE_MS - 300);
    ctx.term.input("./build");
    ctx.wait(400); // total age from first char = 5100 ms >= 5000 ms, only 400 ms since last key
    ws.frame("$ ");
    await ctx.flushTermWrites();
    ctx.wait(200); // 600 ms since "./build" -> still in partial state
    ctx.term.input("/tmp");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), [], "expired buffer + continuing tail sends nothing");
    ctx.term.input("pwd");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), ["pwd", "\r"]);
  }

  // 3. Page moves to background before first frame -> discards buffered keys.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("rm -rf bg");
    ctx.term.input("\r");
    ctx.setForeground(false);
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), [], "backgrounding the tab discards buffered early keys");
  }
});

test("multi-line paste before attach discards the whole buffer and enters partial state; single-line paste still buffers", async (t) => {
  // 1. Multi-line paste before attach (even when replay enables bracketed paste ?2004h) is discarded whole.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("prefix ");
    ctx.term.paste("line1\nline2");
    ws.frame("$ \x1b[?2004h");
    await ctx.flushTermWrites();
    // Continuing right away is still suppressed until Enter / pause.
    ctx.term.input("tail");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), [], "unbracketed multi-line paste and following tail are never sent");
    // After Enter clears partial state, a multi-line paste after attach gets properly bracketed by xterm.
    ctx.term.paste("safe1\nsafe2");
    assert.deepEqual(ws.keys(), ["\x1b[200~safe1\rsafe2\x1b[201~"]);
  }

  // 2. Single-line paste with trailing newline (multi-char + CR) is also rejected pre-attach.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.paste("echo dangerous\n");
    ws.frame("$ \x1b[?2004h");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }
});

test("terminal not found, closing mid-replay, and unmount never send early keys", async (t) => {
  // 1. Terminal gone ([terminal not found]).
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo gone");
    ctx.term.input("\r");
    ws.frame("\r\n[terminal not found]\r\n");
    await ctx.flushTermWrites();
    assert.equal(ctx.states.at(-1), "gone");
    assert.deepEqual(ws.keys(), []);
  }

  // 2. Socket closes while the first replay is still parsing.
  {
    const ctx = setupRealTerminal(t, { holdReplay: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo closed-mid-replay");
    ctx.term.input("\r");
    ws.frame("$ ");
    ws.drop();
    ctx.pendingReplays.shift()!();
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }

  // 3. Unmount (dispose) mid-replay.
  {
    const ctx = setupRealTerminal(t, { holdReplay: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo unmounted");
    ctx.term.input("\r");
    ws.frame("$ ");
    ctx.link.dispose();
    ctx.pendingReplays.shift()!();
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }
});

test("early input cap (4 KiB): exact limit flushes whole, exceeding discards whole without truncating", async (t) => {
  // 1. Exactly EARLY_INPUT_MAX_BYTES ASCII bytes flushes intact.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    const exact = "a".repeat(EARLY_INPUT_MAX_BYTES);
    ctx.term.input(exact);
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), [exact]);
  }

  // 2. Exceeding by 1 byte across chunks discards whole and enters partial state (requires Enter or 1 s pause to resume).
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("a".repeat(EARLY_INPUT_MAX_BYTES - 5));
    ctx.term.input("123456"); // total = EARLY_INPUT_MAX_BYTES + 1
    ctx.term.input("tail-before-attach");
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
    // Typing right after attach is still suppressed until Enter clears partial state.
    ctx.term.input("tail-after");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), []);
    // Next command after Enter works normally.
    ctx.term.input("ls");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), ["ls", "\r"]);
  }

  // 3. Multi-byte UTF-8 counts bytes (not UTF-16 code units) and discards whole on overflow.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("你".repeat(1366)); // 1366 * 3 = 4098 > 4096
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }

  // 4. Overflow triggered mid-replay discards pre-frame buffered keys and enters partial state.
  {
    const ctx = setupRealTerminal(t, { holdReplay: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("a".repeat(EARLY_INPUT_MAX_BYTES - 10));
    ws.frame("$ ");
    ctx.term.input("b".repeat(11));
    ctx.pendingReplays.shift()!();
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }
});

test("without xterm user-input signal, early buffering stays disabled and partial-command suppression protects commands", async (t) => {
  let dataListener: ((text: string) => void) | null = null;
  let finishWrite: (() => void) | null = null;
  const fakeTerm = {
    onData: (fn: (text: string) => void) => {
      dataListener = fn;
      return { dispose: () => void (dataListener = null) };
    },
    write: (_text: string, cb?: () => void) => {
      finishWrite = cb ?? null;
    },
  };

  const sockets: FakeSocket[] = [];
  const clock = { now: 0, wall: 1_000_000 };
  const input = terminalInput(fakeTerm, (d, isUser) => link.input(d, isUser));
  assert.equal(input.supportsUserInputSignal, false);

  const link = linkTerminal({
    id: "t-no-signal",
    transport: () => ({
      socketUrl: async (p) => `ws://machine.test${p}`,
      openSocket: () => {
        const ws = new FakeSocket();
        sockets.push(ws);
        return ws;
      },
    }),
    screen: {
      cols: 80,
      rows: 24,
      reset: () => undefined,
      write: () => undefined,
      writeReplay: (data, onDone) => input.writeReplay(data, onDone),
    },
    setLink: () => undefined,
    failed: () => undefined,
    visible: () => true,
    canBufferEarlyInput: input.supportsUserInputSignal,
    stale: () => () => undefined,
    foreground: () => () => undefined,
    now: () => clock.now,
    wall: () => clock.wall,
  });
  t.after(() => {
    input.dispose();
    link.dispose();
  });

  await settle();
  const ws = sockets[0]!;
  ws.open();

  // Pre-frame input is NOT buffered and marks partial-command state.
  dataListener?.("echo ");
  ws.frame("$ \x1b[6n");
  // Replay query answer and any mid-replay paste/input are dropped during replay.
  dataListener?.("\x1b[1;1R");
  dataListener?.("pasted ");
  finishWrite?.();

  // Tail typed right after attach is suppressed by partial-command guard.
  dataListener?.("tail");
  dataListener?.("\r");
  assert.deepEqual(ws.keys(), [], "no half-command is sent when user-input signal is unavailable");

  // After Enter clears partial state, subsequent commands go through.
  dataListener?.("pwd");
  dataListener?.("\r");
  assert.deepEqual(ws.keys(), ["pwd", "\r"]);
});

test("mouse reports (SGR and legacy X10/VT200) never buffer before first attach or trigger partial-command suppression on reconnect", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  // Mouse reports before initial attach are dropped, never buffered alongside early keys.
  ctx.term.input("\x1b[<35;1;1M");
  ctx.term.input("echo ok");
  ctx.term.input("\x1b[M !!");
  ctx.term.input("\r");
  first.frame("$ ");
  await ctx.flushTermWrites();
  assert.deepEqual(first.keys(), ["echo ok\r"]);
  first.frame("echo ok\r\nok\r\n$ ");
  await ctx.flushTermWrites();
  ctx.wait(RECENT_SEND_DISCONNECT_MS + 1_000);

  // Reconnect while only mouse motion/click reports fire (no keystrokes dropped).
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("\x1b[<35;12;8M");
  ctx.term.input("\x1b[<0;12;8m");
  ctx.term.input("\x1b[M !!");
  second.frame("$ ");
  await ctx.flushTermWrites();

  // Immediately typing after reconnect must go through intact.
  ctx.term.input("iHello world");
  assert.deepEqual(second.keys(), ["iHello world"]);
});

test("continuous mouse reports after attach do not reset the 1 s partial-command idle timer", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  await ctx.flushTermWrites();

  // Drop one key during reconnect to enter partial-command state.
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("x");
  second.frame("$ ");
  await ctx.flushTermWrites();

  // Mouse keeps moving every 400 ms past the 1 s threshold; reports pass through and do not reset the timer.
  ctx.wait(400);
  ctx.term.input("\x1b[<35;10;5M");
  ctx.wait(400);
  ctx.term.input("\x1b[M !!");
  ctx.wait(400);
  ctx.term.input("\x1b[<35;11;5M");

  // 1200 ms since the dropped key "x": partial-command state clears and fresh typing goes through.
  ctx.term.input("abc");
  assert.deepEqual(second.keys(), ["\x1b[<35;10;5M", "\x1b[M !!", "\x1b[<35;11;5M", "abc"]);
});

test("discarding a buffered command that already ended with Enter or Ctrl-C does not suppress the next command", async (t) => {
  // 1. Complete command ending with Enter discarded on immediate stale redial (< 1 s before next command).
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    ctx.term.input("ls");
    ctx.term.input("\r");
    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    await ctx.flushTermWrites();
    // Immediately (< 1 s) type a fresh command: must NOT be swallowed.
    ctx.wait(100);
    ctx.term.input("pwd");
    ctx.term.input("\r");
    assert.deepEqual(first.keys(), []);
    assert.deepEqual(second.keys(), ["pwd", "\r"]);
  }
  // 2. Buffered command ending with Ctrl-C discarded on immediate stale redial.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    ctx.term.input("rm -rf /tmp");
    ctx.term.input("\x03");
    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    await ctx.flushTermWrites();
    ctx.wait(100);
    ctx.term.input("pwd");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), ["pwd", "\r"]);
  }
});

test("Alt+Enter (ESC+CR and ESC+LF) does not clear partial-command suppression", async (t) => {
  for (const altEnter of ["\x1b\r", "\x1b\n"]) {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    first.frame("$ ");
    await ctx.flushTermWrites();

    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    ctx.term.input("line one");
    second.frame("$ ");
    await ctx.flushTermWrites();

    ctx.wait(100);
    ctx.term.input(altEnter);
    ctx.wait(100);
    ctx.term.input("line two");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), [], `Alt+Enter (${JSON.stringify(altEnter)}) must keep suppressing until real Enter`);

    ctx.term.input("ls");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), ["ls", "\r"]);
  }
});

test("classifyPreMountKey distinguishes input keys, terminators, and ignored modifiers or shortcuts", () => {
  const key = (k: string, mods: Partial<{ ctrlKey: boolean; metaKey: boolean; altKey: boolean; shiftKey: boolean; defaultPrevented: boolean; isComposing: boolean; keyCode: number }> = {}) =>
    classifyPreMountKey({
      key: k,
      ctrlKey: false,
      metaKey: false,
      altKey: false,
      shiftKey: false,
      ...mods,
    });

  assert.equal(key("a"), "input");
  assert.equal(key(" "), "input");
  assert.equal(key("中"), "input");
  assert.equal(key("😀"), "input");
  assert.equal(key("Backspace"), "input");
  assert.equal(key("Delete"), "input");
  assert.equal(key("Enter", { altKey: true }), "input");
  assert.equal(key("@", { ctrlKey: true, altKey: true }), "input");
  assert.equal(key("Dead"), "input");
  assert.equal(key("Process"), "input");
  assert.equal(key("Enter", { isComposing: true }), "input");

  assert.equal(key("Enter"), "terminator");
  assert.equal(key("c", { ctrlKey: true }), "terminator");
  assert.equal(key("C", { ctrlKey: true }), "terminator");

  assert.equal(key("Shift"), "none");
  assert.equal(key("Control"), "none");
  assert.equal(key("Alt"), "none");
  assert.equal(key("Meta"), "none");
  assert.equal(key("Tab"), "none");
  assert.equal(key("Escape"), "none");
  assert.equal(key("ArrowUp"), "none");
  assert.equal(key("F6"), "none");
  assert.equal(key("k", { metaKey: true }), "none");
  assert.equal(key("d", { ctrlKey: true }), "none");
  assert.equal(key("c", { ctrlKey: true, shiftKey: true }), "none");
  assert.equal(key("F6", { ctrlKey: true, shiftKey: true }), "none");
  assert.equal(key("ArrowLeft", { altKey: true }), "none");
  assert.equal(key("a", { defaultPrevented: true }), "none");

  // macOS Option+key produces printable characters (~, |, @, {, …) and Dead keys; non-Mac Alt+key stays ignored.
  assert.equal(
    classifyPreMountKey({ key: "~", ctrlKey: false, metaKey: false, altKey: true, shiftKey: false }, true),
    "input",
  );
  assert.equal(
    classifyPreMountKey({ key: "|", ctrlKey: false, metaKey: false, altKey: true, shiftKey: false }, true),
    "input",
  );
  assert.equal(
    classifyPreMountKey({ key: "Dead", ctrlKey: false, metaKey: false, altKey: true, shiftKey: false }, true),
    "input",
  );
  assert.equal(
    classifyPreMountKey({ key: "ArrowLeft", ctrlKey: false, metaKey: false, altKey: true, shiftKey: false }, true),
    "none",
  );
  assert.equal(
    classifyPreMountKey({ key: "d", ctrlKey: false, metaKey: false, altKey: true, shiftKey: false }, false),
    "none",
  );
  assert.equal(
    classifyPreMountKey({ key: "Dead", ctrlKey: false, metaKey: false, altKey: true, shiftKey: false }, false),
    "none",
  );
});

test("pre-mount tracker detaches listeners on take/cancel, stores no text, and applyPreMount enforces the 1 s idle boundary", () => {
  const winListeners = new Map<string, Set<(e: Event) => void>>();
  const docListeners = new Map<string, Set<(e: Event) => void>>();
  const body = { nodeType: 1, tagName: "BODY" } as unknown as HTMLElement;
  const inputEl = { nodeType: 1, tagName: "INPUT" } as unknown as HTMLElement;
  const clock = { mono: 100, wall: 10_000 };

  const fakeWin = {
    addEventListener(type: string, fn: (e: Event) => void) {
      const set = winListeners.get(type) ?? new Set();
      set.add(fn);
      winListeners.set(type, set);
    },
    removeEventListener(type: string, fn: (e: Event) => void) {
      winListeners.get(type)?.delete(fn);
    },
  };
  const fakeDoc = {
    body,
    documentElement: { nodeType: 1, tagName: "HTML" } as unknown as HTMLElement,
    activeElement: body as Element | null,
    visibilityState: "visible" as DocumentVisibilityState,
    querySelectorAll: () => [] as unknown as NodeListOf<Element>,
    addEventListener(type: string, fn: (e: Event) => void) {
      const set = docListeners.get(type) ?? new Set();
      set.add(fn);
      docListeners.set(type, set);
    },
    removeEventListener(type: string, fn: (e: Event) => void) {
      docListeners.get(type)?.delete(fn);
    },
  };

  const fireKey = (k: string, init: Record<string, unknown> = {}) => {
    const ev = {
      key: k,
      ctrlKey: false,
      metaKey: false,
      altKey: false,
      shiftKey: false,
      defaultPrevented: false,
      target: fakeDoc.activeElement,
      ...init,
    } as unknown as Event;
    for (const fn of [...(winListeners.get("keydown") ?? [])]) fn(ev);
  };
  const fireFocusIn = (target: Element) => {
    fakeDoc.activeElement = target;
    const ev = { target } as unknown as Event;
    for (const fn of [...(docListeners.get("focusin") ?? [])]) fn(ev);
  };

  // 1. Recording an unfinished keystroke: stores only timestamps + ended flag, detaches on take(), and is StrictMode-idempotent.
  const tracker = createPreMountInputTracker({
    window: fakeWin as unknown as Window,
    document: fakeDoc as unknown as Document,
    hasBlockingOverlay: () => false,
    now: () => clock.mono,
    wall: () => clock.wall,
  });
  assert.equal(winListeners.get("keydown")?.size, 1);
  assert.equal(docListeners.get("focusin")?.size, 1);

  fireKey("e");
  clock.mono += 60;
  clock.wall += 60;
  fireKey("c");

  const snap1 = tracker.take();
  assert.equal(winListeners.get("keydown")?.size, 0, "keydown listener detached on take()");
  assert.equal(docListeners.get("focusin")?.size, 0, "focusin listener detached on take()");
  assert.deepEqual(snap1, { lastMono: 160, lastWall: 10_060, ended: false });
  assert.deepEqual(Object.keys(snap1!), ["lastMono", "lastWall", "ended"], "no typed text is stored");
  assert.deepEqual(tracker.take(), snap1, "second take() returns frozen snapshot for StrictMode remount");

  // 2. Pre-attach pause does not clear applyPreMount; once attached (takeFlush), 999 ms suppresses and 1000 ms clears.
  const gate999 = createEarlyInputGate({ now: () => clock.mono, wall: () => clock.wall });
  gate999.applyPreMount(snap1);
  clock.mono = 160 + 2_000;
  clock.wall = 10_060 + 2_000;
  gate999.takeFlush(); // attached at 2160
  clock.mono += PARTIAL_COMMAND_IDLE_MS - 1;
  clock.wall += PARTIAL_COMMAND_IDLE_MS - 1;
  assert.equal(gate999.receive("tail", true, true), "drop", "999 ms after attach stays suppressed");

  const gate1000 = createEarlyInputGate({ now: () => clock.mono, wall: () => clock.wall });
  gate1000.applyPreMount(snap1);
  gate1000.takeFlush();
  clock.mono += PARTIAL_COMMAND_IDLE_MS;
  clock.wall += PARTIAL_COMMAND_IDLE_MS;
  assert.equal(gate1000.receive("fresh", true, true), "send", "1000 ms after attach starts clean");

  // 3. Focusing an editable input cancels the tracker, detaches listeners, and marks isCancelled().
  fakeDoc.activeElement = body;
  const tracker2 = createPreMountInputTracker({
    window: fakeWin as unknown as Window,
    document: fakeDoc as unknown as Document,
    hasBlockingOverlay: () => false,
    now: () => clock.mono,
    wall: () => clock.wall,
  });
  assert.equal(tracker2.isCancelled(), false);
  fireKey("x");
  fireFocusIn(inputEl);
  assert.equal(tracker2.isCancelled(), true, "isCancelled() becomes true after focus moves to an input");
  assert.equal(winListeners.get("keydown")?.size, 0, "keydown listener detached when focus moves to an input");
  assert.equal(docListeners.get("focusin")?.size, 0, "focusin listener detached when focus moves to an input");
  assert.equal(tracker2.take(), null, "record voided after focus moved to another input");
});

test("mid-line disconnect with dropped keys suppresses Enter and follow-up commands across reconnect, clearing after 1 s attached idle", async (t) => {
  const ctx = setupRealTerminal(t, { holdReplay: true });
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();

  // Half-line already sent to the shell (no Enter).
  ctx.term.input("echo h00 alph");
  assert.deepEqual(first.keys(), ["echo h00 alph"]);

  // Disconnect while user finishes the first command with Enter and types a second full command.
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("a beta");
  ctx.term.input("\r");
  ctx.term.input("echo h02 alpha beta gamma");
  ctx.term.input("\r");

  // Reconnect replay finishes.
  second.frame("$ echo h00 alph");
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();

  // Immediately continuing after reconnect: Enter does NOT clear residual-line suppression.
  ctx.wait(100);
  ctx.term.input("echo h03");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), [], "nothing is spliced onto the half-line left on the shell");

  // 999 ms after last dropped key is still suppressed.
  ctx.wait(PARTIAL_COMMAND_IDLE_MS - 1);
  ctx.term.input("still-dropped");
  assert.deepEqual(second.keys(), []);

  // Full 1 s pause after last dropped key clears suppression.
  ctx.wait(PARTIAL_COMMAND_IDLE_MS);
  ctx.term.input("echo ok");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), ["echo ok", "\r"]);
});

test("mid-line disconnect: offline Ctrl-C does not clear, while post-attach Ctrl-C sends and clears residual-line suppression", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  await ctx.flushTermWrites();

  ctx.term.input("echo partial ");
  assert.deepEqual(first.keys(), ["echo partial "]);

  // Disconnect: Ctrl-C while disconnected is dropped and must NOT clear residual-line state.
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("\x03");
  ctx.term.input("echo spliced");
  ctx.term.input("\r");

  second.frame("$ echo partial ");
  await ctx.flushTermWrites();

  // Immediately after attach, normal typing + Enter stays suppressed.
  ctx.wait(100);
  ctx.term.input("echo blocked");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), [], "offline Ctrl-C must not clear residual-line suppression");

  // Pressing Ctrl-C once attached sends Ctrl-C (clearing the shell's line) and clears suppression.
  ctx.wait(100);
  ctx.term.input("\x03");
  assert.deepEqual(second.keys(), ["\x03"], "post-attach Ctrl-C is sent through to clear the residual line");

  // Next command immediately after Ctrl-C goes through whole.
  ctx.term.input("echo clean");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), ["\x03", "echo clean", "\r"]);
});

test("mid-line disconnect with a 1.5 s offline pause still suppresses immediate post-attach typing until 1 s after attach", async (t) => {
  // 1. Typing right after attach (after a 1.5 s offline pause) is still suppressed.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    first.frame("$ ");
    await ctx.flushTermWrites();

    ctx.term.input("echo a00 alpha beta");
    assert.deepEqual(first.keys(), ["echo a00 alpha beta"]);

    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    ctx.term.input(" gamma");

    // Pause 1.5 s while STILL disconnected.
    ctx.wait(1_500);

    second.frame("$ echo a00 alpha beta");
    await ctx.flushTermWrites();

    // Immediately resume typing after attach: must NOT splice onto the residual line.
    ctx.wait(100);
    ctx.term.input(" alpha beta gamma");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), [], "1.5 s offline pause must not clear suppression before user sees the attached screen");

    // Pausing 1 s after the last dropped key clears suppression.
    ctx.wait(PARTIAL_COMMAND_IDLE_MS);
    ctx.term.input("pwd");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), ["pwd", "\r"]);
  }

  // 2. Waiting 1 s AFTER attach + replay completes clears suppression.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    first.frame("$ ");
    await ctx.flushTermWrites();

    ctx.term.input("echo a00");
    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    ctx.term.input(" lost");
    ctx.wait(1_500);

    second.frame("$ echo a00");
    await ctx.flushTermWrites();

    // Wait 999 ms after attach: still suppressed? Wait full 1000 ms after attach: clears!
    ctx.wait(PARTIAL_COMMAND_IDLE_MS);
    ctx.term.input(" ok");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), [" ok", "\r"]);
  }
});

test("initial-connect flushed half-line counts as mid-line sent on a subsequent disconnect", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const first = ctx.sockets[0]!;
  first.open();

  // Buffer a half-line during initial dial and flush it on first attach.
  ctx.term.input("echo early ");
  first.frame("$ ");
  await ctx.flushTermWrites();
  assert.deepEqual(first.keys(), ["echo early "]);

  // Disconnect and drop Enter + next command.
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("rest");
  ctx.term.input("\r");
  second.frame("$ echo early ");
  await ctx.flushTermWrites();

  // Must not splice next command onto the flushed half-line.
  ctx.wait(100);
  ctx.term.input("echo next");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), []);
});

test("mid-line disconnect 31 s after echoed output with no dropped keys preserves immediate post-attach typing without losing a key", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  await ctx.flushTermWrites();

  ctx.term.input("echo half ");
  assert.deepEqual(first.keys(), ["echo half "]);
  first.frame("echo half ");
  await ctx.flushTermWrites();
  ctx.wait(RECENT_SEND_DISCONNECT_MS + 1_000);

  // Disconnect with no user keys dropped (mouse reports do not count).
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("\x1b[<35;10;5M");
  second.frame("$ echo half ");
  await ctx.flushTermWrites();

  // Immediately finish typing the line: zero keys lost.
  ctx.term.input("rest");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), ["rest", "\r"]);
});

test("disconnect 31 s after an echoed finished line still clears partial suppression on Enter", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  await ctx.flushTermWrites();

  // Line ended with Enter and echoed > 30 s before disconnect.
  ctx.term.input("echo done");
  ctx.term.input("\r");
  assert.deepEqual(first.keys(), ["echo done", "\r"]);
  first.frame("echo done\r\ndone\r\n$ ");
  await ctx.flushTermWrites();
  ctx.wait(RECENT_SEND_DISCONNECT_MS + 1_000);

  // Disconnect, drop a whole line ending in Enter.
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("echo dropped");
  ctx.term.input("\r");
  second.frame("$ ");
  await ctx.flushTermWrites();

  // Next command immediately after attach goes through whole.
  ctx.wait(100);
  ctx.term.input("echo next");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), ["echo next", "\r"]);
});

test("offline typing followed by a 1.5 s offline pause still suppresses immediate post-attach tail even after a finished line", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  await ctx.flushTermWrites();

  // Finished line with echo > 30 s before disconnect (no residual on shell line).
  ctx.term.input("echo ok");
  ctx.term.input("\r");
  first.frame("echo ok\r\nok\r\n$ ");
  await ctx.flushTermWrites();
  ctx.wait(RECENT_SEND_DISCONNECT_MS + 1_000);

  // Disconnect: type unfinished prefix, then pause 1.5 s while STILL disconnected.
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("echo hel");
  ctx.wait(1_500);

  // Reconnect replay finishes.
  second.frame("$ ");
  await ctx.flushTermWrites();

  // Immediately continuing with the tail + Enter must NOT run "lo".
  ctx.wait(100);
  ctx.term.input("lo");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), [], "offline 1.5 s pause must not clear suppression before attach completes");

  // Because there is no residual on the shell line, Enter clears suppression and the next command runs whole.
  ctx.term.input("pwd");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), ["pwd", "\r"]);
});

test("first dial failing with buffered half-line followed by a 1.5 s redial pause still suppresses immediate post-attach tail", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  ctx.term.input("echo hel");
  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  ctx.wait(1_500);
  second.open();
  second.frame("$ ");
  await ctx.flushTermWrites();

  ctx.wait(20);
  ctx.term.input("lo");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), [], "redial pause after first-dial failure must not let the tail run");

  ctx.term.input("pwd");
  ctx.term.input("\r");
  assert.deepEqual(second.keys(), ["pwd", "\r"]);
});

test("pre-mount unfinished keys with a 2 s initial connect stay suppressed across a 1 s pre-attach pause", async (t) => {
  // 1. Typing again during the slow 2 s connect after a > 1 s pause stays dropped (not buffered).
  {
    const ctx = setupRealTerminal(t, { tickets: "held" });
    ctx.link.applyPreMountInput({ lastMono: ctx.clock.now, lastWall: ctx.clock.wall, ended: false });

    // Pause 1.2 s while first connect is still pending, then keep typing (without Enter).
    ctx.wait(1_200);
    ctx.term.input("tail");

    // Connect finally completes at 2 s.
    ctx.wait(800);
    ctx.tickets[0]!.grant();
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ws.frame("$ ");
    await ctx.flushTermWrites();

    // Immediately pressing Enter right after attach must drop; nothing sent.
    ctx.wait(100);
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), [], "pre-attach pause must not allow pre-mount command tail to buffer or send");
  }

  // 2. Pausing for the entire 2 s connect, then immediately typing right after attach is still suppressed until 1 s after attach.
  {
    const ctx = setupRealTerminal(t, { tickets: "held" });
    ctx.link.applyPreMountInput({ lastMono: ctx.clock.now, lastWall: ctx.clock.wall, ended: false });

    ctx.wait(2_000);
    ctx.tickets[0]!.grant();
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ws.frame("$ ");
    await ctx.flushTermWrites();

    ctx.wait(100);
    ctx.term.input("tail");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), [], "2 s wait before first attach must not clear pre-mount suppression");

    ctx.term.input("pwd");
    ctx.term.input("\r");
    assert.deepEqual(ws.keys(), ["pwd", "\r"]);
  }
});

test("disconnect with no output after last sent input, closing socket window, or immediate post-flush drop enters residual-line suppression", async (t) => {
  // 1. Half-open loss with Enter last, zero offline keys -> suppressed; post-attach Ctrl-C clears.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    first.frame("$ ");
    await ctx.flushTermWrites();

    ctx.term.input("echo hel");
    first.frame("echo hel");
    await ctx.flushTermWrites();
    ctx.wait(5_000);

    // Network silently dies while socket still appears open: "lo\r" is written with no output ever coming back.
    ctx.term.input("lo");
    ctx.term.input("\r");
    ctx.wait(8_000);

    // Socket disconnects and reconnects with ZERO keys typed while disconnected.
    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ echo hel");
    await ctx.flushTermWrites();

    // Later live output must NOT clear residual-line suppression either.
    second.frame("\x07");
    await ctx.flushTermWrites();

    ctx.wait(50);
    ctx.term.input("ls");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), [], "unacked write into a dead socket must enter residual-line suppression on disconnect");

    ctx.term.input("\x03");
    ctx.term.input("pwd");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), ["\x03", "pwd", "\r"]);
  }

  // 2. Socket in CLOSING state (readyState = 2) before onclose: keys are not counted as sent and enter residual-line state.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    first.frame("$ ");
    await ctx.flushTermWrites();

    ctx.term.input("echo hel");
    first.frame("echo hel");
    await ctx.flushTermWrites();
    ctx.wait(RECENT_SEND_DISCONNECT_MS + 1_000);

    first.readyState = 2; // CLOSING before onclose fires
    ctx.term.input("lo");
    ctx.term.input("\r");
    assert.deepEqual(first.keys(), ["echo hel"], "nothing written while socket is CLOSING");

    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ echo hel");
    await ctx.flushTermWrites();

    ctx.term.input("ls");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), [], "CLOSING-window dropped Enter must not clear residual-line suppression");
  }

  // 3. Initial-connect flush immediately followed by disconnect (zero offline keys) -> residual-line suppression.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    ctx.term.input("echo hel");
    first.open();
    first.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(first.keys(), ["echo hel"]);

    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    await ctx.flushTermWrites();

    ctx.wait(20);
    ctx.term.input("lo");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), [], "unacked flushed input followed by disconnect must suppress immediate tail");
  }
});

test("recent send (5 s ago) disconnect enters residual-line state and sends the very first key after a 1 s attached pause", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  await ctx.flushTermWrites();

  // Send input and receive echo, then wait only 5 s (< 30 s) before disconnect with zero offline keys.
  ctx.term.input("echo ok");
  ctx.term.input("\r");
  first.frame("echo ok\r\nok\r\n$ ");
  await ctx.flushTermWrites();
  ctx.wait(5_000);

  ctx.resume(1);
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  second.frame("$ ");
  await ctx.flushTermWrites();

  // Wait 1 s after attach (zero keys dropped during or after disconnect): the VERY FIRST key must send.
  ctx.wait(PARTIAL_COMMAND_IDLE_MS);
  ctx.term.input("p");
  assert.deepEqual(second.keys(), ["p"], "first key after 1 s attached pause sends when residual entered with zero dropped keys");
});

test("recent-send 30 s window enters residual when only one clock advances 60 s or either clock moves backwards", async (t) => {
  const cases: Array<{ label: string; advance: (clock: { now: number; wall: number }) => void }> = [
    { label: "wall +60 s, monotonic +0 s", advance: (c) => void (c.wall += 60_000) },
    { label: "monotonic +60 s, wall +0 s", advance: (c) => void (c.now += 60_000) },
    { label: "monotonic +60 s, wall -5 s", advance: (c) => { c.now += 60_000; c.wall -= 5_000; } },
  ];

  for (const c of cases) {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    first.frame("$ ");
    await ctx.flushTermWrites();

    ctx.term.input("echo ok\r");
    first.frame("echo ok\r\nok\r\n$ ");
    await ctx.flushTermWrites();

    c.advance(ctx.clock);
    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    await ctx.flushTermWrites();

    ctx.wait(50);
    ctx.term.input("ls");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), [], `${c.label}: must conservatively enter residual-line suppression`);
  }
});

test("applyPreMount on a mounted mid-line pane enters residual-line suppression so Enter does not allow splicing", async (t) => {
  const ctx = setupRealTerminal(t);
  await settle();
  const ws = ctx.sockets[0]!;
  ws.open();
  ws.frame("$ ");
  await ctx.flushTermWrites();

  ctx.term.input("echo hel");
  ctx.wait(3_000);
  ctx.link.applyPreMountInput({ lastMono: ctx.clock.now, lastWall: ctx.clock.wall, ended: false });

  ctx.wait(50);
  ctx.term.input("x");
  ctx.term.input("\r");
  ctx.term.input("ls");
  ctx.term.input("\r");
  assert.deepEqual(ws.keys(), ["echo hel"], "Enter must not clear residual-line suppression after pre-mount drop on mid-line pane");

  // Ctrl-C sends and clears.
  ctx.term.input("\x03");
  ctx.term.input("pwd\r");
  assert.deepEqual(ws.keys(), ["echo hel", "\x03", "pwd\r"]);
});

test("disconnect after echoed output (> 30 s) loses nothing; silent program with empty output recovers after 1 s; repeated disconnects keep residual", async (t) => {
  // 1. Echo received > 30 s before disconnect with no offline keys -> zero loss.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    first.frame("$ ");
    await ctx.flushTermWrites();

    ctx.term.input("echo hel");
    first.frame("echo hel");
    await ctx.flushTermWrites();
    ctx.wait(RECENT_SEND_DISCONNECT_MS + 1_000);

    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ echo hel");
    await ctx.flushTermWrites();

    ctx.term.input("lo");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), ["lo", "\r"], "echoed input > 30 s before quiet disconnect loses no keys");
  }

  // 2. Program with no echo (empty output frame) disconnects -> suppressed immediately, then recovers after 1 s.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    first.frame("Password: ");
    await ctx.flushTermWrites();

    ctx.term.input("s");
    first.frame(""); // empty frame does not count as terminal output
    await ctx.flushTermWrites();
    ctx.wait(RECENT_SEND_DISCONNECT_MS + 1_000);

    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("Password: ");
    await ctx.flushTermWrites();

    ctx.wait(100);
    ctx.term.input("ecret");
    assert.deepEqual(second.keys(), [], "no-echo disconnect enters residual-line suppression");

    ctx.wait(PARTIAL_COMMAND_IDLE_MS);
    ctx.term.input("retry");
    ctx.term.input("\r");
    assert.deepEqual(second.keys(), ["retry", "\r"], "silent program recovers after 1 s pause");
  }

  // 3. Repeated onDisconnect calls are idempotent and disconnecting again before clearing keeps residual.
  {
    const clock = { mono: 100, wall: 10_000 };
    const gate = createEarlyInputGate({ now: () => clock.mono, wall: () => clock.wall });
    gate.takeFlush();
    assert.equal(gate.receive("echo hi", true, true), "send");
    gate.onTerminalOutput();
    clock.mono += 5_000;
    clock.wall += 5_000;
    gate.onDisconnect();
    gate.onDisconnect(); // repeated call must be a no-op
    gate.takeFlush();
    clock.mono += 200;
    clock.wall += 200;
    // Disconnect again before residual is cleared -> residual stays active.
    gate.onDisconnect();
    gate.takeFlush();
    clock.mono += 200;
    clock.wall += 200;
    assert.equal(gate.receive("ls\r", true, true), "drop");
    clock.mono += PARTIAL_COMMAND_IDLE_MS;
    clock.wall += PARTIAL_COMMAND_IDLE_MS;
    assert.equal(gate.receive("pwd\r", true, true), "send");
  }
});
