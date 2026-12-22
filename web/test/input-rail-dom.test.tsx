// The rail of a session's inputs and its list, driven in a real DOM (jsdom)
// through the hook a session view uses (`use-input-rail.ts`), against a
// machine whose every request is recorded:
// - nothing is asked, and no dot can be taken, while the view shows the
//   device's copy; one request once it is live, and none for a scroll;
// - never a `/seen`, never anything but a GET;
// - the rail draws the whole transcript's inputs, numbered, the reader's one
//   current, a hover card with what one says, and a click jumps there;
// - fewer than two inputs draw nothing; a session other sessions drive draws
//   theirs as rings; both kinds can be switched in the list;
// - too many for the rail's height: a window of them with ▲/▼ to page it;
// - a touch screen gets the header's button and a bottom sheet instead;
// - a server without the route (404), an agent that does not offer it (403
//   `not_offered`) or an offline copy (503): what the window holds, no error;
//   the first two mark the server's run, so none of its sessions is asked
//   again until the machine's feed names a new run (it restarted, an upgrade
//   among the reasons, with or without a `closed` frame), and then once;
// - a failure that may pass is asked again once, `REASK_MS` after the last
//   request, deferred rather than dropped, never in a loop; the route's own
//   404 for a transcript not there yet is not remembered;
// - a request is called off when the view moves to another session or goes
//   away, and late earlier inputs are not stitched onto a fresher page;
// - what a live session adds after the answer is drawn without asking.
//
// jsdom lays nothing out, so the boxes the rail reads are given sizes here:
// the view's width (`data-pane`) and the rail's height.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import { bootLiveTest, flush } from "./live-harness.js";

const { container, createRoot, QueryClient, QueryClientProvider, MachineProvider, LOCAL, openLocalMachine, noopSocket } = await bootLiveTest({
  act: true,
  visible: true,
  resizeObserver: true,
});

const { answerInputs } = await import("../src/features/sessions/input-index.js");
const { InputListButton, InputRail, useInputRail } = await import("../src/features/sessions/input-rail.js");
const { FAILED_MS, REASK_MS } = await import("../src/features/sessions/use-input-rail.js");
const { forgetAbsentInputs } = await import("../src/features/sessions/inputs-failure.js");
const { machineFeedFor } = await import("../src/app/global-feed.js");
type TranscriptItem = import("../src/api/schema.js").components["schemas"]["TranscriptItem"];
type TranscriptWindow = import("../src/features/sessions/session-feed-state.js").TranscriptWindow;
type JumpOutcome = import("../src/features/sessions/session-search-view.js").JumpOutcome;

/* ── a machine that records every request ───────────────────────────────── */

interface Asked {
  method: string;
  path: string;
  query: URLSearchParams;
  signal: AbortSignal;
}
const asked: Asked[] = [];
/** How the machine answers `GET …/inputs`; set by each test. */
let answer: (url: URL) => Response | Promise<Response> = () => Response.json({ error: "not found" }, { status: 404 });

openLocalMachine({
  fetch: async (request: Request) => {
    const url = new URL(request.url);
    asked.push({ method: request.method.toUpperCase(), path: url.pathname, query: url.searchParams, signal: request.signal });
    if (url.pathname.endsWith("/inputs")) return answer(url);
    return Response.json({ error: "not found" }, { status: 404 });
  },
  socketUrl: async (path: string) => path,
  openSocket: () => noopSocket(),
} as never);

const inputRequests = () => asked.filter((a) => a.path.endsWith("/inputs"));

/* ── the boxes jsdom does not lay out ───────────────────────────────────── */

let paneWidth = 1000;
let railHeight = 600;
const resizeObservers = new Set<{ cb: ResizeObserverCallback; targets: Set<Element> }>();
(globalThis as Record<string, unknown>).ResizeObserver = class {
  private entry: { cb: ResizeObserverCallback; targets: Set<Element> };
  constructor(cb: ResizeObserverCallback) {
    this.entry = { cb, targets: new Set() };
    resizeObservers.add(this.entry);
  }
  observe(target: Element) {
    this.entry.targets.add(target);
  }
  unobserve(target: Element) {
    this.entry.targets.delete(target);
  }
  disconnect() {
    this.entry.targets.clear();
    resizeObservers.delete(this.entry);
  }
};
function triggerResize() {
  for (const entry of [...resizeObservers]) {
    if (entry.targets.size > 0) entry.cb([], {} as ResizeObserver);
  }
}
const proto = window.HTMLElement.prototype;
Object.defineProperty(proto, "clientWidth", {
  configurable: true,
  get(this: HTMLElement) {
    if (this.hasAttribute("data-pane")) return paneWidth;
    if (this.hasAttribute("data-transcript-column")) {
      const railShown = Boolean(this.parentElement?.querySelector("nav[data-input-rail]"));
      return Math.max(0, paneWidth - (railShown ? 16 : 0));
    }
    return 0;
  },
});
Object.defineProperty(proto, "clientHeight", {
  configurable: true,
  get(this: HTMLElement) {
    return this.parentElement?.hasAttribute("data-input-rail") && !this.hasAttribute("data-input-rail-list") ? railHeight : 0;
  },
});

const realMatchMedia = window.matchMedia;
function pointer(coarse: boolean) {
  window.matchMedia = ((query: string) => ({
    ...realMatchMedia(query),
    matches: coarse && query.includes("pointer: coarse"),
  })) as typeof window.matchMedia;
}

/* ── transcripts ────────────────────────────────────────────────────────── */

const at = (i: number) => new Date(Date.UTC(2026, 2, 1, 9, 0, i)).toISOString();
const item = (role: "user" | "assistant", text: string, i: number, extra: Partial<TranscriptItem> = {}): TranscriptItem =>
  ({ role, kind: "text", text, detail: null, meta: null, isError: false, question: null, timestamp: at(i), ...extra }) as TranscriptItem;
const prompt = (i: number) => item("user", `Prompt number ${i}\nwith a second line\nand a third`, i);
const reply = (i: number) => item("assistant", `Answer ${i}`, i);
const peerMessage = (i: number) =>
  item("user", `<cross-session-message from="acp/planner" from-name="Planner">\n\nTask ${i} for you\n</cross-session-message>`, i);

/** `n` turns: each a prompt (or another session's message) and an answer. */
function turns(n: number, make: (i: number) => TranscriptItem = prompt): TranscriptItem[] {
  return Array.from({ length: n }, (_, i) => [make(2 * i), reply(2 * i + 1)]).flat();
}

