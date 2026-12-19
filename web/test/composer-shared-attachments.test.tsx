// One session open in two panes is one draft, attachments and all
// (`draft-attachments.ts`), mounted for real against a fake device whose
// uploads land when the test says:
//
// - uploads landing in the same moment, one in each pane, both stay; so does
//   one landing while the other pane's keystroke is on its way; and one
//   removed stays removed.
// - a send pressed while its upload is going up sends that message as it was
//   pressed: the attachment added since, here or in the other pane, stays for
//   the next one. Removing the held attachment lets the press go.
// - the cap on a message holds across the panes and the uploads under way,
//   and a file that does not fit is named, not dropped unsaid.
// - a pressed send whose uploads land while the state is not known to be
//   current joins the queue rather than going.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";
import { messageRoute, UUID, type MessageRoute } from "./message-route.js";

const harness = await bootLiveTest({ act: true, resizeObserver: true });
const { act } = await import("react");
const { Composer } = await import("../src/features/sessions/composer.js");
const { MAX_ATTACHMENTS, uploadTiming } = await import("../src/features/sessions/composer-box.js");
const { hasUnsavedState } = await import("../src/lib/unsaved-state.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { flushSessionDraft, readSessionDraftSnapshot, sessionDraftKey, writeSessionDraft } = await import("../src/features/sessions/session-draft.js");
const { acpAgentsKey } = await import("../src/features/sessions/acp-agent.js");
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
type Transport = import("../src/lib/transport/index.js").Transport;

const { LOCAL } = harness;
URL.createObjectURL = () => "blob:preview";
URL.revokeObjectURL = () => undefined;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));

interface Posted {
  path: string;
  body: Record<string, unknown>;
}

const READS: Record<string, unknown> = {
  "/api/prefs": { composerSend: "enter", transcriptStyle: "flat" },
  "/api/composer-prefs": { defaults: {}, sessions: {} },
  "/api/models": { source: "cache", models: [{ id: "sonnet", label: "Sonnet", efforts: ["low", "high"], defaultEffort: "high" }] },
  "/api/accounts": { accounts: [], local: null },
  "/api/quota": { accounts: [], claude: null, codex: null },
  "/api/acp/agents": { agents: [], presets: [] },
};

/**
 * The device's uploads, named in the order the test adds the files (`order`):
 * the multipart body a jsdom form makes is not one Node can read back. One in
 * `slow` waits for `land(name)`, any other lands at once, as `/uploads/<name>`.
 */
function uploads(order: string[] = [], slow: string[] = []) {
  const waiting = new Map<string, () => void>();
  const gates = new Map(slow.map((name) => [name, new Promise<void>((resolve) => waiting.set(name, resolve))]));
  let n = 0;
  return {
    answer: async (_request: Request) => {
      const name = order[n++] ?? `file-${n}.txt`;
      await gates.get(name);
      return Response.json({ path: `/uploads/${name}`, name, isImage: false });
    },
    land: (...names: string[]) => names.forEach((name) => waiting.get(name)?.()),
  };
}

/**
 * The device: uploads as `upload` answers them; messages recorded, and
 * answered by `message`, or as the route answers them (`route`). A message
 * whose `clientMessageId` the device would not take (not a UUID) is refused
 * by the route either way.
 */
function device(posted: Posted[], upload: (request: Request) => Promise<Response>, message?: (body: Record<string, unknown>) => Promise<Response>, route: MessageRoute = messageRoute()): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "GET" && url.pathname in READS) return Response.json(READS[url.pathname]);
      if (url.pathname.endsWith("/checklist")) return Response.json({ done: 0, total: 0, items: [] });
      if (url.pathname === "/api/uploads" && request.method === "POST") return upload(request);
      if (request.method === "POST") {
        const body = ((await request.json().catch(() => ({}))) ?? {}) as Record<string, unknown>;
        posted.push({ path: url.pathname, body });
        const taken = typeof body.clientMessageId === "string" && UUID.test(body.clientMessageId);
        if (message && taken && url.pathname.endsWith("/message")) return message(body);
        return url.pathname.endsWith("/message") ? route.answer(body) : Response.json({});
      }
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
}

function feed(id: string): FeedState {
  return {
    items: [], startIndex: 0, endIndex: 0, totalItems: 0, hasMoreBefore: false,
    summary: {
      source: "claude", id, title: "a demo session", cwd: "/home/demo/app", updatedAt: "2026-12-01T10:00:00Z", startedAt: "2026-12-01T09:00:00Z",
      scope: "owned", status: "idle", activity: "idle", unread: false, unreadCount: 0, resident: null,
    },
    canSend: true, sendBlockReason: null, injection: null, permissions: [], questions: [], receipts: [],
    cliChoice: { model: "sonnet", effort: "high", permission: "acceptEdits", at: "2026-12-01T09:30:00Z" },
    account: null, rotation: null, contextTokens: 1200, contextWindow: 200000, claudeRoot: "local", isLive: true,
  } as unknown as FeedState;
}

/** Panes `names` on one session, side by side, their state as `live` says (moved with `setLive`), and their feed as `move` does. */
async function mountPanes(transport: Transport, id: string, names: string[], live = true) {
  harness.openLocalMachine(transport);
  const drafts = createDraftStore();
  let setLive!: (live: boolean) => void;
  let setDetail!: (next: FeedState) => void;
  let setOpen!: (open: string[]) => void;
  function Panes() {
    const [isLive, set] = React.useState(live);
    const [detail, setFeed] = React.useState(() => feed(id));
    const [open, setOpenPanes] = React.useState(names);
    setLive = set;
    setDetail = setFeed;
    setOpen = setOpenPanes;
    return (
      <>
        {open.map((name) => (
          <div key={name} data-pane={name}>
            <Composer source="claude" id={id} detail={detail} live={isLive} drafts={drafts} subtasks={[]} onQueueChanged={() => undefined} />
          </div>
        ))}
      </>
    );
  }
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Panes />, { flushMs: 60, seed: (client) => client.setQueryData(acpAgentsKey(LOCAL), READS["/api/acp/agents"]) });
  });
  return {
    live: (next: boolean) => act(async () => setLive(next)),
    move: (next: FeedState) => act(async () => setDetail(next)),
    /** Only these panes left open. */
    keep: (...open: string[]) => act(async () => setOpen(open)),
    unmount: () => {
      flushSessionDraft();
      page.unmount();
      localStorage.clear();
    },
  };
}

