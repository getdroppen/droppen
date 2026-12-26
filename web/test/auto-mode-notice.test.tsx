// The line over the composer after a turn auto mode could not check
// (`features/sessions/auto-mode-notice.tsx`): what it changes when it is
// pressed and what it says until the device has answered, the way to the
// scheduled task that started the session, and that it neither hides nor is
// hidden by another failure.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test, { type TestContext } from "node:test";
import { propsOf, until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const { container, first, createRoot, QueryClient, QueryClientProvider, router, MachineProvider, LOCAL, registry } = await bootLiveTest({
  act: true,
});
const { constantStore } = await import("../src/lib/machines/store.js");
const { Composer } = await import("../src/features/sessions/composer.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { foldState } = await import("../src/features/sessions/session-feed-pool.js");
const { copyFeedState } = await import("../src/features/sessions/feed-from-copy.js");
const { failureParts } = await import("../src/features/sessions/auto-mode-failure.js");
const { mq } = await import("../src/lib/machines/query.js");
const { createScheduleFixture, UNCHECKED_ERROR, UNCHECKED_SESSION } = await import("../fixtures/datasets/schedules.js");
const { createMockServer } = await import("../fixtures/mock-transport.js");
const { getScenario } = await import("../fixtures/scenarios/index.js");
type Transport = import("../src/lib/transport/types.js").Transport;
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
type Schedule = import("../src/api/schema.js").components["schemas"]["Schedule"];
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];

const SESSION = UNCHECKED_SESSION.split("/")[1]!;
const REASON = "Some actions did not run: auto mode's safety check was unavailable. This account or gateway may not support it.";
const OFFER = "acceptEdits works without that check, but stops and waits whenever a command needs your approval:";
const LOST = "API Error: Connection error.";
/** Another device of the account, whose sessions this page shows too. */
const OTHER_DEVICE = "box-2";

/** The task that started the session, as the device lists it. */
const task = createScheduleFixture().list.schedules.find((schedule) => schedule?.lastRun?.sessionRef === UNCHECKED_SESSION) as Schedule;

interface Prefs {
  defaults: Record<string, { permission: string }>;
  sessions: Record<string, { permission: string }>;
}

/** A device that keeps its picks as the server does, and what it was asked. */
class Device {
  prefs: Prefs = {
    defaults: { claude: { permission: "auto" } },
    sessions: { [`claude/${SESSION}`]: { permission: "auto" }, "claude/another": { permission: "plan" } },
  };
  puts: string[] = [];
  schedules: () => Response = () => Response.json({ schedules: [task], unsupported: [] });
  /** What stands in the way of the next change; the device's own answer without it. */
  onPut: () => Promise<Response | undefined> = async () => undefined;
  onMessage: () => Response = () => Response.json({});
  /** Whether it can change a session alone, which came with a path of its own. */
  sessionOnly = true;
  /** Whether the kept picks have come yet. */
  onPrefs: () => Promise<void> = async () => undefined;
  posted: Record<string, unknown>[] = [];

  readonly transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (request.method === "PUT") {
        const { permission } = (await request.json()) as { permission: string };
        this.puts.push(`${url.pathname}${url.search} ${permission}`);
        const refusal = await this.onPut();
        if (refusal) return refusal;
        const [, session, alone] = /^\/api\/composer-prefs\/(claude\/[^/]+)(\/session-only)?$/.exec(url.pathname) ?? [];
        if (!session || (alone && !this.sessionOnly)) return Response.json({ error: "not found" }, { status: 404 });
        this.prefs = {
          defaults: alone ? this.prefs.defaults : { claude: { permission } },
          sessions: { ...this.prefs.sessions, [session]: { permission } },
        };
        return Response.json(this.prefs);
      }
      if (request.method === "POST" && url.pathname === `/api/sessions/claude/${SESSION}/message`) {
        this.posted.push((await request.json()) as Record<string, unknown>);
        return this.onMessage();
      }
      if (url.pathname === "/api/schedules") return this.schedules();
      if (url.pathname === "/api/composer-prefs") await this.onPrefs();
      const answers: Record<string, unknown> = {
        "/api/models": { models: [{ id: "sonnet", label: null, efforts: ["low"], defaultEffort: "low" }], source: "cache" },
        "/api/composer-prefs": this.prefs,
        "/api/prefs": { composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" },
        "/api/accounts": { accounts: [], defaultAccountId: null, defaultCodexAccountId: null },
      };
      const answer = answers[url.pathname];
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  } as Transport;
}

const row = {
  id: SESSION, source: "claude", title: "a session", activity: "idle", status: "idle", asking: false, attentionAt: null,
  createdAt: "2026-11-08T00:00:00Z", updatedAt: "2026-11-08T09:00:00Z", cwd: "/home/demo/work",
  filePath: "/x.jsonl", gitBranch: null, repoKey: null, resident: null, scope: "owned", server: "test",
  sizeBytes: 1, unreadCount: 0, unread: false,
} as SessionSummary;

const ITEM = { role: "user", kind: "text", text: "draft it", detail: null, isError: false, meta: null, question: null, timestamp: null, toolName: null, truncated: false };

/** The session after a turn that failed with `error`. */
function after(error: string, more: Record<string, unknown> = {}): FeedState {
  const base = copyFeedState({ state: { started: true, startIndex: 0, endIndex: 1, items: [ITEM] as never, fp: "f1", prefixFp: "f0" }, seq: 1 }, row)!;
  return foldState(base, {
    summary: row, canSend: true, sendBlockReason: null, cliChoice: null, contextTokens: null, contextWindow: null,
    claudeRoot: "managed" as const, account: null, rotation: null, receipts: [], questions: [],
    injection: { state: "failed", error, interrupted: false, startedAt: "2026-11-08T09:00:00Z", endedAt: "2026-11-08T09:01:00Z" } as never,
    ...more,
  });
}

/** The real composer for the session on `machine`, and the address it is shown at. */
async function show(t: TestContext, detail: FeedState, device = new Device(), machine: string = LOCAL) {
  registry.setShell("local", LOCAL);
  for (const key of new Set([LOCAL, machine])) {
    registry.openMachine(key, device.transport, {
      info: constantStore({ key, name: key, state: "online" as const, since: 0, canManage: true, live: "live" as const }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    });
  }
  localStorage.clear();
  const drafts = createDraftStore();
  const root = router.createRootRoute({
    component: () => <Composer source="claude" id={SESSION} detail={detail} drafts={drafts} subtasks={[]} onQueueChanged={() => undefined} onOpenSession={() => undefined} />,
  });
  const routes = router.createRouter({ routeTree: root, history: router.createMemoryHistory({ initialEntries: ["/"] }) });
  await routes.load();
  const page = createRoot(container as never);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await React.act(async () => {
    page.render(
      <QueryClientProvider client={client}>
        <MachineProvider machine={machine}>
          <router.RouterProvider router={routes} />
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((resolve) => setTimeout(resolve, 60));
  });
  t.after(() => React.act(async () => page.unmount()));
  return { device, routes, prefs: () => client.getQueryData<Prefs>(mq(machine, "composer-prefs")) };
}

const words = (node: Element | null | undefined) => (node?.textContent ?? "").replace(/\s+/g, " ").trim();
const notice = () => first((n) => n.hasAttribute("data-auto-mode-notice"));
const button = (label: string) => [...(notice()?.querySelectorAll("button") ?? [])].find((b) => words(b) === label);
const failures = () => [...(container as unknown as Element).querySelectorAll('[title="last message failed"]')].map(words);
const page = () => words(container as unknown as Element);
const settle = (ms = 40) => React.act(async () => void (await new Promise((resolve) => setTimeout(resolve, ms))));
async function press(label: string) {
  const target = button(label);
  assert.ok(target, `no button "${label}" in: ${words(notice())}`);
  await React.act(async () => {
    propsOf(target).onClick!();
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
}

test("the page knows the server's text by the words the server has", () => {
  const source = readFileSync(new URL("../../crates/droppen-provider-claude-code/src/resident/auto_mode.rs", import.meta.url), "utf8");
  const said = /const UNCHECKED: &str = "([^"]+)";/.exec(source)?.[1];
  assert.equal(said, UNCHECKED_ERROR, "the fixtures say what a device does");
  assert.deepEqual(failureParts(said), { unchecked: true, other: null });
  assert.deepEqual(failureParts(`${said}\n${LOST}`), { unchecked: true, other: LOST });
  assert.deepEqual(failureParts(`${said}\nclaude ended the turn with error_max_turns\nout of turns`), {
    unchecked: true,
    other: "claude ended the turn with error_max_turns\nout of turns",
  });
  for (const none of [null, undefined, ""]) assert.deepEqual(failureParts(none), { unchecked: false, other: null });
});

test("pressing it changes this session alone, and says so once the device has", async (t) => {
  const device = new Device();
  let release = () => {};
  device.onPut = () => new Promise((resolve) => (release = () => resolve(undefined)));
  const { prefs } = await show(t, after(UNCHECKED_ERROR), device);
  assert.ok(words(notice()).startsWith(REASON), words(notice()));
  await until("the offer", () => words(notice()).includes(OFFER));

  await press("use acceptEdits");
  assert.deepEqual(device.puts, [`/api/composer-prefs/claude/${SESSION}/session-only acceptEdits`]);
  assert.equal(button("saving…")?.disabled, true);
  assert.doesNotMatch(words(notice()), /The permission is now/, "not before the device has it");
  assert.equal(prefs()?.defaults.claude?.permission, "auto", "a new session's, while it is on its way");

  await React.act(async () => release());
  await until("the change", () => words(notice()).includes("The permission is now acceptEdits. Ask it to try again."));
  assert.equal(button("use acceptEdits"), undefined);
  for (const [whose, kept] of [["the device", device.prefs], ["the page", prefs()]] as const) {
    assert.equal(kept?.sessions[`claude/${SESSION}`]?.permission, "acceptEdits", whose);
    assert.equal(kept?.defaults.claude?.permission, "auto", `${whose}: what a new session starts with`);
    assert.equal(kept?.sessions["claude/another"]?.permission, "plan", `${whose}: another session`);
  }
  assert.equal(device.puts.length, 1);
});

test("in the preview it changes that session alone too", async (t) => {
  const mock = createMockServer(getScenario("session-auto-mode").createState(), { replyDelayMs: 0 });
  t.after(() => mock.dispose());
  const before = structuredClone(mock.state.composerPrefs);
  const { cliChoice } = mock.state.sessions.get(UNCHECKED_SESSION)!;
  await show(t, after(UNCHECKED_ERROR, { cliChoice }), Object.assign(new Device(), { transport: mock.transport }));
  await until("the offer", () => button("use acceptEdits") !== undefined);
  await press("use acceptEdits");
  await until("the change", () => words(notice()).includes("The permission is now acceptEdits. Ask it to try again."));
  assert.equal(notice()!.querySelector("[data-permission-save-error]"), null);
  const session = `claude/${SESSION}`;
  assert.deepEqual(mock.state.composerPrefs, {
    defaults: before.defaults,
    sessions: { ...before.sessions, [session]: { ...before.sessions[session], permission: "acceptEdits" } },
  });
  assert.deepEqual(mock.diagnostics(), [], "nothing the preview was asked for is missing");
});

test("nothing is said of the session's mode until the device has said what it is", async (t) => {
  const device = new Device();
  let answer = () => {};
  device.onPrefs = () => new Promise((resolve) => (answer = resolve));
  await show(t, after(UNCHECKED_ERROR), device);
  await settle();
  assert.equal(words(notice()).replace(/A scheduled task started.*$/, ""), REASON);
  await React.act(async () => answer());
  await until("the offer", () => button("use acceptEdits") !== undefined);
});

for (const [how, refuse, reason] of [
  ["refused", async () => Response.json({ error: "the disk is full" }, { status: 500 }), "the disk is full"],
  ["lost on the way", () => Promise.reject(new TypeError("connection lost")), "connection lost"],
] as const) {
  test(`a change that was ${how} is said not to have been made, once, and can be tried again`, async (t) => {
    const device = new Device();
    device.onPut = refuse;
    const { prefs } = await show(t, after(UNCHECKED_ERROR), device);
    await until("the offer", () => button("use acceptEdits") !== undefined);
    await press("use acceptEdits");
    await until("the failure", () => notice()?.querySelector("[data-permission-save-error]") != null);
    const said = words(notice()!.querySelector("[data-permission-save-error]"));
    assert.ok(said.startsWith("The permission was not changed and is still auto: "), said);
    assert.ok(said.includes(reason), said);
    assert.doesNotMatch(words(notice()), /The permission is now/);
    assert.equal(page().split(reason).length - 1, 1, `said once: ${page()}`);
    assert.equal(prefs()?.sessions[`claude/${SESSION}`]?.permission, "auto");

    device.onPut = async () => undefined;
    await press("use acceptEdits");
    await until("the change", () => words(notice()).includes("The permission is now acceptEdits."));
    assert.equal(notice()!.querySelector("[data-permission-save-error]"), null);
  });
}

for (const [how, answer] of [
  ["does not have the path", async () => undefined],
  // Its agent lets no path by that it does not know.
  ["does not offer it", async () => Response.json({ error: "not_offered", message: "the device you reach does not offer that to other devices" }, { status: 403 })],
] as const) {
  test(`a device from before a session's mode could be changed alone, which ${how}, is left as it was and said to be too old`, async (t) => {
    const device = new Device();
    device.sessionOnly = false;
    device.onPut = answer;
    const before = structuredClone(device.prefs);
    const { prefs } = await show(t, after(UNCHECKED_ERROR), device);
    await until("the offer", () => button("use acceptEdits") !== undefined);
    await press("use acceptEdits");
    await until("the failure", () => notice()?.querySelector("[data-permission-save-error]") != null);
    assert.equal(
      words(notice()!.querySelector("[data-permission-save-error]")),
      "The permission was not changed and is still auto: Droppen on this device is too old for this setting; update it first",
    );
    assert.deepEqual(device.prefs, before, "no other way was tried");
    assert.deepEqual(prefs(), before);
    assert.equal(device.puts.length, 1);
    assert.ok(button("use acceptEdits"));
  });
}

test("pressed twice before the page has caught up, it is changed once, and a refusal leaves the mode it had", async (t) => {
  const device = new Device();
  device.onPut = async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
    return Response.json({ error: "the disk is full" }, { status: 500 });
  };
  const { prefs } = await show(t, after(UNCHECKED_ERROR), device);
  await until("the offer", () => button("use acceptEdits") !== undefined);
  await React.act(async () => {
    const { onClick } = propsOf(button("use acceptEdits"));
    onClick!();
    onClick!();
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
  await until("the failure", () => notice()?.querySelector("[data-permission-save-error]") != null);
  await settle(80);
  assert.ok(words(notice()).includes("The permission was not changed and is still auto: "), words(notice()));
  assert.doesNotMatch(words(notice()), /The permission is now/);
  assert.equal(device.puts.length, 1, "one change, asked for once");
  assert.equal(prefs()?.sessions[`claude/${SESSION}`]?.permission, "auto");
  assert.ok(button("use acceptEdits"));
});

test("a change that was made, its answer lost on the way, is said to have been made", async (t) => {
  const device = new Device();
  device.onPut = () => {
    device.prefs = { ...device.prefs, sessions: { ...device.prefs.sessions, [`claude/${SESSION}`]: { permission: "acceptEdits" } } };
    return Promise.reject(new TypeError("connection lost"));
  };
  await show(t, after(UNCHECKED_ERROR), device);
  await until("the offer", () => button("use acceptEdits") !== undefined);
  await press("use acceptEdits");
  await until("the change", () => words(notice()).includes("The permission is now acceptEdits."));
  await settle(80);
  assert.equal(notice()!.querySelector("[data-permission-save-error]"), null);
  assert.equal(page().includes("connection lost"), false);
});

test("a change that fails once the session is out of auto some other way says only which mode it has", async (t) => {
  const device = new Device();
  device.onPut = async () => {
    device.prefs = { ...device.prefs, sessions: { ...device.prefs.sessions, [`claude/${SESSION}`]: { permission: "plan" } } };
    return Response.json({ error: "the disk is full" }, { status: 500 });
  };
  await show(t, after(UNCHECKED_ERROR), device);
  await until("the offer", () => button("use acceptEdits") !== undefined);
  await press("use acceptEdits");
  await until("the mode", () => words(notice()).includes("The permission is now plan. Ask it to try again."));
  await settle(80);
  assert.doesNotMatch(words(notice()), /was not changed|still/);
  assert.equal(page().includes("the disk is full"), false);
});

test("a session that takes no message says why, and offers no change of its mode", async (t) => {
  const { device } = await show(t, after(UNCHECKED_ERROR, { canSend: false, sendBlockReason: "it was archived" }));
  await until("the task", () => button("edit task") !== undefined);
  await settle(80);
  assert.ok(words(notice()).startsWith(REASON));
  assert.equal(button("use acceptEdits"), undefined);
  assert.doesNotMatch(words(notice()), /acceptEdits|The permission/);
  assert.deepEqual(device.puts, []);
});

test("the task that started the session is a press away, on the session's own device", async (t) => {
  for (const [machine, path] of [
    [LOCAL, "/settings"],
    [OTHER_DEVICE, `/m/${OTHER_DEVICE}/settings`],
  ] as const) {
    await t.test(machine, async (t) => {
      const { routes } = await show(t, after(UNCHECKED_ERROR), new Device(), machine);
      await until("the task", () => button("edit task") !== undefined);
      await press("edit task");
      await until("the form's address", () => routes.state.location.pathname === path);
      assert.equal((routes.state.location.search as Record<string, unknown>).schedule, task.id);
    });
  }
});

test("no way to a task that is gone, that runs in another mode, or that cannot be asked for", async (t) => {
  const listed = (...schedules: Schedule[]) => () => Response.json({ schedules, unsupported: [] });
  const cases: [string, () => Response][] = [
    ["deleted", listed()],
    ["changed since", listed({ ...task, action: { ...task.action, permission: "acceptEdits" } as Schedule["action"] })],
    ["over", listed({ ...task, state: "completed" })],
    ["last ran in another session", listed({ ...task, lastRun: { ...task.lastRun!, sessionRef: "claude/another" } })],
    ["on a device that is away", () => Response.json({ error: "machine_offline" }, { status: 503 })],
    ["on a device from before schedules", () => Response.json({ error: "not found" }, { status: 404 })],
    ["not to be read", () => Response.json({ error: "locked" }, { status: 500 })],
  ];
  for (const [name, schedules] of cases) {
    await t.test(name, async (t) => {
      const device = new Device();
      device.schedules = schedules;
      await show(t, after(UNCHECKED_ERROR), device);
      await until("the session's own mode, which can still be changed", () => button("use acceptEdits") !== undefined);
      await settle();
      assert.equal(button("edit task"), undefined);
      assert.doesNotMatch(words(notice()), /scheduled task/);
    });
  }
});

test("a turn that also lost its connection says both", async (t) => {
  await show(t, after(`${UNCHECKED_ERROR}\n${LOST}`));
  assert.deepEqual(failures(), [`send failed: ${LOST}`]);
  assert.ok(words(notice()).startsWith(REASON));
  await until("the offer", () => button("use acceptEdits") !== undefined);
  assert.equal(page().split("check was unavailable").length - 1, 1, "each said once");
});

test("a login that failed on the way still offers an account; the check alone does not", async (t) => {
  const onLocal = { claudeRoot: "local" as const };
  await t.test("both", async (t) => {
    await show(t, after(`${UNCHECKED_ERROR}\nAPI Error: 401 Please run /login`, onLocal));
    await until("the offer", () => first((n) => n.hasAttribute("data-add-account")) !== undefined);
    assert.ok(notice());
  });
  await t.test("the check alone", async (t) => {
    await show(t, after(UNCHECKED_ERROR, onLocal));
    await settle(80);
    assert.ok(notice());
    assert.ok(!first((n) => n.hasAttribute("data-add-account")));
  });
});

test("a message the device then refuses is said beside it", async (t) => {
  const device = new Device();
  device.onMessage = () => Response.json({ error: "the disk is full" }, { status: 500 });
  await show(t, after(UNCHECKED_ERROR), device);
  await until("the offer", () => button("use acceptEdits") !== undefined);
  const box = first((n) => n.nodeName === "TEXTAREA") as HTMLTextAreaElement;
  await React.act(async () => {
    propsOf(box).onChange!({ target: { value: "try again" } });
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
  await React.act(async () => {
    propsOf(box).onKeyDown!({ key: "Enter", shiftKey: false, metaKey: false, ctrlKey: false, keyCode: 13, nativeEvent: { isComposing: false }, preventDefault() {} });
    await new Promise((resolve) => setTimeout(resolve, 40));
  });
  await until("the refusal", () => page().includes("send failed: the disk is full"));
  assert.ok(words(notice()).startsWith(REASON));
  assert.ok(button("use acceptEdits"));
  assert.equal(device.posted[0]?.permission, "auto", "the session's own mode, which nobody changed");
});

test("without the CLI's mark a failure is shown as it always was", async (t) => {
  // The model's last words from an older CLI; and words that only quote the server's.
  for (const said of ["Understood, I did not run it. Nothing was changed.", `It said "${UNCHECKED_ERROR}" and stopped.`]) {
    await t.test(said.slice(0, 20), async (t) => {
      await show(t, after(said));
      assert.deepEqual(failures(), [`send failed: ${said}`]);
      assert.ok(!notice());
    });
  }
});
