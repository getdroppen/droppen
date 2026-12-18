// A permission prompt and a question card each send one decision. The card
// greys itself out once its request is pending — but only at the next render,
// and two presses can land before it: a double tap, Allow and then Deny on a
// slow frame, an Enter held down. Each one used to be a POST of its own, two
// contradicting decisions racing on the wire, and the loser's error drawn
// under a card that had in fact been decided. And a decision that never
// started, or never answered, must not keep the request taken for good, nor
// be sent again unasked.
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
const { PendingPermissions } = await import("../src/features/sessions/permission-card.js");
const { QuestionCard } = await import("../src/features/sessions/question-card.js");
const flight = await import("../src/features/sessions/decision-flight.js");
const { questionDraftKey, readQuestionDraft, sentTiming } = await import("../src/features/sessions/question-draft.js");
const { LOCAL } = harness;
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

/**
 * The device: every decision recorded, and answered only when the test lets it
 * (`answer`); a read of a session's prompts or questions answered by `look`.
 */
function device(
  posted: Posted[],
  answer: (path: string, body: unknown) => Promise<Response>,
  look: (path: string) => Promise<Response> = async () => Response.json({}),
  looked: string[] = [],
): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method !== "POST") {
        if (!/\/(permissions|questions)$/.test(url.pathname)) return Response.json({});
        looked.push(url.pathname);
        return look(url.pathname);
      }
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

/* ── one request, many cards ────────────────────────────────────────────── */

const pane = (permission: SessionPermission, id: string) => <PendingPermissions permissions={[permission]} session={{ source: "acp", id }} />;
const cardsOf = (requestId: string) => [...document.querySelectorAll(`[data-permission-id="${requestId}"]`)];
const resolvedOnce = () =>
  Response.json({ permission: { ...PERMISSION, state: "resolved", selectedOptionId: "once", answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } });

test("one session in two panes: Allow in one, and the other's Deny sends nothing while it is out; both settle on its answer", async (t) => {
  const posted: Posted[] = [];
  const gate = held();
  harness.openLocalMachine(device(posted, gate.answer(resolvedOnce)));
  const page = await harness.mountTree(
    <>
      {pane(PERMISSION, "s-two-panes")}
      {pane(PERMISSION, "s-two-panes")}
    </>,
    { withRouter: false },
  );
  t.after(() => page.unmount());
  const [left, right] = cardsOf("perm-1");
  assert.ok(left && right, "the prompt in both panes");
  await act(async () => void click(left.querySelector('[data-permission-option="once"]')!));
  await settle();
  assert.equal(right.querySelector("fieldset")?.disabled, true, "the other pane's card is busy too");
  await act(async () => void click(right.querySelector('[data-permission-option="deny"]')!));
  await settle();
  assert.deepEqual(posted.map((p) => p.body), [{ optionId: "once" }], "one decision on the wire, not a contradicting second");
  await act(async () => gate.release());
  await settle();
  assert.equal(document.querySelectorAll('[data-settled="resolved"]').length, 2, "both panes settled at once, on the device's answer");
});

