// The session composer, mounted for real against a fake device, at the
// moments its guards have to hold:
//
// - a question the agent is blocked on, or a composer that is shut, holds this
//   tab's queue too, not only what is typed: a queued message sent then would
//   be taken by the server as the question's answer, or go to an agent that is
//   gone;
// - a failed attachment can be removed with no pointer to hover with (a phone,
//   a keyboard), or the composer could never send again;
// - two presses before the next render send one message, not two under two ids;
// - two panes on one session share one draft, attachments and all;
// - a permission prompt is decided only where the session can be reached, and
//   for an ACP session only once the device's list says its agent is there;
// - an ACP session its device's list last said was without its agent takes
//   nothing, while that list is read again or fails to be.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";
import { messageRoute, seedId, type MessageRoute } from "./message-route.js";

const harness = await bootLiveTest({ act: true, resizeObserver: true });
const { act } = await import("react");
const { Composer } = await import("../src/features/sessions/composer.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { flushSessionDraft, readSessionDraftSnapshot, sessionDraftKey, writeSessionDraft } = await import("../src/features/sessions/session-draft.js");
const { machineStorageKey } = await import("../src/lib/machines/storage.js");
const { acpAgentsKey } = await import("../src/features/sessions/acp-agent.js");
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
type Transport = import("../src/lib/transport/index.js").Transport;
type Source = "claude" | "codex" | "acp";

const { LOCAL } = harness;
// An image's preview is an object URL, and Node's own refuses a jsdom file.
URL.createObjectURL = () => "blob:preview";
URL.revokeObjectURL = () => undefined;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));

interface Posted {
  path: string;
  body: Record<string, unknown>;
}

/** What the composer reads of the device besides the session. */
const READS: Record<string, unknown> = {
  "/api/prefs": { composerSend: "enter", transcriptStyle: "flat" },
  "/api/composer-prefs": { defaults: {}, sessions: {} },
  "/api/models": { source: "cache", models: [{ id: "sonnet", label: "Sonnet", efforts: ["low", "high"], defaultEffort: "high" }] },
  "/api/accounts": { accounts: [], local: null },
  "/api/quota": { accounts: [], claude: null, codex: null },
  "/api/acp/agents": { agents: [{ id: "demo-agent", name: "Demo agent" }], presets: [] },
};

/**
 * The device: uploads land (or fail, or wait), messages and decisions are
 * recorded, a message answered as its route answers it (`route`). `upload` is
 * told which upload this is, counting from 1: the multipart body a jsdom form
 * makes is not one Node can read back.
 */
function device(
  posted: Posted[],
  upload: (n: number) => Promise<Response> | Response = (n) => uploaded(n),
  agents: () => Promise<Response> | Response = () => Response.json(READS["/api/acp/agents"]),
  route: MessageRoute = messageRoute(),
): Transport {
  let n = 0;
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "GET" && url.pathname === "/api/acp/agents") return agents();
      if (request.method === "GET" && url.pathname in READS) return Response.json(READS[url.pathname]);
      if (url.pathname.endsWith("/checklist")) return Response.json({ done: 0, total: 0, items: [] });
      if (url.pathname === "/api/uploads" && request.method === "POST") return upload(++n);
      if (request.method === "POST") {
        const body = ((await request.json().catch(() => ({}))) ?? {}) as Record<string, unknown>;
        posted.push({ path: url.pathname, body });
        if (url.pathname.endsWith("/message")) return route.answer(body);
        return Response.json({});
      }
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
}

/** Upload `n` landed, as the file the test pasted `n`th. */
function uploaded(n: number, name = `file-${n}.txt`): Response {
  return Response.json({ path: `/uploads/u-${n}/${name}`, name, isImage: name.endsWith(".png") });
}

/** The feed's state for a session: idle, sendable, nothing open — unless `over` says otherwise. */
function feed(source: Source, id: string, over: Partial<FeedState> & { summary?: Record<string, unknown> } = {}): FeedState {
  const { summary, ...rest } = over;
  return {
    items: [],
    startIndex: 0,
    endIndex: 0,
    totalItems: 0,
    hasMoreBefore: false,
    summary: {
      source,
      id,
      title: "a demo session",
      cwd: "/home/demo/app",
      updatedAt: "2026-12-01T10:00:00Z",
      startedAt: "2026-12-01T09:00:00Z",
      scope: "owned",
      status: "idle",
      activity: "idle",
      unread: false,
      unreadCount: 0,
      resident: null,
      ...summary,
    },
    canSend: true,
    sendBlockReason: null,
    injection: null,
    permissions: [],
    questions: [],
    receipts: [],
    cliChoice: { model: "sonnet", effort: "high", permission: "acceptEdits", at: "2026-12-01T09:30:00Z" },
    account: null,
    rotation: null,
    contextTokens: 1200,
    contextWindow: 200000,
    claudeRoot: "local",
    isLive: true,
    ...rest,
  } as unknown as FeedState;
}

