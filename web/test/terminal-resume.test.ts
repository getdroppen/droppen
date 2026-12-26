// A direct terminal's socket after the page comes back from a long sleep or
// another network: the browser may still call a socket open that will never
// carry a byte again. The pane re-attaches once, lets nothing of the old
// socket reach the screen, and sends keys only once the server has painted
// the new attach — never the ones typed meanwhile.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { ATTACH_MS, AWAY_MS, BURST_MS, linkTerminal, watchStale, type LinkState } from "../src/features/terminals/xterm-pane.js";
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
  /** The handshake went through. */
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  /** A frame from the server. */
  frame(data: string) {
    this.onmessage?.({ data });
  }
  /** The browser saw the connection end. */
  drop() {
    this.readyState = 3;
    this.onclose?.({});
  }
  /** What went out as keys. */
  keys() {
    return this.sent.map((m) => JSON.parse(m) as { type: string; data?: string }).flatMap((m) => (m.type === "input" ? [m.data] : []));
  }
}

/** A ticket's round trip, and whatever it set off. */
const settle = () => new Promise<void>((done) => setImmediate(done));

type Ticket = { path: string; signal?: AbortSignal; grant: () => void; refuse: () => void };

/**
 * A pane on a direct transport (or the channel's, `tunneled`), with timers
 * and both clocks in the test's hands: `wait` moves them all. Tickets come
 * at once, or (`tickets: "held"`) only when the test grants or refuses them.
 */
function pane(
  t: TestContext,
  opts: { visible?: boolean; tunneled?: boolean; tickets?: "held"; stale?: (fn: (batch?: number) => void) => () => void; clock?: { now: number; wall: number } } = {},
) {
  // A second pane in one test starts the clocks over.
  t.mock.timers.reset();
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  const sockets: FakeSocket[] = [];
  const states: LinkState[] = [];
  const painted: string[] = [];
  const failures: number[] = [];
  const tickets: Ticket[] = [];
  const clock = opts.clock ?? { now: 0, wall: 1_000_000 };
  let visible = opts.visible ?? true;
  let stale: ((batch?: number) => void) | undefined;
  let subscribed = 0;
  let unsubscribed = 0;
  const link = linkTerminal({
    id: "t1",
    transport: () => ({
      tunneled: opts.tunneled,
      socketUrl: (path: string, options?: { signal?: AbortSignal }) =>
        opts.tickets === "held"
          ? new Promise<string>((grant, refuse) =>
              tickets.push({ path, signal: options?.signal, grant: () => grant(`ws://machine.test${path}`), refuse: () => refuse(new Error("no ticket")) }),
            )
          : Promise.resolve(`ws://machine.test${path}`),
      openSocket: () => {
        const ws = new FakeSocket();
        sockets.push(ws);
        return ws;
      },
    }),
    screen: {
      cols: 80,
      rows: 24,
      reset: () => void painted.push("reset"),
      write: (data: string) => void painted.push(`write ${data}`),
      writeReplay: (data: string, onDone?: () => void) => {
        painted.push(`replay ${data}`);
        onDone?.();
      },
    },
    setLink: (state: LinkState) => void states.push(state),
    failed: (streak: number) => void failures.push(streak),
    visible: () => visible,
    stale:
      opts.stale ??
      ((fn: (batch?: number) => void) => {
        subscribed += 1;
        stale = fn;
        return () => void (unsubscribed += 1);
      }),
    now: () => clock.now,
    wall: () => clock.wall,
  } as Parameters<typeof linkTerminal>[0]);
  return {
    link,
    sockets,
    states,
    painted,
    failures,
    tickets,
    get subscribed() {
      return subscribed;
    },
    get unsubscribed() {
      return unsubscribed;
    },
    /** The page came back from far enough away to doubt its sockets (its return numbered `batch`). */
    resume: (batch?: number) => stale?.(batch),
    show() {
      visible = true;
      link.shown();
    },
    hide() {
      visible = false;
    },
    /** `ms` gone by, on every clock and timer. */
    wait(ms: number) {
      clock.now += ms;
      clock.wall += ms;
      t.mock.timers.tick(ms);
    },
    /** The newest socket, opened and painted with `replay`. */
    async attach(replay = "$ ") {
      await settle();
      const ws = sockets.at(-1)!;
      ws.open();
      ws.frame(replay);
      return ws;
    },
  };
}

