// When the composer's own queue may go, and when a message typed into it goes
// now — mounted for real against a fake device:
//
// - asked a question, the agent takes the next message as its answer, so what
//   this tab queued before stays queued — whether the question has a card or
//   not (no `tool_use` id, or a resident that only says it is `asking`). One
//   with no card is answered from here: a typed answer goes now, past the
//   queue, which then drains in its order. A pending permission is no question;
//   the queue drains past it.
// - a state not known as it is now (`live` false: a copy read back from the
//   device, a page just shown again) is acted on by nobody: the queue waits, a
//   typed message joins it as `saved`, a permission prompt is not offered.
// - neither is an ACP agent its device's list has not said is there yet.
// - the one-send-at-a-time lock is never left taken: not by a slow send across
//   a scope change and back, nor under StrictMode's replayed effects.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";
import { messageRoute, seedId, UUID } from "./message-route.js";

const harness = await bootLiveTest({ act: true, resizeObserver: true });
const { act } = await import("react");
const { Composer } = await import("../src/features/sessions/composer.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { flushSessionDraft } = await import("../src/features/sessions/session-draft.js");
const { machineStorageKey } = await import("../src/lib/machines/storage.js");
const { acpAgentsKey } = await import("../src/features/sessions/acp-agent.js");
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
type Transport = import("../src/lib/transport/index.js").Transport;
type Source = "claude" | "codex" | "acp";

const { LOCAL } = harness;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));

interface Posted {
  path: string;
  body: Record<string, unknown>;
}

const AGENTS = { agents: [{ id: "helper", name: "Helper" }], presets: [] };
const READS: Record<string, unknown> = {
  "/api/prefs": { composerSend: "enter", transcriptStyle: "flat" },
  "/api/composer-prefs": { defaults: {}, sessions: {} },
  "/api/models": { source: "cache", models: [{ id: "sonnet", label: "Sonnet", efforts: ["low", "high"], defaultEffort: "high" }] },
  "/api/accounts": { accounts: [], local: null },
  "/api/quota": { accounts: [], claude: null, codex: null },
};

/** A message's answer the test lets go of (`release`), so a send can still be out when the test moves on. */
function held() {
  const waiting: (() => void)[] = [];
  return {
    wait: () => new Promise<void>((resolve) => waiting.push(resolve)),
    release: () => waiting.splice(0).forEach((go) => go()),
  };
}

/**
 * The device: messages and decisions recorded and answered (after `gate`, if
 * one is given; the `n`th message refused with `refuse(n)`'s body, as 409); the
 * ACP agent list as `agents` answers it.
 *
 * A message is answered as the device's route answers it (`messageRoute`):
 * one whose `clientMessageId` is not a UUID is refused, and one already taken
 * under its id is answered again as the first time, `duplicate`. The `n`th
 * message gets no answer at all if `lose(n, body)` says so (the device has not
 * taken it yet; the test has it taken when it likes, by `route`); the receipts
 * are what `receipts` says of the ids asked about.
 */
function device(
  posted: Posted[],
  opts: {
    gate?: () => Promise<void>;
    agents?: () => Promise<unknown>;
    refuse?: (n: number) => Record<string, unknown> | null;
    lose?: (n: number, body: Record<string, unknown>) => boolean;
    receipts?: (ids: string[]) => { receipts: unknown[]; unknown: string[] };
  } = {},
  route = messageRoute(),
): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "GET" && url.pathname === "/api/acp/agents") return Response.json(await (opts.agents?.() ?? AGENTS));
      if (request.method === "GET" && url.pathname in READS) return Response.json(READS[url.pathname]);
      if (request.method === "GET" && url.pathname.endsWith("/receipts")) {
        const ids = (url.searchParams.get("ids") ?? "").split(",").filter(Boolean);
        return Response.json(opts.receipts?.(ids) ?? { receipts: [], unknown: [] });
      }
      if (url.pathname.endsWith("/checklist")) return Response.json({ done: 0, total: 0, items: [] });
      if (request.method === "POST") {
        const body = ((await request.json().catch(() => ({}))) ?? {}) as Record<string, unknown>;
        posted.push({ path: url.pathname, body });
        if (url.pathname.endsWith("/message")) {
          const n = posted.filter((p) => p.path.endsWith("/message")).length;
          await opts.gate?.();
          if (opts.lose?.(n, body)) throw new TypeError("network error: no answer");
          const refusal = opts.refuse?.(n);
          if (refusal && typeof body.clientMessageId === "string" && UUID.test(body.clientMessageId)) return Response.json(refusal, { status: 409 });
          return route.answer(body);
        }
        return Response.json({});
      }
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
}

