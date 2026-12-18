// A direct terminal's socket after the page comes back from a long sleep or
// another network: the browser may still call a socket open that will never
// carry a byte again. The pane re-attaches once, lets nothing of the old
// socket reach the screen, and sends keys only once the server has painted
// the new attach — never the ones typed meanwhile.
import assert from "node:assert/strict";
import test from "node:test";
import { AWAY_MS, linkTerminal, watchStale, type LinkState } from "../src/features/terminals/xterm-pane.js";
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

function pane(opts: { visible?: boolean; tunneled?: boolean } = {}) {
  const sockets: FakeSocket[] = [];
  const states: LinkState[] = [];
  const painted: string[] = [];
  let visible = opts.visible ?? true;
  let stale: (() => void) | undefined;
  let subscribed = 0;
  let unsubscribed = 0;
  const link = linkTerminal({
    id: "t1",
    transport: () => ({
      tunneled: opts.tunneled,
      socketUrl: async (path: string) => `ws://machine.test${path}`,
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
      writeReplay: (data: string) => void painted.push(`replay ${data}`),
    },
    setLink: (state: LinkState) => void states.push(state),
    failed: () => undefined,
    visible: () => visible,
    stale: (fn: () => void) => {
      subscribed += 1;
      stale = fn;
      return () => void (unsubscribed += 1);
    },
  } as Parameters<typeof linkTerminal>[0]);
  const shown = (link as { shown?: () => void }).shown?.bind(link);
  return {
    link,
    sockets,
    states,
    painted,
    get subscribed() {
      return subscribed;
    },
    get unsubscribed() {
      return unsubscribed;
    },
    /** The page came back from far enough away to doubt its sockets. */
    resume: () => stale?.(),
    show() {
      visible = true;
      shown?.();
    },
    hide() {
      visible = false;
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

test("a terminal on screen that comes back from a long sleep re-attaches once, and only the new socket paints", async () => {
  const p = pane();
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

test("keys go out only once the server has painted the attach, and the ones typed before are never sent", async () => {
  const p = pane();
  await settle();
  const first = p.sockets[0]!;
  first.open();
  p.link.input("x");
  assert.deepEqual(first.keys(), [], "open is not attached: nothing has said the shell hears it");
  assert.notEqual(p.states.at(-1), "attached");
  first.frame("$ ");
  assert.equal(p.states.at(-1), "attached");
  p.link.input("y");
  assert.deepEqual(first.keys(), ["y"]);

  p.resume();
  p.link.input("into the old socket");
  await settle();
  const fresh = p.sockets[1]!;
  p.link.input("before the handshake");
  fresh.open();
  p.link.input("before the replay");
  fresh.frame("$ ");
  p.link.input("z");
  assert.deepEqual(fresh.keys(), ["z"], "nothing typed during the re-attach is replayed into the shell");
  assert.deepEqual(first.keys(), ["y"]);
});

test("a terminal off screen does not reconnect when the page comes back: once when it is shown, and only once", async () => {
  const p = pane({ visible: false });
  await p.attach();
  p.resume();
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 1, "hidden: no new socket");

  p.show();
  await settle();
  assert.equal(p.sockets.length, 2, "shown: one re-attach");
  await p.attach();
  p.hide();
  p.show();
  await settle();
  assert.equal(p.sockets.length, 2, "shown again with nothing new: none");
});

test("a socket that re-attached on its own after the page came back is not replaced when the pane is shown", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const p = pane({ visible: false });
  const old = await p.attach();
  p.resume();
  old.drop();
  t.mock.timers.tick(20_000);
  await p.attach();
  assert.equal(p.sockets.length, 2);
  p.show();
  await settle();
  assert.equal(p.sockets.length, 2, "the attach after the resume is already a fresh one");
});

test("a page back while its terminal waits out a backoff dials now, not at the end of it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const p = pane();
  const old = await p.attach();
  old.drop();
  assert.equal(p.sockets.length, 1, "waiting out the backoff");
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2, "dialed at once");
  t.mock.timers.tick(20_000);
  await settle();
  assert.equal(p.sockets.length, 2, "and the backoff's own try is gone");
});

test("an attempt that just started is the fresh one: a second signal right after does not start another", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  const p = pane();
  await p.attach();
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2);
  t.mock.timers.tick(200);
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 2, "connecting since a moment ago: left to finish");
  // Still not through long after: another signal replaces it.
  t.mock.timers.tick(5_000);
  p.resume();
  await settle();
  assert.equal(p.sockets.length, 3);
  assert.equal(p.sockets[1]!.closed, true);
});

test("a terminal the server said is gone, or one reached through the machine's channel, is left as it is", async () => {
  const gone = pane();
  await gone.attach("\r\n[terminal not found]\r\n");
  gone.resume();
  await settle();
  assert.equal(gone.sockets.length, 1);
  assert.equal(gone.states.at(-1), "gone");

  // The channel to a machine through the hub has its own way back (`lib/transport/switching.ts`).
  const tunneled = pane({ tunneled: true });
  await tunneled.attach();
  tunneled.resume();
  await settle();
  assert.equal(tunneled.sockets.length, 1);
});

test("unmounting lets go of the page's resume signal and the socket, and nothing dials after", async () => {
  const p = pane();
  await p.attach();
  assert.equal(p.subscribed, 1, "the pane listens for the page coming back");
  p.link.dispose();
  assert.equal(p.unsubscribed, 1, "and stops on unmount");
  assert.equal(p.sockets[0]!.closed, true);
  p.resume();
  p.sockets[0]!.drop();
  await settle();
  assert.equal(p.sockets.length, 1);

  // Unmounted while its ticket was on its way: no socket at all.
  const early = pane();
  early.link.dispose();
  await settle();
  assert.equal(early.sockets.length, 0);
});

/** An event target with the listeners it has, for {@link watchStale}. */
class Target {
  visibilityState = "visible";
  listeners = new Map<string, Set<() => void>>();
  addEventListener(type: string, fn: () => void) {
    if (!this.listeners.has(type)) this.listeners.set(type, new Set());
    this.listeners.get(type)!.add(fn);
  }
  removeEventListener(type: string, fn: () => void) {
    this.listeners.get(type)?.delete(fn);
  }
  fire(type: string) {
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn();
  }
  count() {
    return [...this.listeners.values()].reduce((n, set) => n + set.size, 0);
  }
}

function watcher() {
  const doc = new Target();
  const win = new Target();
  const connection = new Target();
  let clock = 0;
  let stale = 0;
  const stop = watchStale(() => void (stale += 1), { document: doc, window: win, connection, now: () => clock });
  return {
    doc,
    win,
    connection,
    stop,
    get stale() {
      return stale;
    },
    wait: (ms: number) => void (clock += ms),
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
  w.win.fire("pageshow");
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

test("the watcher lets go of every listener when stopped", () => {
  const w = watcher();
  assert.equal(w.doc.count() + w.win.count() + w.connection.count(), 3);
  w.stop();
  assert.equal(w.doc.count() + w.win.count() + w.connection.count(), 0);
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