/** The window a feed holds of `all`: its last `size` items. */
function windowOf(all: TranscriptItem[], size = all.length): TranscriptWindow {
  const startIndex = Math.max(0, all.length - size);
  return {
    sig: `sig-${all.length}`,
    items: all.slice(startIndex),
    startIndex,
    endIndex: all.length,
    totalItems: all.length,
    hasMoreBefore: startIndex > 0,
    prefixFp: null,
    startFp: null,
  };
}

/** The machine answers over `all`, as `GET …/inputs` does. */
function serve(all: TranscriptItem[]) {
  answer = (url) =>
    Response.json(
      answerInputs(all, 0, `sig-${all.length}`, all.length, {
        origin: (url.searchParams.get("origin") as "person" | "peer" | null) ?? null,
        before: url.searchParams.has("before") ? Number(url.searchParams.get("before")) : null,
      }),
    );
}

/* ── the view ───────────────────────────────────────────────────────────── */

interface HostState {
  ready: boolean;
  window: TranscriptWindow | null;
}
let setHost: (next: Partial<HostState>) => void = () => undefined;
const jumps: number[] = [];
let settleJump: ((outcome: JumpOutcome) => void) | undefined;
let cancels = 0;

function View({ id, initial, source }: { id: string; initial: HostState; source: string }) {
  const [state, setState] = React.useState(initial);
  setHost = (next) => setState((prev) => ({ ...prev, ...next }));
  const scrollRef = React.useRef<HTMLDivElement>(null);
  const rowsRef = React.useRef<HTMLDivElement>(null);
  const railRowRef = React.useRef<HTMLDivElement>(null);
  const search = React.useMemo(
    () => ({
      jumpToItem: (index: number, onSettled?: (outcome: JumpOutcome) => void) => {
        jumps.push(index);
        settleJump = onSettled;
      },
      cancelJump: () => void (cancels += 1),
      itemPaging: null,
    }),
    [],
  );
  const rail = useInputRail({ source, id, window: state.window, ready: state.ready, scrollRef, rowsRef, paneRef: railRowRef, search });
  return (
    <div>
      <header data-header="">
        <InputListButton rail={rail} />
      </header>
      <div ref={railRowRef} data-pane="">
        <InputRail rail={rail} />
        <div data-transcript-column="">
          <div ref={scrollRef} className="transcript-scroll">
            <div ref={rowsRef} />
          </div>
        </div>
      </div>
    </div>
  );
}

let mounted: { unmount: () => void } | null = null;
/** The mounted view, now showing session `id` (of `source`, the mounted one's by default). */
let rerender: (id: string, source?: string) => Promise<void> = async () => undefined;
async function mount(id: string, initial: HostState, source = "claude") {
  const root = createRoot(container as never);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const tree = (of: string, from = source) => (
    <QueryClientProvider client={client}>
      <MachineProvider machine={LOCAL}>
        <View id={of} initial={initial} source={from} />
      </MachineProvider>
    </QueryClientProvider>
  );
  await React.act(async () => root.render(tree(id)));
  mounted = root;
  rerender = async (of, from) => {
    await React.act(async () => root.render(tree(of, from)));
    await settle();
  };
  await settle();
}
const settle = (ms = 40) => React.act(async () => void (await flush(ms)));
const update = async (next: Partial<HostState>) => {
  await React.act(async () => setHost(next));
  await settle();
};

/** `Date.now` held still from here on, moved by setting `clock` (ms); put back after each test. */
const realNow = Date.now;
let clock = 0;
function holdClock() {
  const base = realNow();
  clock = 0;
  Date.now = () => base + clock;
}
/** An answer kept back until the test lets it through. */
function heldAnswer() {
  const held = { release: (_: Response) => undefined as void };
  answer = () => new Promise<Response>((resolve) => (held.release = resolve));
  return held;
}
const offline = () => Response.json({ error: "machine_offline", message: "offline", hint: "offline" }, { status: 503 });
const failing = () => Response.json({ error: "listing inputs failed" }, { status: 500 });
/** The machine's feed names the run of the server it reached, as its `settings` frame does on every connect. */
async function runIs(serverStartedAt: string, fromCopy = false) {
  await React.act(async () => machineFeedFor(LOCAL).store.publish({ settings: { serverStartedAt, ...(fromCopy ? { fromCopy } : {}) } as never }));
  await settle();
}

afterEach(async () => {
  // Whatever happened, nothing was ever reported seen, and nothing but read.
  assert.deepEqual(
    asked.filter((a) => a.method !== "GET" || a.path.endsWith("/seen")).map((a) => `${a.method} ${a.path}`),
    [],
    "the rail and its list only ever read",
  );
  await React.act(async () => mounted?.unmount());
  mounted = null;
  asked.length = 0;
  jumps.length = 0;
  settleJump = undefined;
  cancels = 0;
  paneWidth = 1000;
  railHeight = 600;
  window.matchMedia = realMatchMedia;
  Date.now = realNow;
  forgetAbsentInputs();
  machineFeedFor(LOCAL).store.publish({ settings: null });
  document.body.querySelectorAll("[data-base-ui-portal], [data-base-ui-floating-portal]").forEach((n) => n.remove());
});

const rail = () => document.querySelector<HTMLElement>("nav[data-input-rail]");
const dots = () => [...document.querySelectorAll<HTMLButtonElement>("[data-input-dot]")];
const dotFor = (index: number) => document.querySelector<HTMLButtonElement>(`[data-input-dot="${index}"]`)!;
const click = (el: Element) => React.act(async () => void el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0 })));

/* ── tests ──────────────────────────────────────────────────────────────── */

test("while the view shows the device's copy nothing is asked and no dot can be taken; live, one request", async () => {
  const all = turns(5);
  serve(all);
  await mount("cached-then-live", { ready: false, window: windowOf(all) });
  assert.equal(inputRequests().length, 0, "no request while cached");
  assert.ok(rail(), "the rail is drawn from what the copy holds");
  assert.equal(dots().length, 5);
  assert.ok(dots().every((d) => d.getAttribute("aria-disabled") === "true"));
  await click(dots()[0]!);
  assert.deepEqual(jumps, [], "a dot cannot be taken yet");

  await update({ ready: true });
  assert.equal(inputRequests().length, 1, "asked once, when live");
  assert.equal(inputRequests()[0]!.query.get("origin"), null, "the server picks the origin");
  assert.ok(dots().every((d) => d.getAttribute("aria-disabled") === null));
});

