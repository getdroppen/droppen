// A permission prompt and a question card each send one decision. The card
// greys itself out once its request is pending — but only at the next render,
// and two presses can land before it: a double tap, Allow and then Deny on a
// slow frame, an Enter held down. Each one used to be a POST of its own, two
// contradicting decisions racing on the wire, and the loser's error drawn
// under a card that had in fact been decided.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true });
const { act } = await import("react");
const { PendingPermissions } = await import("../src/features/sessions/permission-card.js");
const { QuestionCard } = await import("../src/features/sessions/question-card.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type SessionPermission = import("../src/features/sessions/session-permissions.js").SessionPermission;
type SessionQuestion = import("../src/features/sessions/session-questions.js").SessionQuestion;
type QuestionEntry = import("../src/features/sessions/session-questions.js").QuestionEntry;
type TranscriptItem = import("../src/api/schema.js").components["schemas"]["TranscriptItem"];

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));

interface Posted {
  path: string;
  body: unknown;
}

/** The device: every decision recorded, and answered only when the test lets it (`answer`). */
function device(posted: Posted[], answer: (path: string, body: unknown) => Promise<Response>): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method !== "POST") return Response.json({});
      const body = await request.json().catch(() => null);
      posted.push({ path: url.pathname, body });
      return answer(url.pathname, body);
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
}

/** An answer the test releases, so the first request is still on its way when the second press lands. */
function held() {
  const waiting: (() => void)[] = [];
  return {
    answer: (response: () => Response) => () => new Promise<Response>((resolve) => waiting.push(() => resolve(response()))),
    release: () => waiting.splice(0).forEach((go) => go()),
  };
}

const PERMISSION: SessionPermission = {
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
} as SessionPermission;

test("Allow and then Deny before the card greys out: one decision goes, the first", async (t) => {
  const posted: Posted[] = [];
  const gate = held();
  harness.openLocalMachine(device(posted, gate.answer(() => Response.json({ permission: { ...PERMISSION, state: "resolved", selectedOptionId: "once", answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } }))));
  const page = await harness.mountTree(<PendingPermissions permissions={[PERMISSION]} session={{ source: "acp", id: "s-perm" }} />, { withRouter: false });
  t.after(() => page.unmount());
  const allow = document.querySelector('[data-permission-option="once"]')!;
  const deny = document.querySelector('[data-permission-option="deny"]')!;
  await act(async () => {
    click(allow);
    click(allow);
    click(deny);
  });
  await settle();
  assert.deepEqual(posted.map((p) => p.body), [{ optionId: "once" }], "one POST, for the first press");
  await act(async () => gate.release());
  await settle();
  assert.ok(document.querySelector('[data-settled="resolved"]'), "settled as the first press decided");
  assert.equal(document.querySelector('[data-signal="failed"]'), null, "and no error from a second request");
});

test("a decision that failed can be made again: the card is not left locked", async (t) => {
  const posted: Posted[] = [];
  harness.openLocalMachine(device(posted, async () => Response.json({ error: "unreachable" }, { status: 502 })));
  const page = await harness.mountTree(<PendingPermissions permissions={[PERMISSION]} session={{ source: "acp", id: "s-perm-retry" }} />, { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await settle();
  assert.ok(document.querySelector('[data-signal="failed"]'), "the failure is shown");
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await settle();
  assert.equal(posted.length, 2, "and a second press sends again");
});

/* ── the question card ──────────────────────────────────────────────────── */

const COLOUR: QuestionEntry = {
  question: "Which colour do you prefer?",
  header: "Colour",
  multiSelect: false,
  options: [
    { label: "Red", description: "Warm" },
    { label: "Blue", description: "Cool" },
  ],
};
const record = (requestId: string): SessionQuestion => ({
  requestId,
  toolUseId: `toolu-${requestId}`,
  questions: [COLOUR],
  state: "pending",
  answers: null,
  response: null,
  answeredBy: null,
  answeredAt: null,
  createdAt: "2026-12-01T10:00:00Z",
});
const call = (requestId: string): TranscriptItem => ({
  kind: "tool_use",
  role: "assistant",
  toolName: "AskUserQuestion",
  toolUseId: `toolu-${requestId}`,
  text: COLOUR.question,
  detail: null,
  meta: null,
  isError: false,
  question: [COLOUR],
  timestamp: null,
  truncated: false,
});

async function mountQuestion(posted: Posted[], requestId: string, answer: (path: string, body: unknown) => Promise<Response>) {
  harness.openLocalMachine(device(posted, answer));
  localStorage.clear();
  return harness.mountTree(<QuestionCard item={call(requestId)} record={record(requestId)} session={{ source: "claude", id: `s-${requestId}` }} />, {
    withRouter: false,
  });
}

const answered = (requestId: string, answer: string) => () =>
  Response.json({ question: { ...record(requestId), state: "answered", answers: { [COLOUR.question]: answer }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } });

test("a question answered by a tap: Red and then Blue before the card greys out send one answer", async (t) => {
  const posted: Posted[] = [];
  const gate = held();
  const page = await mountQuestion(posted, "tap", gate.answer(answered("tap", "Red")));
  t.after(() => page.unmount());
  const options = [...document.querySelectorAll('[data-question="pending"] button')].filter((b) => /Red|Blue/.test(b.textContent ?? ""));
  assert.equal(options.length, 2, "the two options");
  await act(async () => {
    click(options[0]!);
    click(options[0]!);
    click(options[1]!);
  });
  await settle();
  assert.equal(posted.length, 1, `one POST (${JSON.stringify(posted.map((p) => p.body))})`);
  assert.match(posted[0]!.path, /\/questions\/tap\/answer$/);
  await act(async () => gate.release());
  await settle();
  assert.ok(document.querySelector('[data-settled="answered"]'));
  assert.equal(document.querySelector('[data-signal="failed"]'), null);
});

test("the Other field: a held Enter, or Enter and the send button together, send the typed answer once", async (t) => {
  const posted: Posted[] = [];
  const gate = held();
  const page = await mountQuestion(posted, "other", gate.answer(answered("other", "Green")));
  t.after(() => page.unmount());
  const field = document.querySelector<HTMLInputElement>('input[aria-label="other answer…"]')!;
  const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setValue.call(field, "Green");
    field.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  const enter = (repeat = false) => new window.KeyboardEvent("keydown", { key: "Enter", repeat, bubbles: true, cancelable: true });
  await act(async () => {
    field.dispatchEvent(enter());
    field.dispatchEvent(enter(true));
    field.dispatchEvent(enter(true));
    click(document.querySelector('button[aria-label="send answer"]')!);
  });
  await settle();
  assert.equal(posted.length, 1, `one POST (${JSON.stringify(posted.map((p) => p.body))})`);
  await act(async () => gate.release());
  await settle();
});

test("let the agent decide, pressed twice: one dismissal", async (t) => {
  const posted: Posted[] = [];
  const gate = held();
  const page = await mountQuestion(posted, "dismiss", gate.answer(() => Response.json({ question: { ...record("dismiss"), state: "dismissed" } })));
  t.after(() => page.unmount());
  const decline = [...document.querySelectorAll("button")].find((b) => b.textContent === "let the agent decide")!;
  await act(async () => {
    click(decline);
    click(decline);
  });
  await settle();
  assert.equal(posted.length, 1);
  assert.match(posted[0]!.path, /\/questions\/dismiss\/dismiss$/);
  await act(async () => gate.release());
  await settle();
});