const QUESTION = {
  requestId: "ask-1",
  toolUseId: "toolu-ask-1",
  state: "pending",
  questions: [{ question: "Which branch?", header: "branch", multiSelect: false, options: [{ label: "main", description: "" }, { label: "next", description: "" }] }],
  answers: null,
  response: null,
  answeredBy: null,
  answeredAt: null,
};

const PERMISSION = {
  requestId: "perm-1",
  toolCallId: "call-1",
  title: "rm -rf build",
  toolName: "shell",
  reason: "Deletes a directory",
  input: '{"command": "rm -rf build"}',
  options: [
    { id: "once", name: "Allow once", kind: "allow_once" },
    { id: "deny", name: "Deny", kind: "reject_once" },
  ],
  state: "pending",
  selectedOptionId: null,
  answeredBy: null,
  answeredAt: null,
  createdAt: "2026-12-01T10:00:00Z",
};

/** This tab's outbox for a session, as an earlier visit left it. */
function seedOutbox(source: Source, id: string, texts: string[]) {
  const outbox = texts.map((text) => ({ clientMessageId: seedId(), text, state: "saved" }));
  localStorage.setItem(machineStorageKey(LOCAL, `queue.${source}.${id}`), JSON.stringify(outbox));
}

/**
 * A composer whose feed state the test moves on. The device's ACP agents are
 * known already, as they are once the session list has loaded: an agent that
 * is gone is known to be gone from the first render. Unless `agents` says how
 * the list stands instead: read `updatedAt` ago, or not read at all (`null`).
 */
async function mountComposer(
  transport: Transport,
  source: Source,
  id: string,
  initial: FeedState,
  agents: { list: unknown; updatedAt: number } | null = { list: READS["/api/acp/agents"], updatedAt: Date.now() },
) {
  harness.openLocalMachine(transport);
  let queries!: import("@tanstack/react-query").QueryClient;
  let move!: (next: FeedState) => void;
  const drafts = createDraftStore();
  function Pane() {
    const [detail, setDetail] = React.useState(initial);
    move = setDetail;
    return <Composer source={source} id={id} detail={detail} drafts={drafts} subtasks={[]} onQueueChanged={() => undefined} />;
  }
  const page = await harness.mountTree(<Pane />, {
    flushMs: 60,
    seed: (client) => {
      queries = client;
      if (agents) client.setQueryData(acpAgentsKey(LOCAL), agents.list, { updatedAt: agents.updatedAt });
    },
  });
  return {
    ...page,
    queries,
    move: (next: FeedState) => act(async () => move(next)),
    unmount: () => {
      flushSessionDraft();
      page.unmount();
      localStorage.clear();
    },
  };
}

const messages = (posted: Posted[]) => posted.filter((p) => p.path.endsWith("/message")).map((p) => p.body.text);
const button = (title: string) => document.querySelector<HTMLButtonElement>(`button[title="${title}"]`);
const click = (el: HTMLElement) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const nativeValue = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!;
function typeInto(field: HTMLTextAreaElement, value: string) {
  nativeValue.call(field, value);
  field.dispatchEvent(new window.Event("input", { bubbles: true }));
}
function paste(field: HTMLTextAreaElement, file: File) {
  const event = new window.Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(event, "clipboardData", { value: { files: [file] } });
  field.dispatchEvent(event);
}

/* ── a question, or a shut composer, holds the queue ────────────────────── */

test("a pending question holds the queued messages: neither the drain nor ▶ sends one as its answer", async (t) => {
  const posted: Posted[] = [];
  const id = "hold-question";
  seedOutbox("claude", id, ["and then update the changelog"]);
  // The device takes a message as the answer while the question is open.
  let open = false;
  const route = messageRoute({ asking: () => open });
  const page = await mountComposer(device(posted, undefined, undefined, route), "claude", id, feed("claude", id, { canSend: false }));
  t.after(() => page.unmount());
  assert.ok(document.body.textContent?.includes("and then update the changelog"), "the queued message is listed");

  // The agent asks; the server still takes a message — as the question's free-text answer.
  open = true;
  await page.move(feed("claude", id, { questions: [QUESTION] as never }));
  await settle(80);
  assert.deepEqual(messages(posted), [], "the drain does not send it as the answer");
  const play = button("send this queued message now");
  if (play) {
    assert.ok(play.disabled, "▶ is held too");
    await act(async () => void click(play));
    await settle();
  }
  assert.deepEqual(messages(posted), [], "▶ does not send it either");

  // Answered in the card: the queue goes on.
  open = false;
  await page.move(feed("claude", id, { questions: [{ ...QUESTION, state: "answered" }] as never }));
  await settle(80);
  assert.deepEqual(messages(posted), ["and then update the changelog"], "once the question settles it goes, as an ordinary message");
  assert.equal(route.answers[0]?.answered, undefined, "the device took it as one, no question open");
  await until("off the queue", () => JSON.parse(localStorage.getItem(machineStorageKey(LOCAL, `queue.claude.${id}`)) ?? "[]").length === 0);
});