const field = (pane: string) => document.querySelector<HTMLTextAreaElement>(`[data-pane="${pane}"] textarea`)!;
const names = (pane: string) =>
  [...document.querySelectorAll(`[data-pane="${pane}"] [data-attachment] button`)].map((b) => (b.getAttribute("aria-label") ?? "").replace(/^remove /, ""));
const stored = (id: string) => readSessionDraftSnapshot(localStorage, sessionDraftKey({ machine: LOCAL, source: "claude", id }));
const messages = (posted: Posted[]) => posted.filter((p) => p.path.endsWith("/message"));
const nativeValue = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!;
function typeInto(box: HTMLTextAreaElement, value: string) {
  nativeValue.call(box, value);
  box.dispatchEvent(new window.Event("input", { bubbles: true }));
}
function paste(box: HTMLTextAreaElement, ...files: string[]) {
  const event = new window.Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(event, "clipboardData", { value: { files: files.map((name) => new window.File([name], name, { type: "text/plain" })) } });
  box.dispatchEvent(event);
}
const enter = (box: HTMLTextAreaElement) => box.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));

/* ── one set for both panes ─────────────────────────────────────────────── */

test("two uploads landing in the same moment, one in each pane, both stay, in both panes and in the draft", async (t) => {
  const posted: Posted[] = [];
  const id = "same-moment";
  const up = uploads(["a.txt", "b.txt"], ["a.txt", "b.txt"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "a.txt"));
  await act(async () => void paste(field("b"), "b.txt"));
  await settle();
  await act(async () => {
    up.land("a.txt", "b.txt");
    await sleep(60);
  });
  await settle(60);
  assert.deepEqual(names("a").sort(), ["a.txt", "b.txt"], "pane A has both");
  assert.deepEqual(names("b").sort(), ["a.txt", "b.txt"], "pane B has both");
  flushSessionDraft();
  assert.deepEqual(stored(id).attachments?.map((a) => a.name).sort(), ["a.txt", "b.txt"], "and so does the draft");
});

test("an upload landing while the other pane's keystroke is on its way stays", async (t) => {
  const posted: Posted[] = [];
  const id = "keystroke";
  const up = uploads(["a.txt"], ["a.txt"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "a.txt"));
  await settle();
  // In one turn, before anything is drawn: pane A's upload lands, then pane B is typed into.
  await act(async () => {
    up.land("a.txt");
    await sleep(30);
    typeInto(field("b"), "see the file");
  });
  await settle(60);
  assert.deepEqual(names("a"), ["a.txt"], "pane A keeps its upload");
  assert.deepEqual(names("b"), ["a.txt"], "pane B has it");
  flushSessionDraft();
  assert.deepEqual(stored(id).attachments?.map((a) => a.name), ["a.txt"]);
  assert.equal(stored(id).text, "see the file");
});