test("a terminal on screen that comes back from a long sleep re-attaches once, and only the new socket paints", async (t) => {
  const p = pane(t);
  const old = await p.attach("$ ls");
  p.resume();
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2, "one new socket for the burst");
  assert.equal(old.closed, true, "the old one is let go");
  assert.equal(p.states.at(-1), "reconnecting");

  const fresh = p.sockets[1]!;
  fresh.open();
  // What the old socket says late — output, its close — changes nothing.
  old.frame("late output");
  old.drop();
  fresh.frame("$ ls\r\nfile");
  assert.deepEqual(p.painted, ["replay $ ls", "reset", "replay $ ls\r\nfile"]);
  assert.equal(p.states.at(-1), "attached");
  await settle();
  assert.equal(p.sockets.length, 2, "the old socket's close sets off no reconnect");
});

test("a socket let go of is deaf for good: its handlers, kept and called again, reach nothing", async (t) => {
  const p = pane(t);
  const old = await p.attach("$ ls");
  const { onopen, onmessage, onclose } = old;
  p.resume();
  await settle();
  const fresh = await p.attach("$ ls");
  const before = { painted: [...p.painted], states: [...p.states], sent: [...old.sent] };
  onopen?.({});
  onmessage?.({ data: "late output" });
  onclose?.({});
  p.wait(60_000);
  await settle();
  assert.deepEqual(p.painted, before.painted);
  assert.deepEqual(p.states, before.states);
  assert.deepEqual(old.sent, before.sent, "not even the resize on open");
  assert.deepEqual(p.failures, []);
  assert.equal(p.sockets.length, 2, "and no reconnect");
  p.link.input("z");
  assert.deepEqual(fresh.keys(), ["z"]);
});

test("initial-connect keys wait for the first frame and then flush, while keys typed during a re-attach are never sent", async (t) => {
  const p = pane(t);
  await settle();
  const first = p.sockets[0]!;
  first.open();
  p.link.input("x");
  assert.deepEqual(first.keys(), [], "open is not attached: nothing goes out before the first frame");
  assert.notEqual(p.states.at(-1), "attached");
  first.frame("$ ");
  assert.equal(p.states.at(-1), "attached");
  assert.deepEqual(first.keys(), ["x"], "initial-connect keys flush once the first attach completes");
  p.link.input("y");
  assert.deepEqual(first.keys(), ["x", "y"]);

  p.resume();
  p.link.input("into the old socket");
  await settle();
  const fresh = p.sockets[1]!;
  p.link.input("before the handshake");
  fresh.open();
  p.link.input("before the replay");
  fresh.frame("$ ");
  // Continuing to type right after attach drops the tail; because "xy" stopped mid-line
  // before the disconnect, Enter does not clear residual-line suppression, while post-attach
  // Ctrl-C passes through to clear the residual line and resumes normal input.
  p.link.input("tail");
  p.link.input("\r");
  p.link.input("spliced");
  assert.deepEqual(fresh.keys(), [], "tail and follow-up after a mid-line disconnect are not sent");
  p.link.input("\x03");
  p.link.input("z");
  assert.deepEqual(fresh.keys(), ["\x03", "z"], "post-attach Ctrl-C clears residual-line suppression and resumes input");
  assert.deepEqual(first.keys(), ["x", "y"]);
});

test("a re-attach with nothing buffered is attached by its empty replay, which clears the rows of the one before", async (t) => {
  const p = pane(t);
  await p.attach("$ old screen");
  p.resume();
  await settle();
  const fresh = await p.attach("");
  assert.equal(p.states.at(-1), "attached");
  assert.deepEqual(p.painted, ["replay $ old screen", "reset", "replay "]);
  p.link.input("z");
  assert.deepEqual(fresh.keys(), ["z"]);
});