test("a shut composer (its ACP agent removed) holds the queued messages too", async (t) => {
  const posted: Posted[] = [];
  const id = "hold-removed";
  seedOutbox("acp", id, ["one more thing"]);
  const page = await mountComposer(device(posted), "acp", id, feed("acp", id, { summary: { acpAgent: "gone-agent" } }));
  t.after(() => page.unmount());
  await settle(120);
  assert.ok(document.querySelector("textarea")?.disabled, "the composer is shut: its agent is not on this device any more");
  assert.deepEqual(messages(posted), [], "and nothing queued goes to the agent that is gone");
  const play = button("send this queued message now");
  if (play) {
    await act(async () => void click(play));
    await settle();
  }
  assert.deepEqual(messages(posted), [], "not by ▶ either");
});

/* ── a failed attachment can always be removed ──────────────────────────── */

test("a failed upload's remove button is always there to press, and removing it lets the message go", async (t) => {
  const posted: Posted[] = [];
  const id = "failed-upload";
  const page = await mountComposer(
    device(posted, () => Response.json({ error: "file too large" }, { status: 413 })),
    "claude",
    id,
    feed("claude", id),
  );
  t.after(() => page.unmount());
  const box = document.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    typeInto(box, "the report");
    paste(box, new window.File(["x"], "report.pdf", { type: "application/pdf" }));
  });
  await settle(60);
  assert.ok(document.body.textContent?.includes("remove the failed attachment to send"), "sending is held by the failure");
  const remove = document.querySelector<HTMLButtonElement>('[data-attachment] button[aria-label="remove report.pdf"]');
  assert.ok(remove, "the failed attachment has a remove button, named by its file");
  const classes = remove.className.split(/\s+/);
  assert.ok(!classes.includes("hidden"), `not display:none until a hover no phone or keyboard can give (${remove.className})`);
  assert.ok(!classes.includes("opacity-0"), "and not invisible: a failed one shows its × outright");

  await act(async () => void click(remove));
  await settle();
  assert.equal(document.querySelectorAll("[data-attachment]").length, 0, "removed");
  const send = document.querySelector<HTMLButtonElement>('button[aria-label="send"]')!;
  assert.equal(send.disabled, false, "and the message can go again");
  await act(async () => void click(send));
  await settle(60);
  assert.deepEqual(messages(posted), ["the report"]);
});

test("a ready attachment's remove button is reachable without a hover: by Tab, and outright on a touch screen, a mouse beside it or not", async (t) => {
  const posted: Posted[] = [];
  const id = "ready-upload";
  const page = await mountComposer(device(posted), "claude", id, feed("claude", id));
  t.after(() => page.unmount());
  const box = document.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => void paste(box, new window.File(["x"], "notes.txt", { type: "text/plain" })));
  await act(async () => void paste(box, new window.File(["y"], "plan.txt", { type: "text/plain" })));
  await settle(60);
  // A pasted file is named as the chip shows it; the button says that name.
  const chips = [...document.querySelectorAll("[data-attachment]")];
  const names = chips.map((chip) => chip.querySelector("button")?.getAttribute("aria-label"));
  assert.deepEqual(names, chips.map((chip) => `remove ${chip.querySelector(".truncate")?.textContent}`), "each remove button says which file it removes");
  assert.equal(new Set(names).size, 2, `not the same name twice (${JSON.stringify(names)})`);
  const remove = chips[0]!.querySelector<HTMLButtonElement>("button");
  assert.ok(remove, "the remove button");
  const classes = remove.className.split(/\s+/);
  assert.ok(!classes.includes("hidden"), "in the tab order, not display:none");
  // `any-pointer`: a touch screen beside a mouse (a laptop's, a tablet's keyboard cover) has no hover to give either.
  for (const shown of ["group-hover:opacity-100", "group-focus-within:opacity-100", "focus-visible:opacity-100", "any-pointer-coarse:opacity-100"]) {
    assert.ok(classes.includes(shown), `${shown} (${remove.className})`);
  }
  assert.ok(classes.some((c) => /^after:-inset-/.test(c)), "and a press target larger than the 14px mark");
});

/* ── one press, one message ─────────────────────────────────────────────── */

test("two presses before the next render send one message, under one id", async (t) => {
  const posted: Posted[] = [];
  const id = "double-press";
  // A draft with an uploaded attachment, as a reload restores it.
  writeSessionDraft(localStorage, sessionDraftKey({ machine: LOCAL, source: "claude", id }), "", [
    { path: "/uploads/u-0/diagram.png", name: "diagram.png", isImage: true },
  ]);
  const page = await mountComposer(device(posted), "claude", id, feed("claude", id));
  t.after(() => page.unmount());
  const send = document.querySelector<HTMLButtonElement>('button[aria-label="send"]');
  assert.ok(send && !send.disabled, "the attachment alone can be sent");
  await act(async () => {
    click(send);
    click(send);
  });
  await settle(60);
  assert.equal(messages(posted).length, 1, `one message, not a second "look at the attached file(s)" (${JSON.stringify(messages(posted))})`);
  assert.deepEqual(posted[0]?.body.images, ["/uploads/u-0/diagram.png"]);

  // Enter, then Enter again before a render: the same.
  const box = document.querySelector<HTMLTextAreaElement>("textarea")!;
  await act(async () => {
    typeInto(box, "and the legend");
  });
  await act(async () => {
    box.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    box.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  });
  await settle(60);
  assert.deepEqual(messages(posted).slice(1), ["and the legend"]);
});