test("an attachment removed in one pane is gone from both, and typing does not bring it back", async (t) => {
  const posted: Posted[] = [];
  const id = "removed";
  writeSessionDraft(localStorage, sessionDraftKey({ machine: LOCAL, source: "claude", id }), "", [{ path: "/uploads/old.txt", name: "old.txt", isImage: false }]);
  const page = await mountPanes(device(posted, uploads().answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  assert.deepEqual(names("a"), ["old.txt"]);
  assert.deepEqual(names("b"), ["old.txt"]);
  await act(async () => void click(document.querySelector('[data-pane="a"] [data-attachment] button')!));
  await settle();
  assert.deepEqual(names("b"), [], "removed in pane A, gone from pane B");
  await act(async () => void typeInto(field("b"), "without it"));
  await act(async () => void typeInto(field("a"), "without it, really"));
  await settle(60);
  flushSessionDraft();
  assert.deepEqual([names("a"), names("b")], [[], []], "typing in either does not bring it back");
  assert.equal(stored(id).attachments, undefined, "nor does the draft");
});

/* ── a pressed send is the message as it was pressed ────────────────────── */

test("a send pressed while its upload goes up sends that message alone: what the other pane added since stays", async (t) => {
  const posted: Posted[] = [];
  const id = "pressed-batch";
  const up = uploads(["report.pdf", "later.txt"], ["report.pdf"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "report.pdf"));
  await act(async () => void typeInto(field("a"), "the report"));
  await act(async () => void enter(field("a")));
  await settle();
  assert.deepEqual(messages(posted), [], "waiting for the upload");
  // Meanwhile pane B attaches something of its own, which lands at once.
  await act(async () => void paste(field("b"), "later.txt"));
  await settle(60);
  assert.ok(names("a").includes("later.txt"), "pane A shows it too");

  await act(async () => {
    up.land("report.pdf");
    await sleep(60);
  });
  await until("the message", () => messages(posted).length === 1);
  assert.equal(messages(posted)[0]!.body.text, "the report");
  assert.deepEqual(messages(posted)[0]!.body.files, ["/uploads/report.pdf"], "only the attachment held by the press");
  await settle(60);
  assert.deepEqual(names("a"), ["later.txt"], "the later one stays, for the next message");
  assert.deepEqual(names("b"), ["later.txt"]);
  flushSessionDraft();
  assert.deepEqual(stored(id).attachments?.map((a) => a.name), ["later.txt"]);
});

test("removing the attachment a press is waiting on lets the press go: nothing is sent, the text stays", async (t) => {
  const posted: Posted[] = [];
  const id = "pressed-removed";
  const up = uploads(["big.zip"], ["big.zip"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "big.zip"));
  await act(async () => void typeInto(field("a"), "the archive"));
  await act(async () => void enter(field("a")));
  await settle();
  await act(async () => void click(document.querySelector('[data-pane="a"] [data-attachment] button')!));
  await act(async () => {
    up.land("big.zip");
    await sleep(60);
  });
  await settle(60);
  assert.deepEqual(messages(posted), [], "the message it was is not the message left");
  assert.equal(field("a").value, "the archive", "and what was typed is still there to send");
});

test("a pressed send whose upload lands while the state is not known to be current joins the queue, and goes once it is", async (t) => {
  const posted: Posted[] = [];
  const id = "pressed-stale";
  const up = uploads(["notes.txt"], ["notes.txt"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a"], false);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "notes.txt"));
  await act(async () => void typeInto(field("a"), "with notes"));
  await act(async () => void enter(field("a")));
  await act(async () => {
    up.land("notes.txt");
    await sleep(60);
  });
  await settle(60);
  assert.deepEqual(messages(posted), [], "not sent on a state that may be gone");
  assert.match(document.body.textContent ?? "", /with notes/, "kept in the queue");
  await page.live(true);
  await until("the queued message", () => messages(posted).length === 1);
  assert.deepEqual(messages(posted)[0]!.body.files, ["/uploads/notes.txt"]);
});

/* ── the cap, across panes ──────────────────────────────────────────────── */

test(`two panes at ${MAX_ATTACHMENTS - 1} cannot make ${MAX_ATTACHMENTS + 1}: the file that does not fit is named`, async (t) => {
  const posted: Posted[] = [];
  const id = "cap";
  const kept = Array.from({ length: MAX_ATTACHMENTS - 1 }, (_, i) => ({ path: `/uploads/kept-${i}.txt`, name: `kept-${i}.txt`, isImage: false }));
  writeSessionDraft(localStorage, sessionDraftKey({ machine: LOCAL, source: "claude", id }), "", kept);
  const up = uploads(["one-more.txt", "first.txt", "second.txt"], ["one-more.txt"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  assert.equal(names("a").length, MAX_ATTACHMENTS - 1);
  // Pane A's upload is on its way and holds the last place; pane B's finds none.
  await act(async () => void paste(field("a"), "one-more.txt"));
  await act(async () => void paste(field("b"), "and-another.txt"));
  await settle();
  const refused = document.querySelector('[data-pane="b"] [data-attachments-refused]');
  assert.ok(refused, "pane B says what it could not add");
  assert.match(refused!.textContent ?? "", /and-another\.txt/);
  assert.match(refused!.textContent ?? "", new RegExp(`at most ${MAX_ATTACHMENTS}`));
  await act(async () => {
    up.land("one-more.txt", "and-another.txt");
    await sleep(60);
  });
  await settle(60);
  assert.equal(names("a").length, MAX_ATTACHMENTS, "the cap, and no more");
  assert.equal(names("b").length, MAX_ATTACHMENTS);
  assert.ok(!names("a").includes("and-another.txt"));

  // One pane alone: of two files with one place left, the one that fits goes and the other is named.
  await act(async () => void click(document.querySelector('[data-pane="a"] [data-attachment] button')!));
  await settle();
  await act(async () => void paste(field("a"), "first.txt", "second.txt"));
  await settle(60);
  assert.ok(names("a").includes("first.txt"));
  assert.match(document.querySelector('[data-pane="a"] [data-attachments-refused]')?.textContent ?? "", /second\.txt/);
});

test(`a refused message of ${MAX_ATTACHMENTS} attachments is not put back beside the other pane's upload under way: it waits in the queue, and the draft never holds ${MAX_ATTACHMENTS + 1}`, async (t) => {
  const posted: Posted[] = [];
  const id = "refused-full";
  const files = Array.from({ length: MAX_ATTACHMENTS }, (_, i) => `part-${i}.txt`);
  const up = uploads([...files, "late.txt"], ["late.txt"]);
  let refuse!: () => void;
  const refused = new Promise<void>((resolve) => (refuse = resolve));
  const answer = async () => {
    await refused;
    return Response.json({ error: "bad_request" }, { status: 400 });
  };
  const page = await mountPanes(device(posted, up.answer, answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), ...files));
  await until("the uploads", () => names("a").length === MAX_ATTACHMENTS);
  await act(async () => void typeInto(field("a"), "all the parts"));
  await act(async () => void enter(field("a")));
  await until("the send", () => messages(posted).length === 1);
  await settle();
  // The other pane starts an upload while the send is out, its place held.
  await act(async () => void paste(field("b"), "late.txt"));
  await settle();
  await act(async () => refuse());
  await settle(80);
  await act(async () => {
    up.land("late.txt");
    await sleep(60);
  });
  await settle(80);
  for (const pane of ["a", "b"]) assert.ok(names(pane).length <= MAX_ATTACHMENTS, `never more than ${MAX_ATTACHMENTS} (pane ${pane}): ${names(pane).length}`);
  assert.deepEqual(names("b"), ["late.txt"], "the upload that held its place keeps it");
  assert.ok((stored(id).attachments?.length ?? 0) <= MAX_ATTACHMENTS, "nor in the stored draft");
  const outbox = JSON.parse(localStorage.getItem(`rh.queue.claude.${id}`) ?? "[]") as { text: string; files?: string[]; state?: string }[];
  assert.equal(outbox.length, 1, "the refused message waits in the queue");
  assert.equal(outbox[0]!.text, "all the parts");
  assert.equal(outbox[0]!.files?.length, MAX_ATTACHMENTS, "with every path it carried, to send again as it is");
  assert.ok(document.querySelector('[data-pane="a"] [data-attachments-held-back]'), "and the composer says why it was not put back");
});

/* ── a pressed send is what it was pressed as ───────────────────────────── */

/** A question the agent asked with no card to answer it in (no `tool_use` id): the composer answers it. */
test(`a refused message of ${MAX_ATTACHMENTS} put back once its pane has closed, the other pane's upload landed meanwhile: it waits in the queue, whole, and the draft never holds ${MAX_ATTACHMENTS + 1}`, async (t) => {
  const posted: Posted[] = [];
  const id = "refused-full-closed";
  const files = Array.from({ length: MAX_ATTACHMENTS }, (_, i) => `part-${i}.txt`);
  const up = uploads([...files, "late.txt"]);
  let refuse!: () => void;
  const refused = new Promise<void>((resolve) => (refuse = resolve));
  const answer = async () => {
    await refused;
    return Response.json({ error: "bad_request" }, { status: 400 });
  };
  const page = await mountPanes(device(posted, up.answer, answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), ...files));
  await until("the uploads", () => names("a").length === MAX_ATTACHMENTS);
  await act(async () => void typeInto(field("a"), "all the parts"));
  await act(async () => void enter(field("a")));
  await until("the send", () => messages(posted).length === 1);
  await settle();
  // The pane that sent it closes; the other one's upload lands while the send is out.
  await page.keep("b");
  await act(async () => void paste(field("b"), "late.txt"));
  await until("landed", () => names("b").includes("late.txt"));
  // Its draft not on disk yet (written after the render that draws it), when the refusal lands.
  writeSessionDraft(localStorage, sessionDraftKey({ machine: LOCAL, source: "claude", id }), "", []);
  await act(async () => refuse());
  await settle(120);
  assert.ok(names("b").length <= MAX_ATTACHMENTS, `never more than ${MAX_ATTACHMENTS}: ${names("b").length}`);
  assert.deepEqual(names("b"), ["late.txt"], "the upload that landed keeps its place");
  flushSessionDraft();
  assert.ok((stored(id).attachments?.length ?? 0) <= MAX_ATTACHMENTS, "nor in the stored draft");
  const outbox = JSON.parse(localStorage.getItem(`rh.queue.claude.${id}`) ?? "[]") as { text: string; files?: string[] }[];
  assert.equal(outbox.length, 1, "the refused message waits in the queue");
  assert.equal(outbox[0]!.files?.length, MAX_ATTACHMENTS, "whole: every path it carried");
});

test("an upload that never answers, its pane closed, gives its place back after a while, and its answer coming late adds nothing", async (t) => {
  // Given up on after 100 ms here (`uploadTiming`), not the app's two minutes.
  if (uploadTiming) {
    const was = uploadTiming.timeoutMs;
    uploadTiming.timeoutMs = 100;
    t.after(() => void (uploadTiming.timeoutMs = was));
  }
  const posted: Posted[] = [];
  const id = "stuck-upload";
  const files = Array.from({ length: MAX_ATTACHMENTS }, (_, i) => `part-${i}.txt`);
  const up = uploads(["stuck.txt", ...files], ["stuck.txt"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "stuck.txt"));
  await settle();
  // Its pane closes with the upload still going; nothing draws it now.
  await page.keep("b");
  await act(async () => void (await sleep(250)));
  assert.equal(hasUnsavedState(), false, "given up on: nothing left to warn about on leaving");
  await act(async () => void paste(field("b"), ...files));
  await until("every one of the other pane's", () => names("b").length === MAX_ATTACHMENTS);
  assert.equal(document.querySelector('[data-pane="b"] [data-attachments-refused]') === null, true, "none refused for want of room");
  // The one given up on answers at last.
  await act(async () => {
    up.land("stuck.txt");
    await sleep(60);
  });
  await settle(80);
  assert.equal(names("b").length, MAX_ATTACHMENTS, "its late answer is not added");
  assert.equal(names("b").includes("stuck.txt"), false);
  flushSessionDraft();
  assert.equal(stored(id).attachments?.length, MAX_ATTACHMENTS);
});

test("a refused message held back from the draft: its notice names no place, and goes once the message leaves the queue", async (t) => {
  const posted: Posted[] = [];
  const id = "held-back-gone";
  const files = Array.from({ length: MAX_ATTACHMENTS }, (_, i) => `part-${i}.txt`);
  const up = uploads([...files, "late.txt"], ["late.txt"]);
  let refuse!: () => void;
  const refused = new Promise<void>((resolve) => (refuse = resolve));
  const answer = async () => {
    await refused;
    return Response.json({ error: "bad_request" }, { status: 400 });
  };
  const page = await mountPanes(device(posted, up.answer, answer), id, ["a", "b"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), ...files));
  await until("the uploads", () => names("a").length === MAX_ATTACHMENTS);
  await act(async () => void typeInto(field("a"), "all the parts"));
  await act(async () => void enter(field("a")));
  await until("the send", () => messages(posted).length === 1);
  await act(async () => void paste(field("b"), "late.txt"));
  await settle();
  await act(async () => refuse());
  await settle(80);
  const notice = () => document.querySelector('[data-pane="a"] [data-attachments-held-back]');
  assert.ok(notice(), "held back, and said so");
  assert.doesNotMatch(notice()?.textContent ?? "", /below|above/, "naming no place: the queue is where it is drawn");
  await act(async () => void click(document.querySelector('[data-pane="a"] button[title="remove from queue"]')!));
  await settle(80);
  assert.equal(notice() === null, true, "the message gone from the queue, its notice goes too");
});

const uncarded = (requestId: string) => ({
  requestId, toolUseId: null, state: "pending",
  questions: [{ question: "Which branch?", header: "branch", multiSelect: false, options: [{ label: "main", description: "" }] }],
  answers: null, response: null, answeredBy: null, answeredAt: null,
});
const asking = (id: string, ...requestIds: string[]) => ({ ...feed(id), questions: requestIds.map(uncarded) }) as unknown as FeedState;

/** One pane whose feed the test moves on (`move`), and whose state is known to be current as `live` says. */
async function mountMoving(transport: Transport, id: string, initial: FeedState, live = true, onQueueChanged: () => void = () => undefined) {
  harness.openLocalMachine(transport);
  const drafts = createDraftStore();
  let move!: (next: FeedState) => void;
  let setLive!: (live: boolean) => void;
  function Pane() {
    const [detail, setDetail] = React.useState(initial);
    const [isLive, set] = React.useState(live);
    move = setDetail;
    setLive = set;
    return (
      <div data-pane="a">
        <Composer source="claude" id={id} detail={detail} live={isLive} drafts={drafts} subtasks={[]} onQueueChanged={onQueueChanged} />
      </div>
    );
  }
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Pane />, { flushMs: 60, seed: (client) => client.setQueryData(acpAgentsKey(LOCAL), READS["/api/acp/agents"]) });
  });
  return {
    move: (next: FeedState) => act(async () => move(next)),
    live: (next: boolean) => act(async () => setLive(next)),
    unmount: () => {
      flushSessionDraft();
      page.unmount();
      localStorage.clear();
    },
  };
}
const outboxTexts = (id: string) =>
  // A message only queued is stored with no `state`: it is `saved` (`outboxState`).
  (JSON.parse(localStorage.getItem(`rh.queue.claude.${id}`) ?? "[]") as { text: string; state?: string }[]).map((m) => `${m.text}:${m.state ?? "saved"}`);