test("through the machine's channel too, keys wait for the first frame, and its dial has no deadline", async (t) => {
  const p = pane(t, { tunneled: true });
  await settle();
  const ws = p.sockets[0]!;
  ws.open();
  p.link.input("x");
  p.wait(10 * ATTACH_MS);
  await settle();
  assert.equal(p.sockets.length, 1, "left to the channel, however long");
  assert.equal(ws.closed, false);
  assert.deepEqual(ws.keys(), [], "still held until the first frame arrives");
  ws.frame("$ ");
  // Early input expired before attach; the 1 s idle window starts once attach replay finishes.
  p.wait(1_000);
  p.link.input("y");
  assert.deepEqual(ws.keys(), ["y"]);
});

test("a dial with no first frame in time is given up and tried again, however far it got", async (t) => {
  // Opened, and then neither a byte nor a close: the network the handshake went through is gone.
  const open = pane(t);
  await settle();
  const silent = open.sockets[0]!;
  silent.open();
  open.wait(ATTACH_MS - 1);
  assert.equal(silent.closed, false);
  open.wait(1);
  assert.equal(silent.closed, true, "given up");
  assert.equal(silent.onmessage, null, "and deaf");
  assert.equal(open.states.at(-1), "reconnecting");
  assert.deepEqual(open.failures, [1], "a failed attempt");
  open.wait(20_000);
  const next = await open.attach();
  assert.equal(open.sockets.length, 2);
  // Its first frame, late: nothing.
  silent.readyState = 1;
  silent.frame("late");
  assert.deepEqual(open.painted, ["replay $ "]);
  open.link.input("z");
  assert.deepEqual(next.keys(), ["z"]);
});

test("a ticket that never comes is given up as well, and the one that comes late is not used", async (t) => {
  const p = pane(t, { tickets: "held" });
  assert.equal(p.tickets.length, 1);
  p.wait(ATTACH_MS);
  assert.equal(p.states.at(-1), "reconnecting");
  p.wait(20_000);
  assert.equal(p.tickets.length, 2, "asked again after the backoff");
  p.tickets[0]!.grant();
  await settle();
  assert.equal(p.sockets.length, 0, "the late ticket opens nothing");
  // Each dial given up in a row has longer: a slow link's replay still gets through.
  p.wait(ATTACH_MS);
  await settle();
  assert.equal(p.tickets.length, 2, "not given up at the first deadline");
  p.tickets[1]!.grant();
  const ws = await p.attach("$ ");
  assert.equal(p.states.at(-1), "attached");
  p.wait(10 * ATTACH_MS);
  assert.equal(ws.closed, false, "attached: no deadline");
});

test("a ticket of a dial let go of, landing after the next one's ticket was granted or refused, is not used", async (t) => {
  for (const next of ["granted", "refused"] as const) {
    const p = pane(t, { tickets: "held" });
    p.resume();
    assert.equal(p.tickets.length, 2, `${next}: the return dials again at once`);
    if (next === "granted") {
      p.tickets[1]!.grant();
      await p.attach();
    } else {
      p.tickets[1]!.refuse();
      await settle();
    }
    p.tickets[0]!.grant();
    await settle();
    assert.equal(p.sockets.length, next === "granted" ? 1 : 0, `${next}: the old ticket opens nothing`);
    p.wait(5_000);
    await settle();
    assert.equal(p.tickets.length, next === "granted" ? 2 : 3, `${next}: only the backoff's own dial follows`);
    p.link.dispose();
  }
});

test("the first signal of a return replaces a dial under way that it did not start, however fresh", async (t) => {
  const p = pane(t);
  await settle();
  const first = p.sockets[0]!;
  first.open();
  p.wait(200);
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2, "the network moved after the first dial: dialed again");
  assert.equal(first.closed, true);
});

test("the rest of a return leaves the dial its first signal set off alone, attached or not; a later one does not", async (t) => {
  const p = pane(t);
  await p.attach();
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2);
  p.wait(200);
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2, "connecting since a moment ago: left to finish");
  const fresh = await p.attach();
  p.wait(BURST_MS - 300);
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2, "attached by the burst's own dial: left as it is");
  assert.equal(fresh.closed, false);
  p.wait(BURST_MS);
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 3, "a later return");
  assert.equal(fresh.closed, true);
});

