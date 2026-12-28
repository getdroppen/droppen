// Concurrent decisions from two devices, unanswered-own-decision handling,
// auto-dismiss countdown / session-leave cleanup, accessible live regions,
// touch targets, and taken-back recovery (`decision-flight.ts`,
// `permission-card.tsx`, `question-card.tsx`, `session-permissions.ts`,
// `session-questions.ts`).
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
const permMod = await import("../src/features/sessions/permission-card.js") as Record<string, unknown>;
const { PendingPermissions } = permMod as typeof import("../src/features/sessions/permission-card.js");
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

function device(
  answer: (path: string, body: unknown) => Promise<Response>,
  listPermissions: () => SessionPermission[] = () => [],
): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method !== "POST") return Response.json({ permissions: listPermissions(), questions: [] });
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

const perm = (requestId: string, over: Partial<SessionPermission> = {}): SessionPermission =>
  ({ ...PERMISSION, requestId, toolCallId: `call-${requestId}`, ...over }) as SessionPermission;

const settledPerm = (requestId: string, opt: "allow" | "deny"): SessionPermission =>
  perm(requestId, { state: "resolved", selectedOptionId: opt, answeredBy: "dev", answeredAt: "2026-12-01T10:00:05Z" });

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

test("permission race (409 before state update): persistent status live region, touch target, and dismiss", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const allowed = settledPerm("perm-race", "allow");
  harness.openLocalMachine(
    device(async () => Response.json({ error: "permission_settled", hint: "dev already decided this permission", permission: allowed }, { status: 409 })),
  );
  const session = { source: "claude" as const, id: "s-race-allow" };
  const page = await harness.mountTree(<DockWithState permissions={[PERMISSION]} session={session} />, { withRouter: false });
  t.after(() => page.unmount());

  // Persistent status live region exists BEFORE the beaten notice arrives and wraps ONLY the sentence (never the countdown/button).
  const liveRegion = document.querySelector('[data-permissions-dock] [role="status"]');
  assert.ok(liveRegion, "persistent role=status container is already mounted before notice appears");
  assert.equal(document.querySelector("[data-permission-beaten]"), null);

  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  await act(async () => page.rerender(<DockWithState permissions={[allowed]} session={session} />));
  await until("beaten notice shown", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  const notice = document.querySelector("[data-permission-beaten]")!;
  assert.match(liveRegion.textContent ?? "", /Another device already allowed this\./, "live region announces notice sentence");
  assert.equal(liveRegion.querySelector("button, [data-countdown]"), null, "countdown button stays outside role=status so screen readers do not re-read every second");
  assert.doesNotMatch(liveRegion.textContent ?? "", /\b1[0-5]\b/, "live region contains no countdown digits");
  assert.match(notice.textContent ?? "", /Another device already allowed this\./);
  assert.match(notice.textContent ?? "", /rm -rf build/);

  // Mobile/coarse touch target is 44px (min-h-11).
  const dismissBtn = notice.querySelector<HTMLButtonElement>('button[aria-label="dismiss"]')!;
  assert.ok(dismissBtn, "dismiss button present");
  assert.match(dismissBtn.className, /pointer-coarse:min-h-11/, "coarse touch target >= 44px");
  assert.match(dismissBtn.className, /max-md:min-h-11/, "mobile touch target >= 44px");

  await act(async () => void click(dismissBtn));
  await settle();
  assert.equal(document.querySelector("[data-permission-beaten]"), null);
});