/**
 * Messages answered as `route` answers them when they come, the first one's
 * answer held back until `release`: another pane's send out, holding the
 * session's send lock.
 */
function firstHeld(route: MessageRoute) {
  let release!: () => void;
  const first = new Promise<void>((resolve) => (release = resolve));
  let n = 0;
  return {
    release: () => release(),
    message: async (body: Record<string, unknown>) => {
      const answer = route.answer(body);
      if (++n === 1) await first;
      return answer;
    },
  };
}
/** What the delivery previews over every pane's composer read: the messages sent that nothing else shows yet. */
const previewTexts = () => [...document.querySelectorAll('[aria-live="polite"] > div')].map((preview) => preview.textContent ?? "");

test("a message pressed with no question open, its upload landing once one is (with no card), is not sent as the answer: it joins the queue", async (t) => {
  const posted: Posted[] = [];
  const id = "pressed-then-asked";
  const up = uploads(["log.txt"], ["log.txt"]);
  const page = await mountMoving(device(posted, up.answer), id, feed(id));
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "log.txt"));
  await act(async () => void typeInto(field("a"), "here is the log"));
  await act(async () => void enter(field("a")));
  await settle();
  // The agent asks while the file is still going up.
  await page.move(asking(id, "ask-late"));
  await act(async () => {
    up.land("log.txt");
    await sleep(60);
  });
  await settle(80);
  assert.deepEqual(messages(posted), [], "not taken as the answer to a question asked after it was written");
  assert.deepEqual(outboxTexts(id), ["here is the log:saved"], "kept in the queue, to go once the question is settled");
});