function feed(source: Source, id: string, over: Partial<FeedState> & { summary?: Record<string, unknown> } = {}): FeedState {
  const { summary, ...rest } = over;
  return {
    items: [],
    startIndex: 0,
    endIndex: 0,
    totalItems: 0,
    hasMoreBefore: false,
    summary: {
      source, id, title: "a demo session", cwd: "/home/demo/app", updatedAt: "2026-12-01T10:00:00Z", startedAt: "2026-12-01T09:00:00Z",
      scope: "owned", status: "idle", activity: "idle", unread: false, unreadCount: 0, resident: null,
      ...summary,
    },
    canSend: true, sendBlockReason: null, injection: null, permissions: [], questions: [], receipts: [],
    cliChoice: { model: "sonnet", effort: "high", permission: "acceptEdits", at: "2026-12-01T09:30:00Z" },
    account: null, rotation: null, contextTokens: 1200, contextWindow: 200000, claudeRoot: "local", isLive: true,
    ...rest,
  } as unknown as FeedState;
}

/** A question the agent asked with no card to answer it in: no `tool_use` id. */
const UNCARDED = {
  requestId: "ask-1", toolUseId: null, state: "pending",
  questions: [{ question: "Which branch?", header: "branch", multiSelect: false, options: [{ label: "main", description: "" }] }],
  answers: null, response: null, answeredBy: null, answeredAt: null,
};
const PERMISSION = {
  requestId: "perm-1", toolCallId: "call-1", title: "rm -rf build", toolName: "shell", reason: "Deletes a directory", input: "{}",
  options: [{ id: "once", name: "Allow once", kind: "allow_once" }, { id: "deny", name: "Deny", kind: "reject_once" }],
  state: "pending", selectedOptionId: null, answeredBy: null, answeredAt: null, createdAt: "2026-12-01T10:00:00Z",
};
const resident = (over: Record<string, unknown>) => ({ phase: "working", queued: 0, queuedMessages: [], background: 0, ...over });

/** Messages queued before the composer opens, each under an id of its own the device takes (a UUID); their ids. */
function seedOutbox(source: Source, id: string, texts: string[]): string[] {
  const outbox = texts.map((text) => ({ clientMessageId: seedId(), text, state: "saved" }));
  localStorage.setItem(machineStorageKey(LOCAL, `queue.${source}.${id}`), JSON.stringify(outbox));
  return outbox.map((m) => m.clientMessageId);
}
const outboxOf = (source: Source, id: string) => JSON.parse(localStorage.getItem(machineStorageKey(LOCAL, `queue.${source}.${id}`)) ?? "[]") as { text: string }[];

/** A composer whose feed state and liveness the test moves on. */
async function mountComposer(
  transport: Transport,
  source: Source,
  id: string,
  initial: FeedState,
  opts: { live?: boolean; strict?: boolean; agentsKnown?: boolean; onQueueChanged?: (asked?: { doubt?: boolean }) => void } = {},
) {
  harness.openLocalMachine(transport);
  let move!: (next: { detail: FeedState; live: boolean }) => void;
  let current = { detail: initial, live: opts.live ?? true };
  const drafts = createDraftStore();
  function Pane() {
    const [state, setState] = React.useState(current);
    move = setState;
    return <Composer source={source} id={id} detail={state.detail} live={state.live} drafts={drafts} subtasks={[]} onQueueChanged={opts.onQueueChanged ?? (() => undefined)} />;
  }
  const tree = opts.strict ? (
    <React.StrictMode>
      <Pane />
    </React.StrictMode>
  ) : (
    <Pane />
  );
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(tree, {
      flushMs: 60,
      seed: (client) => {
        if (opts.agentsKnown !== false) client.setQueryData(acpAgentsKey(LOCAL), AGENTS);
      },
    });
  });
  const to = (next: Partial<typeof current>) =>
    act(async () => {
      current = { ...current, ...next };
      move(current);
    });
  return {
    ...page,
    move: (detail: FeedState) => to({ detail }),
    live: (live: boolean) => to({ live }),
    unmount: () => {
      flushSessionDraft();
      page.unmount();
      localStorage.clear();
    },
  };
}

const messages = (posted: Posted[]) => posted.filter((p) => p.path.endsWith("/message")).map((p) => p.body.text);
const ids = (posted: Posted[]) => posted.filter((p) => p.path.endsWith("/message")).map((p) => p.body.clientMessageId);
const play = () => document.querySelector<HTMLButtonElement>('button[title="send this queued message now"]');
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const nativeValue = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!;
async function typeAndSend(text: string) {
  const box = document.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    nativeValue.call(box, text);
    box.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await act(async () => void box.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));
}
async function pressPlay() {
  const button = play();
  if (!button) return;
  await act(async () => void click(button));
  await settle();
}

/* ── a question with no card ────────────────────────────────────────────── */