test("permission race (state update before 409): desktop denied while phone clicked allow — notice still appears after card unmounts", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const denied = settledPerm("perm-race-ws-first", "deny");
  const pending = perm("perm-race-ws-first");
  const gate = held();
  harness.openLocalMachine(
    device(gate.answer(() => Response.json({ error: "permission_settled", hint: "dev already decided this permission", permission: denied }, { status: 409 }))),
  );
  const session = { source: "claude" as const, id: "s-race-deny" };
  const page = await harness.mountTree(<DockWithState permissions={[pending]} session={session} />, { withRouter: false });
  t.after(() => page.unmount());

  await act(async () => void click(document.querySelector('[data-permission-option="allow"]')!));
  await settle();
  await act(async () => page.rerender(<DockWithState permissions={[denied]} session={session} />));
  await settle();
  assert.equal(document.querySelector('[data-permission-id="perm-race-ws-first"]'), null, "card already unmounted");
  await act(async () => gate.release());
  await until("beaten notice shown after card unmounted", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  assert.match(document.querySelector("[data-permission-beaten]")?.textContent ?? "", /Another device already denied this\./);
});

test("own unanswered decision (timeout or network drop) followed by 409 uses subjectless wording, never blaming another device", async (t) => {
  await i18next.changeLanguage("en");

  // Case 1 (timeout): first Allow hangs -> times out, still open -> second Allow gets 409 -> subjectless wording.
  flight.forgetDecisionsForTests();
  const wasTimeout = flight.decisionTiming.timeoutMs;
  flight.decisionTiming.timeoutMs = 70;
  let posts1 = 0;
  const p1 = perm("d1-timeout");
  const done1 = settledPerm("d1-timeout", "allow");
  harness.openLocalMachine(
    device(
      async () => (++posts1 === 1 ? new Promise<Response>(() => undefined) : Response.json({ error: "permission_settled", hint: "", permission: done1 }, { status: 409 })),
      () => [p1],
    ),
  );
  const s1 = { source: "claude" as const, id: "s-own-timeout" };
  const page1 = await harness.mountTree(<DockWithState permissions={[p1]} session={s1} />, { withRouter: false });
  t.after(() => {
    flight.decisionTiming.timeoutMs = wasTimeout;
    return page1.unmount();
  });

  await act(async () => void click(document.querySelector('[data-permission-option="allow"]')!));
  await settle(220);
  await act(async () => void click(document.querySelector('[data-permission-option="allow"]')!));
  await settle();
  await act(async () => page1.rerender(<DockWithState permissions={[done1]} session={s1} />));
  await until("subjectless timeout notice shown", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  const text1 = document.querySelector("[data-permission-beaten]")!.textContent ?? "";
  assert.match(text1, /This was already allowed\./);
  assert.doesNotMatch(text1, /Another device/i);
  await page1.unmount();
  flight.decisionTiming.timeoutMs = wasTimeout;

  // Case 2 (network drop): first Deny throws network error -> second Deny gets 409 -> subjectless wording.
  flight.forgetDecisionsForTests();
  let posts2 = 0;
  const p2 = perm("d2-network");
  const done2 = settledPerm("d2-network", "deny");
  harness.openLocalMachine(
    device(
      async () => {
        if (++posts2 === 1) throw new TypeError("network lost");
        return Response.json({ error: "permission_settled", hint: "", permission: done2 }, { status: 409 });
      },
      () => [p2],
    ),
  );
  const s2 = { source: "claude" as const, id: "s-own-network" };
  const page2 = await harness.mountTree(<DockWithState permissions={[p2]} session={s2} />, { withRouter: false });
  t.after(() => page2.unmount());

  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  await act(async () => page2.rerender(<DockWithState permissions={[done2]} session={s2} />));
  await until("subjectless network notice shown", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  const text2 = document.querySelector("[data-permission-beaten]")!.textContent ?? "";
  assert.match(text2, /This was already denied\./);
  assert.doesNotMatch(text2, /Another device/i);
});

test("taken-back decision clears beaten notice and never shows stale opposite notice after this page succeeds", async (t) => {
  await i18next.changeLanguage("en");

  // Another device's Allow returns 409, check-again finds it open (taken back), then this page's Deny succeeds -> no beaten notice.
  flight.forgetDecisionsForTests();
  let posts = 0;
  let release!: () => void;
  const heldPost = new Promise<void>((r) => { release = r; });
  const p3 = perm("taken-back-perm");
  const allowed3 = settledPerm("taken-back-perm", "allow");
  const denied3 = settledPerm("taken-back-perm", "deny");
  harness.openLocalMachine(
    device(
      async () => {
        if (++posts === 1) return Response.json({ error: "permission_settled", hint: "", permission: allowed3 }, { status: 409 });
        await heldPost;
        return Response.json({ permission: denied3 });
      },
      () => [p3],
    ),
  );
  const s3 = { source: "claude" as const, id: "s-taken-back" };
  const page3 = await harness.mountTree(<DockWithState permissions={[p3]} session={s3} />, { withRouter: false });
  t.after(() => page3.unmount());

  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  const checkAgain = [...document.querySelectorAll("button")].find((b) => /check again/.test(b.textContent ?? ""))!;
  await act(async () => void click(checkAgain));
  await settle();
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  await act(async () => page3.rerender(<DockWithState permissions={[denied3]} session={s3} />));
  await settle();
  release();
  await settle();
  assert.equal(document.querySelector("[data-permission-beaten]"), null, "no stale beaten notice after own decision succeeded");
  await page3.unmount();

  // Beaten notice shown, then device takes back decision (listed pending again) -> notice disappears.
  flight.forgetDecisionsForTests();
  const pReopen = perm("reopen-perm");
  const allowedReopen = settledPerm("reopen-perm", "allow");
  harness.openLocalMachine(
    device(async () => Response.json({ error: "permission_settled", hint: "", permission: allowedReopen }, { status: 409 })),
  );
  const sReopen = { source: "claude" as const, id: "s-reopen" };
  const pageReopen = await harness.mountTree(<DockWithState permissions={[pReopen]} session={sReopen} />, { withRouter: false });
  t.after(() => pageReopen.unmount());

  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  await act(async () => pageReopen.rerender(<DockWithState permissions={[allowedReopen]} session={sReopen} />));
  await until("beaten notice shown before reopen", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  await act(async () => pageReopen.rerender(<DockWithState permissions={[pReopen]} session={sReopen} />));
  await settle();
  assert.equal(document.querySelector("[data-permission-beaten]"), null, "notice cleared when device takes back decision");
  // Even if it resolves later without a new 409, the cleared notice stays gone.
  await act(async () => pageReopen.rerender(<DockWithState permissions={[allowedReopen]} session={sReopen} />));
  await settle();
  assert.equal(document.querySelector("[data-permission-beaten]"), null, "cleared doubt.beaten does not resurface");
});

test("permission beaten notice clears on leaving session and auto-dismisses on countdown (pausing on hover/focus)", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const timing = permMod.beatenNoticeTiming as { seconds: number; tickMs: number } | undefined;
  assert.ok(timing, "beatenNoticeTiming is exported");
  const origSeconds = timing.seconds;
  const origTickMs = timing.tickMs;
  timing.seconds = 2;
  timing.tickMs = 40;
  t.after(() => {
    timing.seconds = origSeconds;
    timing.tickMs = origTickMs;
  });

  // Part 1: leaving session clears notices so returning to that session shows none.
  const pA = perm("d4-a");
  const doneA = settledPerm("d4-a", "allow");
  harness.openLocalMachine(
    device(async () => Response.json({ error: "permission_settled", hint: "", permission: doneA }, { status: 409 })),
  );
  const s4 = { source: "claude" as const, id: "s-d4" };
  const sOther = { source: "claude" as const, id: "s-other" };
  const page = await harness.mountTree(<DockWithState permissions={[pA]} session={s4} />, { withRouter: false });
  t.after(() => page.unmount());

  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  await act(async () => page.rerender(<DockWithState permissions={[doneA]} session={s4} />));
  await until("beaten notice shown", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  await act(async () => page.rerender(<DockWithState permissions={[]} session={sOther} />));
  await settle();
  await act(async () => page.rerender(<DockWithState permissions={[doneA]} session={s4} />));
  await settle();
  assert.equal(document.querySelector("[data-permission-beaten]"), null, "leaving session cleared beaten notice");

  // Part 2: hover/focus pauses countdown; leaving resumes and auto-dismisses.
  const pB = perm("d4-b");
  const doneB = settledPerm("d4-b", "allow");
  harness.openLocalMachine(
    device(async () => Response.json({ error: "permission_settled", hint: "", permission: doneB }, { status: 409 })),
  );
  await act(async () => page.rerender(<DockWithState permissions={[pB]} session={s4} />));
  await settle();
  await act(async () => void click(document.querySelector('[data-permission-option="deny"]')!));
  await settle();
  await act(async () => page.rerender(<DockWithState permissions={[doneB]} session={s4} />));
  await until("second beaten notice shown", () => document.querySelector("[data-permission-beaten]") !== null, 2000);
  const btn = document.querySelector<HTMLButtonElement>('[data-permission-beaten] button[aria-label="dismiss"]')!;
  // Focus holds countdown.
  await act(async () => void btn.focus());
  await settle(150);
  assert.ok(document.querySelector("[data-permission-beaten]"), "countdown paused while focused");
  // Blur resumes countdown -> auto-dismisses.
  await act(async () => void btn.blur());
  await until("notice auto-dismissed after countdown", () => document.querySelector("[data-permission-beaten]") === null, 2000);
});

test("permission race with cancelled state uses accurate wording", async (t) => {
  await i18next.changeLanguage("en");
  flight.forgetDecisionsForTests();
  const cancelled = perm("perm-race-cancel", { state: "cancelled" });
  const pending = perm("perm-race-cancel");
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

test("question race: persistent status container, answered and dismissed notices", async (t) => {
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

  const liveRegion = document.querySelector('[data-question] [role="status"]');
  assert.ok(liveRegion, "question card mounts persistent role=status container before notice appears");

  const blue = [...document.querySelectorAll('[data-question="pending"] button')].find((b) => b.textContent?.includes("Blue"))!;
  await act(async () => void click(blue));
  await settle();
  await act(async () => page.rerender(card(won)));
  await settle();
  await act(async () => gate.release());
  await until("question beaten notice shown", () => document.querySelector("[data-question-beaten]") !== null, 2000);
  assert.ok(liveRegion.contains(document.querySelector("[data-question-beaten]")!), "question beaten notice renders inside persistent live region");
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

test("every concurrent decision notice string (other-device and subjectless) is translated into zh-CN, zh-TW, and ja", () => {
  assert.equal((zhCN as Record<string, string>)["Another device already allowed this."], "另一台设备已经先允许了。");
  assert.equal((zhCN as Record<string, string>)["Another device already denied this."], "另一台设备已经先拒绝了。");
  assert.equal((zhCN as Record<string, string>)["Another device already answered this."], "另一台设备已经先回答了。");
  assert.equal((zhCN as Record<string, string>)["Another device already dismissed this."], "另一台设备已经先忽略了。");
  assert.equal((zhTW as Record<string, string>)["Another device already allowed this."], "另一台裝置已經先允許了。");
  assert.equal((zhTW as Record<string, string>)["Another device already denied this."], "另一台裝置已經先拒絕了。");
  assert.equal((zhTW as Record<string, string>)["Another device already answered this."], "另一台裝置已經先回答了。");
  assert.equal((zhTW as Record<string, string>)["Another device already dismissed this."], "另一台裝置已經先忽略了。");

  const keys = [
    "Another device already allowed this.",
    "Another device already denied this.",
    "Another device already answered this.",
    "Another device already dismissed this.",
    "This was already allowed.",
    "This was already denied.",
    "This was already answered.",
    "This was already dismissed.",
    "This permission prompt was already cancelled.",
    "This question was already cancelled.",
  ];
  for (const [lang, table] of Object.entries({ "zh-CN": zhCN, "zh-TW": zhTW, ja })) {
    for (const key of keys) {
      assert.ok((table as Record<string, string>)[key], `${lang} translates "${key}"`);
    }
  }
});