/* ── two panes, one draft ───────────────────────────────────────────────── */

test("two panes on one session: an attachment added in one is not wiped by typing in the other", async (t) => {
  const posted: Posted[] = [];
  const id = "two-panes";
  let release!: () => void;
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  harness.openLocalMachine(
    // Pane B's file is the first upload, and is held; pane A's, the second, lands at once.
    device(posted, async (n) => {
      if (n === 1) await held;
      return uploaded(n, n === 1 ? "slow.txt" : "photo.png");
    }),
  );
  const drafts = createDraftStore();
  const pane = (name: string) => (
    <div data-pane={name}>
      <Composer source="claude" id={id} detail={feed("claude", id)} drafts={drafts} subtasks={[]} onQueueChanged={() => undefined} />
    </div>
  );
  const page = await harness.mountTree(
    <>
      {pane("a")}
      {pane("b")}
    </>,
    { flushMs: 60 },
  );
  t.after(() => {
    release();
    flushSessionDraft();
    page.unmount();
    localStorage.clear();
  });
  const field = (name: string) => document.querySelector<HTMLTextAreaElement>(`[data-pane="${name}"] textarea`)!;
  const thumbs = (name: string) => document.querySelectorAll(`[data-pane="${name}"] [data-attachment]`).length;
  const stored = () => readSessionDraftSnapshot(localStorage, sessionDraftKey({ machine: LOCAL, source: "claude", id }));

  // Pane B starts an upload that is still on its way when pane A's lands.
  await act(async () => void paste(field("b"), new window.File(["s"], "slow.txt", { type: "text/plain" })));
  await settle();
  await act(async () => void paste(field("a"), new window.File(["p"], "photo.png", { type: "image/png" })));
  await settle(60);
  assert.deepEqual(stored().attachments?.map((a) => a.name), ["photo.png"], "pane A's upload is in the draft");
  assert.equal(thumbs("b"), 2, "pane B shows it beside its own upload, which is still going");

  // Typing in pane B writes the draft back with pane A's attachment in it.
  await act(async () => void typeInto(field("b"), "both files"));
  flushSessionDraft();
  assert.deepEqual(stored().attachments?.map((a) => a.name), ["photo.png"], "typing in pane B keeps pane A's attachment");
  assert.equal(stored().text, "both files");

  // Pane B's upload lands: both are in the draft, and in both panes.
  await act(async () => {
    release();
    await sleep(60);
  });
  flushSessionDraft();
  assert.deepEqual(stored().attachments?.map((a) => a.name).sort(), ["photo.png", "slow.txt"]);
  assert.equal(thumbs("a"), 2, "pane A shows pane B's upload too");
  assert.equal(thumbs("b"), 2);
});

/* ── a permission is decided only where the session can be reached ─────── */

test("a pending permission is shown, not offered, while the composer cannot send to the session", async (t) => {
  const posted: Posted[] = [];
  const id = "perm-copy";
  // A window drawn from the machine's copy: the machine's own state is not in yet.
  const page = await mountComposer(device(posted), "acp", id, feed("acp", id, { fromCopy: true, summary: { acpAgent: "demo-agent" }, permissions: [PERMISSION] } as never));
  t.after(() => page.unmount());
  await settle(60);
  assert.ok(document.querySelector('[data-permission="pending"]'), "the prompt is shown");
  assert.equal(document.querySelectorAll("[data-permission-option], [data-permission-cancel]").length, 0, "with nothing to press");
  assert.match(document.querySelector('[data-permission="pending"] [data-settled="pending"]')?.textContent ?? "", /waiting for a decision/, "said to be waiting, not drawn as settled");

  // The machine's state is in: now it can be decided.
  await page.move(feed("acp", id, { summary: { acpAgent: "demo-agent" }, permissions: [PERMISSION] } as never));
  await settle(60);
  const allow = document.querySelector<HTMLButtonElement>('[data-permission-option="once"]');
  assert.ok(allow, "offered once the session can be reached");
  await act(async () => void click(allow));
  await settle(60);
  assert.deepEqual(posted.map((p) => p.path), [`/api/sessions/acp/${id}/permissions/perm-1`]);
});