test("the burst holds only while both clocks say a moment, for the same return: a clock set back or gone on ends it", async (t) => {
  const moves: [string, (clock: { now: number; wall: number }) => void][] = [
    ["the wall clock set back", (c) => void (c.wall -= 60 * 60_000)],
    ["the wall clock gone on through a sleep the monotonic one stood still in", (c) => void (c.wall += 60_000)],
    ["the monotonic clock gone on, the wall clock set back as much", (c) => void (c.now += 60_000)],
  ];
  for (const [what, move] of moves) {
    const clock = { now: 0, wall: 1_000_000 };
    const p = pane(t, { clock });
    await p.attach();
    p.resume(1);
    await settle();
    move(clock);
    p.resume(1);
    await settle();
    assert.equal(p.sockets.length, 3, `${what}: the same return's number, but not a moment on`);
  }
  // A moment on, on both: the same return is left alone, another return's number is not.
  const p = pane(t);
  await p.attach();
  p.resume(1);
  await settle();
  p.wait(200);
  p.resume(1);
  await settle();
  assert.equal(p.sockets.length, 2);
  p.resume(2);
  await settle();
  assert.equal(p.sockets.length, 3, "another return, however soon");
});

test("a dial let go of aborts its ticket's request, whatever lets it go, and the late answer does nothing", async (t) => {
  const timedOut = pane(t, { tickets: "held" });
  timedOut.wait(ATTACH_MS);
  assert.equal(timedOut.tickets[0]!.signal?.aborted, true, "at its deadline");
  timedOut.tickets[0]!.grant();
  await settle();
  assert.equal(timedOut.sockets.length, 0, "granted late: no socket");

  const replaced = pane(t, { tickets: "held" });
  replaced.resume();
  assert.equal(replaced.tickets[0]!.signal?.aborted, true, "at a return");
  assert.equal(replaced.tickets[1]!.signal?.aborted, false, "not the new dial's");
  replaced.tickets[0]!.refuse();
  await settle();
  replaced.wait(5_000);
  await settle();
  assert.equal(replaced.tickets.length, 2, "refused late: no retry");
  assert.deepEqual(replaced.failures, []);

  const hidden = pane(t, { tickets: "held", visible: false });
  hidden.resume();
  assert.equal(hidden.tickets[0]!.signal?.aborted, true, "at a return off screen");

  const unmounted = pane(t, { tickets: "held" });
  unmounted.link.dispose();
  assert.equal(unmounted.tickets[0]!.signal?.aborted, true, "at unmount");

  // One that came is over: nothing to abort when its socket goes.
  const done = pane(t, { tickets: "held" });
  done.tickets[0]!.grant();
  const ws = await done.attach();
  done.link.dispose();
  assert.equal(ws.closed, true);
  assert.equal(done.tickets[0]!.signal?.aborted, false);
});

test("a page back while its terminal waits out a backoff dials now, not at the end of it", async (t) => {
  const p = pane(t);
  const old = await p.attach();
  old.drop();
  assert.equal(p.sockets.length, 1, "waiting out the backoff");
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2, "dialed at once");
  p.wait(15_000);
  await settle();
  assert.equal(p.sockets.length, 2, "and the backoff's own try is gone");

  // The return's own dial dropped at once: the rest of the return dials again now, too.
  const q = pane(t);
  await q.attach();
  q.resume();
  await settle();
  q.sockets[1]!.drop();
  q.wait(100);
  q.resume();
  await settle();
  assert.equal(q.sockets.length, 3);
});

test("the server's gone, and the close after it: no reconnect, no failure", async (t) => {
  const p = pane(t);
  const ws = await p.attach("\r\n[terminal not found]\r\n");
  ws.drop();
  p.wait(60_000);
  await settle();
  assert.equal(p.sockets.length, 1);
  assert.equal(p.states.at(-1), "gone");
  assert.deepEqual(p.failures, []);
});