test("the whole transcript's inputs, numbered; the newest is current; a click jumps there and a scroll asks nothing", async () => {
  const all = turns(650); // 650 prompts, the window only the last 100 items
  serve(all);
  railHeight = 10_000;
  await mount("whole", { ready: true, window: windowOf(all, 100) });
  assert.equal(inputRequests().length, 1);
  // The server's first page: its newest 300, the 350 before it not loaded yet.
  assert.equal(dots().length, 300);
  const last = dots().at(-1)!;
  assert.equal(last.getAttribute("aria-current"), "true");
  assert.equal(last.getAttribute("aria-label"), "input 650 of 650: Prompt number 1298");
  assert.equal(dots()[0]!.getAttribute("aria-label"), "input 351 of 650: Prompt number 700");
  assert.equal(document.querySelector('[data-input-cap="up"]')?.getAttribute("aria-label"), "350 earlier inputs");

  await click(dotFor(700));
  assert.deepEqual(jumps, [700], "the search's jump, to the input's index");
  await React.act(async () => settleJump?.("landed"));
  const scroller = document.querySelector(".transcript-scroll")!;
  for (let i = 0; i < 20; i++) scroller.dispatchEvent(new window.Event("scroll"));
  await settle();
  assert.equal(inputRequests().length, 1, "neither the jump nor a scroll asked again");
});

test("the hover card says the input itself: its first line in bold, the next lines, its number and time", async () => {
  const all = turns(3);
  serve(all);
  await mount("card", { ready: true, window: windowOf(all) });
  const dot = dotFor(2);
  await React.act(async () => {
    dot.dispatchEvent(new window.MouseEvent("mouseenter", { bubbles: false }));
    dot.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    dot.dispatchEvent(new window.MouseEvent("mousemove", { bubbles: true }));
  });
  await settle(500);
  const card = document.querySelector('[data-input-card="2"]');
  assert.ok(card, "the card opens");
  assert.equal(card.querySelector("p.font-semibold")?.textContent, "Prompt number 2");
  assert.match(card.textContent ?? "", /with a second line\s*and a third/);
  assert.match(card.textContent ?? "", /2 of 3/);
});

test("fewer than two inputs draw neither the rail nor the button", async () => {
  const all = turns(1);
  serve(all);
  await mount("one", { ready: true, window: windowOf(all) });
  assert.ok(!rail());
  assert.ok(!document.querySelector("[data-input-list-button]"));
});