test("a pending permission of a session whose agent was removed is shown, not offered", async (t) => {
  const posted: Posted[] = [];
  const id = "perm-removed";
  const page = await mountComposer(
    device(posted),
    "acp",
    id,
    feed("acp", id, { summary: { acpAgent: "gone-agent" }, permissions: [PERMISSION] } as never),
  );
  t.after(() => page.unmount());
  await settle(120);
  assert.ok(document.querySelector('[data-permission="pending"]'), "the prompt is shown");
  assert.equal(document.querySelectorAll("[data-permission-option], [data-permission-cancel]").length, 0, "with nothing to press");
  assert.deepEqual(posted, []);
});

/* ── an ACP session's agent is known to be there before a decision goes ── */

const ACP_PROMPT = (id: string, acpAgent: string | null) => feed("acp", id, { summary: { acpAgent }, permissions: [PERMISSION] } as never);
const options = () => [...document.querySelectorAll<HTMLButtonElement>("[data-permission-option]")];
// A button in a disabled fieldset says nothing of it itself (`disabled` is its own attribute).
const pressable = (b: HTMLButtonElement) => !b.disabled && !b.closest("fieldset")?.disabled;
const offered = () => options().length > 0 && options().every(pressable);
const decisions = (posted: Posted[]) => posted.filter((p) => p.path.includes("/permissions/"));

test("the device's agent list failed to come (a 500): a pending permission waits, says so, and a retry reads the list again", async (t) => {
  const posted: Posted[] = [];
  const id = "perm-list-failed";
  let reads = 0;
  const agents = () => (++reads === 1 ? Response.json({ error: "internal" }, { status: 500 }) : Response.json(READS["/api/acp/agents"]));
  const page = await mountComposer(device(posted, undefined, agents), "acp", id, ACP_PROMPT(id, "demo-agent"), null);
  t.after(() => page.unmount());
  await until("the failure said", () => document.querySelector("[data-permission-retry]") !== null);
  assert.ok(options().length > 0 && !offered(), "the prompt's options are drawn, not to be pressed");
  assert.match(document.querySelector("[data-permission-hold]")?.textContent ?? "", /could not check/);
  await act(async () => void click(options()[0]!));
  await settle();
  assert.deepEqual(decisions(posted), [], "nothing is decided for an agent not known to be there");

  await act(async () => void click(document.querySelector<HTMLButtonElement>("[data-permission-retry]")!));
  await until("the list read again, the agent there", offered);
  assert.equal(reads, 2);
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="once"]')!));
  await until("decided", () => decisions(posted).length === 1);
});

test("a list read a while ago is read again first: the permission waits while it is, and with the agent found gone it is not offered", async (t) => {
  const posted: Posted[] = [];
  const id = "perm-list-stale";
  const waiting: (() => void)[] = [];
  // Removed on the device since the list was read.
  const agents = () => new Promise<Response>((resolve) => waiting.push(() => resolve(Response.json({ agents: [], presets: [] }))));
  const page = await mountComposer(device(posted, undefined, agents), "acp", id, ACP_PROMPT(id, "demo-agent"), {
    list: READS["/api/acp/agents"],
    updatedAt: Date.now() - 10 * 60_000,
  });
  t.after(() => page.unmount());
  await until("read again", () => waiting.length === 1);
  await settle();
  assert.ok(options().length > 0 && !offered(), "the old list, which still has the agent, lets nothing go while it is read again");
  assert.match(document.querySelector("[data-permission-hold]")?.textContent ?? "", /checking/);
  await act(async () => void click(options()[0]!));
  await settle();
  assert.deepEqual(decisions(posted), []);

  await act(async () => waiting.splice(0).forEach((go) => go()));
  await until("not offered: the agent is gone", () => options().length === 0);
  assert.ok(document.querySelector('[data-permission="pending"] [data-settled="pending"]'), "shown as waiting, nothing to press");
  assert.deepEqual(decisions(posted), []);
});

test("an old list that has the agent, read again while the browser says it is offline: the permission waits for the read, and goes once it is done", async (t) => {
  const { onlineManager } = await import("@tanstack/react-query");
  const posted: Posted[] = [];
  const id = "perm-list-paused";
  onlineManager.setOnline(false);
  t.after(() => onlineManager.setOnline(true));
  const page = await mountComposer(device(posted), "acp", id, ACP_PROMPT(id, "demo-agent"), {
    list: READS["/api/acp/agents"],
    updatedAt: Date.now() - 10 * 60_000,
  });
  t.after(() => page.unmount());
  await settle();
  assert.ok(options().length > 0 && !offered(), "the old list's word is not taken while its reading again waits for the network");
  assert.match(document.querySelector("[data-permission-hold]")?.textContent ?? "", /checking/);
  await act(async () => void click(options()[0]!));
  await settle();
  assert.deepEqual(decisions(posted), [], "nothing decided meanwhile");
  await act(async () => void onlineManager.setOnline(true));
  await until("read again, the agent there", offered);
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="once"]')!));
  await until("decided", () => decisions(posted).length === 1);
});