test("a terminal off screen does not reconnect when the page comes back: once when it is shown, and only once", async (t) => {
  const p = pane(t, { visible: false });
  const old = await p.attach();
  p.resume();
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 1, "hidden: no new socket");
  assert.equal(old.closed, true, "but what it had is let go of at once");
  p.link.input("x");
  assert.deepEqual(old.keys(), []);

  p.show();
  await settle();
  assert.equal(p.sockets.length, 2, "shown: one re-attach");
  await p.attach();
  p.hide();
  p.show();
  await settle();
  assert.equal(p.sockets.length, 2, "shown again with nothing new: none");
});

test("off screen, the late first frame of a dial from before the return does not stand for a fresh attach", async (t) => {
  const p = pane(t, { visible: false });
  await settle();
  const old = p.sockets[0]!;
  old.open();
  const { onmessage } = old;
  p.resume();
  onmessage?.({ data: "$ queued before the sleep" });
  assert.notEqual(p.states.at(-1), "attached");
  assert.deepEqual(p.painted, []);
  p.show();
  await settle();
  assert.equal(p.sockets.length, 2, "shown: re-attached");
  await p.attach();
  assert.equal(p.states.at(-1), "attached");
});

test("off screen, a dial after the return that attached on its own is not replaced when the pane is shown", async (t) => {
  const p = pane(t, { visible: false });
  const old = await p.attach();
  const { onmessage } = old;
  old.drop();
  p.resume();
  p.wait(20_000);
  await settle();
  assert.equal(p.sockets.length, 2, "the backoff's dial, after the return");
  // The old socket's late frame before the new one's first, then the new one's.
  onmessage?.({ data: "late" });
  assert.notEqual(p.states.at(-1), "attached");
  await p.attach();
  onmessage?.({ data: "later" });
  p.show();
  await settle();
  assert.equal(p.sockets.length, 2, "the attach after the return is already a fresh one");
});

test("switched away between two signals of one return, the pane keeps the dial the first set off; another return off screen still lets go at once", async (t) => {
  for (const first of ["attached", "connecting"]) {
    const p = pane(t);
    await p.attach();
    p.resume(1);
    await settle();
    assert.equal(p.sockets.length, 2, first);
    p.wait(80);
    const fresh = first === "attached" ? await p.attach() : p.sockets[1]!;
    // Another pane brought forward in the app: the page itself stays in view.
    p.hide();
    p.wait(120);
    p.resume(1);
    await settle();
    assert.equal(fresh.closed, false, `${first}: the same return, off screen: its dial is kept`);
    p.show();
    await settle();
    assert.equal(p.sockets.length, 2, `${first}: shown again: no second dial`);
    if (first === "connecting") await p.attach();
    p.link.input("z");
    assert.deepEqual(fresh.keys(), ["z"], first);

    // Another return while off screen: what it had is let go of at once.
    p.hide();
    p.resume(2);
    await settle();
    assert.equal(fresh.closed, true, `${first}: another return`);
    assert.equal(p.sockets.length, 2, `${first}: and no dial until shown`);
    p.link.input("lost");
    assert.deepEqual(fresh.keys(), ["z"], first);
    p.show();
    await settle();
    assert.equal(p.sockets.length, 3, `${first}: shown: one re-attach`);
    p.link.dispose();
  }
  // The same return's number, but a second on: no longer a moment, so let go of.
  const p = pane(t);
  await p.attach();
  p.resume(1);
  await settle();
  const fresh = await p.attach();
  p.hide();
  p.wait(BURST_MS);
  p.resume(1);
  await settle();
  assert.equal(fresh.closed, true);
  p.show();
  await settle();
  assert.equal(p.sockets.length, 3);
});

test("a terminal the server said is gone, or one reached through the machine's channel, is left as it is", async (t) => {
  const gone = pane(t);
  await gone.attach("\r\n[terminal not found]\r\n");
  gone.resume();
  await settle();
  assert.equal(gone.sockets.length, 1);
  assert.equal(gone.states.at(-1), "gone");

  // The channel to a machine through the hub has its own way back (`lib/transport/switching.ts`).
  const tunneled = pane(t, { tunneled: true });
  await tunneled.attach();
  tunneled.resume();
  await settle();
  assert.equal(tunneled.sockets.length, 1);
});