test("a question with no card holds the queue, its typed answer goes now past it, and the queue drains after", async (t) => {
  const posted: Posted[] = [];
  const id = "no-card";
  const [queued] = seedOutbox("claude", id, ["queued before the question"]);
  const page = await mountComposer(device(posted), "claude", id, feed("claude", id, { canSend: false }));
  t.after(() => page.unmount());
  await page.move(feed("claude", id, { questions: [UNCARDED] as never }));
  await settle(80);
  assert.deepEqual(messages(posted), [], "the drain does not send a message written before the question as its answer");
  await pressPlay();
  assert.deepEqual(messages(posted), [], "nor does ▶");

  assert.ok(document.querySelector('button[aria-label="send as your answer"]'), "the box says what typing does now");
  await typeAndSend("use main");
  await until("the typed answer", () => messages(posted).length === 1);
  assert.deepEqual(messages(posted), ["use main"], "the answer goes now, past the held queue");
  await settle(80);
  assert.deepEqual(messages(posted), ["use main"], "and the queue still waits while the question is open");

  await page.move(feed("claude", id, { questions: [{ ...UNCARDED, state: "answered" }] as never }));
  await until("the queue to drain", () => messages(posted).length === 2);
  assert.deepEqual(messages(posted), ["use main", "queued before the question"], "answered: the queue goes on, in its order");
  assert.equal(ids(posted)[1], queued, "under the id it was queued with");
  await until("the device's answer", () => outboxOf("claude", id).length === 0);
});

test("a resident that only says it is asking holds the queue the same way", async (t) => {
  const posted: Posted[] = [];
  const id = "asking-only";
  seedOutbox("claude", id, ["after the question"]);
  const page = await mountComposer(device(posted), "claude", id, feed("claude", id, { summary: { resident: resident({ asking: true }) } }));
  t.after(() => page.unmount());
  await settle(80);
  assert.deepEqual(messages(posted), [], "asking, with no record yet: nothing queued is its answer");
  await pressPlay();
  assert.deepEqual(messages(posted), [], "not by ▶ either");
  await page.move(feed("claude", id, { summary: { resident: resident({ asking: false }) } }));
  await until("the queue to drain", () => messages(posted).length === 1);
  assert.deepEqual(messages(posted), ["after the question"]);
});

test("a pending permission is no question: the queue drains past it", async (t) => {
  const posted: Posted[] = [];
  const id = "permission-only";
  seedOutbox("claude", id, ["carry on after that"]);
  const page = await mountComposer(
    device(posted),
    "claude",
    id,
    feed("claude", id, { permissions: [PERMISSION] as never, summary: { resident: resident({ asking: true }) } }),
  );
  t.after(() => page.unmount());
  await until("the queue to drain", () => messages(posted).length === 1);
  assert.deepEqual(messages(posted), ["carry on after that"]);
});

/* ── a state not known as it is now ─────────────────────────────────────── */

test("a state not known to be current holds the queue, a typed message joins it, and it all goes once it is", async (t) => {
  const posted: Posted[] = [];
  const id = "stale";
  seedOutbox("claude", id, ["first"]);
  const page = await mountComposer(device(posted), "claude", id, feed("claude", id), { live: false });
  t.after(() => page.unmount());
  await settle(80);
  assert.deepEqual(messages(posted), [], "a copy's, or a hidden page's, state sends nothing on its own");
  await pressPlay();
  assert.deepEqual(messages(posted), [], "nor by ▶");
  assert.ok(document.querySelector('button[aria-label="add to queue"]'), "what is typed now is queued, and the button says so");
  await typeAndSend("second");
  await settle(80);
  assert.deepEqual(messages(posted), [], "the typed message waits too");
  assert.match(document.body.textContent ?? "", /second/, "listed in the queue, kept");
  assert.equal(document.querySelector("textarea")!.value, "", "and the box is free to type the next");

  await page.live(true);
  await until("both, in order", () => messages(posted).length === 2);
  assert.deepEqual(messages(posted), ["first", "second"]);
});

test("a permission prompt is not offered while the state is not known to be current", async (t) => {
  const posted: Posted[] = [];
  const id = "stale-permission";
  const page = await mountComposer(device(posted), "claude", id, feed("claude", id, { permissions: [PERMISSION] as never }), { live: false });
  t.after(() => page.unmount());
  await settle();
  const allow = () => document.querySelector<HTMLButtonElement>('[data-permission-option="once"]');
  assert.ok(allow(), "drawn");
  assert.equal(allow()!.closest("fieldset")?.disabled, true, "but not to be pressed yet");
  await act(async () => void click(allow()!));
  await settle();
  assert.deepEqual(posted, [], "a press sends nothing");
  await page.live(true);
  assert.equal(allow()!.closest("fieldset")?.disabled, false, "once current, it can be decided");
  await act(async () => void click(allow()!));
  await until("the decision", () => posted.length === 1);
  assert.match(posted[0]!.path, /\/permissions\/perm-1$/);
});

/* ── an ACP agent the list has not said is there ────────────────────────── */