test("an old list without the agent, whose reading again fails: the permission says it could not check, and a retry that finds the agent lets it go", async (t) => {
  const posted: Posted[] = [];
  const id = "perm-list-stale-failed";
  let reads = 0;
  const agents = () => (++reads === 1 ? Response.json({ error: "internal" }, { status: 500 }) : Response.json(READS["/api/acp/agents"]));
  const page = await mountComposer(device(posted, undefined, agents), "acp", id, ACP_PROMPT(id, "demo-agent"), {
    list: { agents: [], presets: [] },
    updatedAt: Date.now() - 10 * 60_000,
  });
  t.after(() => page.unmount());
  await until("the failure said, with a retry", () => document.querySelector("[data-permission-retry]") !== null);
  assert.match(document.querySelector("[data-permission-hold]")?.textContent ?? "", /could not check/);
  assert.ok(options().length > 0 && !offered(), "drawn, not to be pressed");
  await act(async () => void click(options()[0]!));
  await settle();
  assert.deepEqual(decisions(posted), []);
  await act(async () => void click(document.querySelector<HTMLButtonElement>("[data-permission-retry]")!));
  await until("read again, the agent there", offered);
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="once"]')!));
  await until("decided", () => decisions(posted).length === 1);
});

test("an ACP session whose agent was removed stays shut while the list is read again, while that fails, and once it is read: nothing typed, attached or queued goes", async (t) => {
  const posted: Posted[] = [];
  const id = "acp-removed-reread";
  const gone = { agents: [], presets: [] };
  let reads = 0;
  const waiting: (() => void)[] = [];
  // Read again in the background: that fails; the retry says what the device says, still gone.
  const agents = () =>
    new Promise<Response>((resolve) => waiting.push(() => resolve(++reads === 1 ? Response.json({ error: "internal" }, { status: 500 }) : Response.json(gone))));
  const removed = feed("acp", id, {
    canSend: false,
    sendBlockReason: "this session's agent was removed",
    summary: { acpAgent: "gone-agent" },
    permissions: [PERMISSION],
  } as never);
  const page = await mountComposer(device(posted, undefined, agents), "acp", id, removed, { list: gone, updatedAt: Date.now() });
  t.after(() => page.unmount());
  await settle(60);
  const field = () => document.querySelector<HTMLTextAreaElement>("textarea")!;
  const queued = () => JSON.parse(localStorage.getItem(machineStorageKey(LOCAL, `queue.acp.${id}`)) ?? "[]") as unknown[];
  const takesNothing = async (when: string) => {
    assert.equal(field().disabled, true, `${when}: the message box is shut`);
    assert.equal(button("attach files (or paste into the message box)")?.disabled, true, `${when}: nothing to attach with`);
    const pickers = [...document.querySelectorAll<HTMLInputElement>('input[type="file"]')];
    assert.ok(pickers.length > 0 && pickers.every((input) => input.disabled), `${when}: no file to be picked`);
    // Text that got in all the same, and Enter on it.
    await act(async () => void typeInto(field(), `typed ${when}`));
    await act(async () => void field().dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })));
    await settle();
    assert.deepEqual(queued(), [], `${when}: nothing queued`);
    assert.deepEqual(posted, [], `${when}: nothing sent, nothing decided`);
  };
  await takesNothing("with the list saying it is gone");

  void page.queries.refetchQueries({ queryKey: acpAgentsKey(LOCAL) });
  await until("read again", () => waiting.length === 1);
  await takesNothing("while the list is read again");
  await act(async () => waiting.splice(0).forEach((go) => go()));
  await until("the failure said, with a retry", () => document.querySelector("[data-permission-retry]") !== null);
  assert.match(document.querySelector("[data-permission-hold]")?.textContent ?? "", /could not check/, "its permission says why it waits");
  assert.ok(options().length > 0 && !offered(), "and is not to be pressed");
  await takesNothing("once reading it failed");

  await act(async () => void click(document.querySelector<HTMLButtonElement>("[data-permission-retry]")!));
  await until("read again", () => waiting.length === 1);
  await act(async () => waiting.splice(0).forEach((go) => go()));
  await until("read, the agent still gone: its permission shown, not offered", () => options().length === 0);
  await takesNothing("once it is read");
});

test("an ACP session that does not name its agent: its permission waits, and says why", async (t) => {
  const posted: Posted[] = [];
  const id = "perm-no-agent";
  const page = await mountComposer(device(posted), "acp", id, ACP_PROMPT(id, null));
  t.after(() => page.unmount());
  await settle(60);
  assert.ok(options().length > 0 && !offered(), "nothing to press");
  assert.match(document.querySelector("[data-permission-hold]")?.textContent ?? "", /does not say which agent/);
  assert.equal(document.querySelector("[data-permission-retry]"), null, "no retry: reading the list again would not say either");
  await act(async () => void click(options()[0]!));
  await settle();
  assert.deepEqual(decisions(posted), []);
});