test("a session other sessions drive draws their messages as rings, with who sent each", async () => {
  // The person wrote once: one input goes nowhere, so the rail is the other sessions'.
  const all = [prompt(0), reply(1), ...turns(4, peerMessage).map((it, i) => ({ ...it, timestamp: at(10 + i) }))];
  serve(all);
  await mount("peer", { ready: true, window: windowOf(all) });
  await settle();
  assert.equal(rail()?.getAttribute("data-input-rail"), "peer");
  assert.equal(dots().length, 4);
  assert.match(dots()[0]!.querySelector("[data-shape]")!.className, /shadow-\[inset/, "a ring, not a dot");
  assert.equal(inputRequests().at(-1)!.query.get("origin"), "peer", "the other sessions' list asked for");
  const dot = dots()[0]!;
  await React.act(async () => {
    dot.dispatchEvent(new window.MouseEvent("mouseenter", { bubbles: false }));
    dot.dispatchEvent(new window.MouseEvent("mouseover", { bubbles: true }));
    dot.dispatchEvent(new window.MouseEvent("mousemove", { bubbles: true }));
  });
  await settle(500);
  const card = document.querySelector("[data-input-card]");
  assert.match(card?.textContent ?? "", /Planner/);
  assert.match(card?.textContent ?? "", /Task \d+ for you/);
});

test("with enough of both, the list switches between the person's inputs and the other sessions'", async () => {
  const all = [...turns(3), ...turns(5, peerMessage).map((it, i) => ({ ...it, timestamp: at(100 + i) }))];
  serve(all);
  await mount("both", { ready: true, window: windowOf(all) });
  assert.equal(rail()?.getAttribute("data-input-rail"), "person");
  assert.equal(dots().length, 3);
  await click(document.querySelector("[data-input-rail-list]")!);
  await settle();
  const other = document.querySelector<HTMLButtonElement>('[data-input-origin="peer"]');
  assert.ok(other, "the switch is in the list");
  assert.match(other.textContent ?? "", /from other sessions\s*5/);
  await click(other);
  await settle();
  assert.equal(inputRequests().at(-1)!.query.get("origin"), "peer");
  assert.equal(rail()?.getAttribute("data-input-rail"), "peer");
  assert.equal(dots().length, 5);
});

test("more than the rail has room for: a window around the current one, paged with ▲ and ▼", async () => {
  const all = turns(200);
  serve(all);
  railHeight = 400;
  await mount("windowed", { ready: true, window: windowOf(all) });
  const drawn = dots();
  assert.ok(drawn.length < 200 && drawn.length > 10, `a window of dots (${drawn.length})`);
  assert.equal(drawn.at(-1)!.getAttribute("data-input-dot"), "398", "around the newest, the current one");
  assert.ok(!document.querySelector('[data-input-cap="down"]'), "nothing below the newest");
  const up = document.querySelector<HTMLButtonElement>('[data-input-cap="up"]')!;
  assert.equal(up.getAttribute("aria-label"), `${200 - drawn.length} earlier inputs`);
  await click(up);
  const paged = dots();
  assert.ok(Number(paged[0]!.dataset.inputDot) < Number(drawn[0]!.dataset.inputDot), "the window moved up");
  assert.ok(document.querySelector('[data-input-cap="down"]'), "and there is a way back down");
  assert.equal(inputRequests().length, 1, "paging the rail asks nothing");
});

test("past the loaded inputs, ▲ asks for the earlier ones, and only then", async () => {
  const all = turns(320);
  serve(all);
  railHeight = 10_000;
  await mount("earlier", { ready: true, window: windowOf(all, 50) });
  assert.equal(dots().length, 300);
  await click(document.querySelector('[data-input-cap="up"]')!);
  await settle();
  assert.equal(inputRequests().length, 2);
  assert.equal(inputRequests()[1]!.query.get("before"), "40", "before the first input loaded");
  assert.equal(dots().length, 320);
  assert.ok(!document.querySelector('[data-input-cap="up"]'));
});

test("on a touch screen there is no rail: the header's button opens a bottom sheet, and a row jumps and closes it", async () => {
  pointer(true);
  const all = turns(6);
  serve(all);
  await mount("touch", { ready: true, window: windowOf(all) });
  assert.ok(!rail(), "nothing at the left edge, where the back gesture is");
  const button = document.querySelector<HTMLButtonElement>("[data-input-list-button]");
  assert.ok(button);
  assert.equal(button.getAttribute("aria-label"), "jump to an input");
  await click(button);
  await settle();
  const sheet = document.querySelector("[data-bottom-sheet]");
  assert.ok(sheet, "a bottom sheet");
  const rows = [...sheet.querySelectorAll<HTMLButtonElement>("[data-input-row]")];
  assert.equal(rows.length, 6);
  assert.ok(rows.every((r) => /\bmin-h-11\b/.test(r.className)), "rows a finger can hit (44px)");
  assert.equal(rows.at(-1)!.getAttribute("aria-current"), "true");
  assert.match(rows[0]!.textContent ?? "", /#1/);
  await click(rows[2]!);
  await settle(300);
  assert.deepEqual(jumps, [4]);
  assert.ok(!document.querySelector("[data-bottom-sheet]"), "the sheet closed");
});

test("a narrow view with a mouse: the header's button opens the list as a popover", async () => {
  paneWidth = 400;
  const all = turns(4);
  serve(all);
  await mount("narrow", { ready: true, window: windowOf(all) });
  assert.ok(!rail());
  await click(document.querySelector("[data-input-list-button]")!);
  await settle();
  assert.ok(!document.querySelector("[data-bottom-sheet]"));
  assert.equal(document.querySelectorAll("[data-input-list] [data-input-row]").length, 4);
});

test("rail stays stable without oscillating across 479/480/488/495/496px when wrapped in the transcript column", async () => {
  const all = turns(4);
  serve(all);
  paneWidth = 479;
  await mount("threshold-stability", { ready: true, window: windowOf(all) });

  const col = document.querySelector<HTMLElement>("[data-transcript-column]")!;
  assert.ok(col, "transcript column wrapper is mounted inside the outer rail row");

  for (const [width, expectedShown] of [
    [479, false],
    [480, true],
    [488, true],
    [495, true],
    [496, true],
  ] as const) {
    paneWidth = width;
    for (let tick = 0; tick < 4; tick++) {
      await React.act(async () => triggerResize());
      assert.equal(
        Boolean(rail()),
        expectedShown,
        `paneWidth=${width}px (tick ${tick}) keeps railShown=${expectedShown} without oscillating`,
      );
      assert.equal(
        Boolean(document.querySelector("[data-input-list-button]")),
        !expectedShown,
        `paneWidth=${width}px (tick ${tick}) keeps header button complementary`,
      );
      assert.equal(
        col.clientWidth,
        expectedShown ? width - 16 : width,
        `paneWidth=${width}px inner transcript column reflects the 16px rail without feeding back into railShown`,
      );
    }
  }
});

test("the rail's list opens on the input the reader is in, focused there, not on its first row", async () => {
  const all = turns(30);
  serve(all);
  await mount("focus", { ready: true, window: windowOf(all) });
  await click(document.querySelector("[data-input-rail-list]")!);
  await settle();
  const current = document.querySelector("[data-input-list] [data-input-row][aria-current]");
  assert.equal(current?.getAttribute("data-input-row"), "58", "the newest is current");
  assert.ok(document.activeElement === current, "the current row has the focus");
});

for (const [name, status, body] of [
  ["an older server (404)", 404, { error: "not found" }],
  ["an agent that does not offer the route (403 not_offered)", 403, { error: "not_offered", message: "the device you reach does not offer that to other devices" }],
] as const) {
  test(`${name}: the window's inputs, no error, and no session on that server asked again`, async () => {
    holdClock();
    const all = turns(500);
    answer = () => Response.json(body, { status });
    railHeight = 10_000;
    await mount(`absent-${status}`, { ready: true, window: windowOf(all, 100) });
    assert.equal(inputRequests().length, 1);
    assert.equal(dots().length, 50, "the 50 prompts the window holds");
    assert.ok(!document.querySelector('[data-signal="failed"]'), "no error shown");
    await click(document.querySelector("[data-input-rail-list]")!);
    await settle();
    assert.ok(document.querySelector("[data-input-window-only]"), "the list says it is the loaded part only");
    await click(document.querySelector("[data-input-rail-list]")!);
    await settle();
    await click(dots()[0]!);
    assert.deepEqual(jumps, [900], "still a way to the window's inputs");
    // Opened again past the wait: still not asked.
    clock = REASK_MS + 1;
    await click(document.querySelector("[data-input-rail-list]")!);
    await settle();
    assert.equal(inputRequests().length, 1);
    await React.act(async () => mounted?.unmount());
    mounted = null;
    await mount(`absent-${status}`, { ready: true, window: windowOf(all, 100) });
    assert.equal(inputRequests().length, 1, "the session is not asked again while the page is open");
    await React.act(async () => mounted?.unmount());
    mounted = null;
    const other = turns(8);
    await mount(`absent-${status}-other`, { ready: true, window: windowOf(other) });
    assert.equal(inputRequests().length, 1, "nor another session on the same server");
    assert.equal(dots().length, 8, "which shows what its window holds");
  });
}

test("an offline copy that cannot answer (503): the window's inputs, then the whole list once the device is back", async () => {
  const all = turns(300);
  answer = () => Response.json({ error: "machine_offline", message: "offline", hint: "offline" }, { status: 503 });
  railHeight = 10_000;
  await mount("offline", { ready: true, window: windowOf(all, 40) });
  assert.equal(inputRequests().length, 1);
  assert.equal(dots().length, 20);
  serve(all);
  const now = Date.now;
  Date.now = () => now() + REASK_MS + 1;
  try {
    await update({ ready: false });
    assert.equal(inputRequests().length, 1, "nothing asked while away");
    await update({ ready: true });
  } finally {
    Date.now = now;
  }
  assert.equal(inputRequests().length, 2, "asked again when back");
  assert.equal(dots().length, 300);
});

/* ── asked again, and what is called off ───────────────────────────────── */

test("a 503 the feed is back from within REASK_MS: asked again when REASK_MS is up, not dropped", async () => {
  holdClock();
  const all = turns(300);
  answer = offline;
  railHeight = 10_000;
  await mount("offline-soon", { ready: true, window: windowOf(all, 40) });
  assert.equal(inputRequests().length, 1);
  serve(all);
  await update({ ready: false });
  clock = REASK_MS - 500;
  await update({ ready: true });
  const scroller = document.querySelector(".transcript-scroll")!;
  for (let i = 0; i < 10; i++) scroller.dispatchEvent(new window.Event("scroll"));
  await settle();
  assert.equal(inputRequests().length, 1, "not yet, and a scroll asks nothing");
  await settle(700);
  assert.equal(inputRequests().length, 2, "asked once REASK_MS was up");
  assert.equal(dots().length, 300);
  clock = 5 * REASK_MS;
  await settle(150);
  assert.equal(inputRequests().length, 2, "and only once");
});

test("a request that fails while the view stays live (500): asked again once, REASK_MS after it", async () => {
  holdClock();
  const all = turns(300);
  answer = () => {
    clock = REASK_MS - 300; // the answer was slow to come
    serve(all);
    return failing();
  };
  railHeight = 10_000;
  await mount("error-live", { ready: true, window: windowOf(all, 40) });
  assert.equal(inputRequests().length, 1);
  assert.equal(dots().length, 20, "the window's, meanwhile");
  await settle(450);
  assert.equal(inputRequests().length, 2);
  assert.equal(dots().length, 300);
});

test("one more try only: a second failure waits for the feed's next return, never a loop", async () => {
  holdClock();
  answer = () => {
    clock += REASK_MS - 300;
    return failing();
  };
  railHeight = 10_000;
  await mount("error-twice", { ready: true, window: windowOf(turns(300), 40) });
  await settle(450);
  assert.equal(inputRequests().length, 2, "the one more try");
  clock += 6 * REASK_MS;
  await settle(450);
  assert.equal(inputRequests().length, 2, "no third on its own");
  await update({ ready: false });
  await update({ ready: true });
  assert.equal(inputRequests().length, 3, "the feed back allows one more");
  clock += 6 * REASK_MS;
  await settle(450);
  assert.equal(inputRequests().length, 3);
});

test("the route's own 404, no transcript there yet, is not the server's: asked again later, and on the next visit", async () => {
  holdClock();
  const all = turns(30);
  answer = () => {
    clock = REASK_MS - 300;
    return Response.json({ error: "session not found" }, { status: 404 });
  };
  railHeight = 10_000;
  await mount("not-yet", { ready: true, window: windowOf(all, 10) });
  assert.equal(inputRequests().length, 1);
  await settle(450);
  assert.equal(inputRequests().length, 2, "asked again");
  await React.act(async () => mounted?.unmount());
  mounted = null;
  serve(all);
  await mount("not-yet", { ready: true, window: windowOf(all, 10) });
  assert.equal(inputRequests().length, 3, "not remembered as a server without the route");
  assert.equal(dots().length, 30);
});

test("the route's own 404 marks nothing for the server: another session there is still asked", async () => {
  answer = () => Response.json({ error: "session not found" }, { status: 404 });
  await mount("gone-session", { ready: true, window: windowOf(turns(5)) });
  assert.equal(inputRequests().length, 1);
  await React.act(async () => mounted?.unmount());
  mounted = null;
  const other = turns(30);
  serve(other);
  await mount("other-session", { ready: true, window: windowOf(other, 10) });
  assert.equal(inputRequests().length, 2, "asked");
  assert.equal(dots().length, 30);
});

test("a view of something that is no agent session asks nothing, and marks nothing for the server", async () => {
  serve(turns(5));
  await mount("not-a-session", { ready: true, window: windowOf(turns(5)) }, "plugin");
  assert.equal(inputRequests().length, 0, "nothing to ask");
  await React.act(async () => mounted?.unmount());
  mounted = null;
  await mount("a-session", { ready: true, window: windowOf(turns(5)) });
  assert.equal(inputRequests().length, 1, "a session on the same server is asked");
});

test("a view that moves on from something that is no agent session to one asks once, and calls nothing off", async () => {
  serve(turns(5));
  await mount("not-a-session-first", { ready: true, window: windowOf(turns(5)) }, "plugin");
  assert.equal(inputRequests().length, 0);
  await rerender("a-session-next", "claude");
  assert.equal(inputRequests().length, 1, "one request");
  assert.ok(!inputRequests()[0]!.signal.aborted, "and not one made and dropped");
});

test("a server restarted under a view that stayed live, its socket gone without a `closed` frame: asked again once the feed names a new run", async () => {
  holdClock();
  const all = turns(300);
  await runIs("2026-03-01T09:00:00Z");
  answer = () => Response.json({ error: "not found" }, { status: 404 });
  railHeight = 10_000;
  await mount("restarted", { ready: true, window: windowOf(all, 40) });
  assert.equal(inputRequests().length, 1);
  assert.equal(dots().length, 20);
  // Upgraded in place: the socket closed without a word, the view never left
  // live, and the feed's reconnect says the server started again.
  serve(all);
  clock = REASK_MS + 1;
  await runIs("2026-03-01T09:05:00Z");
  assert.equal(inputRequests().length, 2, "asked once the feed names a new run");
  assert.equal(dots().length, 300, "the whole list");
  await click(document.querySelector("[data-input-rail-list]")!);
  await settle();
  assert.ok(!document.querySelector("[data-input-window-only]"), "no longer the loaded part only");
  await React.act(async () => mounted?.unmount());
  mounted = null;
  await mount("restarted-other", { ready: true, window: windowOf(turns(6)) });
  assert.equal(inputRequests().length, 3, "and the server's other sessions with it");
});

test("a restart soon after the last request: asked when REASK_MS is up, once", async () => {
  holdClock();
  const all = turns(300);
  await runIs("run-1");
  answer = () => Response.json({ error: "not found" }, { status: 404 });
  railHeight = 10_000;
  await mount("restarted-soon", { ready: true, window: windowOf(all, 40) });
  serve(all);
  clock = REASK_MS - 500;
  await runIs("run-2");
  assert.equal(inputRequests().length, 1, "not yet");
  await settle(700);
  assert.equal(inputRequests().length, 2, "asked once REASK_MS was up");
  assert.equal(dots().length, 300);
  clock = 5 * REASK_MS;
  await settle(150);
  assert.equal(inputRequests().length, 2, "and only once");
});

test("a reconnect to the same run asks nothing; a new run still without the list is asked once, then none of its sessions", async () => {
  holdClock();
  await runIs("run-1");
  answer = () => Response.json({ error: "not_offered", message: "the device you reach does not offer that to other devices" }, { status: 403 });
  railHeight = 10_000;
  await mount("still-old", { ready: true, window: windowOf(turns(300), 40) });
  assert.equal(inputRequests().length, 1);
  clock = REASK_MS + 1;
  // A blip: the view away and back, the feed again on the run it was on.
  await update({ ready: false });
  await runIs("run-1");
  await update({ ready: true });
  assert.equal(inputRequests().length, 1, "the same run: nothing asked");
  // Restarted, still without the route; this time a `closed` frame came first.
  await update({ ready: false });
  await runIs("run-2");
  assert.equal(inputRequests().length, 1, "nothing asked while away");
  await update({ ready: true });
  assert.equal(inputRequests().length, 2, "asked once for the new run");
  clock = 10 * REASK_MS;
  await settle(200);
  await click(document.querySelector("[data-input-rail-list]")!);
  await settle();
  assert.ok(document.querySelector("[data-input-window-only]"), "still the loaded part only");
  assert.equal(inputRequests().length, 2, "no more");
  await React.act(async () => mounted?.unmount());
  mounted = null;
  await mount("still-old-other", { ready: true, window: windowOf(turns(6)) });
  assert.equal(inputRequests().length, 2, "nor another session there");
});

test("the feed's first word after the mark is no restart, nor is the device's copy speaking; the next run is", async () => {
  holdClock();
  answer = () => Response.json({ error: "not found" }, { status: 404 });
  await mount("first-word", { ready: true, window: windowOf(turns(30), 10) });
  assert.equal(inputRequests().length, 1, "asked before the feed said which run it reached");
  clock = REASK_MS + 1;
  await runIs("run-1");
  assert.equal(inputRequests().length, 1, "the run that answered");
  await runIs("run-0", true);
  assert.equal(inputRequests().length, 1, "the copy's word is about no run");
  await runIs("run-1");
  assert.equal(inputRequests().length, 1);
  serve(turns(30));
  await runIs("run-2");
  assert.equal(inputRequests().length, 2, "a new run is asked");
  assert.equal(dots().length, 30);
});

test("opening the list after a failure, REASK_MS on, asks again, and the later try it stands for does not fire", async () => {
  holdClock();
  const all = turns(60);
  answer = () => {
    clock = REASK_MS - 600; // the later try is due in 600ms
    return failing();
  };
  railHeight = 10_000;
  await mount("opened-retry", { ready: true, window: windowOf(all, 40) });
  assert.equal(inputRequests().length, 1);
  serve(all);
  clock = REASK_MS + 1;
  await click(document.querySelector("[data-input-rail-list]")!);
  await settle();
  assert.equal(inputRequests().length, 2, "asked as the list opened");
  assert.equal(document.querySelectorAll("[data-input-list] [data-input-row]").length, 60);
  await settle(800);
  assert.equal(inputRequests().length, 2, "the later try was called off");
});

test("a transcript rewritten shorter (the window shrank): what was known is dropped and asked again", async () => {
  const all = turns(40);
  serve(all);
  await mount("shrink", { ready: true, window: windowOf(all) });
  assert.equal(inputRequests().length, 1);
  assert.equal(dots().length, 40);
  const rewritten = turns(10);
  serve(rewritten);
  await update({ window: windowOf(rewritten) });
  assert.equal(inputRequests().length, 2, "asked again");
  assert.equal(dots().length, 10);
});

test("another session in the same view: the request for the first is called off, and its late answer is not drawn", async () => {
  const first = turns(30);
  const held = heldAnswer();
  await mount("switch-a", { ready: true, window: windowOf(first) });
  assert.equal(inputRequests().length, 1);
  const second = turns(3);
  await React.act(async () => setHost({ ready: false, window: windowOf(second) }));
  await rerender("switch-b");
  assert.ok(inputRequests()[0]!.signal.aborted, "called off");
  held.release(Response.json(answerInputs(first, 0, "sig-a", first.length, {})));
  await settle();
  assert.equal(dots().length, 3, "the second session's own");
  assert.equal(inputRequests().length, 1, "nothing asked for it before it is live");
});

test("unmounted: the request in flight is called off, and a later try is not left to fire", async () => {
  holdClock();
  const held = heldAnswer();
  await mount("gone", { ready: true, window: windowOf(turns(5)) });
  await React.act(async () => mounted?.unmount());
  mounted = null;
  assert.ok(inputRequests()[0]!.signal.aborted, "called off");
  held.release(failing());
  answer = () => {
    clock = REASK_MS - 200;
    return failing();
  };
  await mount("gone-later", { ready: true, window: windowOf(turns(5)) });
  assert.equal(inputRequests().length, 2);
  await React.act(async () => mounted?.unmount());
  mounted = null;
  await settle(400);
  assert.equal(inputRequests().length, 2, "nothing asked after the view went away");
});

test("earlier inputs that come back after a fresh answer replaced the page are dropped, not stitched on", async () => {
  holdClock();
  const all = turns(650);
  serve(all);
  railHeight = 10_000;
  await mount("stale-earlier", { ready: true, window: windowOf(all, 100) });
  assert.equal(dots()[0]!.getAttribute("data-input-dot"), "700");
  const grown = turns(700);
  const held = { release: (_: Response) => undefined as void };
  answer = (url) =>
    url.searchParams.has("before")
      ? new Promise<Response>((resolve) => (held.release = resolve))
      : Response.json(answerInputs(grown, 0, `sig-${grown.length}`, grown.length, {}));
  await click(document.querySelector('[data-input-cap="up"]')!);
  assert.equal(inputRequests().at(-1)!.query.get("before"), "700");
  // Meanwhile the transcript grew and the feed came back: a fresh newest page.
  await update({ ready: false, window: windowOf(grown, 100) });
  clock = REASK_MS + 1;
  await update({ ready: true });
  assert.equal(dots()[0]!.getAttribute("data-input-dot"), "800", "the fresh page");
  held.release(Response.json(answerInputs(all, 0, `sig-${all.length}`, all.length, { before: 700 })));
  await settle();
  assert.equal(dots()[0]!.getAttribute("data-input-dot"), "800", "the late earlier ones are dropped");
  assert.equal(dots().length, 300);
});

test("what a live session adds after the answer is drawn without asking", async () => {
  const all = turns(4);
  serve(all);
  await mount("live-tail", { ready: true, window: windowOf(all) });
  assert.equal(dots().length, 4);
  const grown = [...all, prompt(8), reply(9)];
  await update({ window: windowOf(grown) });
  assert.equal(dots().length, 5);
  assert.equal(dots().at(-1)!.getAttribute("aria-label"), "input 5 of 5: Prompt number 8");
  assert.equal(inputRequests().length, 1);
});

test("a jump that lands on a row that is no input asks again, once", async () => {
  const all = turns(4);
  serve(all);
  await mount("rewritten", { ready: true, window: windowOf(all) });
  // The transcript was rewritten under the answer: item 2 is an answer now.
  const rewritten = [...all];
  rewritten[2] = reply(2);
  await update({ window: { ...windowOf(rewritten), totalItems: rewritten.length } });
  await click(dotFor(2));
  await React.act(async () => settleJump?.("landed"));
  await settle();
  assert.equal(inputRequests().length, 2, "asked again");
  await click(dots()[0]!);
  rewritten[0] = reply(0);
  await update({ window: windowOf(rewritten) });
  await React.act(async () => settleJump?.("landed"));
  await settle();
  assert.equal(inputRequests().length, 2, "but only once");
});

test("a jump that could not get there says so on its dot for a moment; a second click while it runs stops it", async () => {
  const all = turns(3);
  serve(all);
  await mount("failed", { ready: true, window: windowOf(all) });
  await click(dotFor(0));
  assert.match(dotFor(0).getAttribute("aria-label") ?? "", /going to this input/);
  await React.act(async () => settleJump?.("failed"));
  assert.equal(dotFor(0).getAttribute("data-signal"), "failed");
  await settle(FAILED_MS + 100);
  assert.equal(dotFor(0).getAttribute("data-signal"), null, "gone after a moment");
  await click(dotFor(2));
  await click(dotFor(2));
  assert.equal(cancels, 1, "the running jump was stopped");
});

test("every word the rail and its list say is translated in each language the app speaks", async () => {
  const { readFileSync } = await import("node:fs");
  const { zhCN } = await import("../src/i18n/zh-CN.js");
  const { zhTW } = await import("../src/i18n/zh-TW.js");
  const { ja } = await import("../src/i18n/ja.js");
  const keys = new Set<string>();
  for (const file of ["input-rail.tsx", "input-list.tsx", "use-input-rail.ts", "input-index.ts"]) {
    const source = readFileSync(new URL(`../src/features/sessions/${file}`, import.meta.url), "utf8");
    for (const match of source.matchAll(/\bt\("((?:[^"\\]|\\.)+)"/g)) keys.add(match[1]!);
  }
  assert.ok(keys.size >= 15, `the rail's words were found (${keys.size})`);
  const missing = [...keys].flatMap((key) =>
    Object.entries({ "zh-CN": zhCN, "zh-TW": zhTW, ja }).flatMap(([lang, table]) => (key in table ? [] : [`${lang}: ${key}`])),
  );
  assert.deepEqual(missing, []);
});

test("flush 5-char input rail counts tighten letter-spacing while 1–4 char and non-flush desktop counts stay untouched", async () => {
  const { I18nextProvider } = await import("react-i18next");
  const { makeI18n } = await import("./render.js");
  const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });
  const noop = () => {};
  const sampleInputs = Array.from({ length: 12 }, (_, i) => ({
    index: i * 2,
    at: "2026-11-15T09:00:00Z",
    preview: `Input ${i}`,
    more: false,
    images: 0,
    files: 0,
  }));
  const makeView = (earlier: number) => ({
    list: { origin: "person" as const, inputs: sampleInputs, total: sampleInputs.length + earlier, truncated: true, windowOnly: false },
    counts: { person: sampleInputs.length + earlier, peer: 0 },
    origin: "person" as const,
    switchable: false,
    setOrigin: noop,
    ready: true,
    windowOnly: false,
    railShown: true,
    buttonShown: true,
    sheet: false,
    current: sampleInputs.length - 1,
    jumping: null,
    failed: null,
    paging: null,
    jump: noop,
    cancel: noop,
    loadingEarlier: false,
    loadEarlier: noop,
    opened: noop,
  });

  const probe = document.createElement("div");
  document.body.appendChild(probe);
  const r = createRoot(probe);
  const renderCap = async (earlier: number, flush: boolean) => {
    await React.act(async () => {
      r.render(
        <I18nextProvider i18n={i18n}>
          <InputRail rail={makeView(earlier)} flush={flush} />
        </I18nextProvider>,
      );
    });
    const span = probe.querySelector('[data-input-cap="up"] > span');
    assert.ok(span, `expected up cap for earlier=${earlier} flush=${flush}`);
    return { text: span.textContent, tokens: span.className.split(/\s+/).filter(Boolean) };
  };

  try {
    // 5-char counts in flush panes get tight tracking.
    for (const [earlier, expected] of [
      [100_000, "+100K"],
      [999_999, "+999K"],
    ] as const) {
      const cap = await renderCap(earlier, true);
      assert.equal(cap.text, expected);
      assert.ok(cap.tokens.includes("self-start"));
      assert.ok(cap.tokens.includes("tracking-[-0.11em]"), `${expected} in flush pane tightens tracking`);
    }

    // 1–4 char counts in flush panes stay untouched (no tracking override).
    for (const [earlier, expected] of [
      [5, "+5"],
      [999, "+999"],
      [1_000, "+1K"],
      [10_000, "+10K"],
      [99_999, "+99K"],
      [1_000_000, "+1M"],
    ] as const) {
      const cap = await renderCap(earlier, true);
      assert.equal(cap.text, expected);
      assert.ok(cap.tokens.includes("self-start"));
      assert.equal(
        cap.tokens.some((c) => c.includes("tracking-")),
        false,
        `${expected} must not alter tracking`,
      );
    }

    // Non-flush (single-column beside list) only scopes tight tracking to max-md, leaving desktop untouched.
    const nonFlushLong = await renderCap(999_999, false);
    assert.equal(nonFlushLong.text, "+999K");
    assert.ok(nonFlushLong.tokens.includes("max-md:self-start"));
    assert.ok(nonFlushLong.tokens.includes("max-md:tracking-[-0.11em]"));
    assert.equal(nonFlushLong.tokens.includes("tracking-[-0.11em]"), false);
  } finally {
    await React.act(async () => r.unmount());
    probe.remove();
  }
});