for (const answer of ["there", "gone"] as const) {
  test(`while the device's agent list loads, an ACP session's queue and prompt wait; the agent ${answer}, ${answer === "there" ? "both go" : "nothing does"}`, async (t) => {
    const posted: Posted[] = [];
    const id = `agent-${answer}`;
    let list!: (value: unknown) => void;
    const loaded = new Promise((resolve) => (list = resolve));
    seedOutbox("acp", id, ["one more thing"]);
    const page = await mountComposer(
      device(posted, { agents: () => loaded }),
      "acp",
      id,
      feed("acp", id, { permissions: [PERMISSION] as never, summary: { acpAgent: "helper" } }),
      { agentsKnown: false },
    );
    t.after(() => page.unmount());
    await settle(80);
    const allow = () => document.querySelector<HTMLButtonElement>('[data-permission-option="once"]');
    assert.deepEqual(messages(posted), [], "nothing queued goes to an agent not known to be there");
    assert.equal(allow()?.closest("fieldset")?.disabled ?? true, true, "and the prompt is not offered");
    if (allow()) {
      await act(async () => void click(allow()!));
      await settle();
    }
    assert.deepEqual(posted, [], "a press sends nothing");

    await act(async () => list(answer === "there" ? AGENTS : { agents: [], presets: [] }));
    await settle(120);
    if (answer === "there") {
      await until("the queue to drain", () => messages(posted).length === 1);
      assert.equal(allow()?.closest("fieldset")?.disabled, false, "the prompt is offered");
    } else {
      assert.deepEqual(messages(posted), [], "the agent is gone: nothing goes");
      assert.equal(allow(), null, "and the prompt is a record");
      assert.equal(document.querySelector("textarea")?.disabled, true, "the composer is shut");
    }
  });
}

/* ── the one-send lock ──────────────────────────────────────────────────── */

test("a slow send across the session going another instance's and back does not leave the composer locked", async (t) => {
  const posted: Posted[] = [];
  const id = "slow-scope";
  const gate = held();
  const page = await mountComposer(device(posted, { gate: gate.wait }), "claude", id, feed("claude", id));
  t.after(() => page.unmount());
  await typeAndSend("first");
  await until("the first send", () => messages(posted).length === 1);
  await page.move(feed("claude", id, { summary: { scope: "external" } }));
  await settle();
  await page.move(feed("claude", id));
  await settle();
  await act(async () => gate.release());
  await settle(80);
  await typeAndSend("second");
  await until("the second send", () => messages(posted).length === 2, 3000);
  assert.deepEqual(messages(posted), ["first", "second"]);
});

const EXTERNAL = { error: "external_session", hint: "another instance holds this session" };
const readOnly = () => /another instance holds this session/.test(document.body.textContent ?? "") && !document.querySelector("textarea");

test("a slow send refused as another instance's, the session ours again before the refusal lands, does not leave the composer read-only", async (t) => {
  const posted: Posted[] = [];
  const id = "late-external";
  const gate = held();
  const page = await mountComposer(device(posted, { gate: gate.wait, refuse: (n) => (n === 1 ? EXTERNAL : null) }), "claude", id, feed("claude", id));
  t.after(() => page.unmount());
  await typeAndSend("first");
  await until("the first send", () => messages(posted).length === 1);
  await page.move(feed("claude", id, { summary: { scope: "external" } }));
  await settle();
  await page.move(feed("claude", id));
  await settle();
  await act(async () => gate.release());
  await settle(80);
  assert.equal(readOnly(), false, "the refusal is older than the frame that gave the session back");
  await typeAndSend("second");
  await until("the second send", () => messages(posted).length === 2, 3000);
  assert.deepEqual(messages(posted), ["first", "second"]);
});

test("a refusal as another instance's landing after the frames gave the session back reads the session's state once: not again as the refusal is dropped, nor with the next frame while that read is out", async (t) => {
  const { createSessionFeedPool } = await import("../src/features/sessions/session-feed-pool.js");
  const { FakeSocket } = await import("./fake-socket.js");
  const posted: Posted[] = [];
  const id = "late-external-one-read";
  const gate = held();
  // The session's feed, for real, on a socket of the test's: what the composer asks of it goes to the device as state reads, counted.
  const sockets: InstanceType<typeof FakeSocket>[] = [];
  let reads = 0;
  const pool = createSessionFeedPool(
    {
      socketUrl: async (path) => path,
      openSocket: (url) => {
        const socket = new FakeSocket(url);
        sockets.push(socket);
        return socket;
      },
      noteFailure: () => undefined,
      fetchHistory: async () => ({ status: 500, error: "unused" }),
      fetchState: (_source, _id, _held, signal) => {
        reads++;
        return new Promise((_resolve, reject) => signal?.addEventListener("abort", () => reject(new Error("called off"))));
      },
    },
    { cached: 8, idleSockets: 0, idleMs: 60_000 },
  );
  const sessionFeed = pool.feed("claude", id);
  const letGo = pool.acquire(sessionFeed, { current: true });
  t.after(() => {
    letGo();
    sessionFeed.stop();
  });
  await settle();
  sockets[0]!.open();
  sockets[0]!.frame({
    type: "snapshot", sig: "s:1", summary: { id, source: "claude", title: "a demo session", status: "idle" },
    items: [], startIndex: 0, endIndex: 0, totalItems: 0, hasMoreBefore: false, prefixFp: "fp", startFp: null, canSend: true, questions: [], permissions: [],
  });
  assert.equal(sessionFeed.getView().stateLive, true);
  const page = await mountComposer(device(posted, { gate: gate.wait, refuse: (n) => (n === 1 ? EXTERNAL : null) }), "claude", id, feed("claude", id), {
    // As the session's view does (`useSessionFeed`).
    onQueueChanged: (asked) => (asked?.doubt ? sessionFeed.doubtState() : sessionFeed.refreshState()),
  });
  t.after(() => page.unmount());
  await typeAndSend("first");
  await until("the first send", () => messages(posted).length === 1);
  await page.move(feed("claude", id, { summary: { scope: "external" } }));
  await settle();
  await page.move(feed("claude", id));
  await settle();
  const before = reads;
  await act(async () => gate.release());
  await settle(80);
  assert.equal(readOnly(), false, "the refusal, older than the frame that gave the session back, is dropped");
  assert.equal(sessionFeed.getView().stateLive, false, "and the state it contradicts is in doubt");
  sockets[0]!.frame({ type: "delta", sig: "s:2", fromIndex: 0, items: [], endIndex: 0, totalItems: 0, prefixFp: "fp" });
  await settle();
  assert.equal(reads - before, 1, "read again once: not again as the refusal is dropped, nor by the frame after it");
});