test("a session busy with a turn (it takes no message now) still has its permission decided: only the agent's being there is waited for", async (t) => {
  const posted: Posted[] = [];
  const id = "perm-busy";
  const busy = feed("acp", id, {
    canSend: false,
    summary: { acpAgent: "demo-agent", status: "running", activity: "working" },
    permissions: [PERMISSION],
  } as never);
  const page = await mountComposer(device(posted), "acp", id, busy);
  t.after(() => page.unmount());
  await until("offered", offered);
  assert.equal(document.querySelector("[data-permission-hold]"), null);
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="once"]')!));
  await until("decided", () => decisions(posted).length === 1);
  assert.equal(decisions(posted)[0]!.path, `/api/sessions/acp/${id}/permissions/perm-1`);
});

/* ── an unanswered decision, and the session's own record of the request ── */

const { decisionTiming } = await import("../src/features/sessions/decision-flight.js");

/** Decisions given up on after `ms` here, not after the app's twenty seconds. */
function quickDecisions(t: test.TestContext, ms = 80) {
  const was = decisionTiming.timeoutMs;
  decisionTiming.timeoutMs = ms;
  t.after(() => void (decisionTiming.timeoutMs = was));
}

/** `device`, whose decisions never answer, and whose list of the session's prompts reads as `look` says. */
function unanswering(posted: Posted[], look: () => Promise<Response> | Response): Transport {
  const base = device(posted);
  return {
    ...base,
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname.includes("/permissions/")) {
        posted.push({ path: url.pathname, body: ((await request.json().catch(() => ({}))) ?? {}) as Record<string, unknown> });
        return new Promise<Response>(() => {});
      }
      if (request.method === "GET" && url.pathname.endsWith("/permissions")) return look();
      return base.fetch(request);
    },
  };
}

const unreadable = () => Response.json({ error: "unreachable" }, { status: 502 });
const unknownNote = () => document.querySelector("[data-permission-unconfirmed]");

test("a decision left unknown, its request listed decided (its card gone, only pending ones are drawn) and then pending again: it can be decided again", async (t) => {
  quickDecisions(t);
  const posted: Posted[] = [];
  const id = "s-listed-again";
  const page = await mountComposer(unanswering(posted, unreadable), "claude", id, feed("claude", id, { permissions: [PERMISSION] }));
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="once"]')!));
  await until("not known", () => unknownNote() !== null, 2000);
  await page.move(feed("claude", id, { permissions: [{ ...PERMISSION, state: "resolved", selectedOptionId: "deny" }] }));
  await settle();
  assert.equal(document.querySelector("[data-permission-id]") === null, true, "decided: no card");
  // The same request, pending again: the device took the decision back.
  await page.move(feed("claude", id, { permissions: [PERMISSION] }));
  await settle();
  assert.equal(unknownNote() === null, true, "taken back: nothing is left unknown");
  assert.equal(offered(), true, "and it can be decided again");
  assert.equal(decisions(posted).length, 1, "by a press only");
});

test("a look at an unanswered decision that comes back after the session's state has moved on (decided, then pending again) is not written over it", async (t) => {
  // Long enough for both frames to land while the look is out, well before it is given up on.
  quickDecisions(t, 400);
  const posted: Posted[] = [];
  const id = "s-look-late";
  let answer!: () => void;
  let looking = false;
  const looked = new Promise<void>((resolve) => (answer = resolve));
  const look = () => {
    looking = true;
    return looked.then(unreadable);
  };
  const page = await mountComposer(unanswering(posted, look), "claude", id, feed("claude", id, { permissions: [PERMISSION] }));
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="once"]')!));
  // The decision is given up on, and the device is asked what became of it.
  await until("the look sent", () => looking, 2000);
  // While it is out, the session's state lists the request decided, then pending again; then it comes back, unread.
  const sent = Date.now();
  await page.move(feed("claude", id, { permissions: [{ ...PERMISSION, state: "resolved", selectedOptionId: "deny" }] }));
  await page.move(feed("claude", id, { permissions: [PERMISSION] }));
  assert.equal(Date.now() - sent < 400, true, "both frames landed before the look could be given up on");
  await act(async () => answer());
  await settle(100);
  assert.equal(unknownNote() === null, true, "what the look read is older than what the session's state said since");
  await until("it can be decided again", offered, 2000);
  assert.equal(decisions(posted).length, 1, "by a press only");
});

/** `device`, whose decisions are refused with the request as `winner` left it (a `409`). */
function refusing(posted: Posted[], winner: Record<string, unknown>): Transport {
  const base = device(posted);
  return {
    ...base,
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname.includes("/permissions/")) {
        posted.push({ path: url.pathname, body: ((await request.json().catch(() => ({}))) ?? {}) as Record<string, unknown> });
        return Response.json({ error: "permission_settled", hint: "bob already decided this permission", permission: winner }, { status: 409 });
      }
      return base.fetch(request);
    },
  };
}

