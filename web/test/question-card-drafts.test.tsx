// A question card's draft across what becomes of its request
// (`features/sessions/question-draft.ts`): kept by request; removed by the
// page whose answer the device takes (its `200`), card drawn or not, and by
// nothing else on a page — not the session listing the question settled,
// which may be a moment the device takes back or a page behind, not a
// refusal, a look, another card; the rest swept 7 days after its last edit.
//
// Another page is played by another card of the same request, drawn after
// this one or beside it: what removed a draft was whichever card drew its
// question settled, wherever that card was. And what is stored is looked for
// by what it holds (`holding`) where a test must read the same on a build
// that named the key by call.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true });
const { act } = await import("react");
const { QuestionCard } = await import("../src/features/sessions/question-card.js");
const drafts = await import("../src/features/sessions/question-draft.js");
const { LOCAL } = harness;
type Transport = import("../src/lib/transport/index.js").Transport;
type SessionQuestion = import("../src/features/sessions/session-questions.js").SessionQuestion;
type QuestionEntry = import("../src/features/sessions/session-questions.js").QuestionEntry;
type QuestionState = import("../src/features/sessions/session-questions.js").QuestionState;
type TranscriptItem = import("../src/api/schema.js").components["schemas"]["TranscriptItem"];

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const setInput = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;

interface Posted {
  path: string;
  body: unknown;
}

/** The device: every decision kept in `posted` and answered by `answer`; a read of a session's questions answered by `look`. */
function device(posted: Posted[], answer: () => Promise<Response>, look: () => Promise<Response>): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method !== "POST") return url.pathname.endsWith("/questions") ? look() : Response.json({});
      posted.push({ path: url.pathname, body: await request.json().catch(() => null) });
      return answer();
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
}

/** Answers the test lets go of, in the order they were asked for. */
function gate() {
  const waiting: ((response: Response) => void)[] = [];
  return {
    answer: () => new Promise<Response>((resolve) => waiting.push(resolve)),
    release: (response: Response) => waiting.shift()?.(response),
  };
}

const never = () => new Promise<Response>(() => {});

const COLOUR: QuestionEntry = {
  question: "Which colour do you prefer?",
  header: "Colour",
  multiSelect: false,
  options: [
    { label: "Red", description: "Warm" },
    { label: "Blue", description: "Cool" },
  ],
};

/** The record of request `requestId` of the call `toolu-<call>`. */
function request(requestId: string, state: QuestionState = "pending", call = requestId): SessionQuestion {
  const decided = state === "answered" || state === "dismissed";
  return {
    requestId,
    toolUseId: `toolu-${call}`,
    questions: [COLOUR],
    state,
    answers: state === "answered" ? { [COLOUR.question]: "Red" } : null,
    response: null,
    answeredBy: decided ? "demo" : null,
    answeredAt: decided ? "2026-12-01T10:00:05Z" : null,
    createdAt: "2026-12-01T10:00:00Z",
  };
}

const session = (id: string) => ({ source: "claude" as const, id });

/** A card of `record` in session `id`, drawn where the transcript has the call. */
function card(id: string, record: SessionQuestion, held = false) {
  const item: TranscriptItem = {
    kind: "tool_use",
    role: "assistant",
    toolName: "AskUserQuestion",
    toolUseId: record.toolUseId,
    text: COLOUR.question,
    detail: null,
    meta: null,
    isError: false,
    question: [COLOUR],
    timestamp: null,
    truncated: false,
  };
  return <QuestionCard item={item} record={record} session={session(id)} held={held} />;
}

/** The device's `200`: the request as it left it. */
const took = (record: SessionQuestion, state: QuestionState = "answered") => Response.json({ question: request(record.requestId, state, record.toolUseId!.slice("toolu-".length)) });
/** Delivering failed on the device, which took the answer back. */
const failed = () => Response.json({ error: "unreachable" }, { status: 502 });

/** A request's draft as stored, by hand. */
const stored = (text: string) => JSON.stringify({ version: 1, writtenAt: Date.now(), picked: {}, other: { 0: text } });