test("a send refused as another instance's before any frame says so blocks the composer: the refusal is the news", async (t) => {
  const posted: Posted[] = [];
  const id = "early-external";
  const page = await mountComposer(device(posted, { refuse: () => EXTERNAL }), "claude", id, feed("claude", id));
  t.after(() => page.unmount());
  await typeAndSend("first");
  await until("the refusal", readOnly);
  // A frame that still says nothing new about the session leaves it so.
  await page.move(feed("claude", id, { totalItems: 1 }));
  await settle(80);
  assert.equal(readOnly(), true);
});

test("under StrictMode two queued messages go, each once, in order", async (t) => {
  const posted: Posted[] = [];
  const id = "strict";
  const queued = seedOutbox("claude", id, ["one", "two"]);
  const page = await mountComposer(device(posted), "claude", id, feed("claude", id), { strict: true });
  t.after(() => page.unmount());
  await until("both", () => messages(posted).length >= 2, 3000);
  await settle(80);
  assert.deepEqual(messages(posted), ["one", "two"]);
  assert.deepEqual(ids(posted), queued, "each under its own id, once");
  assert.deepEqual(outboxOf("claude", id), [], "each taken by the device, and off the queue");
});

test("a queued message refused once goes again with ▶ under the id it was queued with, and the device's answer takes it off the queue", async (t) => {
  const posted: Posted[] = [];
  const id = "retried";
  const [queued] = seedOutbox("claude", id, ["try again"]);
  const page = await mountComposer(device(posted, { refuse: (n) => (n === 1 ? { error: "session_busy" } : null) }), "claude", id, feed("claude", id));
  t.after(() => page.unmount());
  await until("the first try", () => messages(posted).length === 1);
  await settle(80);
  assert.match(document.body.textContent ?? "", /queue paused/, "refused: the queue waits for ▶");
  const resend = document.querySelector<HTMLButtonElement>('button[title="resend under the same message id — it cannot run twice"]');
  assert.ok(resend, "kept as refused, to go again with ▶");
  await act(async () => void click(resend));
  await until("the second try", () => messages(posted).length === 2);
  assert.deepEqual(ids(posted), [queued, queued], "the same message, under the same id");
  await until("the device's answer", () => outboxOf("claude", id).length === 0);
});

test("a send that got no answer, the device saying it has not seen it and taking it just after, goes again with ▶ under its id: answered as the one taken (duplicate), it leaves the queue, sent no third time", async (t) => {
  const posted: Posted[] = [];
  const id = "lost-then-duplicate";
  const route = messageRoute();
  const late: Record<string, unknown>[] = [];
  const transport = device(
    posted,
    {
      lose: (n, body) => n === 1 && late.push(body) > 0,
      // Asked while it is still on its way: never seen. It lands a moment after.
      receipts: (asked) => {
        const lookup = { receipts: [], unknown: asked };
        late.splice(0).forEach((body) => void route.answer(body));
        return lookup;
      },
    },
    route,
  );
  const page = await mountComposer(transport, "claude", id, feed("claude", id));
  t.after(() => page.unmount());
  await typeAndSend("did this arrive");
  await until("the first try", () => messages(posted).length === 1);
  const resend = () => document.querySelector<HTMLButtonElement>('button[title="resend under the same message id — it cannot run twice"]');
  await until("listed as never seen, to go again with ▶", () => resend() !== null);
  assert.equal(route.answers.length, 1, "the device took it after all");
  await act(async () => void click(resend()!));
  await until("the second try", () => messages(posted).length === 2);
  const [first] = ids(posted);
  assert.deepEqual(ids(posted), [first, first], "the same message, under the same id");
  assert.equal(route.answers[1]?.duplicate, true, "answered as the one it already had");
  assert.equal(route.answers[1]?.qid, route.answers[0]?.qid);
  await until("off the queue", () => outboxOf("claude", id).length === 0);
  await settle(120);
  assert.equal(messages(posted).length, 2, "and not sent again");
});