test("unmounting lets go of the page's resume signal, the socket and the deadline, and nothing dials after", async (t) => {
  const p = pane(t);
  await p.attach();
  assert.equal(p.subscribed, 1, "the pane listens for the page coming back");
  p.link.dispose();
  assert.equal(p.unsubscribed, 1, "and stops on unmount");
  assert.equal(p.sockets[0]!.closed, true);
  p.resume();
  p.sockets[0]!.drop();
  await settle();
  assert.equal(p.sockets.length, 1);

  // Unmounted while its ticket was on its way: no socket at all, and no deadline left.
  const early = pane(t, { tickets: "held" });
  early.link.dispose();
  early.wait(10 * ATTACH_MS);
  early.tickets[0]!.grant();
  await settle();
  assert.equal(early.sockets.length, 0);
  assert.deepEqual(early.states, []);
  assert.deepEqual(early.failures, []);
});

/** An event target with the listeners it has, for {@link watchStale}. */
class Target {
  visibilityState = "visible";
  listeners = new Map<string, Set<(event?: unknown) => void>>();
  addEventListener(type: string, fn: (event?: unknown) => void) {
    if (!this.listeners.has(type)) this.listeners.set(type, new Set());
    this.listeners.get(type)!.add(fn);
  }
  removeEventListener(type: string, fn: (event?: unknown) => void) {
    this.listeners.get(type)?.delete(fn);
  }
  fire(type: string, event?: unknown) {
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(event);
  }
  count() {
    return [...this.listeners.values()].reduce((n, set) => n + set.size, 0);
  }
}

/** The page as {@link watchStale} hears it, with a wall clock and a monotonic one the test moves. */
function watcher() {
  const doc = new Target();
  const win = new Target();
  const connection = new Target();
  const clock = { wall: 0, mono: 0 };
  let stale = 0;
  const sources = { document: doc, window: win, connection, now: () => clock.wall, monotonic: () => clock.mono };
  const stop = watchStale(() => void (stale += 1), sources);
  return {
    doc,
    win,
    connection,
    clock,
    sources,
    stop,
    get stale() {
      return stale;
    },
    wait: (ms: number) => {
      clock.wall += ms;
      clock.mono += ms;
    },
    hide() {
      doc.visibilityState = "hidden";
      doc.fire("visibilitychange");
    },
    show() {
      doc.visibilityState = "visible";
      doc.fire("visibilitychange");
    },
  };
}

test("the page back in view after long enough out of sight is stale; a glance away or a focus is not", () => {
  const w = watcher();
  w.win.fire("focus");
  w.win.fire("pageshow", { persisted: false });
  assert.equal(w.stale, 0, "a focus");
  w.hide();
  w.wait(AWAY_MS - 1);
  w.show();
  assert.equal(w.stale, 0, "away for less than AWAY_MS");
  w.hide();
  w.wait(AWAY_MS);
  w.show();
  assert.equal(w.stale, 1, "a phone unlocked after a sleep");
  w.win.fire("focus");
  w.show();
  assert.equal(w.stale, 1, "told once");
});

test("online again or on another network is stale at once in view, and once back in view when it came while hidden", () => {
  const w = watcher();
  w.win.fire("online");
  assert.equal(w.stale, 1, "online");
  w.connection.fire("change");
  assert.equal(w.stale, 2, "Wi-Fi to cellular");
  w.hide();
  w.connection.fire("change");
  assert.equal(w.stale, 2, "not while out of sight");
  w.show();
  assert.equal(w.stale, 3, "but once in view again, however short the time away");
});

test("shown again from the back-forward cache is stale on its own, and told once with the return to view it comes with", () => {
  const w = watcher();
  w.win.fire("pageshow", { persisted: true });
  assert.equal(w.stale, 1, "no visibilitychange, no network: still a return");
  w.wait(BURST_MS);
  w.hide();
  w.wait(AWAY_MS);
  w.show();
  w.win.fire("pageshow", { persisted: true });
  assert.equal(w.stale, 2, "in view and shown from the cache: one return");
  w.wait(BURST_MS);
  w.hide();
  w.wait(AWAY_MS);
  w.win.fire("pageshow", { persisted: true });
  assert.equal(w.stale, 2, "not while out of sight");
  w.show();
  assert.equal(w.stale, 3, "the other way round, once too");
  w.win.fire("pageshow");
  assert.equal(w.stale, 3, "a first load is not");
});