test("an answer pressed for one question, its upload landing once another is asked, is not sent: it is left to be read again", async (t) => {
  const posted: Posted[] = [];
  const id = "answer-retargeted";
  const up = uploads(["shot.txt"], ["shot.txt"]);
  const page = await mountMoving(device(posted, up.answer), id, asking(id, "ask-a"));
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "shot.txt"));
  await act(async () => void typeInto(field("a"), "the main branch"));
  await act(async () => void enter(field("a")));
  await settle();
  await page.move(asking(id, "ask-b"));
  await act(async () => {
    up.land("shot.txt");
    await sleep(60);
  });
  await settle(80);
  assert.deepEqual(messages(posted), [], "not sent as the answer to a question it was not written for");
  assert.equal(field("a").value, "the main branch", "the text is still there");
  assert.equal(document.querySelectorAll('[data-pane="a"] [data-attachment]').length, 1, "and so is the attachment");
  assert.ok(document.querySelector("[data-pressed-dropped]"), "and the composer says why it did not go");
});

test("an answer pressed for a question still open when its upload lands goes, as that answer", async (t) => {
  const posted: Posted[] = [];
  const id = "answer-kept";
  const up = uploads(["shot.txt"], ["shot.txt"]);
  const route = messageRoute({ asking: () => true });
  const page = await mountMoving(device(posted, up.answer, undefined, route), id, asking(id, "ask-a"));
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "shot.txt"));
  await act(async () => void typeInto(field("a"), "the main branch"));
  await act(async () => void enter(field("a")));
  await settle();
  await act(async () => {
    up.land("shot.txt");
    await sleep(60);
  });
  await until("the answer", () => messages(posted).length === 1);
  assert.equal(messages(posted)[0]!.body.text, "the main branch");
  assert.equal(route.answers[0]?.answered, true, "taken by the device as the question's answer");
  await settle(80);
  assert.deepEqual(outboxTexts(id), [], "and nothing is left queued");
  assert.equal(previewTexts().some((text) => text.includes("the main branch")), false, "nor a preview waiting for an echo of it: the card shows it");
});

/** An answer to the question with no card `ask-a`, pressed with `shot.txt` still going up. */
async function pressAnswer() {
  await act(async () => void paste(field("a"), "shot.txt"));
  await act(async () => void typeInto(field("a"), "the main branch"));
  await act(async () => void enter(field("a")));
  await settle();
}
const dropped = () => document.querySelector("[data-pressed-dropped]") !== null;

test("an answer pressed, its upload landing while the state is not known to be current, is not queued as a message: answered elsewhere meanwhile, it is left to be read again", async (t) => {
  const posted: Posted[] = [];
  const id = "answer-unsure-then-answered";
  const up = uploads(["shot.txt"], ["shot.txt"]);
  const page = await mountMoving(device(posted, up.answer), id, asking(id, "ask-a"));
  t.after(() => page.unmount());
  await pressAnswer();
  await page.live(false);
  await act(async () => {
    up.land("shot.txt");
    await sleep(60);
  });
  await settle(80);
  assert.deepEqual(messages(posted), [], "nothing goes on a state not known to be current");
  assert.deepEqual(outboxTexts(id), [], "and the answer is not queued as a message of its own");
  assert.equal(field("a").value, "the main branch", "it stays in the composer");
  // The question was answered on another screen; the state is current again.
  await page.move(feed(id));
  await page.live(true);
  await settle(120);
  assert.deepEqual(messages(posted), [], "never sent as a new message");
  assert.deepEqual(outboxTexts(id), []);
  assert.equal(field("a").value, "the main branch", "still there to be read again");
  assert.ok(dropped(), "and the composer says why it did not go");
});