/* ── one queue for every pane of a session ──────────────────────────────── */

/**
 * The same session in two panes (the second drawn when `second()` is
 * called), each a composer of its own, their state and liveness moved together.
 */
async function mountTwoPanes(transport: Transport, source: Source, id: string, initial: FeedState, opts: { live?: boolean; doubts?: (boolean | undefined)[] } = {}) {
  harness.openLocalMachine(transport);
  let current = { detail: initial, live: opts.live ?? true, both: false, first: true };
  const moves = new Set<(next: typeof current) => void>();
  const drafts = createDraftStore();
  function Pane({ hidden = false }: { hidden?: boolean }) {
    const [state, setState] = React.useState(current);
    React.useEffect(() => {
      moves.add(setState);
      return () => void moves.delete(setState);
    }, []);
    if (hidden ? !state.both : !state.first) return null;
    // As the feed does: told the state is in doubt, it reads it again, not live till then (`doubts` counts what it is told).
    const onQueueChanged = (asked?: { doubt?: boolean }) => {
      opts.doubts?.push(asked?.doubt);
      if (!opts.doubts || !asked?.doubt) return;
      current = { ...current, live: false };
      for (const move of moves) move(current);
    };
    return (
      <div data-pane={hidden ? "b" : "a"}>
        <Composer source={source} id={id} detail={state.detail} live={state.live} drafts={drafts} subtasks={[]} onQueueChanged={onQueueChanged} />
      </div>
    );
  }
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <>
        <Pane />
        <Pane hidden />
      </>,
      { flushMs: 60, seed: (client) => client.setQueryData(acpAgentsKey(LOCAL), AGENTS) },
    );
  });
  const to = (next: Partial<typeof current>) =>
    act(async () => {
      current = { ...current, ...next };
      for (const move of moves) move(current);
    });
  return {
    ...page,
    second: () => to({ both: true }),
    /** The second pane closed again. */
    closeSecond: () => to({ both: false }),
    /** The first pane closed, the second left open; and drawn again. */
    closeFirst: () => to({ first: false }),
    openFirst: () => to({ first: true }),
    move: (detail: FeedState) => to({ detail }),
    live: (live: boolean) => to({ live }),
    unmount: () => {
      flushSessionDraft();
      page.unmount();
    },
  };
}