test("when a live trailing window trims past page.upTo, the index backfills so earlier inputs and the rail do not disappear", async () => {
  holdClock();
  // Initial transcript: 100 items with only 1 person input at index 0.
  const initial: TranscriptItem[] = [prompt(0), ...Array.from({ length: 99 }, (_, i) => reply(i + 1))];
  serve(initial);
  await mount("trailing-gap", { ready: true, window: windowOf(initial, 100) });
  assert.equal(inputRequests().length, 1);
  assert.ok(!rail(), "one input alone does not draw the rail");

  // Session stays live and adds a second person input at index 110, then grows to 800 items.
  const grown800: TranscriptItem[] = [
    ...initial,
    ...Array.from({ length: 10 }, (_, i) => reply(100 + i)),
    prompt(110),
    ...Array.from({ length: 689 }, (_, i) => reply(111 + i)),
  ];
  serve(grown800);
  await update({ window: windowOf(grown800, 800) });
  assert.equal(inputRequests().length, 1, "still covered by page + window, no extra request");
  assert.ok(rail(), "both inputs are visible in the rail");
  assert.deepEqual(dots().map((d) => Number(d.dataset.inputDot)), [0, 110]);

  // Item 801 trims the trailing window to [201, 801): index 110 falls into the gap [100, 201).
  const grown801: TranscriptItem[] = [...grown800, reply(800)];
  serve(grown801);
  clock = REASK_MS + 1;
  await update({ window: windowOf(grown801, 600) });
  assert.equal(inputRequests().length, 2, "window start moving past page.upTo triggers a backfill");
  assert.ok(rail(), "the rail does not disappear after the window trims past index 110");
  assert.deepEqual(dots().map((d) => Number(d.dataset.inputDot)), [0, 110]);
});