test("an answer pressed, its upload landing while the state is not known to be current, goes as that answer once it is, the question still open", async (t) => {
  const posted: Posted[] = [];
  const id = "answer-unsure-then-live";
  const up = uploads(["shot.txt"], ["shot.txt"]);
  const route = messageRoute({ asking: () => true });
  const page = await mountMoving(device(posted, up.answer, undefined, route), id, asking(id, "ask-a"));
  t.after(() => page.unmount());
  await pressAnswer();
  await page.live(false);
  await act(async () => {
    up.land("shot.txt");
    await sleep(60);
  });
  await settle(80);
  assert.deepEqual(messages(posted), []);
  await page.live(true);
  await until("the answer", () => messages(posted).length === 1);
  assert.equal(messages(posted)[0]!.body.text, "the main branch");
  assert.deepEqual(messages(posted)[0]!.body.files, ["/uploads/shot.txt"]);
  assert.equal(route.answers[0]?.answered, true, "taken by the device as the question's answer");
  await settle(80);
  assert.deepEqual(outboxTexts(id), [], "it went as itself, never by the queue");
  assert.equal(previewTexts().some((text) => text.includes("the main branch")), false, "and no preview waits for an echo of it");
});

test("an answer the device could not take as one (answered elsewhere a moment before) goes as an ordinary message: the state is asked for at once, and nothing is left queued", async (t) => {
  const posted: Posted[] = [];
  const id = "answer-lost";
  const up = uploads(["shot.txt"], ["shot.txt"]);
  const route = messageRoute({ asking: () => "lost" });
  let asked = 0;
  const page = await mountMoving(device(posted, up.answer, undefined, route), id, asking(id, "ask-a"), true, () => void asked++);
  t.after(() => page.unmount());
  await pressAnswer();
  const before = asked;
  await act(async () => {
    up.land("shot.txt");
    await sleep(60);
  });
  await until("sent", () => messages(posted).length === 1);
  await settle(80);
  assert.equal(route.answers[0]?.answered, false, "delivered as an ordinary message");
  assert.ok(asked > before, "and the state read again at once, so the card and the queue say where it went");
  assert.deepEqual(outboxTexts(id), []);
  assert.equal(messages(posted).length, 1);
  assert.equal(previewTexts().some((text) => text.includes("the main branch")), true, "shown as a message sent, till the transcript has it");
});

test("a message pressed as one for the queue (the state not known to be current, a question listed) is not sent as the answer when its upload lands once the state is current", async (t) => {
  const posted: Posted[] = [];
  const id = "queued-not-answer";
  const up = uploads(["shot.txt"], ["shot.txt"]);
  const page = await mountMoving(device(posted, up.answer), id, asking(id, "ask-a"), false);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "shot.txt"));
  await act(async () => void typeInto(field("a"), "for later"));
  assert.ok(document.querySelector('[data-pane="a"] button[title="add to queue"]'), "the button says it joins the queue");
  await act(async () => void enter(field("a")));
  await settle();
  await page.live(true);
  await act(async () => {
    up.land("shot.txt");
    await sleep(60);
  });
  await settle(120);
  assert.deepEqual(messages(posted), [], "not taken as the answer it was not pressed as");
  assert.deepEqual(outboxTexts(id), ["for later:saved"], "it joined the queue, held while the question is open");
});

test("an answer pressed while another pane's send is out waits for it, and then goes as that answer: it is not queued as a message", async (t) => {
  const posted: Posted[] = [];
  const id = "answer-behind-lock";
  const up = uploads(["shot.txt"], ["shot.txt"]);
  let open = false;
  const route = messageRoute({ asking: () => open });
  const lock = firstHeld(route);
  const page = await mountPanes(device(posted, up.answer, lock.message, route), id, ["a", "b"]);
  t.after(() => page.unmount());
  // The right pane's message is out, holding the session's send lock, when the agent asks.
  await act(async () => void typeInto(field("b"), "an earlier note"));
  await act(async () => void enter(field("b")));
  await until("the note out", () => messages(posted).length === 1);
  open = true;
  await page.move(asking(id, "ask-a"));
  await settle();
  await pressAnswer();
  await act(async () => {
    up.land("shot.txt");
    await sleep(60);
  });
  await settle(80);
  assert.equal(messages(posted).length, 1, "the answer waits for the send that is out");
  assert.deepEqual(outboxTexts(id), ["an earlier note:sending"], "and is not queued as a message");
  assert.equal(field("a").value, "the main branch");
  await act(async () => lock.release());
  await until("the answer", () => messages(posted).length === 2);
  assert.equal(messages(posted)[1]!.body.text, "the main branch");
  assert.deepEqual(messages(posted)[1]!.body.files, ["/uploads/shot.txt"]);
  assert.equal(route.answers[0]?.answered, undefined, "the note, sent with no question open, an ordinary message");
  assert.equal(route.answers[1]?.answered, true, "the answer taken by the device as the question's answer");
  await settle(80);
  assert.deepEqual(outboxTexts(id), []);
  assert.equal(previewTexts().some((text) => text.includes("the main branch")), false, "and no preview waits for an echo of it");
});