const inPane = (pane: "a" | "b", selector: string) => document.querySelector<HTMLElement>(`[data-pane="${pane}"] ${selector}`);
async function typeAndSendIn(pane: "a" | "b", text: string) {
  const box = inPane(pane, "textarea") as HTMLTextAreaElement;
  await act(async () => {
    nativeValue.call(box, text);
    box.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await act(async () => void box.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));
}
const storedTexts = (source: Source, id: string) =>
  (JSON.parse(localStorage.getItem(machineStorageKey(LOCAL, `queue.${source}.${id}`)) ?? "[]") as { text: string }[]).map((m) => m.text);

test("two panes on one session: a queued message removed in one is not sent by the other", async (t) => {
  const posted: Posted[] = [];
  const id = "two-panes-remove";
  const page = await mountTwoPanes(device(posted), "claude", id, feed("claude", id), { live: false });
  t.after(() => {
    page.unmount();
    localStorage.clear();
  });
  await typeAndSendIn("a", "never mind this");
  await settle();
  assert.deepEqual(storedTexts("claude", id), ["never mind this"], "queued, the state not current");
  // The same session opened in a second pane: it draws the queue too.
  await page.second();
  await settle();
  assert.match(inPane("b", "[data-outbox]")?.textContent ?? document.querySelector('[data-pane="b"]')?.textContent ?? "", /never mind this/);
  // Taken back in the first pane.
  await act(async () => void click(inPane("a", 'button[title="remove from queue"]')!));
  await settle();
  assert.deepEqual(storedTexts("claude", id), [], "gone from the outbox");
  assert.doesNotMatch(document.querySelector('[data-pane="b"]')?.textContent ?? "", /never mind this/, "and from the other pane's list");

  await page.live(true);
  await settle(150);
  assert.deepEqual(messages(posted), [], "neither pane sends what was taken back");
});

test("two panes on one session each queue a message: both are kept, in the order queued, and both go", async (t) => {
  const posted: Posted[] = [];
  const id = "two-panes-queue";
  const page = await mountTwoPanes(device(posted), "claude", id, feed("claude", id), { live: false });
  t.after(() => {
    page.unmount();
    localStorage.clear();
  });
  await page.second();
  await settle();
  await typeAndSendIn("a", "from the left");
  await settle();
  await typeAndSendIn("b", "from the right");
  await settle();
  assert.deepEqual(storedTexts("claude", id), ["from the left", "from the right"], "the second write did not drop the first");

  await page.live(true);
  await until("both sent", () => messages(posted).length === 2);
  await settle(150);
  assert.deepEqual(messages(posted), ["from the left", "from the right"], "each once, in order");
});

test("a send out in one pane, that pane closed, and the send answered: the other pane's queued message goes on its own", async (t) => {
  const posted: Posted[] = [];
  const id = "two-panes-handover";
  const first = held();
  const page = await mountTwoPanes(device(posted, { gate: () => (messages(posted).length === 1 ? first.wait() : Promise.resolve()) }), "claude", id, feed("claude", id));
  t.after(() => {
    page.unmount();
    localStorage.clear();
  });
  await page.second();
  await settle();
  await typeAndSendIn("a", "first, from the left");
  await until("the left one out", () => messages(posted).length === 1);
  // The right pane's message waits behind the one out: the session's send lock is the left pane's.
  await typeAndSendIn("b", "then, from the right");
  await settle();
  assert.deepEqual(storedTexts("claude", id), ["first, from the left", "then, from the right"]);
  await page.closeFirst();
  await settle();
  await act(async () => first.release());
  await until("the right one goes, with nothing pressed", () => messages(posted).length === 2);
  assert.deepEqual(messages(posted), ["first, from the left", "then, from the right"]);
});

test("a queued message refused in one pane waits for ▶ in every pane: another pane opened, the first drawn again, the state read again, nothing goes until ▶", async (t) => {
  const posted: Posted[] = [];
  const id = "two-panes-refused";
  const [queued] = seedOutbox("claude", id, ["after the refusal"]);
  const page = await mountTwoPanes(device(posted, { refuse: (n) => (n === 1 ? { error: "session_busy" } : null) }), "claude", id, feed("claude", id));
  t.after(() => {
    page.unmount();
    localStorage.clear();
  });
  await until("the first try", () => messages(posted).length === 1);
  await settle(80);
  await page.second();
  await settle(150);
  assert.equal(messages(posted).length, 1, "the other pane opened does not send it again");
  await page.closeFirst();
  await settle();
  await page.openFirst();
  await settle(150);
  assert.equal(messages(posted).length, 1, "nor does the first, drawn again");
  await page.live(false);
  await page.live(true);
  await settle(150);
  assert.equal(messages(posted).length, 1, "nor a state read again");
  assert.deepEqual(storedTexts("claude", id), ["after the refusal"], "it is still queued, under its id");
  const resend = inPane("b", 'button[title="resend under the same message id — it cannot run twice"]');
  assert.ok(resend, "▶ is there for it");
  await act(async () => void click(resend));
  await until("sent again with ▶", () => messages(posted).length === 2);
  assert.deepEqual(ids(posted), [queued, queued], "under the id it was queued with");
  await until("the device's answer", () => outboxOf("claude", id).length === 0);
});

const saysFailed = (pane: "a" | "b") => (document.querySelector(`[data-pane="${pane}"]`)?.textContent ?? "").includes("send failed:");

for (const taken of ["sent again with ▶", "removed"] as const) {
  test(`a queued message refused in one pane, ${taken} in another that is then closed: the first no longer says it failed, and the queue behind it goes on`, async (t) => {
    const posted: Posted[] = [];
    const id = `two-panes-refusal-${taken === "removed" ? "removed" : "sent-again"}`;
    seedOutbox("claude", id, ["refused at first", "queued behind it"]);
    const again = held();
    const page = await mountTwoPanes(
      device(posted, {
        refuse: (n) => (n === 1 ? { error: "session_busy" } : null),
        gate: () => (taken !== "removed" && messages(posted).length === 2 ? again.wait() : Promise.resolve()),
      }),
      "claude",
      id,
      feed("claude", id),
    );
    t.after(() => {
      page.unmount();
      localStorage.clear();
    });
    await until("the first try", () => messages(posted).length === 1);
    await settle(80);
    assert.equal(saysFailed("a"), true, "the pane it was refused in says so");
    await page.second();
    await settle();
    if (taken === "removed") {
      await act(async () => void click(inPane("b", 'button[title="remove from queue"]')!));
      await settle();
    } else {
      await act(async () => void click(inPane("b", 'button[title="resend under the same message id — it cannot run twice"]')!));
      await until("sent again from the other pane", () => messages(posted).length === 2);
    }
    await page.closeSecond();
    await settle();
    await act(async () => again.release());
    await until("the one behind it goes, with nothing pressed", () => messages(posted).at(-1) === "queued behind it");
    await settle(80);
    assert.equal(saysFailed("a"), false, "and the first pane no longer says the message failed");
    const sent = taken === "removed" ? ["refused at first", "queued behind it"] : ["refused at first", "refused at first", "queued behind it"];
    assert.deepEqual(messages(posted), sent);
    assert.deepEqual(outboxOf("claude", id), []);
  });
}

const readOnlyIn = (pane: "a" | "b") =>
  (document.querySelector(`[data-pane="${pane}"]`)?.textContent ?? "").includes(EXTERNAL.hint) && inPane(pane, "textarea") === null;

test("a queued message refused as another instance's, removed in another pane while the state is still being read: the first pane stays read-only, and nothing written there is queued, until a state gives the session back", async (t) => {
  const posted: Posted[] = [];
  const id = "two-panes-external-removed";
  seedOutbox("claude", id, ["run it here"]);
  const doubts: (boolean | undefined)[] = [];
  const page = await mountTwoPanes(device(posted, { refuse: (n) => (n === 1 ? EXTERNAL : null) }), "claude", id, feed("claude", id), { doubts });
  t.after(() => {
    page.unmount();
    localStorage.clear();
  });
  await until("the refusal", () => readOnlyIn("a"));
  assert.ok(doubts.includes(true), "the state the refusal contradicts is read again, and has not answered");
  await page.second();
  await settle();
  assert.deepEqual(storedTexts("claude", id), ["run it here"], "kept in the outbox as refused, for every pane");
  await act(async () => void click(inPane("b", 'button[title="remove from queue"]')!));
  await settle(80);
  assert.deepEqual(storedTexts("claude", id), [], "removed in the other pane");
  // Were the first pane not read-only, a message written there would join the queue: the state is not current.
  if (inPane("a", "textarea") !== null) await typeAndSendIn("a", "written in the left pane");
  await settle(80);
  assert.deepEqual(storedTexts("claude", id), [], "nothing written in the first pane joins the queue");
  assert.equal(readOnlyIn("a"), true, "the first pane is still read-only: whose the session is waits for a state that says");
  assert.deepEqual(messages(posted), ["run it here"]);
  // The session given back, as a frame says it, and read as it is now: the first pane can write again.
  await page.move(feed("claude", id, { summary: { scope: "external" } }));
  await page.move(feed("claude", id));
  await page.live(true);
  await settle(80);
  assert.equal(readOnlyIn("a"), false, "given back, the first pane is no longer read-only");
});

test("a send refused as another instance's after the frames gave the session back: the box shows the draft put back, and nothing queued goes until the state is read again", async (t) => {
  const posted: Posted[] = [];
  const id = "late-external-two-panes";
  const first = held();
  const doubts: (boolean | undefined)[] = [];
  const page = await mountTwoPanes(
    device(posted, { gate: () => (messages(posted).length === 1 ? first.wait() : Promise.resolve()), refuse: (n) => (n === 1 ? EXTERNAL : null) }),
    "claude",
    id,
    feed("claude", id),
    { doubts },
  );
  t.after(() => {
    page.unmount();
    localStorage.clear();
  });
  await page.second();
  await settle();
  await typeAndSendIn("a", "first");
  await until("the first send", () => messages(posted).length === 1);
  // Queued in the other pane while the first is out.
  await typeAndSendIn("b", "second");
  await settle();
  // The session reads as another instance's, and is given back, while the first is out.
  await page.move(feed("claude", id, { canSend: false, summary: { scope: "external" } }));
  await settle();
  await page.move(feed("claude", id));
  await settle();
  // Then the first comes back refused as another instance's: older than the frame that gave the session back, or not.
  await act(async () => first.release());
  await settle(120);
  assert.ok(doubts.includes(true), "the state the refusal contradicts is read again");
  assert.deepEqual(messages(posted), ["first"], "nothing queued goes while it is read, slow or failing");
  await until("the box back", () => inPane("a", "textarea") !== null);
  const box = inPane("a", "textarea") as HTMLTextAreaElement;
  assert.equal(box.value, "first", "the refused message, put back, is what the box shows");
  await page.live(true);
  await until("the queue goes on once the state is read", () => messages(posted).length === 2);
  await act(async () => void box.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));
  await until("Enter sends what the box shows", () => messages(posted).length === 3);
  assert.deepEqual(messages(posted), ["first", "second", "first"]);
});

/* ── offline is the composer's to wait out, not the query client's ──────── */

test("a message sent while the browser says it is offline goes, or fails, at once: it is not held to be sent later on its own", async (t) => {
  const { onlineManager } = await import("@tanstack/react-query");
  const posted: Posted[] = [];
  const id = "offline-send";
  onlineManager.setOnline(false);
  t.after(() => onlineManager.setOnline(true));
  const page = await mountComposer(device(posted), "claude", id, feed("claude", id));
  t.after(() => page.unmount());
  await typeAndSend("while offline");
  await settle(80);
  assert.deepEqual(messages(posted), ["while offline"], "tried at once, not paused until the browser is back");
  // Gone from the screen, the browser back: nothing goes again on its own.
  await act(async () => page.rerender(<span />));
  await act(async () => void onlineManager.setOnline(true));
  await settle(120);
  assert.deepEqual(messages(posted), ["while offline"]);
});