/** The first question's Other field of the `index`th card. */
const field = (index = 0) => document.querySelectorAll<HTMLInputElement>('input[aria-label="other answer…"]')[index];
const typeOther = (text: string, index = 0) =>
  act(async () => {
    setInput.call(field(index)!, text);
    field(index)!.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
const pressSend = (index = 0) => act(async () => void click(document.querySelectorAll('button[aria-label="send answer"]')[index]!));
const option = (label: string) => [...document.querySelectorAll('[data-question] button')].find((b) => b.textContent?.includes(label))!;
const button = (text: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === text)!;

/** Every key in this browser's storage. */
function storedKeys(): string[] {
  const keys: string[] = [];
  for (let index = 0; index < localStorage.length; index++) {
    const key = localStorage.key(index);
    if (key !== null) keys.push(key);
  }
  return keys.sort();
}

/** The keys whose value holds `text`, whatever their names. */
const holding = (text: string) => storedKeys().filter((key) => localStorage.getItem(key)?.includes(text));

/** Everything stored, key-sorted. */
const everything = () => Object.fromEntries(storedKeys().map((key) => [key, localStorage.getItem(key)]));

/** A page with nothing drawn yet, its device answering by `answer` and `look`; `draw` draws the next tree. */
async function openPage(t: test.TestContext, answer: () => Promise<Response>, look: () => Promise<Response> = async () => Response.json({ questions: [] })) {
  const posted: Posted[] = [];
  harness.openLocalMachine(device(posted, answer, look));
  localStorage.clear();
  const page = await harness.mountTree(<span />, { withRouter: false });
  t.after(() => {
    page.unmount();
    localStorage.clear();
  });
  const draw = async (node: React.ReactNode) => {
    await act(async () => page.rerender(node));
    await settle();
  };
  return { posted, draw };
}

/* ── what main lost, or kept for good ───────────────────────────────────── */

test("an answer still out, the question drawn answered on another page and then taken back: drawn again, the typed answer is there", async (t) => {
  const answers = gate();
  const { posted, draw } = await openPage(t, answers.answer);
  const expired = request("two-pages", "expired");
  await draw(card("s-two-pages", expired));
  await typeOther("Green");
  await pressSend();
  assert.equal(posted.length, 1, "the answer is out");
  // Switched away while it is out.
  await draw(<span />);
  // Another page draws the question as the session lists it: answered, the moment the device takes before it delivers.
  await draw(card("s-two-pages", request("two-pages", "answered")));
  assert.ok(document.querySelector('[data-settled="answered"]'), "drawn answered there");
  await draw(<span />);
  // Delivering fails: the device takes the answer back.
  await act(async () => answers.release(failed()));
  await settle();
  await draw(card("s-two-pages", expired));
  assert.equal(field()?.value, "Green", "drawn again, the typed answer is there");
  assert.equal(holding("Green").length, 1, "and stored");
});

test("this page's answer still out when the session lists it answered, taken back while the card is away: drawn again, the typed answer is there to send again by a press", async (t) => {
  const answers = gate();
  let sent = 0;
  const { posted, draw } = await openPage(t, () => (++sent === 1 ? answers.answer() : Promise.resolve(took(expired))));
  const expired = request("own-page", "expired");
  await draw(card("s-own-page", expired));
  await typeOther("Green");
  await pressSend();
  // The session's state lists it answered while the answer is still out: the card draws it so.
  await draw(card("s-own-page", request("own-page", "answered")));
  assert.ok(document.querySelector('[data-settled="answered"]'), "drawn answered");
  await draw(<span />);
  await act(async () => answers.release(failed()));
  await settle();
  await draw(card("s-own-page", expired));
  assert.equal(field()?.value, "Green", "drawn again, with nothing typed again");
  assert.equal(holding("Green").length, 1, "and stored");
  await until("free to answer again", () => document.querySelector<HTMLFieldSetElement>("[data-question] fieldset")?.disabled === false);
  await pressSend();
  await until("answered again, by a press", () => posted.length === 2);
  assert.deepEqual(posted[1]!.body, posted[0]!.body, "the same answer");
  await until("settled on its answer", () => document.querySelector('[data-settled="answered"]') !== null);
});

test("another page's edit, never sent, is kept when the session lists the question answered for a moment", async (t) => {
  const answers = gate();
  const { posted, draw } = await openPage(t, answers.answer);
  const expired = request("edited", "expired");
  const panes = (record: SessionQuestion) => (
    <>
      {card("s-edited", record)}
      {card("s-edited", record)}
    </>
  );
  await draw(panes(expired));
  await typeOther("Green", 0);
  // The other page changes the request's draft, and sends nothing.
  await typeOther("Blue", 1);
  await pressSend(0);
  assert.deepEqual(posted.map((p) => p.body), [{ answers: { [COLOUR.question]: "Green" } }], "this page sends what it shows");
  await draw(panes(request("edited", "answered")));
  await act(async () => answers.release(failed()));
  await settle();
  await draw(panes(expired));
  await draw(<span />);
  await draw(panes(expired));
  assert.deepEqual([field(0)?.value, field(1)?.value], ["Blue", "Blue"], "drawn again, the other page's edit is there");
  assert.equal(holding("Blue").length, 1, "and stored");
});

test("the same call asked again: a card of the earlier request, drawn settled, leaves the new request's draft alone", async (t) => {
  const { draw } = await openPage(t, never);
  const earlier = request("asked-1", "cancelled", "asked");
  const asked = request("asked-2", "pending", "asked");
  await draw(card("s-asked", asked));
  await typeOther("Green");
  await draw(<span />);
  // A page whose state has only the earlier request, settled.
  await draw(card("s-asked", earlier));
  assert.ok(document.querySelector('[data-settled="cancelled"]'), "the earlier request drawn settled");
  await draw(<span />);
  await draw(card("s-asked", asked));
  assert.equal(field()?.value, "Green", "the new request's draft is there");
  assert.equal(holding("Green").length, 1, "and stored");
});

test("a page behind (its state not known to be current) drawing the question settled leaves the draft alone", async (t) => {
  const { draw } = await openPage(t, never);
  const expired = request("behind", "expired");
  await draw(card("s-behind", expired));
  await typeOther("Green");
  await draw(<span />);
  // Drawn from an old copy: the question answered for a moment the device has since taken back.
  await draw(card("s-behind", request("behind", "answered"), true));
  assert.ok(document.querySelector('[data-settled="answered"]'), "drawn answered");
  await draw(<span />);
  await draw(card("s-behind", expired));
  assert.equal(field()?.value, "Green", "the draft is there");
  assert.equal(holding("Green").length, 1, "and stored");
});

test("a draft whose request never settles here is kept 7 days from its last edit, and swept as a page starts after that", async (t) => {
  const { draw } = await openPage(t, never);
  const pending = request("left");
  await draw(card("s-left", pending));
  await typeOther("Green");
  const edited = Date.now();
  await draw(<span />);
  // A page starting a minute short of 7 days after the edit.
  drafts.sweepRequestDrafts(localStorage, edited + drafts.REQUEST_DRAFT_KEPT_MS - 60_000);
  await draw(card("s-left", pending));
  assert.equal(field()?.value, "Green", "kept until then");
  await draw(<span />);
  // And one starting past it.
  drafts.sweepRequestDrafts(localStorage, Date.now() + drafts.REQUEST_DRAFT_KEPT_MS + 1);
  await draw(card("s-left", pending));
  assert.equal(field()?.value, "", "swept");
  assert.deepEqual(holding("Green"), [], "nothing of it stored");
});

/* ── removed once the device takes this page's answer, and only then ────── */

test("a tap that is the answer: the request's draft is kept while the answer is out, and removed once the device takes it, and no other key", async (t) => {
  const answers = gate();
  const { posted, draw } = await openPage(t, answers.answer);
  const pending = request("tap-1", "pending", "tap");
  const key = drafts.requestDraftKey(LOCAL, session("s-tap"), "tap-1");
  const others = {
    [drafts.requestDraftKey(LOCAL, session("s-tap"), "tap-0")]: stored("an earlier request of the call"),
    [drafts.requestDraftKey(LOCAL, session("s-other"), "tap-1")]: stored("another session's"),
    [drafts.requestDraftKey("m-a", session("s-tap"), "tap-1")]: stored("another machine's"),
    "rh.draft.claude.s-tap": '{"version":1,"text":"composer","revision":"r"}',
  };
  for (const [name, value] of Object.entries(others)) localStorage.setItem(name, value);
  await draw(card("s-tap", pending));
  await typeOther("Gre");
  assert.ok(localStorage.getItem(key) !== null, "typed into");
  await act(async () => void click(option("Red")));
  await settle();
  assert.equal(posted.length, 1, "the tap is the answer");
  assert.ok(localStorage.getItem(key) !== null, "kept while the answer is out");
  await act(async () => answers.release(took(pending)));
  await until("settled", () => document.querySelector('[data-settled="answered"]') !== null);
  assert.deepEqual(everything(), Object.fromEntries(Object.entries(others).sort(([a], [b]) => a.localeCompare(b))), "the request's draft removed, and nothing else");
});

test("letting the agent decide: the request's draft is removed once the device takes the dismissal", async (t) => {
  const answers = gate();
  const { posted, draw } = await openPage(t, answers.answer);
  const pending = request("declined");
  const key = drafts.requestDraftKey(LOCAL, session("s-declined"), "declined");
  await draw(card("s-declined", pending));
  await typeOther("Green");
  await act(async () => void click(button("let the agent decide")));
  await settle();
  assert.match(posted[0]?.path ?? "", /\/questions\/declined\/dismiss$/);
  assert.ok(localStorage.getItem(key) !== null, "kept while the dismissal is out");
  await act(async () => answers.release(took(pending, "dismissed")));
  await until("settled", () => document.querySelector('[data-settled="dismissed"]') !== null);
  assert.equal(localStorage.getItem(key), null, "removed once taken");
});

test("a card gone before the device takes its answer still removes the draft its press named, and not the one drawn in its place", async (t) => {
  const answers = gate();
  const { draw } = await openPage(t, answers.answer);
  const first = request("gone-1", "expired", "gone");
  const again = request("gone-2", "pending", "gone");
  const firstKey = drafts.requestDraftKey(LOCAL, session("s-gone"), "gone-1");
  const againKey = drafts.requestDraftKey(LOCAL, session("s-gone"), "gone-2");
  await draw(card("s-gone", first));
  await typeOther("Green");
  await pressSend();
  // Switched away while the answer is out; the call is asked again meanwhile, and typed into.
  await draw(<span />);
  await draw(card("s-gone", again));
  assert.equal(field()?.value, "", "the new request starts from nothing");
  await typeOther("Blue");
  await draw(<span />);
  await act(async () => answers.release(took(first)));
  await until("the answered request's draft removed, its card gone", () => localStorage.getItem(firstKey) === null);
  assert.match(localStorage.getItem(againKey) ?? "", /Blue/, "the new request's is kept");
});

test("known limitation, on purpose: once this page's answer is taken, another page's edit of the request goes too", async (t) => {
  // The request is over then: the other page's edit is never drawn again,
  // and could not be sent.
  const answers = gate();
  const { posted, draw } = await openPage(t, answers.answer);
  const pending = request("forked");
  const panes = (
    <>
      {card("s-forked", pending)}
      {card("s-forked", pending)}
    </>
  );
  await draw(panes);
  await typeOther("Green", 0);
  await typeOther("Blue", 1);
  await pressSend(0);
  assert.deepEqual(posted.map((p) => p.body), [{ answers: { [COLOUR.question]: "Green" } }], "sent what this page shows, not what is stored");
  await act(async () => answers.release(took(pending)));
  await until("settled", () => document.querySelectorAll('[data-settled="answered"]').length === 2);
  assert.equal(localStorage.getItem(drafts.requestDraftKey(LOCAL, session("s-forked"), "forked")), null);
});

test("a refusal (409) naming the question answered, and a look after it, remove nothing", async (t) => {
  const expired = request("refused", "expired");
  let sent = 0;
  // Another screen's answer, taken on the device and not delivered: this page's is refused with it. Delivering it then fails.
  const answer = () =>
    ++sent === 1
      ? Promise.resolve(Response.json({ error: "question_settled", hint: "already answered", question: request("refused", "answered") }, { status: 409 }))
      : never();
  const { posted, draw } = await openPage(t, answer, async () => Response.json({ questions: [expired] }));
  const key = drafts.requestDraftKey(LOCAL, session("s-refused"), "refused");
  await draw(card("s-refused", expired));
  await typeOther("Green");
  await pressSend();
  await until("shut as listed decided", () => document.querySelector("[data-question-look]") !== null, 2000);
  assert.match(localStorage.getItem(key) ?? "", /Green/, "kept after the refusal");
  await until("check again pressable", () => document.querySelector<HTMLButtonElement>("[data-question-look]")?.disabled === false, 2000);
  await act(async () => void click(document.querySelector("[data-question-look]")!));
  await until("looked: open again", () => document.querySelector("[data-question-unconfirmed]") === null, 2000);
  assert.match(localStorage.getItem(key) ?? "", /Green/, "kept after the look");
  assert.equal(field()?.value, "Green", "and drawn");
  assert.equal(posted.length, 1, "nothing sent again");
});

test("a stored value that cannot be read: nothing restored and nothing removed, drawn settled or not; an edit here writes the whole draft over it", async (t) => {
  const { draw } = await openPage(t, never);
  const pending = request("garbled");
  const key = drafts.requestDraftKey(LOCAL, session("s-garbled"), "garbled");
  localStorage.setItem(key, "not JSON");
  await draw(card("s-garbled", pending));
  assert.equal(field()?.value, "", "nothing restored");
  assert.equal(localStorage.getItem(key), "not JSON", "and left as it is");
  await draw(card("s-garbled", request("garbled", "answered")));
  assert.equal(localStorage.getItem(key), "not JSON", "drawn settled, still left");
  await draw(<span />);
  // Storage that throws on reading the key: unreadable too.
  const { getItem } = Storage.prototype;
  Storage.prototype.getItem = function (name: string) {
    if (name === key) throw new Error("getItem: blocked");
    return getItem.call(this, name);
  };
  try {
    await draw(card("s-garbled", pending));
  } finally {
    Storage.prototype.getItem = getItem;
  }
  assert.equal(field()?.value, "", "nothing restored from storage that throws");
  assert.equal(localStorage.getItem(key), "not JSON", "and nothing removed");
  await typeOther("Green");
  const written = JSON.parse(localStorage.getItem(key) ?? "null");
  assert.equal(typeof written?.writtenAt, "number");
  assert.deepEqual({ ...written, writtenAt: 0 }, { version: 1, writtenAt: 0, picked: {}, other: { 0: "Green" } }, "the user's edit wins, whole");
});

test("a storage event from another page does nothing to a card: its draft is not read again, written or removed", async (t) => {
  const { draw } = await openPage(t, never);
  const pending = request("evented");
  const key = drafts.requestDraftKey(LOCAL, session("s-evented"), "evented");
  await draw(card("s-evented", pending));
  await typeOther("Green");
  // Another page writes the request's draft, and then empties the whole store.
  const theirs = stored("Blue");
  localStorage.setItem(key, theirs);
  const calls: string[] = [];
  const { getItem, setItem, removeItem, clear } = Storage.prototype;
  Storage.prototype.getItem = function (name: string) {
    if (name.includes("question")) calls.push(`get ${name}`);
    return getItem.call(this, name);
  };
  Storage.prototype.setItem = function (name: string, value: string) {
    calls.push(`set ${name}`);
    setItem.call(this, name, value);
  };
  Storage.prototype.removeItem = function (name: string) {
    calls.push(`remove ${name}`);
    removeItem.call(this, name);
  };
  Storage.prototype.clear = function () {
    calls.push("clear");
    clear.call(this);
  };
  try {
    await act(async () => {
      window.dispatchEvent(new window.StorageEvent("storage", { key, oldValue: null, newValue: theirs, storageArea: localStorage }));
      window.dispatchEvent(new window.StorageEvent("storage", { key: null, oldValue: null, newValue: null, storageArea: localStorage }));
    });
    await settle();
  } finally {
    Object.assign(Storage.prototype, { getItem, setItem, removeItem, clear });
  }
  assert.deepEqual(calls, [], "no storage touched");
  assert.equal(field()?.value, "Green", "the card draws what it had");
  assert.equal(localStorage.getItem(key), theirs, "and the other page's write stands");
});