test("trailing-window backfill is throttled to the reask interval and coalesces rapid trims", async () => {
  holdClock();
  const initial: TranscriptItem[] = [prompt(0), ...Array.from({ length: 99 }, (_, i) => reply(i + 1))];
  serve(initial);
  await mount("trailing-throttle", { ready: true, window: windowOf(initial, 100) });
  assert.equal(inputRequests().length, 1);

  const grown801: TranscriptItem[] = [
    ...initial,
    ...Array.from({ length: 10 }, (_, i) => reply(100 + i)),
    prompt(110),
    ...Array.from({ length: 690 }, (_, i) => reply(111 + i)),
  ];
  serve(grown801);
  // Still inside the throttle window: should defer rather than fire immediately.
  clock = REASK_MS - 350;
  await update({ window: windowOf(grown801, 600) });
  assert.equal(inputRequests().length, 1, "deferred while inside the throttle interval");

  // Another trim before the timer fires must coalesce into the single pending backfill.
  const grown802: TranscriptItem[] = [...grown801, reply(801)];
  serve(grown802);
  await update({ window: windowOf(grown802, 600) });
  assert.equal(inputRequests().length, 1, "rapid trims coalesce into one scheduled backfill");

  await settle(500);
  assert.equal(inputRequests().length, 2, "fires once after the throttle interval elapses");
  assert.ok(rail(), "rail recovers once backfill resolves");
  assert.deepEqual(dots().map((d) => Number(d.dataset.inputDot)), [0, 110]);
});