for (const presses of [1, 2]) {
  test(`an answer pressed with nothing going up${presses > 1 ? ", and pressed again while it waits," : ""} while another pane's send is out, waits in the box for it, then goes once as that answer: it is not queued as a message`, async (t) => {
    const posted: Posted[] = [];
    const id = `typed-answer-behind-lock-${presses}`;
    let open = false;
    const route = messageRoute({ asking: () => open });
    const lock = firstHeld(route);
    const page = await mountPanes(device(posted, uploads().answer, lock.message, route), id, ["a", "b"]);
    t.after(() => page.unmount());
    // The right pane's message is out, holding the session's send lock, when the agent asks.
    await act(async () => void typeInto(field("b"), "an earlier note"));
    await act(async () => void enter(field("b")));
    await until("the note out", () => messages(posted).length === 1);
    open = true;
    await page.move(asking(id, "ask-a"));
    await settle();
    await act(async () => void typeInto(field("a"), "the main branch"));
    assert.ok(document.querySelector('[data-pane="a"] button[title="send as your answer"]'), "the button says it goes as the answer");
    for (let n = 0; n < presses; n++) {
      await act(async () => void enter(field("a")));
      await settle(80);
      assert.equal(messages(posted).length, 1, "the answer waits for the send that is out");
      assert.deepEqual(outboxTexts(id), ["an earlier note:sending"], "and is not queued as a message");
      assert.equal(field("a").value, "the main branch", "it stays in the box");
    }
    await act(async () => lock.release());
    await until("the answer", () => messages(posted).length === 2);
    assert.equal(messages(posted)[1]!.body.text, "the main branch");
    assert.equal(route.answers[1]?.answered, true, "taken by the device as the question's answer");
    await settle(120);
    assert.equal(messages(posted).length, 2, "once");
    assert.deepEqual(outboxTexts(id), [], "and nothing is left queued");
    assert.equal(field("a").value, "", "sent, it leaves the box");
    assert.equal(previewTexts().some((text) => text.includes("the main branch")), false, "and no preview waits for an echo of it");
  });
}

test("an answer left unsent for a question asked since, sent again by hand: it goes once, and the notice goes with it", async (t) => {
  const posted: Posted[] = [];
  const id = "dropped-then-sent";
  const up = uploads(["shot.txt"], ["shot.txt"]);
  const page = await mountMoving(device(posted, up.answer), id, asking(id, "ask-a"));
  t.after(() => page.unmount());
  await pressAnswer();
  await page.move(asking(id, "ask-b"));
  await act(async () => {
    up.land("shot.txt");
    await sleep(60);
  });
  await settle(80);
  assert.ok(dropped(), "left to be read again, and said so");
  // Read again, it is the answer to the question asked now: sent by hand.
  await act(async () => void enter(field("a")));
  await until("sent", () => messages(posted).length === 1);
  await settle(80);
  assert.equal(dropped(), false, "the notice goes with the draft it was about");
  assert.equal(messages(posted).length, 1);
});

test("an answer left unsent: emptied, or written over, its notice goes", async (t) => {
  for (const change of ["emptied", "written over"] as const) {
    const posted: Posted[] = [];
    const id = `dropped-then-${change === "emptied" ? "emptied" : "replaced"}`;
    const up = uploads(["shot.txt"], ["shot.txt"]);
    const page = await mountMoving(device(posted, up.answer), id, asking(id, "ask-a"));
    await pressAnswer();
    await page.move(asking(id, "ask-b"));
    await act(async () => {
      up.land("shot.txt");
      await sleep(60);
    });
    await settle(80);
    assert.ok(dropped());
    await act(async () => void typeInto(field("a"), change === "emptied" ? "" : "something else entirely"));
    await settle(80);
    assert.equal(dropped(), false, `${change}, the draft is not the one the notice was about`);
    assert.deepEqual(messages(posted), []);
    page.unmount();
  }
});

for (const change of ["sent by hand", "removed"] as const) {
  test(`an answer of an attachment alone left unsent, ${change === "removed" ? "its attachment removed" : "then sent by hand"}: its notice goes`, async (t) => {
    const posted: Posted[] = [];
    const id = `dropped-attachment-${change === "removed" ? "removed" : "sent"}`;
    const up = uploads(["shot.txt"], ["shot.txt"]);
    const page = await mountMoving(device(posted, up.answer), id, asking(id, "ask-a"));
    t.after(() => page.unmount());
    await act(async () => void paste(field("a"), "shot.txt"));
    await act(async () => void enter(field("a")));
    await settle();
    await page.move(asking(id, "ask-b"));
    await act(async () => {
      up.land("shot.txt");
      await sleep(60);
    });
    await settle(80);
    assert.ok(dropped(), "left to be read again, and said so");
    assert.equal(field("a").value, "", "an answer of the attachment alone: no text to tell it by");
    if (change === "removed") {
      await act(async () => void click(document.querySelector('[data-pane="a"] [data-attachment] button')!));
    } else {
      await act(async () => void enter(field("a")));
      await until("sent", () => messages(posted).length === 1);
    }
    await settle(80);
    assert.equal(dropped(), false, `${change}, the draft is not the one the notice was about`);
    assert.equal(messages(posted).length, change === "removed" ? 0 : 1);
  });
}

test("a pressed send whose text is emptied and typed anew while its upload goes up is not sent: the new text stays", async (t) => {
  const posted: Posted[] = [];
  const id = "pressed-retyped";
  const up = uploads(["plan.txt"], ["plan.txt"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "plan.txt"));
  await act(async () => void typeInto(field("a"), "first thought"));
  await act(async () => void enter(field("a")));
  await settle();
  // Taken back and written again, in the field alone: the composer above it does not draw again.
  await act(async () => void typeInto(field("a"), ""));
  await act(async () => void typeInto(field("a"), "second thought"));
  await act(async () => {
    up.land("plan.txt");
    await sleep(60);
  });
  await settle(80);
  assert.deepEqual(messages(posted), [], "what was taken back does not go");
  assert.equal(field("a").value, "second thought", "and what replaced it stays to be sent");
});

/* ── the set's life: a send out, a pane closed, an upload removed ───────── */

/** One pane whose composer the test closes and opens again (`away`, `back`), as going to another session and back does. */
async function mountAway(transport: Transport, id: string) {
  harness.openLocalMachine(transport);
  const drafts = createDraftStore();
  let setShown!: (shown: boolean) => void;
  function Pane() {
    const [shown, set] = React.useState(true);
    setShown = set;
    return <div data-pane="a">{shown && <Composer source="claude" id={id} detail={feed(id)} drafts={drafts} subtasks={[]} onQueueChanged={() => undefined} />}</div>;
  }
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Pane />, { flushMs: 60, seed: (client) => client.setQueryData(acpAgentsKey(LOCAL), READS["/api/acp/agents"]) });
  });
  return {
    away: () => act(async () => setShown(false)),
    back: () => act(async () => setShown(true)),
    unmount: () => {
      flushSessionDraft();
      page.unmount();
      localStorage.clear();
    },
  };
}
const draftKeyOf = (id: string) => sessionDraftKey({ machine: LOCAL, source: "claude", id });
const storedPaths = (id: string) => (stored(id).attachments ?? []).map((a) => a.path);