test("a card unmounted while its decision is out and drawn again is busy, sends nothing, and settles when the answer lands", async (t) => {
  const posted: Posted[] = [];
  const gate = held();
  harness.openLocalMachine(device(posted, gate.answer(resolvedOnce)));
  const page = await harness.mountTree(pane(PERMISSION, "s-remount"), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await settle();
  // Switched away and back: the card is gone and drawn anew.
  await act(async () => page.rerender(<span />));
  await settle();
  assert.equal(cardsOf("perm-1").length, 0);
  await act(async () => page.rerender(pane(PERMISSION, "s-remount")));
  await settle();
  assert.equal(document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset')?.disabled, true, "busy: its decision is still out");
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  assert.equal(posted.length, 1, `nothing more sent (${JSON.stringify(posted.map((p) => p.body))})`);
  await act(async () => gate.release());
  await settle();
  assert.ok(document.querySelector('[data-settled="resolved"]'), "settled as the device answered the first card");
});

const SIDES: QuestionEntry = {
  question: "Which sides with it?",
  header: "Sides",
  multiSelect: true,
  options: [
    { label: "Red", description: "Warm" },
    { label: "Blue", description: "Cool" },
  ],
};

test("the same call asked again (a new request id): the card starts over, and answers the new request", async (t) => {
  const posted: Posted[] = [];
  const gate = held();
  // The first request's answer is slow and then refused; the second's is answered.
  harness.openLocalMachine(
    device(posted, (path) =>
      path.includes("/questions/again-1/")
        ? gate.answer(() => Response.json({ error: "unreachable" }, { status: 502 }))()
        : Promise.resolve(Response.json({ question: { ...second, state: "answered", answers: { [SIDES.question]: ["Blue"] }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } })),
    ),
  );
  localStorage.clear();
  // Several to gather (not a tap): a tick and the Other text, then send.
  const first: SessionQuestion = { ...record("again-1"), questions: [SIDES] };
  const second: SessionQuestion = { ...first, requestId: "again-2" };
  const item: TranscriptItem = { ...call("again-1"), text: SIDES.question, question: [SIDES] };
  const card = (question: SessionQuestion) => <QuestionCard item={item} record={question} session={{ source: "claude", id: "s-again" }} />;
  const key = questionDraftKey(LOCAL, { source: "claude", id: "s-again" }, "toolu-again-1");
  const page = await harness.mountTree(card(first), { withRouter: false });
  t.after(() => page.unmount());
  const field = () => document.querySelector<HTMLInputElement>('input[aria-label="other answer…"]')!;
  const option = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[data-question="pending"] button')].find((b) => b.textContent?.includes(label))!;
  const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  await act(async () => void click(option("Red")));
  await act(async () => {
    setValue.call(field(), "Green");
    field().dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await act(async () => void click([...document.querySelectorAll("button")].find((b) => b.textContent === "send answers")!));
  await settle();
  assert.equal(document.querySelector<HTMLFieldSetElement>('[data-question="pending"] fieldset')?.disabled, true, "busy on the first request");
  assert.deepEqual(posted.map((p) => p.body), [{ answers: { [SIDES.question]: ["Red", "Green"] } }], "the tick and the Other text went");
  // What this is about: all of it is still there while the first is out.
  assert.equal(field().value, "Green", "the Other text is still in the field");
  assert.equal(option("Red").getAttribute("aria-checked"), "true", "and Red still ticked");
  assert.deepEqual(JSON.parse(localStorage.getItem(`${key}#again-1`) ?? "null"), { version: 1, requestId: "again-1", picked: { 0: [0] }, other: { 0: "Green" } }, "and kept, in its request's place");

  // The question asked again under a new request, the first still out.
  await act(async () => page.rerender(card(second)));
  await settle();
  assert.equal(field().value, "", "nothing typed for the last request is carried into this one");
  assert.equal(option("Red").getAttribute("aria-checked"), "false", "nor anything ticked for it");
  assert.ok(!option("Blue").closest("fieldset")?.disabled, "not busy: nothing is out for this request");
  await act(async () => gate.release());
  await settle();
  assert.equal(document.querySelector('[data-signal="failed"]'), null, "the first request's failure is not drawn under the new one");
  await act(async () => void click(option("Blue")));
  await act(async () => void click([...document.querySelectorAll("button")].find((b) => b.textContent === "send answers")!));
  await settle();
  assert.deepEqual(
    posted.map((p) => p.path.replace(/^.*\/questions\//, "")),
    ["again-1/answer", "again-2/answer"],
    "the new press answers the new request",
  );
  assert.deepEqual(posted[1]!.body, { answers: { [SIDES.question]: ["Blue"] } }, "with only what was picked for it");
  assert.ok(document.querySelector('[data-settled="answered"]'));
});

test("a question whose answer failed can be answered again", async (t) => {
  const posted: Posted[] = [];
  const page = await mountQuestion(posted, "retry", async () => Response.json({ error: "unreachable" }, { status: 502 }));
  t.after(() => page.unmount());
  const red = () => [...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Red"))!;
  await act(async () => void click(red()));
  await settle();
  assert.ok(document.querySelector('[data-signal="failed"]'), "the failure is shown");
  await act(async () => void click(red()));
  await settle();
  assert.equal(posted.length, 2, "and a second press sends again");
});

/* ── a decision that never started, or never answered ───────────────────── */

/** Decisions given up on after `ms` here, not after the app's twenty seconds. */
function quickTimeout(t: test.TestContext, ms = 80) {
  const was = flight.decisionTiming.timeoutMs;
  flight.decisionTiming.timeoutMs = ms;
  t.after(() => {
    flight.decisionTiming.timeoutMs = was;
  });
}

const listed = (permission: SessionPermission) => async () => Response.json({ permissions: [permission] });
const never = () => new Promise<Response>(() => {});

test("a decision whose send throws before it starts gives the request back: a second press sends", async (t) => {
  const posted: Posted[] = [];
  harness.openLocalMachine(device(posted, async () => resolvedOnce()));
  const page = await harness.mountTree(pane(PERMISSION, "s-throws"), { withRouter: false });
  t.after(() => page.unmount());
  // The mutation cannot be built, once: `mutate` throws where it is called.
  const cache = page.queryClient.getMutationCache();
  const build = cache.build.bind(cache);
  let refused = 0;
  cache.build = ((...args: Parameters<typeof cache.build>) => {
    if (refused++ === 0) throw new Error("could not start");
    return build(...args);
  }) as typeof cache.build;
  await act(async () => {
    try {
      click(document.querySelector('[data-permission-option="once"]')!);
    } catch {
      // React reports a handler's throw; the card is what is checked here.
    }
  });
  await settle();
  assert.equal(posted.length, 0, "nothing went");
  assert.equal(document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset')?.disabled, false, "and the card is not left busy");
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await until("the decision", () => posted.length === 1);
  await until("settled", () => document.querySelector('[data-settled="resolved"]') !== null);
});

test("a question's send that throws before it starts gives the request back too", async (t) => {
  const posted: Posted[] = [];
  const page = await mountQuestion(posted, "throws", async () => answered("throws", "Red")());
  t.after(() => page.unmount());
  const cache = page.queryClient.getMutationCache();
  const build = cache.build.bind(cache);
  let refused = 0;
  cache.build = ((...args: Parameters<typeof cache.build>) => {
    if (refused++ === 0) throw new Error("could not start");
    return build(...args);
  }) as typeof cache.build;
  const red = () => [...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Red"))!;
  await act(async () => {
    try {
      click(red());
    } catch {
      // As above.
    }
  });
  await settle();
  assert.equal(posted.length, 0);
  assert.equal(document.querySelector<HTMLFieldSetElement>('[data-question="pending"] fieldset')?.disabled, false, "not left busy");
  await act(async () => void click(red()));
  await until("the answer", () => posted.length === 1);
});

test("a decision that never answers, the card drawn again meanwhile: busy, then the device is asked; still open, it can be decided again by a press, and nothing is resent unasked", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  const looked: string[] = [];
  harness.openLocalMachine(device(posted, never, listed(PERMISSION), looked));
  const page = await harness.mountTree(pane(PERMISSION, "s-hung"), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  // Switched away and back while it is out.
  await act(async () => page.rerender(<span />));
  await act(async () => page.rerender(pane(PERMISSION, "s-hung")));
  const fieldset = () => document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset');
  assert.equal(fieldset()?.disabled, true, "busy: its decision is out");
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  assert.equal(posted.length, 1, "a press now sends nothing");

  await until("the device asked what became of it", () => looked.length === 1, 2000);
  await until("free again: the device still shows it open", () => fieldset()?.disabled === false, 2000);
  await settle(200);
  assert.equal(posted.length, 1, "nothing sent again on its own");
  assert.deepEqual(looked, ["/api/sessions/acp/s-hung/permissions"]);
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await until("the second decision, pressed", () => posted.length === 2);
  assert.deepEqual(posted[1]!.body, { optionId: "deny" });
});

test("a decision that never answers, which the device lists decided: the card waits for the session to say so, then settles; nothing sent again", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  const taken = { ...PERMISSION, state: "resolved", selectedOptionId: "once", answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } as SessionPermission;
  harness.openLocalMachine(device(posted, never, listed(taken)));
  const page = await harness.mountTree(pane(PERMISSION, "s-landed"), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await until("the device's word noted", () => /lists this as decided/.test(document.querySelector("[data-permission-unconfirmed]")?.textContent ?? ""), 2000);
  assert.equal(document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset')?.disabled, true, "nothing to press meanwhile");
  assert.equal(document.querySelector('[data-signal="failed"]') === null, true, "not drawn as a failure");
  // The session's own state says it is decided.
  await act(async () => page.rerender(pane(taken, "s-landed")));
  await until("settled", () => document.querySelector('[data-settled="resolved"]') !== null);
  assert.equal(document.querySelector("[data-permission-unconfirmed]") === null, true);
  assert.equal(posted.length, 1);
});

test("a decision that never answers, and the device cannot say what became of it: nothing is decided until a look says", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  let reads = 0;
  harness.openLocalMachine(
    device(posted, never, async () => (++reads === 1 ? Response.json({ error: "unreachable" }, { status: 502 }) : listed(PERMISSION)())),
  );
  const page = await harness.mountTree(pane(PERMISSION, "s-unsure"), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await until("said not to be known", () => document.querySelector("[data-permission-unconfirmed]") !== null, 2000);
  const fieldset = () => document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset');
  assert.equal(fieldset()?.disabled, true, "nothing to press");
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle(150);
  assert.equal(posted.length, 1, "and nothing sent, by a press or on its own");
  await act(async () => void click(document.querySelector("[data-permission-look]")!));
  await until("looked again: still open", () => fieldset()?.disabled === false, 2000);
  assert.equal(document.querySelector("[data-permission-unconfirmed]"), null);
  assert.equal(posted.length, 1, "a look sends no decision");
});

test("an answer that never answers, which the device lists answered: the question card waits for the session to say so, then settles", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  const taken = { ...record("hung-q"), state: "answered", answers: { [COLOUR.question]: "Red" }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } as SessionQuestion;
  harness.openLocalMachine(device(posted, never, async () => Response.json({ questions: [taken] })));
  localStorage.clear();
  const card = (current: SessionQuestion) => <QuestionCard item={call("hung-q")} record={current} session={{ source: "claude", id: "s-hung-q" }} />;
  const page = await harness.mountTree(card(record("hung-q")), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click([...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Red"))!));
  await until("the device's word noted", () => /lists this as decided/.test(document.querySelector("[data-question-unconfirmed]")?.textContent ?? ""), 2000);
  await act(async () => page.rerender(card(taken)));
  await until("settled", () => document.querySelector('[data-settled="answered"]') !== null);
  assert.equal(posted.length, 1);
});

/* ── a draft is its request's ───────────────────────────────────────────── */

test("an old request's settled card does not take the new request's draft under the same call with it", async (t) => {
  harness.openLocalMachine(device([], async () => Response.json({})));
  localStorage.clear();
  const session = { source: "claude" as const, id: "s-redrawn" };
  const key = questionDraftKey(LOCAL, session, "toolu-old");
  // The call was asked again (request "new"), and something was typed for it.
  const stored = { version: 1, requestId: "new", picked: {}, other: { 0: "Green" } };
  localStorage.setItem(key, JSON.stringify(stored));
  const old: SessionQuestion = { ...record("old"), state: "answered", answers: { [COLOUR.question]: "Red" }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" };
  // A pane still drawing the old, settled request first.
  const page = await harness.mountTree(<QuestionCard item={call("old")} record={old} session={session} />, { withRouter: false });
  t.after(() => page.unmount());
  await settle();
  assert.ok(document.querySelector('[data-settled="answered"]'), "the old request drawn settled");
  assert.deepEqual(JSON.parse(localStorage.getItem(key) ?? "null"), stored, "the new request's draft is still there");
  await act(async () => page.rerender(<QuestionCard item={call("old")} record={{ ...record("old"), requestId: "new" }} session={session} />));
  await settle();
  assert.equal(document.querySelector<HTMLInputElement>('input[aria-label="other answer…"]')?.value, "Green", "and the new request's card finds it");
});

test("the call asked again: a pane still on the old request typing on, and answering it, leaves the new request's draft as the other pane wrote it", async (t) => {
  const posted: Posted[] = [];
  harness.openLocalMachine(device(posted, async () => answered("old", "Green")()));
  localStorage.clear();
  const session = { source: "claude" as const, id: "s-two-requests" };
  const fresh = { ...record("old"), requestId: "new" };
  const typeOtherInto = (field: HTMLInputElement, value: string) =>
    act(async () => {
      setInput.call(field, value);
      field.dispatchEvent(new window.Event("input", { bubbles: true }));
    });
  const panes = (oldShown: boolean) => (
    <>
      <div data-pane="new">
        <QuestionCard item={call("old")} record={fresh} session={session} />
      </div>
      {oldShown && (
        <div data-pane="old">
          <QuestionCard item={call("old")} record={record("old")} session={session} />
        </div>
      )}
    </>
  );
  const page = await harness.mountTree(panes(true), { withRouter: false });
  t.after(() => page.unmount());
  const field = (pane: string) => document.querySelector<HTMLInputElement>(`[data-pane="${pane}"] input[aria-label="other answer…"]`)!;
  await typeOtherInto(field("new"), "Blue, for the new one");
  await typeOtherInto(field("old"), "Green");
  await act(async () => void click(document.querySelector('[data-pane="old"] button[aria-label="send answer"]')!));
  await until("the old request answered", () => document.querySelector('[data-pane="old"] [data-settled="answered"]') !== null);
  // The pane on the new request is drawn again.
  await act(async () => page.rerender(<span />));
  await act(async () => page.rerender(panes(false)));
  await settle();
  assert.equal(field("new").value, "Blue, for the new one", "its draft is as it was written");
});

test("a row drawn for another call, its record not in yet, is not the last call's: none of its answer drawn, the other call's draft kept", async (t) => {
  const posted: Posted[] = [];
  harness.openLocalMachine(device(posted, async () => answered("row-a", "Red")()));
  localStorage.clear();
  const session = { source: "claude" as const, id: "s-row" };
  const page = await harness.mountTree(<QuestionCard item={call("row-a")} record={record("row-a")} session={session} />, { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click([...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Red"))!));
  await until("answered", () => document.querySelector('[data-settled="answered"]') !== null);
  // The same row now draws another call, typed into earlier, whose record has not arrived.
  const otherKey = questionDraftKey(LOCAL, session, "toolu-row-b");
  const stored = { version: 1, requestId: "row-b", picked: {}, other: { 0: "Green" } };
  localStorage.setItem(otherKey, JSON.stringify(stored));
  await act(async () => page.rerender(<QuestionCard item={call("row-b")} record={undefined} session={session} />));
  await settle();
  assert.equal(document.querySelector('[data-settled="answered"]'), null, "the last call's answer is not drawn on this one");
  assert.deepEqual(JSON.parse(localStorage.getItem(otherKey) ?? "null"), stored, "and its draft is not cleared");
  await act(async () => page.rerender(<QuestionCard item={call("row-b")} record={record("row-b")} session={session} />));
  await settle();
  assert.equal(document.querySelector<HTMLInputElement>('input[aria-label="other answer…"]')?.value, "Green", "its record in, the card finds its draft");
});

test("a decision made while the browser says it is offline goes, or fails, at once: it is not held to be sent later on its own", async (t) => {
  const { onlineManager } = await import("@tanstack/react-query");
  const posted: Posted[] = [];
  let fail = true;
  harness.openLocalMachine(device(posted, async () => (fail ? Response.json({ error: "unreachable" }, { status: 502 }) : resolvedOnce())));
  onlineManager.setOnline(false);
  t.after(() => onlineManager.setOnline(true));
  const page = await harness.mountTree(pane(PERMISSION, "s-offline"), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await settle();
  assert.equal(posted.length, 1, "tried at once, not paused until the browser is back");
  assert.ok(document.querySelector('[data-signal="failed"]'), "its failure shown");
  assert.equal(document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset')?.disabled, false, "and the card free");
  // The card went away and came back; the browser is back online.
  await act(async () => page.rerender(<span />));
  fail = false;
  await act(async () => void onlineManager.setOnline(true));
  await settle(100);
  assert.equal(posted.length, 1, "nothing resumed on its own");
  await act(async () => page.rerender(pane(PERMISSION, "s-offline")));
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await until("decided again, by a press", () => posted.length === 2);
  assert.deepEqual(posted[1]!.body, { optionId: "deny" });
});


/* ── what a look finds is not the last word ─────────────────────────────── */

const other = () => document.querySelectorAll<HTMLInputElement>('input[aria-label="other answer…"]');
/** Press "check again" once it can be pressed: the note is drawn a moment before the look that set it has settled. */
async function pressLook(selector: string) {
  await until("check again pressable", () => document.querySelector<HTMLButtonElement>(selector)?.disabled === false, 2000);
  await act(async () => void click(document.querySelector(selector)!));
}
const setInput = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;

test("an expired question's answer that never answers, listed answered for a moment and then taken back: the draft is kept in both panes and across a remount, and the answer goes again only by a press", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  const looked: string[] = [];
  const session = { source: "claude" as const, id: "s-rewound" };
  const expired = { ...record("rewound"), state: "expired" } as SessionQuestion;
  // The device marks an expired question's answer taken before it sends the message, and takes it back when the send fails.
  let onDevice: SessionQuestion = { ...expired, state: "answered", answers: { [COLOUR.question]: "Green" }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" };
  // The first answer never answers; the one pressed again does, so nothing is left out after the test.
  const answer = () => (posted.length === 1 ? never() : Promise.resolve(answered("rewound", "Green")()));
  harness.openLocalMachine(device(posted, answer, async () => Response.json({ questions: [onDevice] }), looked));
  localStorage.clear();
  const panes = (current: SessionQuestion) => (
    <>
      <QuestionCard item={call("rewound")} record={current} session={session} />
      <QuestionCard item={call("rewound")} record={current} session={session} />
    </>
  );
  const page = await harness.mountTree(panes(expired), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => {
    setInput.call(other()[0]!, "Green");
    other()[0]!.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("looked up", () => looked.length === 1, 2000);
  await settle(60);
  assert.equal(document.querySelector('[data-settled="answered"]') === null, true, "not settled on a look alone");
  assert.equal(other()[0]?.value, "Green", "the typed answer is still in the field");
  const key = questionDraftKey(LOCAL, session, "toolu-rewound");
  assert.deepEqual(readQuestionDraft(localStorage, key, "rewound").other, { 0: "Green" }, "and in the stored draft");
  // The send failed on the device: the question is expired again, and the session's state says so.
  onDevice = expired;
  await act(async () => page.rerender(panes({ ...expired })));
  await act(async () => page.rerender(<span />));
  await act(async () => page.rerender(panes({ ...expired })));
  await settle();
  assert.deepEqual([...other()].map((field) => field.value), ["Green", "Green"], "both panes find the draft, drawn again");
  await settle(150);
  assert.equal(posted.length, 1, "nothing sent again on its own");
  await pressLook("[data-question-look]");
  await until("looked again: open, so it can be answered", () => document.querySelector("[data-question-unconfirmed]") === null, 2000);
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("answered again, by a press", () => posted.length === 2);
  assert.deepEqual(posted[1]!.body, posted[0]!.body);
  await until("settled on its answer", () => document.querySelector('[data-settled="answered"]') !== null);
});

/** Type `text` into the first question's Other field. */
const typeOther = (text: string) =>
  act(async () => {
    setInput.call(other()[0]!, text);
    other()[0]!.dispatchEvent(new window.Event("input", { bubbles: true }));
  });

test("an expired question's answer still out when the session lists it answered, taken back while the card is away: drawn again, its draft is there, and it goes again only by a press", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  const looked: string[] = [];
  const session = { source: "claude" as const, id: "s-pushed" };
  const expired = { ...record("pushed"), state: "expired" } as SessionQuestion;
  // The device marks the answer taken before it sends the message, and takes it back if the send fails.
  const taken = { ...expired, state: "answered", answers: { [COLOUR.question]: "Green" }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } as SessionQuestion;
  let onDevice = taken;
  const answer = () => (posted.length === 1 ? never() : Promise.resolve(answered("pushed", "Green")()));
  harness.openLocalMachine(device(posted, answer, async () => Response.json({ questions: [onDevice] }), looked));
  localStorage.clear();
  const card = (current: SessionQuestion) => <QuestionCard item={call("pushed")} record={current} session={session} />;
  const page = await harness.mountTree(card(expired), { withRouter: false });
  t.after(() => page.unmount());
  await typeOther("Green");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  // The session's own state lists it answered while the answer is still out.
  await act(async () => page.rerender(card(taken)));
  await settle();
  // Away from the screen: the answer is given up on and looked up, and the send fails on the device.
  await act(async () => page.rerender(<span />));
  await until("looked up", () => looked.length === 1, 2000);
  onDevice = expired;
  await act(async () => page.rerender(card(expired)));
  await settle(150);
  assert.equal(other()[0]?.value, "Green", "drawn again, the typed answer is there");
  assert.deepEqual(readQuestionDraft(localStorage, questionDraftKey(LOCAL, session, "toolu-pushed"), "pushed").other, { 0: "Green" });
  assert.equal(document.querySelector("[data-question-unconfirmed]") === null, true, "taken back by the session's own state: it can be answered again");
  assert.equal(posted.length, 1, "nothing sent again on its own");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("answered again, by a press", () => posted.length === 2);
  await until("settled on its answer", () => document.querySelector('[data-settled="answered"]') !== null);
});

test("an expired question's answer with no reply, its page gone: another page of the browser drawing it answered for a moment keeps the draft they share, and the answer goes again from it", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  const looked: string[] = [];
  const session = { source: "claude" as const, id: "s-two-pages" };
  const expired = { ...record("two-pages"), state: "expired" } as SessionQuestion;
  // The device marks the answer taken before it sends the message, and takes it back if the send fails.
  const taken = { ...expired, state: "answered", answers: { [COLOUR.question]: "Green" }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } as SessionQuestion;
  const answer = () => (posted.length === 1 ? never() : Promise.resolve(answered("two-pages", "Green")()));
  harness.openLocalMachine(device(posted, answer, async () => Response.json({ questions: [taken] }), looked));
  localStorage.clear();
  const key = questionDraftKey(LOCAL, session, "toolu-two-pages");
  const card = (current: SessionQuestion) => <QuestionCard item={call("two-pages")} record={current} session={session} />;
  const page = await harness.mountTree(card(expired), { withRouter: false });
  t.after(() => page.unmount());
  await typeOther("Green");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("given up on, and looked up: listed answered", () => looked.length === 1 && document.querySelector("[data-question-unconfirmed]") !== null, 2000);
  // That page is closed. Another page of the same browser shares its storage, and nothing of its decisions.
  await act(async () => page.rerender(<span />));
  flight.forgetDecisionsForTests();
  await act(async () => page.rerender(card(taken)));
  await settle(60);
  assert.deepEqual(readQuestionDraft(localStorage, key, "two-pages").other, { 0: "Green" }, "listed answered while that answer has had no reply: the draft stays");
  // The send failed on the device: the question is expired again.
  await act(async () => page.rerender(card(expired)));
  await settle(60);
  assert.equal(other()[0]?.value, "Green", "drawn again, the typed answer is there");
  assert.equal(posted.length, 1, "nothing sent again on its own");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("answered again, by a press", () => posted.length === 2);
  await until("settled on its reply", () => document.querySelector('[data-settled="answered"]') !== null);
  await settle(60);
  assert.deepEqual(readQuestionDraft(localStorage, key, "two-pages").other, {}, "its reply came: the draft goes");
  assert.equal(Object.keys(localStorage).filter((k) => k.startsWith(key)).length, 0, "and so does the note that it was out");
});

/** A sent answer's note kept `ms` here, not the app's ten minutes, to see it run out. */
function shortNote(t: test.TestContext, ms: number) {
  const was = sentTiming.keptMs;
  sentTiming.keptMs = ms;
  t.after(() => {
    sentTiming.keptMs = was;
  });
}

/**
 * An expired question `id` on its own session, answered "Green" from its Other
 * field by a POST that never answers: given up on, and looked up, the device
 * listing it answered (until `deviceLists` says otherwise). The card is left
 * shut on it, the session's state still listing it expired.
 */
async function answeredWithNoReply(t: test.TestContext, id: string) {
  const posted: Posted[] = [];
  const looked: string[] = [];
  const session = { source: "claude" as const, id: `s-${id}` };
  const expired = { ...record(id), state: "expired" } as SessionQuestion;
  // The device marks the answer taken before it sends the message, and takes it back if the send fails.
  const taken = { ...expired, state: "answered", answers: { [COLOUR.question]: "Green" }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } as SessionQuestion;
  let lists = async () => Response.json({ questions: [taken] });
  harness.openLocalMachine(device(posted, never, () => lists(), looked));
  localStorage.clear();
  const card = (current: SessionQuestion) => <QuestionCard item={call(id)} record={current} session={session} />;
  const page = await harness.mountTree(card(expired), { withRouter: false });
  t.after(() => page.unmount());
  await typeOther("Green");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("given up on, and looked up: listed answered", () => looked.length === 1 && document.querySelector("[data-question-unconfirmed]") !== null, 2000);
  const key = questionDraftKey(LOCAL, session, `toolu-${id}`);
  return {
    posted,
    looked,
    expired,
    taken,
    deviceLists: (next: () => Promise<Response>) => void (lists = next),
    draw: (current: SessionQuestion | null) => act(async () => page.rerender(current ? card(current) : <span />)),
    /** Two pages of the same browser, as `a` and `b` draw it: they share the storage, and nothing else. */
    drawPages: (a: SessionQuestion, b: SessionQuestion) =>
      act(async () =>
        page.rerender(
          <>
            <div data-page="a">{card(a)}</div>
            <div data-page="b">{card(b)}</div>
          </>,
        ),
      ),
    stored: () => readQuestionDraft(localStorage, key, id).other,
    target: { machine: LOCAL, kind: "question" as const, source: session.source, id: session.id, requestId: id },
  };
}

test("an answer with no reply, its request shut on this page, listed answered only after the note ran out: the draft goes, drawn again or not, and the request stays shut", async (t) => {
  quickTimeout(t);
  shortNote(t, 400);
  const { posted, taken, draw, stored, target } = await answeredWithNoReply(t, "past-note");
  // As long on as the note goes, and no reply ever came: the session's state lists it answered for the first time.
  await settle(450);
  await draw(taken);
  await settle(60);
  assert.deepEqual(stored(), {}, "past the note's time, what the device took is its to keep: the draft goes");
  await draw(null);
  await draw(taken);
  await settle(60);
  assert.deepEqual(stored(), {}, "drawn again on the same page: nothing of it comes back");
  assert.equal(flight.takeDecision(target), false, "the request stays shut here: no second answer can go");
  assert.equal(posted.length, 1, "nothing sent again on its own");
});

test("an answer with no reply that another page sees listed answered while the note runs: the draft is kept, and goes once the note runs out", async (t) => {
  quickTimeout(t);
  shortNote(t, 1_000);
  const { posted, taken, draw, stored } = await answeredWithNoReply(t, "note-runs-out");
  // Another page of the same browser: it shares the storage, and nothing of this page's decisions.
  await draw(null);
  flight.forgetDecisionsForTests();
  await draw(taken);
  await settle(60);
  assert.deepEqual(stored(), { 0: "Green" }, "while the note runs, the device may yet give the answer back: kept");
  await until("the note run out and read again: the draft goes", () => Object.keys(stored()).length === 0, 2500);
  assert.equal(posted.length, 1, "nothing sent again on its own");
});

test("an answer with no reply, listed answered while the note runs and then expired again (taken back): the clearing is called off, and the draft outlives the note", async (t) => {
  quickTimeout(t);
  shortNote(t, 600);
  const { posted, expired, taken, draw, stored } = await answeredWithNoReply(t, "called-off");
  await draw(null);
  flight.forgetDecisionsForTests();
  await draw(taken);
  await settle(60);
  assert.deepEqual(stored(), { 0: "Green" }, "kept while the note runs");
  await draw(expired);
  await settle(700);
  assert.deepEqual(stored(), { 0: "Green" }, "taken back before the note ran out: nothing clears it after");
  assert.equal(other()[0]?.value, "Green", "the typed answer is in its field");
  assert.equal(posted.length, 1, "nothing sent again on its own");
});

test("two pages out of order: one draws the answer taken and hears no more, the other sees it given back and writes the draft again; the first one's note runs out with the device listing it expired, and the new draft is kept", async (t) => {
  quickTimeout(t);
  shortNote(t, 400);
  const { posted, looked, expired, taken, deviceLists, draw, drawPages, stored } = await answeredWithNoReply(t, "out-of-order");
  await draw(null);
  flight.forgetDecisionsForTests();
  // The device gives the answer back. Page A drew it taken and its stream went; page B draws it expired again.
  deviceLists(async () => Response.json({ questions: [expired] }));
  await drawPages(taken, expired);
  await typeOther("Blue");
  assert.deepEqual(stored(), { 0: "Blue" }, "page B's draft");
  await settle(800);
  assert.deepEqual(stored(), { 0: "Blue" }, "page A's note run out, the device listing it expired: page B's draft is kept");
  assert.equal(looked.length, 2, "page A asked the device as its note ran out");
  assert.equal(document.querySelector('[data-page="b"] input[aria-label="other answer…"]') === null, false, "and page B can answer from it");
  assert.equal(posted.length, 1, "nothing sent again on its own");
});

test("an answer with no reply whose draft another page writes again while the note runs: kept as long again from that write, and then, the device listing it answered, it goes", async (t) => {
  quickTimeout(t);
  shortNote(t, 1_000);
  const { posted, looked, expired, taken, draw, drawPages, stored } = await answeredWithNoReply(t, "written-again");
  await draw(null);
  flight.forgetDecisionsForTests();
  await drawPages(taken, expired);
  await settle(400);
  await typeOther("Blue");
  await settle(700);
  assert.deepEqual(stored(), { 0: "Blue" }, "past the first note's time, it was written since: kept");
  assert.equal(looked.length, 1, "and the device not asked yet");
  await until("run out from that write, and the device asked: listed answered, it goes", () => Object.keys(stored()).length === 0, 2500);
  assert.equal(looked.length, 2);
  assert.equal(posted.length, 1, "nothing sent again on its own");
});

test("an answer with no reply whose note runs out while the device is asked, the other page writing the draft meanwhile: kept, though the device lists it answered", async (t) => {
  quickTimeout(t);
  shortNote(t, 300);
  const { posted, looked, expired, taken, deviceLists, draw, drawPages, stored } = await answeredWithNoReply(t, "written-meanwhile");
  const asked = held();
  deviceLists(asked.answer(() => Response.json({ questions: [taken] })));
  await draw(null);
  flight.forgetDecisionsForTests();
  await drawPages(taken, expired);
  await until("the note run out, and the device asked", () => looked.length === 2, 2500);
  await typeOther("Blue");
  deviceLists(async () => Response.json({ questions: [expired] }));
  await act(async () => asked.release());
  await settle(60);
  assert.deepEqual(stored(), { 0: "Blue" }, "written while the device was asked: kept");
  assert.equal(posted.length, 1, "nothing sent again on its own");
});

for (const [name, lists] of [
  ["unreadable", async () => Response.json({}, { status: 500 })],
  ["not listing it", async () => Response.json({ questions: [] })],
] as const) {
  test(`an answer with no reply drawn answered by another page after its note ran out, the device ${name}: the draft is kept`, async (t) => {
    quickTimeout(t);
    shortNote(t, 300);
    const { posted, looked, taken, deviceLists, draw, stored } = await answeredWithNoReply(t, `kept-${name.replaceAll(" ", "-")}`);
    await draw(null);
    flight.forgetDecisionsForTests();
    deviceLists(lists);
    await settle(350);
    await draw(taken);
    await until("the device asked", () => looked.length === 2, 2000);
    await settle(60);
    assert.deepEqual(stored(), { 0: "Green" }, "nobody knows it settled: kept");
    assert.equal(posted.length, 1, "nothing sent again on its own");
  });
}

test("an answer refused at once (409) with the question answered, which the device then takes back, the session's state listing it expired all along: never drawn answered, it can be checked again, drawn again or not, and goes again only by a press", async (t) => {
  const posted: Posted[] = [];
  const looked: string[] = [];
  const session = { source: "claude" as const, id: "s-first-409" };
  const expired = { ...record("first-409"), state: "expired" } as SessionQuestion;
  // Another screen's answer, taken on the device and not yet sent: this page's is refused with it. Its send then fails.
  const taken = { ...expired, state: "answered", answers: { [COLOUR.question]: "Blue" }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } as SessionQuestion;
  let onDevice = taken;
  const answer = () =>
    posted.length === 1
      ? Promise.resolve(Response.json({ error: "question_settled", hint: "already answered", question: taken }, { status: 409 }))
      : Promise.resolve(answered("first-409", "Green")());
  harness.openLocalMachine(device(posted, answer, async () => Response.json({ questions: [onDevice] }), looked));
  localStorage.clear();
  const card = (current: SessionQuestion) => <QuestionCard item={call("first-409")} record={current} session={session} />;
  const page = await harness.mountTree(card(expired), { withRouter: false });
  t.after(() => page.unmount());
  await typeOther("Green");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("refused", () => posted.length === 1);
  await settle(60);
  assert.equal(document.querySelector('[data-settled="answered"]') === null, true, "a refusal naming the question answered is not drawn as its answer");
  assert.equal(document.querySelector("[data-question-unconfirmed]") !== null, true, "it says the device lists it answered, and offers to check again");
  // The device takes the other answer back; the session's state never listed it answered.
  onDevice = expired;
  await act(async () => page.rerender(<span />));
  await act(async () => page.rerender(card({ ...expired })));
  await settle(60);
  assert.equal(document.querySelector('[data-settled="answered"]') === null, true, "drawn again: still not drawn answered");
  assert.equal(other()[0]?.value, "Green", "the typed answer is there");
  await pressLook("[data-question-look]");
  await until("looked again: open, so it can be answered", () => document.querySelector("[data-question-unconfirmed]") === null, 2000);
  assert.equal(posted.length, 1, "nothing sent again on its own");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("answered, by a press", () => posted.length === 2);
  await until("settled on its reply", () => document.querySelector('[data-settled="answered"]') !== null);
});

test("a press after an unanswered one, refused with the first one's taken answer (409) that the device then takes back: never drawn answered, and it goes again only by a press, drawn again or not", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  const looked: string[] = [];
  const session = { source: "claude" as const, id: "s-late-409" };
  const expired = { ...record("late-409"), state: "expired" } as SessionQuestion;
  const taken = { ...expired, state: "answered", answers: { [COLOUR.question]: "Green" }, answeredBy: "demo", answeredAt: "2026-12-01T10:00:05Z" } as SessionQuestion;
  // The first never answers; the second meets the first one's answer, taken but not yet sent; the third goes.
  const answer = () =>
    posted.length === 1
      ? never()
      : posted.length === 2
        ? Promise.resolve(Response.json({ error: "question_settled", hint: "already answered", question: taken }, { status: 409 }))
        : Promise.resolve(answered("late-409", "Green")());
  harness.openLocalMachine(device(posted, answer, async () => Response.json({ questions: [expired] }), looked));
  localStorage.clear();
  const card = (current: SessionQuestion) => <QuestionCard item={call("late-409")} record={current} session={session} />;
  const page = await harness.mountTree(card(expired), { withRouter: false });
  t.after(() => page.unmount());
  await typeOther("Green");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("looked up: still open, so it can be answered again", () => looked.length === 1 && document.querySelector('button[aria-label="send answer"]:not(:disabled)') !== null, 2000);
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("refused", () => posted.length === 2);
  await settle(60);
  assert.equal(document.querySelector('[data-settled="answered"]') === null, true, "a refusal naming the first answer, still on its way, is not drawn as the answer");
  // The session's state lists it answered, then the send fails on the device and it is expired again.
  await act(async () => page.rerender(card(taken)));
  await act(async () => page.rerender(card(expired)));
  await act(async () => page.rerender(<span />));
  await act(async () => page.rerender(card(expired)));
  await settle(150);
  assert.equal(other()[0]?.value, "Green", "the typed answer is there");
  assert.equal(document.querySelector("[data-question-unconfirmed]") === null, true, "taken back: it can be answered again");
  assert.equal(posted.length, 2, "nothing sent again on its own");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("answered, by a press", () => posted.length === 3);
  await until("settled on its answer", () => document.querySelector('[data-settled="answered"]') !== null);
});

for (const [name, look] of [
  ["an empty list", async () => Response.json({ permissions: [], questions: [] })],
  ["a list of other requests only", async () => Response.json({ permissions: [{ ...PERMISSION, requestId: "perm-other" }], questions: [record("q-other")] })],
] as const) {
  test(`a decision that never answers, the device's list ${name}: nothing can be decided, and a look that finds the same stays so`, async (t) => {
    quickTimeout(t);
    const posted: Posted[] = [];
    const looked: string[] = [];
    harness.openLocalMachine(device(posted, never, look, looked));
    const page = await harness.mountTree(pane(PERMISSION, `s-unlisted-${name.length}`), { withRouter: false });
    t.after(() => page.unmount());
    await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
    await until("said not to be known", () => document.querySelector("[data-permission-unconfirmed]") !== null, 2000);
    const fieldset = () => document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset');
    assert.equal(fieldset()?.disabled, true, "nothing to press");
    await pressLook("[data-permission-look]");
    await until("looked again", () => looked.length === 2, 2000);
    await settle(60);
    assert.equal(fieldset()?.disabled, true, "still nothing to press");
    await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
    await settle(60);
    assert.equal(posted.length, 1, "no second decision");
  });

  test(`an answer that never answers, the device's list ${name}: the question card stays shut`, async (t) => {
    quickTimeout(t);
    const posted: Posted[] = [];
    harness.openLocalMachine(device(posted, never, look));
    localStorage.clear();
    const id = `unlisted-q-${name.length}`;
    const page = await harness.mountTree(<QuestionCard item={call(id)} record={record(id)} session={{ source: "claude", id: `s-${id}` }} />, { withRouter: false });
    t.after(() => page.unmount());
    const red = () => [...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Red"))!;
    await act(async () => void click(red()));
    await until("said not to be known", () => document.querySelector("[data-question-unconfirmed]") !== null, 2000);
    await act(async () => void click(red()));
    await settle(60);
    assert.equal(posted.length, 1, "no second answer");
  });
}

test("a decision refused (409) after the session's state listed its request decided and then open again while it was out: the device is asked, and listed open, it can be decided again by a press; nothing sent again", async (t) => {
  const posted: Posted[] = [];
  const looked: string[] = [];
  const gate = held();
  // Another screen's decision, taken on the device while this one was out, and given back after.
  const bobs = { ...PERMISSION, state: "resolved", selectedOptionId: "once", answeredBy: "bob", answeredAt: "2026-12-01T10:00:03Z" } as SessionPermission;
  const refused = gate.answer(() => Response.json({ error: "permission_settled", hint: "bob already decided this permission", permission: bobs }, { status: 409 }));
  harness.openLocalMachine(device(posted, () => (posted.length === 1 ? refused() : Promise.resolve(resolvedOnce())), listed(PERMISSION), looked));
  const page = await harness.mountTree(pane(PERMISSION, "s-refused-late"), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await settle();
  // While it is out, the session's state lists it decided, and then open again: taken back.
  await act(async () => page.rerender(pane(bobs, "s-refused-late")));
  await act(async () => page.rerender(pane(PERMISSION, "s-refused-late")));
  await act(async () => gate.release());
  await until("the device asked what it lists now", () => looked.length === 1, 2000);
  const card = () => document.querySelector<HTMLElement>('[data-permission-id="perm-1"]');
  await until("free again: the device lists it open", () => card()?.querySelector("fieldset")?.disabled === false, 2000);
  await settle();
  assert.equal(document.querySelector("[data-permission-unconfirmed]") === null, true, "not shut as listed decided on a refusal older than the state");
  assert.match(card()?.textContent ?? "", /the device turned this down, and shows it open again/);
  assert.equal(posted.length, 1, "nothing sent again on its own");
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await until("decided again, by a press", () => posted.length === 2);
  assert.deepEqual(posted[1]!.body, { optionId: "deny" });
});

test("an answer refused (409) after the session's state listed the question answered and then open again while it was out: the device is asked, and listed open, the draft is there to answer again by a press", async (t) => {
  const posted: Posted[] = [];
  const looked: string[] = [];
  const gate = held();
  const session = { source: "claude" as const, id: "s-answer-refused-late" };
  const open = record("answer-refused-late");
  const taken = { ...open, state: "answered", answers: { [COLOUR.question]: "Blue" }, answeredBy: "bob", answeredAt: "2026-12-01T10:00:03Z" } as SessionQuestion;
  const refused = gate.answer(() => Response.json({ error: "question_settled", hint: "already answered", question: taken }, { status: 409 }));
  const answer = () => (posted.length === 1 ? refused() : Promise.resolve(answered("answer-refused-late", "Green")()));
  harness.openLocalMachine(device(posted, answer, async () => Response.json({ questions: [open] }), looked));
  localStorage.clear();
  const card = (current: SessionQuestion) => <QuestionCard item={call("answer-refused-late")} record={current} session={session} />;
  const page = await harness.mountTree(card(open), { withRouter: false });
  t.after(() => page.unmount());
  await typeOther("Green");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await settle();
  await act(async () => page.rerender(card(taken)));
  await act(async () => page.rerender(card({ ...open })));
  await act(async () => gate.release());
  await until("the device asked what it lists now", () => looked.length === 1, 2000);
  await until("answerable again", () => document.querySelector<HTMLButtonElement>('button[aria-label="send answer"]')?.disabled === false, 2000);
  await settle();
  assert.equal(document.querySelector("[data-question-unconfirmed]") === null, true, "not shut as listed answered on a refusal older than the state");
  assert.match(document.querySelector("[data-question]")?.textContent ?? "", /the device turned this down, and shows it open again/);
  assert.equal(other()[0]?.value, "Green", "the typed answer is in its field");
  assert.equal(posted.length, 1, "nothing sent again on its own");
  await act(async () => void click(document.querySelector('button[aria-label="send answer"]')!));
  await until("answered again, by a press", () => posted.length === 2);
  await until("settled on its reply", () => document.querySelector('[data-settled="answered"]') !== null);
});

test("a decision that never answers, the device unreadable and then listing nothing: nothing can be decided", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  let reads = 0;
  harness.openLocalMachine(device(posted, never, async () => (++reads === 1 ? Response.json({ error: "unreachable" }, { status: 502 }) : Response.json({ permissions: [] }))));
  const page = await harness.mountTree(pane(PERMISSION, "s-502-empty"), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await until("said not to be known", () => document.querySelector("[data-permission-unconfirmed]") !== null, 2000);
  await pressLook("[data-permission-look]");
  await until("looked again", () => reads === 2, 2000);
  await settle(60);
  assert.equal(document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset')?.disabled, true, "still nothing to press");
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle(60);
  assert.equal(posted.length, 1, "no second decision");
});

test("an answer that never answers, the device unreadable and then listing nothing: the question card stays shut", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  let reads = 0;
  harness.openLocalMachine(device(posted, never, async () => (++reads === 1 ? Response.json({ error: "unreachable" }, { status: 502 }) : Response.json({ questions: [] }))));
  localStorage.clear();
  const page = await harness.mountTree(<QuestionCard item={call("q-502-empty")} record={record("q-502-empty")} session={{ source: "claude", id: "s-q-502-empty" }} />, { withRouter: false });
  t.after(() => page.unmount());
  const red = () => [...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Red"))!;
  await act(async () => void click(red()));
  await until("said not to be known", () => document.querySelector("[data-question-unconfirmed]") !== null, 2000);
  await pressLook("[data-question-look]");
  await until("looked again", () => reads === 2, 2000);
  await settle(60);
  assert.equal(document.querySelector("[data-question-unconfirmed]") !== null, true, "still not known");
  await act(async () => void click(red()));
  await settle(60);
  assert.equal(posted.length, 1, "no second answer");
});

test("a decision left unknown stays so across a remount, and is let go once the session says the request is decided", async (t) => {
  quickTimeout(t);
  const posted: Posted[] = [];
  harness.openLocalMachine(device(posted, never, async () => Response.json({ error: "unreachable" }, { status: 502 })));
  const page = await harness.mountTree(pane(PERMISSION, "s-let-go"), { withRouter: false });
  t.after(() => page.unmount());
  await act(async () => void click(document.querySelector('[data-permission-option="once"]')!));
  await until("said not to be known", () => document.querySelector("[data-permission-unconfirmed]") !== null, 2000);
  const fieldset = () => document.querySelector<HTMLFieldSetElement>('[data-permission-id="perm-1"] fieldset');
  await act(async () => page.rerender(<span />));
  await act(async () => page.rerender(pane(PERMISSION, "s-let-go")));
  await settle();
  assert.equal(fieldset()?.disabled, true, "drawn again, still shut");
  // Decided on another screen: the session's state says so.
  await act(async () => page.rerender(pane({ ...PERMISSION, state: "resolved", selectedOptionId: "deny" } as SessionPermission, "s-let-go")));
  await settle();
  // The same request drawn open again (a replay): nothing is left of the unknown.
  await act(async () => page.rerender(pane(PERMISSION, "s-let-go")));
  await settle();
  assert.equal(document.querySelector("[data-permission-unconfirmed]") === null, true, "the unknown is let go");
  assert.equal(fieldset()?.disabled, false);
});

test("an answer made while the browser says it is offline goes, or fails, at once: it is not held to be sent later on its own", async (t) => {
  const { onlineManager } = await import("@tanstack/react-query");
  const posted: Posted[] = [];
  let fail = true;
  onlineManager.setOnline(false);
  t.after(() => onlineManager.setOnline(true));
  const page = await mountQuestion(posted, "offline-q", async () => (fail ? Response.json({ error: "unreachable" }, { status: 502 }) : answered("offline-q", "Red")()));
  t.after(() => page.unmount());
  const red = () => [...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Red"))!;
  await act(async () => void click(red()));
  await settle();
  assert.equal(posted.length, 1, "tried at once, not paused until the browser is back");
  assert.equal(document.querySelector('[data-signal="failed"]') !== null, true, "its failure shown");
  await act(async () => page.rerender(<span />));
  fail = false;
  await act(async () => void onlineManager.setOnline(true));
  await settle(100);
  assert.equal(posted.length, 1, "nothing resumed on its own");
});