test("trailing-window backfill on a peer-driven session refreshes the active peer page without looping", async () => {
  holdClock();
  // One person input + two peer inputs so autoOrigin selects peer while chosen remains null.
  const initial: TranscriptItem[] = [
    prompt(0),
    reply(1),
    peerMessage(2),
    reply(3),
    peerMessage(4),
    ...Array.from({ length: 95 }, (_, i) => reply(5 + i)),
  ];
  serve(initial);
  await mount("trailing-peer", { ready: true, window: windowOf(initial, 100) });
  // Initial fetch (origin=null -> person) + peer page fetch (origin=peer).
  assert.equal(rail()?.getAttribute("data-input-rail"), "peer");
  const beforeBackfill = inputRequests().length;

  const grown801: TranscriptItem[] = [
    ...initial,
    ...Array.from({ length: 10 }, (_, i) => reply(100 + i)),
    peerMessage(110),
    ...Array.from({ length: 690 }, (_, i) => reply(111 + i)),
  ];
  serve(grown801);
  clock = REASK_MS + 1;
  await update({ window: windowOf(grown801, 600) });
  assert.equal(inputRequests().length, beforeBackfill + 1, "one backfill request for the active peer page");
  assert.equal(inputRequests().at(-1)!.query.get("origin"), "peer");
  assert.deepEqual(dots().map((d) => Number(d.dataset.inputDot)), [2, 4, 110]);

  clock = 3 * REASK_MS;
  await settle(150);
  assert.equal(inputRequests().length, beforeBackfill + 1, "no loop after peer page catches up");
});