test("a message refused after its session was left and opened again comes back whole, once: text and attachments in the composer, and not in the queue", async (t) => {
  const posted: Posted[] = [];
  const id = "refused-reopened";
  const up = uploads(["notes.txt"]);
  let refuse!: () => void;
  const refused = new Promise<void>((resolve) => (refuse = resolve));
  const answer = async () => {
    await refused;
    return Response.json({ error: "bad_request" }, { status: 400 });
  };
  const page = await mountAway(device(posted, up.answer, answer), id);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "notes.txt"));
  await until("the upload", () => names("a").length === 1);
  await act(async () => void typeInto(field("a"), "read these"));
  await act(async () => void enter(field("a")));
  await until("the send", () => messages(posted).length === 1);
  await settle();
  // Away to another session and back, the send still out.
  await page.away();
  await settle();
  await page.back();
  await settle();
  await act(async () => refuse());
  await settle(80);
  assert.equal(field("a").value, "read these", "the text is back");
  assert.deepEqual(names("a"), ["notes.txt"], "and what it attached, in the composer open now");
  assert.deepEqual(storedPaths(id), ["/uploads/notes.txt"], "and in the stored draft");
  assert.deepEqual(outboxTexts(id), [], "and nowhere else: not in the queue as well");
  await act(async () => void typeInto(field("a"), "read these, please"));
  await settle(400);
  assert.deepEqual(storedPaths(id), ["/uploads/notes.txt"], "typing on does not write them out of the draft");
});

test("an upload still going when the session's last pane closes is kept in the stored draft when it lands", async (t) => {
  const posted: Posted[] = [];
  const id = "landed-closed";
  const up = uploads(["late.txt"], ["late.txt"]);
  const page = await mountAway(device(posted, up.answer), id);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "late.txt"));
  await settle();
  await page.away();
  await settle();
  await act(async () => {
    up.land("late.txt");
    await sleep(60);
  });
  await settle();
  assert.deepEqual(storedPaths(id), ["/uploads/late.txt"], "what landed with no pane open is written down, so a reload finds it");
  await page.back();
  await settle(80);
  assert.deepEqual(names("a"), ["late.txt"], "and the session opened again shows it");
});

test("once its last upload lands with no pane open, the set is let go: the next pane reads the draft as it is stored then", async (t) => {
  const posted: Posted[] = [];
  const id = "let-go";
  const up = uploads(["late.txt"], ["late.txt"]);
  const page = await mountAway(device(posted, up.answer), id);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), "late.txt"));
  await settle();
  await page.away();
  await settle();
  await act(async () => {
    up.land("late.txt");
    await sleep(60);
  });
  await settle();
  // Another tab of the app clears the draft in the meantime.
  writeSessionDraft(localStorage, draftKeyOf(id), "", []);
  await page.back();
  await settle(80);
  assert.deepEqual(names("a"), [], "not a copy left over from before");
});

test(`removing an upload still going gives its place back at once: at ${MAX_ATTACHMENTS - 1} and one going up, another file fits straight away`, async (t) => {
  const posted: Posted[] = [];
  const id = "removed-going";
  const files = Array.from({ length: MAX_ATTACHMENTS - 1 }, (_, i) => `part-${i}.txt`);
  const up = uploads([...files, "slow.txt", "swap.txt"], ["slow.txt"]);
  const page = await mountPanes(device(posted, up.answer), id, ["a"]);
  t.after(() => page.unmount());
  await act(async () => void paste(field("a"), ...files));
  await until("the uploads", () => names("a").length === MAX_ATTACHMENTS - 1);
  await act(async () => void paste(field("a"), "slow.txt"));
  await settle();
  const remove = document.querySelector('[data-pane="a"] [data-attachment] button[aria-label="remove slow.txt"]');
  assert.ok(remove, "the upload going up can be removed");
  await act(async () => void click(remove));
  await act(async () => void paste(field("a"), "swap.txt"));
  await settle(80);
  // A boolean, never the element: a failing assert on a jsdom node walks the whole DOM.
  assert.equal(document.querySelector('[data-pane="a"] [data-attachments-refused]') === null, true, "the file that replaced it is not refused");
  assert.equal(names("a").at(-1), "swap.txt");
  await act(async () => {
    up.land("slow.txt");
    await sleep(60);
  });
  await settle();
  assert.equal(names("a").includes("slow.txt"), false, "what was removed does not come back when it lands");
  assert.equal(names("a").length, MAX_ATTACHMENTS);
});

test("the previews a closed composer drew are let go with it", async (t) => {
  const posted: Posted[] = [];
  const id = "previews-closed";
  let made = 0;
  const revoked = new Set<string>();
  URL.createObjectURL = () => `blob:preview-${++made}`;
  URL.revokeObjectURL = (url: string) => void revoked.add(url);
  t.after(() => {
    URL.createObjectURL = () => "blob:preview";
    URL.revokeObjectURL = () => undefined;
  });
  const up = uploads(["shot.png", "going.png"], ["going.png"]);
  const page = await mountAway(device(posted, up.answer), id);
  t.after(() => page.unmount());
  const image = (name: string) => new window.File([name], name, { type: "image/png" });
  for (const name of ["shot.png", "going.png"]) {
    await act(async () => {
      const event = new window.Event("paste", { bubbles: true, cancelable: true });
      Object.defineProperty(event, "clipboardData", { value: { files: [image(name)] } });
      field("a").dispatchEvent(event);
    });
  }
  await settle();
  assert.equal(made, 2, "a preview for each image");
  await page.away();
  await settle();
  assert.equal(revoked.size, 2, "both let go: the one uploaded and the one still going up");
  up.land("going.png");
  await settle();
});
