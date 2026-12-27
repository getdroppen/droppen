// Concurrent decisions from two devices: the first to reach the server wins,
// and the second receives a 409 (`permission_settled` / `question_settled`).
// The losing screen must tell the user that another device already answered
// (naming whether it was allowed, denied, dismissed, cancelled, or answered),
// whether the 409 lands before or after the live state update removes the card.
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
const i18next = (await import("./i18n-all.js")).default;
const { PendingPermissions } = await import("../src/features/sessions/permission-card.js");
const { QuestionCard } = await import("../src/features/sessions/question-card.js");
const flight = await import("../src/features/sessions/decision-flight.js");
const { ja } = await import("../src/i18n/ja.js");
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
const { LOCAL } = harness;
type Transport = import("../src/lib/transport/index.js").Transport;
type SessionPermission = import("../src/features/sessions/session-permissions.js").SessionPermission;
type SessionQuestion = import("../src/features/sessions/session-questions.js").SessionQuestion;
type QuestionEntry = import("../src/features/sessions/session-questions.js").QuestionEntry;
type TranscriptItem = import("../src/api/schema.js").components["schemas"]["TranscriptItem"];

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));

function device(answer: (path: string, body: unknown) => Promise<Response>): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method !== "POST") return Response.json({ permissions: [], questions: [] });
      const body = await request.json().catch(() => null);
      return answer(url.pathname, body);
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
}

function held() {
  const waiting: (() => void)[] = [];
  return {
    answer: (response: () => Response) => () => new Promise<Response>((resolve) => waiting.push(() => resolve(response()))),
    release: () => waiting.splice(0).forEach((go) => go()),
  };
}

const PERMISSION: SessionPermission = {
  requestId: "perm-race",
  toolCallId: "call-race",
  title: "rm -rf build",
  toolName: "Bash",
  reason: "This command requires approval",
  input: '{"command": "rm -rf build"}',
  options: [
    { id: "allow", name: "Allow", kind: "allow_once" },
    { id: "deny", name: "Deny", kind: "reject_once" },
  ],
  state: "pending",
  selectedOptionId: null,
  answeredBy: null,
  answeredAt: null,
  createdAt: "2026-12-01T10:00:00Z",
} as SessionPermission;

const COLOUR: QuestionEntry = {
  question: "Which colour do you prefer?",
  header: "Colour",
  multiSelect: false,
  options: [
    { label: "Red", description: "Warm" },
    { label: "Blue", description: "Cool" },
  ],
};