test("time away is read on both clocks: a monotonic one stood still in a sleep, or a wall clock set back, still doubts", () => {
  const w = watcher();
  // A device asleep: its monotonic clock stood still, the wall clock did not.
  w.hide();
  w.clock.wall += AWAY_MS;
  w.show();
  assert.equal(w.stale, 1, "the wall clock says long enough");
  // The wall clock set back while away: how long, it cannot say.
  w.wait(BURST_MS);
  w.hide();
  w.clock.wall -= 60 * 60_000;
  w.show();
  assert.equal(w.stale, 2, "set back: doubted all the same");
  // Set back by less than the time away: the monotonic clock still says long enough.
  w.wait(BURST_MS);
  w.hide();
  w.clock.mono += AWAY_MS;
  w.clock.wall += AWAY_MS - 10_000;
  w.show();
  assert.equal(w.stale, 3);
  // A glance away on both: not.
  w.hide();
  w.wait(AWAY_MS - 1);
  w.show();
  assert.equal(w.stale, 3);
  // Told of a network change, then asleep at once, the monotonic clock standing still: the wake is a return of its own.
  w.connection.fire("change");
  assert.equal(w.stale, 4);
  w.hide();
  w.clock.wall += AWAY_MS;
  w.show();
  assert.equal(w.stale, 5);
});

test("the watcher lets go of every listener when stopped", () => {
  const w = watcher();
  assert.equal(w.doc.count() + w.win.count() + w.connection.count(), 4);
  w.stop();
  assert.equal(w.doc.count() + w.win.count() + w.connection.count(), 0);
});

test("the page's own watcher and the pane: online, a first frame at 80 ms, the network change at 200 ms, one re-attach", async (t) => {
  const w = watcher();
  w.stop();
  const clock = { now: 0, wall: 1_000_000 };
  const p = pane(t, { clock, stale: (fn) => watchStale(fn, { ...w.sources, now: () => clock.wall, monotonic: () => clock.now }) });
  const old = await p.attach();
  w.win.fire("online");
  await settle();
  assert.equal(p.sockets.length, 2);
  assert.equal(old.closed, true);
  p.wait(80);
  const fresh = await p.attach();
  assert.equal(p.states.at(-1), "attached");
  p.wait(120);
  w.connection.fire("change");
  await settle();
  assert.equal(p.sockets.length, 2, "the same return: the attach it made is kept");
  assert.equal(fresh.closed, false);
  assert.deepEqual(p.painted, ["replay $ ", "reset", "replay $ "], "and painted once");
  p.link.input("z");
  assert.deepEqual(fresh.keys(), ["z"]);
  // A network change seconds later is another return.
  p.wait(5_000);
  w.connection.fire("change");
  await settle();
  assert.equal(p.sockets.length, 3);
  p.link.dispose();
});

test("the page's own watcher and the pane: online, a first frame at 80 ms, another pane brought forward, the network change at 200 ms, one re-attach", async (t) => {
  const w = watcher();
  w.stop();
  const clock = { now: 0, wall: 1_000_000 };
  const p = pane(t, { clock, stale: (fn) => watchStale(fn, { ...w.sources, now: () => clock.wall, monotonic: () => clock.now }) });
  await p.attach();
  w.win.fire("online");
  await settle();
  p.wait(80);
  const fresh = await p.attach();
  p.hide();
  p.wait(120);
  w.connection.fire("change");
  await settle();
  assert.equal(fresh.closed, false, "the same return: the attach it made is kept off screen too");
  p.show();
  await settle();
  assert.equal(p.sockets.length, 2, "shown again: no second dial");
  assert.deepEqual(p.painted, ["replay $ ", "reset", "replay $ "]);
  p.link.input("z");
  assert.deepEqual(fresh.keys(), ["z"]);
  p.link.dispose();
});