test("a decision refused (409) in the composer: its card stays shut until the session's state lists the request decided, and then goes, nothing drawn decided or failed", async (t) => {
  const posted: Posted[] = [];
  const id = "s-refused";
  const bobs = { ...PERMISSION, state: "resolved", selectedOptionId: "once", answeredBy: "bob", answeredAt: "2026-12-01T10:00:03Z" };
  const page = await mountComposer(refusing(posted, bobs), "claude", id, feed("claude", id, { permissions: [PERMISSION] }));
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="once"]')!));
  await until("refused, and shut as listed decided", () => unknownNote() !== null, 2000);
  assert.equal(document.querySelector<HTMLFieldSetElement>("[data-permission-id] fieldset")?.disabled, true, "its options cannot be pressed");
  assert.equal(document.querySelector('[data-settled="resolved"]') === null, true, "not drawn as the winner's on the refusal alone");
  assert.equal(document.querySelector('[data-permission-id] [data-signal="failed"]') === null, true, "nor as an error");
  await page.move(feed("claude", id, { permissions: [bobs] }));
  await settle();
  // The composer docks pending prompts only: a decided one is the transcript's to tell, not a card's.
  assert.equal(document.querySelector("[data-permission-id]") === null, true, "listed decided: the card goes");
  assert.equal(document.querySelector('[data-settled="resolved"]') === null, true, "and no winner is drawn in its place");
  assert.equal(decisions(posted).length, 1, "one decision, by the press");
});

const turnedDown = () => /turned this down/.test(document.querySelector('[data-permission-id] [data-signal="failed"]')?.textContent ?? "");

/**
 * A decision in the composer refused (a `409`, the request as bob left it)
 * only after the session's state has listed its request decided (its card
 * gone) and then pending again (its card drawn again): the device, asked,
 * lists it pending. Decisions after the first are held until `answer`.
 */
async function refusedLate(t: test.TestContext, id: string) {
  const posted: Posted[] = [];
  const looked: string[] = [];
  const bobs = { ...PERMISSION, state: "resolved", selectedOptionId: "once", answeredBy: "bob", answeredAt: "2026-12-01T10:00:03Z" };
  let refuse!: () => void;
  const refused = new Promise<void>((resolve) => (refuse = resolve));
  let answer!: () => void;
  const answered = new Promise<void>((resolve) => (answer = resolve));
  const base = device(posted);
  const transport: Transport = {
    ...base,
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname.includes("/permissions/")) {
        posted.push({ path: url.pathname, body: ((await request.json().catch(() => ({}))) ?? {}) as Record<string, unknown> });
        if (decisions(posted).length > 1) return answered.then(() => Response.json({ permission: { ...PERMISSION, state: "resolved", selectedOptionId: "deny" } }));
        await refused;
        return Response.json({ error: "permission_settled", hint: "bob already decided this permission", permission: bobs }, { status: 409 });
      }
      if (request.method === "GET" && url.pathname.endsWith("/permissions")) {
        looked.push(url.pathname);
        return Response.json({ permissions: [PERMISSION] });
      }
      return base.fetch(request);
    },
  };
  const page = await mountComposer(transport, "claude", id, feed("claude", id, { permissions: [PERMISSION] }));
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="once"]')!));
  await until("the decision out", () => decisions(posted).length === 1, 2000);
  await page.move(feed("claude", id, { permissions: [bobs] }));
  await settle();
  assert.equal(document.querySelector("[data-permission-id]") === null, true, "listed decided: the card goes");
  await page.move(feed("claude", id, { permissions: [PERMISSION] }));
  await settle();
  assert.equal(document.querySelector("[data-permission-id]") === null, false, "pending again: the card is drawn again");
  await act(async () => refuse());
  await until("the card drawn again says the device turned it down", turnedDown, 2000);
  assert.equal(offered(), true, "and it can be decided again");
  assert.equal(looked.length, 1, "the device asked once");
  assert.equal(decisions(posted).length, 1, "nothing sent again on its own");
  return { posted, bobs, page, answer };
}

test("a decision refused (409) in the composer after two frames of the session's state: the card drawn again says the device turned it down, and a press sends again and takes the notice away", async (t) => {
  const { posted, answer } = await refusedLate(t, "s-refused-late");
  await act(async () => void click(document.querySelector<HTMLButtonElement>('[data-permission-option="deny"]')!));
  await until("sent again, by a press", () => decisions(posted).length === 2, 2000);
  assert.equal(turnedDown(), false, "the next decision takes the notice away");
  await act(async () => answer());
  await settle();
  assert.equal(decisions(posted).length, 2);
});

test("a decision refused (409) in the composer after two frames of the session's state: the notice goes once the session's state lists the request decided", async (t) => {
  const { posted, bobs, page } = await refusedLate(t, "s-refused-late-listed");
  await page.move(feed("claude", "s-refused-late-listed", { permissions: [bobs] }));
  await page.move(feed("claude", "s-refused-late-listed", { permissions: [PERMISSION] }));
  await settle();
  assert.equal(turnedDown(), false, "listed decided since: the notice goes");
  assert.equal(offered(), true);
  assert.equal(decisions(posted).length, 1, "nothing sent again on its own");
});