const questionRecord = (requestId: string): SessionQuestion => ({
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

const questionCall = (requestId: string): TranscriptItem => ({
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

function DockWithState({
  permissions,
  session,
}: {
  permissions: readonly SessionPermission[];
  session: { source: "claude"; id: string };
}) {
  flight.useListedDecisions({ machine: LOCAL, ...session }, permissions, []);
  return <PendingPermissions permissions={permissions.filter((p) => p.state === "pending")} source="claude" session={session} />;
}

test("permission race (409 before state update): phone allowed while desktop clicked deny — desktop sees allowed notice and can dismiss it", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const allowed: SessionPermission = {
    ...PERMISSION,
    state: "resolved",
    selectedOptionId: "allow",
    answeredBy: "dev",
    answeredAt: "2026-12-01T10:00:05Z",
  };
  harness.openLocalMachine(
    device(async () => Response.json({ error: "permission_settled", hint: "dev already decided this permission", permission: allowed }, { status: 409 })),
  );
  const session = { source: "claude" as const, id: "s-race-allow" };
  const page = await harness.mountTree(<DockWithState permissions={[PERMISSION]} session={session} />, { withRouter: false });
  t.after(() => page.unmount());

  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  // Live state frame arrives marking the permission resolved; the pending card unmounts.
  await act(async () => page.rerender(<DockWithState permissions={[allowed]} session={session} />));
  await until("beaten notice shown", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  const notice = document.querySelector("[data-permission-beaten]")!;
  assert.match(notice.textContent ?? "", /Another device already allowed this\./);
  assert.match(notice.textContent ?? "", /rm -rf build/);
  // Dismissing removes the notice.
  await act(async () => void click(notice.querySelector('button[aria-label="dismiss"]')!));
  await settle();
  assert.equal(document.querySelector("[data-permission-beaten]"), null);
});

test("permission race (state update before 409): desktop denied while phone clicked allow — notice still appears after card unmounts", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const denied: SessionPermission = {
    ...PERMISSION,
    requestId: "perm-race-ws-first",
    state: "resolved",
    selectedOptionId: "deny",
    answeredBy: "dev",
    answeredAt: "2026-12-01T10:00:05Z",
  };
  const pending: SessionPermission = { ...PERMISSION, requestId: "perm-race-ws-first" };
  const gate = held();
  harness.openLocalMachine(
    device(gate.answer(() => Response.json({ error: "permission_settled", hint: "dev already decided this permission", permission: denied }, { status: 409 }))),
  );
  const session = { source: "claude" as const, id: "s-race-deny" };
  const page = await harness.mountTree(<DockWithState permissions={[pending]} session={session} />, { withRouter: false });
  t.after(() => page.unmount());

  await act(async () => void click(document.querySelector('[data-permission-option="allow"]')!));
  await settle();
  // Live state update arrives BEFORE the 409 response returns, unmounting PermissionCard.
  await act(async () => page.rerender(<DockWithState permissions={[denied]} session={session} />));
  await settle();
  assert.equal(document.querySelector('[data-permission-id="perm-race-ws-first"]'), null, "card already unmounted");
  // Now the 409 arrives.
  await act(async () => gate.release());
  await until("beaten notice shown after card unmounted", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  assert.match(document.querySelector("[data-permission-beaten]")?.textContent ?? "", /Another device already denied this\./);
});

test("permission race with unknown option kind or cancelled state uses accurate wording", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const cancelled: SessionPermission = {
    ...PERMISSION,
    requestId: "perm-race-cancel",
    state: "cancelled",
  };
  const pending: SessionPermission = { ...PERMISSION, requestId: "perm-race-cancel" };
  harness.openLocalMachine(
    device(async () => Response.json({ error: "permission_settled", hint: "cancelled", permission: cancelled }, { status: 409 })),
  );
  const session = { source: "claude" as const, id: "s-race-cancel" };
  const page = await harness.mountTree(<DockWithState permissions={[pending]} session={session} />, { withRouter: false });
  t.after(() => page.unmount());

  await act(async () => void click(document.querySelector('[data-permission-option="allow"]')!));
  await settle();
  await act(async () => page.rerender(<DockWithState permissions={[cancelled]} session={session} />));
  await until("cancelled beaten notice shown", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  assert.match(document.querySelector("[data-permission-beaten]")?.textContent ?? "", /This permission prompt was already cancelled\./);
});

test("question race: phone answered while desktop clicked another option — desktop sees beaten notice on the settled card", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const open = questionRecord("q-race-1");
  const won: SessionQuestion = {
    ...open,
    state: "answered",
    answers: { [COLOUR.question]: "Red" },
    answeredBy: "dev",
    answeredAt: "2026-12-01T10:00:05Z",
  };
  const gate = held();
  harness.openLocalMachine(
    device(gate.answer(() => Response.json({ error: "question_settled", hint: "dev already answered it", question: won }, { status: 409 }))),
  );
  localStorage.clear();
  const session = { source: "claude" as const, id: "s-q-race" };
  const card = (current: SessionQuestion) => <QuestionCard item={questionCall("q-race-1")} record={current} session={session} />;
  const page = await harness.mountTree(card(open), { withRouter: false });
  t.after(() => page.unmount());

  const blue = [...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Blue"))!;
  await act(async () => void click(blue));
  await settle();
  // State update arrives first, then 409 returns.
  await act(async () => page.rerender(card(won)));
  await settle();
  await act(async () => gate.release());
  await until("question beaten notice shown", () => document.querySelector("[data-question-beaten]") !== null, 2000);
  assert.match(document.querySelector("[data-question-beaten]")?.textContent ?? "", /Another device already answered this\./);
});

test("question race when another device dismissed it says dismissed", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const open = questionRecord("q-race-dismiss");
  const won: SessionQuestion = { ...open, state: "dismissed", answeredBy: "dev", answeredAt: "2026-12-01T10:00:05Z" };
  harness.openLocalMachine(
    device(async () => Response.json({ error: "question_settled", hint: "already dismissed", question: won }, { status: 409 })),
  );
  localStorage.clear();
  const session = { source: "claude" as const, id: "s-q-race-dismiss" };
  const card = (current: SessionQuestion) => <QuestionCard item={questionCall("q-race-dismiss")} record={current} session={session} />;
  const page = await harness.mountTree(card(open), { withRouter: false });
  t.after(() => page.unmount());

  const red = [...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Red"))!;
  await act(async () => void click(red));
  await settle();
  await act(async () => page.rerender(card(won)));
  await until("question dismissed beaten notice shown", () => document.querySelector("[data-question-beaten]") !== null, 2000);
  assert.match(document.querySelector("[data-question-beaten]")?.textContent ?? "", /Another device already dismissed this\./);
});

test("every concurrent decision notice string is translated into zh-CN, zh-TW, and ja", () => {
  const keys = [
    "Another device already allowed this.",
    "Another device already denied this.",
    "Another device already answered this.",
    "Another device already dismissed this.",
    "This permission prompt was already cancelled.",
    "This question was already cancelled.",
  ];
  for (const [lang, table] of Object.entries({ "zh-CN": zhCN, "zh-TW": zhTW, ja })) {
    for (const key of keys) {
      assert.ok((table as Record<string, string>)[key], `${lang} translates "${key}"`);
    }
  }
});