test("further trailing trims while a backfill request is in flight do not schedule a redundant follow-up request", async () => {
  holdClock();
  const initial: TranscriptItem[] = [prompt(0), ...Array.from({ length: 99 }, (_, i) => reply(i + 1))];
  serve(initial);
  await mount("trailing-inflight", { ready: true, window: windowOf(initial, 100) });
  assert.equal(inputRequests().length, 1);

  // First trim past page.upTo (100) starts request #2, held in flight.
  const grown750: TranscriptItem[] = [
    ...initial,
    ...Array.from({ length: 10 }, (_, i) => reply(100 + i)),
    prompt(110),
    ...Array.from({ length: 639 }, (_, i) => reply(111 + i)),
  ];
  const held = heldAnswer();
  clock = REASK_MS + 1;
  await update({ window: windowOf(grown750, 600) });
  assert.equal(inputRequests().length, 2, "backfill request #2 is in flight");

  // While request #2 is still in flight, another trim advances startIndex further past page.upTo.
  // Advance the clock close to askedAt + REASK_MS so any wrongly scheduled timer would fire soon.
  const grown801: TranscriptItem[] = [...grown750, ...Array.from({ length: 51 }, (_, i) => reply(750 + i))];
  clock = 2 * REASK_MS - 250;
  await update({ window: windowOf(grown801, 600) });
  assert.equal(inputRequests().length, 2, "in-flight request is not aborted or duplicated");

  // Request #2 resolves with upTo=801, covering startIndex=201.
  held.release(Response.json(answerInputs(grown801, 0, `sig-${grown801.length}`, grown801.length, { origin: "person" })));
  await settle(450);
  assert.equal(inputRequests().length, 2, "no redundant follow-up request fires after the in-flight backfill resolves");
  assert.deepEqual(dots().map((d) => Number(d.dataset.inputDot)), [0, 110]);
});