test("the page's own watcher and the pane: a return, its first frame at 80 ms, then a sleep the monotonic clock stood still in, re-attaches on waking", async (t) => {
  for (const asleep of ["out of sight", "in view"]) {
    const w = watcher();
    w.stop();
    const clock = { now: 0, wall: 1_000_000 };
    const p = pane(t, { clock, stale: (fn) => watchStale(fn, { ...w.sources, now: () => clock.wall, monotonic: () => clock.now }) });
    await p.attach();
    w.win.fire("online");
    await settle();
    p.wait(80);
    const fresh = await p.attach();
    assert.equal(p.sockets.length, 2, asleep);
    // A minute asleep: the wall clock goes on; the monotonic one and the timers stand still.
    if (asleep === "out of sight") w.hide();
    clock.wall += 60_000;
    if (asleep === "out of sight") w.show();
    else w.connection.fire("change");
    await settle();
    assert.equal(p.sockets.length, 3, `${asleep}: dialed again on waking`);
    assert.equal(fresh.closed, true, asleep);
    const next = p.sockets[2]!;
    p.link.input("before the handshake");
    next.open();
    p.link.input("before the replay");
    next.frame("$ ");
    p.link.input("tail");
    p.link.input("\r");
    assert.deepEqual(next.keys(), [], `${asleep}: partial tail after re-attach stays dropped`);
    p.link.input("z");
    assert.deepEqual(next.keys(), ["z"], `${asleep}: fresh command after Enter goes out`);
    assert.deepEqual(fresh.keys(), [], asleep);
    p.link.dispose();
  }
});

test("each telling of the watcher carries its return's number: the same within one return, the next after it", () => {
  const w = watcher();
  const batches: number[] = [];
  w.stop();
  const stop = watchStale((batch) => void batches.push(batch), w.sources);
  w.win.fire("online");
  w.wait(200);
  w.connection.fire("change");
  assert.deepEqual(batches, [1, 1], "online, then the network change: one return");
  w.wait(BURST_MS);
  w.connection.fire("change");
  assert.deepEqual(batches, [1, 1, 2], "a moment later is another");
  // Out of sight in between: another, however short the time.
  w.hide();
  w.connection.fire("change");
  w.show();
  assert.deepEqual(batches, [1, 1, 2, 3]);
  // The wall clock gone on while the monotonic one stood still: another.
  w.clock.wall += 60_000;
  w.win.fire("online");
  assert.deepEqual(batches, [1, 1, 2, 3, 4]);
  stop();
});

test("by default the watcher hears the page itself: its document, window and navigator.connection", (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: 1_000_000 });
  const win = new Target();
  const doc = new Target();
  const connection = new Target();
  const g = globalThis as { addEventListener?: unknown; removeEventListener?: unknown; document?: unknown };
  const saved = { add: g.addEventListener, remove: g.removeEventListener, document: g.document };
  g.addEventListener = win.addEventListener.bind(win);
  g.removeEventListener = win.removeEventListener.bind(win);
  g.document = doc;
  const navigator = globalThis.navigator as unknown as object;
  Object.defineProperty(navigator, "connection", { value: connection, configurable: true });
  try {
    let stale = 0;
    const stop = watchStale(() => void (stale += 1));
    win.fire("online");
    assert.equal(stale, 1, "online");
    connection.fire("change");
    assert.equal(stale, 2, "another network");
    doc.visibilityState = "hidden";
    doc.fire("visibilitychange");
    t.mock.timers.tick(AWAY_MS);
    doc.visibilityState = "visible";
    doc.fire("visibilitychange");
    assert.equal(stale, 3, "in view again after a sleep");
    stop();
    assert.equal(win.count() + doc.count() + connection.count(), 0);
  } finally {
    delete (navigator as { connection?: unknown }).connection;
    g.addEventListener = saved.add;
    g.removeEventListener = saved.remove;
    g.document = saved.document;
    if (saved.add === undefined) delete g.addEventListener;
    if (saved.remove === undefined) delete g.removeEventListener;
    if (saved.document === undefined) delete g.document;
  }
});
