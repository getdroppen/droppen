// Early keystrokes typed into a newly opened terminal before its first attach
// finishes parsing the server's replay:
// - Kept in order during the initial dial (including while the initial replay
//   is being parsed) and flushed once the replay finishes, so a command typed
//   immediately after "+" or selecting a terminal runs whole rather than as a
//   truncated tail.
// - Terminal query answers produced by parsing the replay stay dropped.
// - Never buffered or flushed on reconnect, after any first-dial failure, when
//   the terminal is gone, when hidden/switched away or unmounted, or when the
//   buffered input exceeds the 4 KiB cap (whole buffer discarded, never cut).
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { Terminal } from "@xterm/xterm/lib/xterm.mjs";
import { terminalInput } from "../src/features/terminals/reconnect.js";
import { ATTACH_MS, EARLY_INPUT_MAX_BYTES, linkTerminal, type LinkState } from "../src/features/terminals/xterm-pane.js";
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

/**
 * Wire a real xterm `Terminal` through `terminalInput` and `linkTerminal` the
 * exact way `XtermCanvas` does, with controllable replay completion when a test
 * needs to inject keystrokes strictly mid-replay.
 */
function setupRealTerminal(
  t: TestContext,
  opts: {
    tickets?: "held";
    visible?: boolean;
    throwOnOpen?: boolean;
    holdReplay?: boolean;
    useTimers?: boolean;
  } = {},
) {
  if (opts.useTimers) {
    t.mock.timers.reset();
    t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  }
  const term = new Terminal({ cols: 80, rows: 24 });
  const sockets: FakeSocket[] = [];
  const states: LinkState[] = [];
  const tickets: Ticket[] = [];
  const pendingReplays: Array<() => void> = [];
  let visible = opts.visible ?? true;
  let staleFn: ((batch?: number) => void) | undefined;
  let throwOpen = opts.throwOnOpen ?? false;
  const clock = { now: 0, wall: 1_000_000 };

  const input = terminalInput(term, (data) => link.input(data), {
    onReplayInputDropped: () => link.discardEarlyInput(),
  });
  const link = linkTerminal({
    id: "t-early",
    transport: () => ({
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
          // Hold the replay write in a controllable gate while still entering
          // `input.writeReplay` so mid-replay user input and parser query
          // responses can be tested deterministically.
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
    stale: (fn) => {
      staleFn = fn;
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
    hide() {
      visible = false;
      link.discardEarlyInput();
    },
    show() {
      visible = true;
      link.shown();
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

test("typing before the first frame, during replay parsing, and after replay delivers one complete command in order", async (t) => {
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

  // User continues typing and pasting during replay parsing.
  // Provide a minimal textarea shim so `term.paste()` runs xterm's real paste path.
  const core = ctx.term as unknown as { _core?: { textarea?: { value: string } } };
  if (core._core && !core._core.textarea) core._core.textarea = { value: "" };
  ctx.term.paste("three > out.txt");
  assert.deepEqual(ws.keys(), [], "mid-replay user input stays ordered behind pre-frame keys");

  // 4. Replay finishes parsing: buffered keys flush once, in order.
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();
  assert.deepEqual(ws.keys(), ["echo one two three > out.txt"], "early keys flush in one ordered frame");

  // 5. Typing after attach sends normally without re-flushing earlier keys.
  ctx.term.input("\r");
  assert.deepEqual(ws.keys(), ["echo one two three > out.txt", "\r"], "early keys flushed once and never duplicated");
});

test("replay queries (CPR, DA1, DA2, OSC color, DECRQM) stay suppressed while user keys before and during replay are sent", async (t) => {
  const ctx = setupRealTerminal(t, { holdReplay: true });
  await settle();
  const ws = ctx.sockets[0]!;
  ws.open();

  // User types before first frame.
  ctx.term.input("echo ");
  // Replay contains cursor position, primary/secondary DA, OSC 11 color, and DECRQM queries.
  ws.frame("$ vim\r\n\x1b[6n\x1b[c\x1b[>c\x1b]11;?\x07\x1b[?12$p");
  // User keeps typing while replay is parsing.
  ctx.term.input("ok\r");
  assert.deepEqual(ws.keys(), []);

  // Complete replay parsing: query answers must be dropped, user command flushed cleanly.
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();
  assert.deepEqual(ws.keys(), ["echo ok\r"], "only user keys reach the server; no replay query answers leak");

  // Live query after attach still gets answered normally.
  ws.frame("\x1b[H\x1b[6n");
  await ctx.flushTermWrites();
  assert.equal(ws.keys().at(-1), "\x1b[1;1R");
});

test("typing during an unheld async replay (no prior keys) preserves user keys and drops replay query answers", async (t) => {
  // Real xterm schedules `term.write` via `setTimeout` when no prior user input occurred.
  const ctx = setupRealTerminal(t);
  await settle();
  const ws = ctx.sockets[0]!;
  ws.open();

  ws.frame("$ \x1b[6n\x1b[c\x1b[>c\x1b]11;?\x07\x1b[?12$p");
  // Typed synchronously while xterm's async replay timer has not yet parsed the replay.
  ctx.term.input("echo mid-replay\r");
  await ctx.flushTermWrites();
  assert.deepEqual(ws.keys(), ["echo mid-replay\r"]);
});

test("first dial failures (ticket refused, openSocket throw, early close, attach timeout, stale redial) discard all early keys", async (t) => {
  // 1. Ticket refused on first dial, then second dial attaches.
  {
    const ctx = setupRealTerminal(t, { tickets: "held", useTimers: true });
    ctx.term.input("echo should-drop-ticket\r");
    ctx.tickets[0]!.refuse();
    await settle();
    ctx.term.input("during-backoff");
    ctx.wait(2_000);
    await settle();
    assert.equal(ctx.tickets.length, 2);
    ctx.tickets[1]!.grant();
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ws.frame("$ ");
    ctx.wait(50);
    assert.deepEqual(ws.keys(), [], "ticket failure discards pre-frame and backoff keys");
  }

  // 2. openSocket throws on first dial, then second dial attaches.
  {
    const ctx = setupRealTerminal(t, { throwOnOpen: true, useTimers: true });
    ctx.term.input("echo should-drop-open\r");
    await settle();
    ctx.wait(2_000);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ws.frame("$ ");
    ctx.wait(50);
    assert.deepEqual(ws.keys(), [], "openSocket throw discards early keys");
  }

  // 3. First socket closes before first frame, then second dial attaches.
  {
    const ctx = setupRealTerminal(t, { useTimers: true });
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    ctx.term.input("echo should-drop-close\r");
    first.drop();
    ctx.wait(2_000);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    ctx.wait(50);
    assert.deepEqual(first.keys(), []);
    assert.deepEqual(second.keys(), [], "early close discards early keys before retry attaches");
  }

  // 4. First dial hits ATTACH_MS deadline without a first frame, then retry attaches.
  {
    const ctx = setupRealTerminal(t, { useTimers: true });
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    ctx.term.input("echo should-drop-timeout\r");
    ctx.wait(ATTACH_MS);
    ctx.wait(2_000);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    ctx.wait(50);
    assert.deepEqual(first.keys(), []);
    assert.deepEqual(second.keys(), [], "attach timeout discards early keys");
  }

  // 5. Stale redial replaces first dial before its first frame arrives.
  {
    const ctx = setupRealTerminal(t, { useTimers: true });
    await settle();
    const first = ctx.sockets[0]!;
    first.open();
    ctx.term.input("echo should-drop-redial\r");
    ctx.resume(1);
    await settle();
    const second = ctx.sockets[1]!;
    second.open();
    second.frame("$ ");
    ctx.wait(50);
    assert.deepEqual(first.keys(), []);
    assert.deepEqual(second.keys(), [], "stale redial before first attach discards early keys");
  }
});

test("reconnect drops keys typed before and during the reconnect replay", async (t) => {
  const ctx = setupRealTerminal(t, { holdReplay: true });
  await settle();
  const first = ctx.sockets[0]!;
  first.open();
  first.frame("$ ");
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();

  ctx.term.input("live-before-drop");
  assert.deepEqual(first.keys(), ["live-before-drop"]);

  // Reconnect via stale resume (no timer mock needed).
  ctx.resume(1);
  ctx.term.input("typed-while-disconnected");
  await settle();
  const second = ctx.sockets[1]!;
  second.open();
  ctx.term.input("typed-before-reconnect-frame");
  second.frame("$ \x1b[6n");
  ctx.term.input("typed-during-reconnect-replay");
  ctx.pendingReplays.shift()!();
  await ctx.flushTermWrites();

  assert.deepEqual(second.keys(), [], "all keys typed during reconnect are dropped");
  ctx.term.input("after-reconnect");
  assert.deepEqual(second.keys(), ["after-reconnect"]);
});

test("terminal not found, hiding/switching terminal, closing mid-replay, and unmount never send early keys", async (t) => {
  // 1. Terminal gone ([terminal not found]).
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo gone\r");
    ws.frame("\r\n[terminal not found]\r\n");
    await ctx.flushTermWrites();
    assert.equal(ctx.states.at(-1), "gone");
    assert.deepEqual(ws.keys(), []);
  }

  // 2. Switching away to another terminal (hiding pane) before first frame, even if switched back before first frame arrives.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo abandoned\r");
    ctx.hide();
    ctx.show();
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), [], "switching away discards buffered early keys permanently");
  }

  // 3. Switching away while the first replay is still parsing.
  {
    const ctx = setupRealTerminal(t, { holdReplay: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo abandoned-mid-replay\r");
    ws.frame("$ ");
    ctx.hide();
    ctx.pendingReplays.shift()!();
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }

  // 4. Socket closes while the first replay is still parsing.
  {
    const ctx = setupRealTerminal(t, { holdReplay: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo closed-mid-replay\r");
    ws.frame("$ ");
    ws.drop();
    ctx.pendingReplays.shift()!();
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }

  // 5. Unmount (dispose) before first frame or mid-replay.
  {
    const ctx = setupRealTerminal(t, { holdReplay: true });
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    ctx.term.input("echo unmounted\r");
    ws.frame("$ ");
    ctx.link.dispose();
    ctx.pendingReplays.shift()!();
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), []);
  }
});

test("early input cap (4 KiB): exact limit flushes whole, exceeding discards the entire segment without truncating", async (t) => {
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

  // 2. Exceeding by 1 byte across multiple chunks discards the entire segment (never truncated).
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
    assert.deepEqual(ws.keys(), [], "overflow discards the whole early buffer and further pre-attach keys");
    // Live typing after attach still works normally.
    ctx.term.input("ls\r");
    assert.deepEqual(ws.keys(), ["ls\r"]);
  }

  // 3. Multi-byte UTF-8 counts bytes (not UTF-16 code units) and discards whole on overflow.
  {
    const ctx = setupRealTerminal(t);
    await settle();
    const ws = ctx.sockets[0]!;
    ws.open();
    // Each CJK char is 3 UTF-8 bytes: 1366 * 3 = 4098 > 4096 (even though .length === 1366).
    ctx.term.input("你".repeat(1366));
    ws.frame("$ ");
    await ctx.flushTermWrites();
    assert.deepEqual(ws.keys(), [], "UTF-8 byte length is enforced and discards whole on overflow");
  }

  // 4. Overflow triggered mid-replay also discards pre-frame buffered keys.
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
    assert.deepEqual(ws.keys(), [], "mid-replay overflow discards entire early segment");
  }
});

test("fallback without xterm user-input signal drops replay-window keys and invalidates buffered early keys so no half-command fires", () => {
  // Minimal Terminal double without `_core.coreService.onUserInput` (exercises the defensive fallback).
  let dataListener: ((text: string) => void) | null = null;
  let keyListener: ((ev: { key: string; domEvent: KeyboardEvent }) => void) | null = null;
  let finishWrite: (() => void) | null = null;
  const fakeTerm = {
    onData: (fn: (text: string) => void) => {
      dataListener = fn;
      return { dispose: () => void (dataListener = null) };
    },
    onKey: (fn: (ev: { key: string; domEvent: KeyboardEvent }) => void) => {
      keyListener = fn;
      return { dispose: () => void (keyListener = null) };
    },
    write: (_text: string, cb?: () => void) => {
      finishWrite = cb ?? null;
    },
  };

  let dropped = 0;
  const sent: string[] = [];
  const input = terminalInput(fakeTerm, (d) => sent.push(d), {
    onReplayInputDropped: () => {
      dropped += 1;
    },
  });

  // Before replay: goes through.
  dataListener?.("echo ");
  assert.deepEqual(sent, ["echo "]);

  // During replay: both query answer and user key stay dropped, and key press triggers `onReplayInputDropped`.
  input.writeReplay("$ \x1b[6n");
  dataListener?.("\x1b[1;1R");
  assert.equal(dropped, 0, "replay query answer alone does not trigger drop callback");
  keyListener?.({ key: "x", domEvent: {} as KeyboardEvent });
  dataListener?.("x");
  assert.equal(dropped, 1, "key pressed while unable to distinguish triggers early-buffer invalidation");
  assert.deepEqual(sent, ["echo "]);

  finishWrite?.();
  dataListener?.("y");
  assert.deepEqual(sent, ["echo ", "y"]);
  input.dispose();
});
