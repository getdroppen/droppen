// The scheduled tasks page against the preview's device: which page a device
// gets, every kind of task and run, switching, running now, deleting, and
// what stays on the page when the device stops answering.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { createClock } from "../fixtures/datasets/common.js";
import { createMockServer, type MockServerState } from "../fixtures/mock-transport.js";
import { getScenario } from "../fixtures/scenarios/index.js";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

// Under Node the router runs as on a server, where it follows no navigation; under this name, as in a browser.
process.env.NODE_ENV = "test";
const harness = await bootLiveTest({ act: true, queryBody: true, localStorage: true, resizeObserver: true });
const { act } = await import("react");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { createGlobalFeedStore, GlobalFeedContext } = await import("../src/app/global-feed.js");
const { closeMachine } = await import("../src/lib/machines/registry.js");
const { LOCAL } = await import("../src/lib/machines/key.js");

type Transport = import("../src/lib/transport/index.js").Transport;
type FeedContent = Parameters<typeof createGlobalFeedStore>[1];

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const $ = <E extends Element = HTMLElement>(selector: string) => document.querySelector<E>(selector);
const text = (selector: string) => ($(selector)?.textContent ?? "").replace(/\s+/g, " ").trim();
const row = (id: string) => `[data-schedule="${id}"]`;
const button = (within: string, label: RegExp) =>
  [...document.querySelectorAll<HTMLButtonElement>(`${within} button`)].find((b) =>
    label.test(b.getAttribute("aria-label") ?? b.textContent ?? ""),
  );

async function click(el: Element | null | undefined) {
  assert.ok(el, "nothing to click");
  await act(async () => {
    el.dispatchEvent(new window.PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new window.MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new window.MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0, detail: 1 }));
    await sleep(20);
  });
}

async function choose(id: string, item: string) {
  await click($(`[data-testid="actions-schedule-${id}"]`));
  await until(`menu of ${id}`, () => $(`[data-testid="${item}-schedule-${id}"]`) !== null);
  await click($(`[data-testid="${item}-schedule-${id}"]`));
}

const expand = (id: string) => click($(`${row(id)} button[aria-expanded]`));

/** The rows' own errors, as shown. */
const rowErrors = (id: string) => [...document.querySelectorAll(`${row(id)} [role="alert"]`)].map((error) => error.textContent);

interface Opened {
  state: MockServerState;
  /** Every request made, as "GET /api/schedules". */
  asked: string[];
  /** Answers put in front of the device's own, by the same name. */
  answers: Map<string, () => Response | Promise<Response>>;
  feed: ReturnType<typeof createGlobalFeedStore>;
  refetch: () => Promise<void>;
  /** Show the same page for another device, whose schedules answer as `list` does. */
  goTo: (machine: string, list: () => Response) => Promise<void>;
  errors: unknown[];
}

/** The device the page is shown for, changed under it as the settings page's own menu does. */
let showDevice: (machine: string) => void;
function OnDevice({ children }: { children: React.ReactNode }) {
  const [machine, setMachine] = React.useState<string>(LOCAL);
  showDevice = setMachine;
  return <harness.MachineProvider machine={machine}>{children}</harness.MachineProvider>;
}

async function open(
  t: TestContext,
  scenario: Parameters<typeof getScenario>[0],
  {
    prepare,
    sessions = true,
    held,
  }: { prepare?: (state: MockServerState) => void; sessions?: boolean; held?: [string, () => Promise<Response>] } = {},
): Promise<Opened> {
  const state = getScenario(scenario).createState(createClock());
  prepare?.(state);
  const server = createMockServer(state, { replyDelayMs: 0 });
  const asked: string[] = [];
  const answers: Opened["answers"] = new Map(held ? [held] : []);
  harness.openLocalMachine({
    ...server.transport,
    fetch: (request: Request) => {
      const name = `${request.method} ${new URL(request.url, "http://device.test").pathname}`;
      asked.push(name);
      return Promise.resolve(answers.get(name)?.() ?? server.transport.fetch(request));
    },
    openSocket: harness.noopSocket,
  } as Transport);
  const feed = createGlobalFeedStore(LOCAL, {
    connected: true,
    failed: false,
    settings: state.serverInfo,
    sessions: sessions ? [...state.sessions.values()].map((record) => record.summary) : null,
  } as FeedContent);
  const page = await harness.mountTree(
    <GlobalFeedContext.Provider value={feed}>
      <OnDevice>
        <ScheduleSection />
      </OnDevice>
      <ConfirmHost />
    </GlobalFeedContext.Provider>,
    { withRouter: true, initialEntries: ["/settings"], flushMs: 40 },
  );
  const others: string[] = [];
  t.after(() => {
    page.unmount();
    server.dispose();
    for (const machine of others) closeMachine(machine);
    closeMachine(LOCAL, { evenTheHome: true });
  });
  return {
    state: server.state,
    asked,
    answers,
    feed,
    errors: page.errors,
    goTo: async (machine, list) => {
      others.push(machine);
      harness.registry.openMachine(machine, {
        ...server.transport,
        fetch: async (request: Request) =>
          new URL(request.url, "http://device.test").pathname === "/api/schedules" ? list() : Response.json({ error: "not here" }, { status: 404 }),
        openSocket: harness.noopSocket,
      } as Transport);
      await act(async () => {
        showDevice(machine);
        await sleep(20);
      });
    },
    refetch: () =>
      act(async () => {
        await page.queryClient.invalidateQueries();
        await sleep(20);
      }),
  };
}

const listed = () => until("the list", () => $('[data-schedules-page="list"]') !== null);

test("a device with run records gets the new list, and is never asked for the old one", async (t) => {
  const { asked, errors } = await open(t, "settings-schedules");
  await listed();
  assert.equal($("[data-scheduled-tasks-list]"), null);
  assert.equal(asked.includes("GET /api/scheduled-tasks"), false);
  assert.deepEqual(errors, []);
});

for (const [name, status, body] of [
  ["404, asked directly", 404, { error: "not_found" }],
  ["403 not_offered, asked through the account", 403, { error: "not_offered" }],
] as const) {
  test(`a device from before the route keeps its list and form · ${name}`, async (t) => {
    const { answers, asked, refetch } = await open(t, "settings-schedules", {
      prepare: (state) => {
        state.schedulesRoute = "absent";
      },
    });
    answers.set("GET /api/schedules", () => Response.json(body, { status }));
    await refetch();
    await until("the old list", () => $("[data-scheduled-tasks-list]") !== null);
    assert.equal($("[data-schedules-page]"), null);
    assert.match(text("[data-legacy-schedules]"), /^Update this device to see every task and its runs\./);
    assert.ok(button("body", /add scheduled task/));
    assert.equal(asked.some((name) => name.endsWith("/runs")), false);
  });
}

for (const [name, status, body, shown] of [
  ["an old device", 404, { error: "not_found" }, "[data-scheduled-tasks-list]"],
  ["a new one", 200, { schedules: [], total: 0, unsupported: [] }, '[data-schedules-page="list"]'],
] as const) {
  test(`until the device answers, neither page's list is shown · ${name}`, async (t) => {
    let answer = () => {};
    const waited = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const held = async () => {
      await waited;
      return Response.json(body, { status });
    };
    await open(t, "settings-schedules", { held: ["GET /api/schedules", held] });
    assert.equal(text('[data-schedules-page="loading"] [data-list-state="loading"]'), "loading…");
    assert.equal($("[data-scheduled-tasks-list]"), null);
    assert.equal($("[data-schedule-new]"), null);
    answer();
    await until(shown, () => $(shown) !== null);
  });
}

test("every kind of task says when, what and how it last went", async (t) => {
  await open(t, "settings-schedules");
  await listed();
  const news = (id: string) => text(`${row(id)} [data-schedule-news]`);

  assert.match(text(row("sched-daily-digest")), /every day at 09:00/);
  assert.match(text(row("sched-daily-digest")), /~\/code\/shop-api/);
  assert.equal(news("sched-daily-digest"), "took 3 min 12 s");
  assert.match(text(`${row("sched-daily-digest")} [data-schedule-next]`), /^(today|tomorrow) 09:00$/);

  assert.match(text(`${row("sched-standup-note")} [data-schedule-target]`), /^message to .+webhook/i, "by the session's title, not its id");
  assert.equal(news("sched-standup-note"), "delivered when sent");
  assert.equal(news("sched-release-reminder"), "queued when sent");
  assert.equal(news("sched-hourly-audit"), "skipped: the run before was not over");
  assert.match(news("sched-nightly-bench"), /^failed: the working directory does not exist/);
  assert.equal(news("sched-once-cleanup"), "has not run yet");
  assert.match(text(row("sched-once-cleanup")), /once · /);
  assert.equal(news("sched-bad-expression"), "the schedule never comes round");
  assert.equal(text(`${row("sched-bad-expression")} [data-schedule-next]`), "will not run");
  assert.equal(text(`${row("sched-paused-docs")} [data-schedule-next]`), "paused");
  assert.equal(news("sched-build-runner"), "running; no result yet", "its session is still in the turn the run started");
  assert.equal(text("[data-schedule-count]"), "18", "what waits, runs, is over and cannot be read, all of it");
});

test("a session the list does not have is said on the row, once the list is there", async (t) => {
  const { feed, state } = await open(t, "settings-schedules", { sessions: false });
  await listed();
  const news = (id: string) => text(`${row(id)} [data-schedule-news]`);
  assert.match(news("sched-archived-target"), /^failed: /, "with no session list there is nothing to say of it");
  assert.equal(news("sched-report-lost"), "took 3 min 12 s");
  await act(async () => {
    feed.publish({ sessions: [...state.sessions.values()].map((record) => record.summary) });
    await sleep(20);
  });
  assert.equal(news("sched-archived-target"), "session not found; it may be archived");
  assert.equal(news("sched-report-lost"), "the session it reports to was not found");
  await expand("sched-archived-target");
  assert.match(text('[data-schedule-details="sched-archived-target"]'), /Every run fails until it is back/);
});

test("a task this page or the device cannot read is named, with why, and can only be deleted", async (t) => {
  const { errors } = await open(t, "settings-schedules");
  await listed();
  for (const [id, why] of [
    ["sched-newer-action", /This page cannot read it/],
    ["sched-from-newer-version", /does not know what it uses \(trigger\.timezone\)/],
  ] as const) {
    assert.ok($(`${row(id)}[data-schedule-unreadable]`), id);
    assert.match(text(row(id)), why);
    assert.equal($(`${row(id)} [role="switch"]`), null);
    assert.equal($(`${row(id)} [data-list-details]`), null, "nothing to open");
    await click($(`[data-testid="actions-schedule-${id}"]`));
    await until("its menu", () => $('[role="menu"]') !== null);
    assert.deepEqual([...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent), ["delete"]);
    await click($(`[data-testid="actions-schedule-${id}"]`));
    await until("its menu gone", () => $('[role="menu"]') === null);
  }
  assert.deepEqual(errors, []);
});

test("a task waiting for approval that this page cannot read can still be deleted", async (t) => {
  const { state } = await open(t, "settings-schedules", {
    prepare: ({ schedules }) => {
      const at = schedules.schedules.findIndex((s) => s.state === "needs_approval");
      schedules.schedules[at] = { ...schedules.schedules[at]!, id: "sched-odd", action: { kind: "make_coffee" } as never };
    },
  });
  await listed();
  assert.equal(button('[data-pending-schedule="sched-odd"]', /review/), undefined);
  await click($('[data-testid="actions-pending-sched-odd"]'));
  await until("its menu", () => $('[role="menu"]') !== null);
  assert.deepEqual([...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent), ["delete"]);
  await click($('[role="menuitem"]'));
  await until("the question", () => $('[role="dialog"]') !== null);
  await click([...document.querySelectorAll('[role="dialog"] button')].find((b) => /^delete$/.test(b.textContent ?? "")));
  await until("the row gone", () => $('[data-pending-schedule="sched-odd"]') === null);
  assert.equal(state.schedules.schedules.some((s) => s.id === "sched-odd"), false);
});

test("a state from a newer device never breaks the page", async (t) => {
  const { errors } = await open(t, "settings-schedules", {
    prepare: ({ schedules }) => {
      schedules.schedules[0] = { ...schedules.schedules[0]!, state: "sleeping" as never };
      schedules.schedules[1] = { ...schedules.schedules[1]!, trigger: { every: 5 } as never };
      schedules.unsupported = [{ id: "sched-bare", name: "", reason: "not known here" } as never];
    },
  });
  await listed();
  assert.ok($(`${row("sched-daily-digest")}[data-schedule-unreadable]`));
  assert.ok($(`${row("sched-standup-note")}[data-schedule-unreadable]`));
  assert.match(text(row("sched-bare")), /unnamed task.*not known here/);
  assert.deepEqual(errors, []);
});

test("finished tasks are folded away, with no switch, and still open to their runs", async (t) => {
  await open(t, "settings-schedules");
  await listed();
  const fold = $("[data-finished-schedules] > button")!;
  assert.equal(fold.getAttribute("aria-expanded"), "false");
  assert.match(fold.textContent ?? "", /finished tasks\s*2/);
  const box = document.getElementById(fold.getAttribute("aria-controls")!)!;
  assert.equal(box.hidden, true);
  await click(fold);
  assert.equal(box.hidden, false);
  assert.equal(text(`${row("sched-once-done")} [data-schedule-next]`), "finished");
  assert.equal(text(`${row("sched-trial-ended")} [data-schedule-next]`), "ended");
  assert.equal(box.querySelector('[role="switch"]'), null);
});

test("runs are asked for when a row opens, ten at a time, each with its way into the session", async (t) => {
  const { asked } = await open(t, "settings-schedules");
  await listed();
  const runs = "GET /api/schedules/sched-daily-digest/runs";
  assert.equal(asked.includes(runs), false, "a closed row asks for none");
  await expand("sched-daily-digest");
  await until("the runs", () => document.querySelectorAll("[data-schedule-run]").length === 10);
  await click(button('[data-schedule-details="sched-daily-digest"]', /show earlier runs/));
  await until("the rest", () => document.querySelectorAll("[data-schedule-run]").length === 14);
  assert.equal(button('[data-schedule-details="sched-daily-digest"]', /show earlier runs/), undefined, "a short page is the last");

  const link = $('[data-schedule-run="run-sched-daily-digest-14"] a')!;
  assert.equal(link.textContent, "open session");
  assert.match(link.getAttribute("href") ?? "", /\/sessions\/claude\/sess-checkout-retry$/);
  assert.equal($('[data-schedule-run="run-sched-daily-digest-12"] a'), null, "a run that started none has nowhere to go");

  await expand("sched-standup-note");
  await until("its runs", () => $('[data-schedule-run="run-sched-standup-note-3"]') !== null);
  assert.equal(text('[data-schedule-run="run-sched-standup-note-3"] a'), "open target session");
  assert.doesNotMatch(text('[data-schedule-details="sched-standup-note"]'), /took|running|first turn/, "a message has no end to tell of");
});

test("how to change the mode stands by the last run auto mode could not check, while the task still runs in it", async (t) => {
  const id = "sched-changelog-draft";
  const hints = () => [...document.querySelectorAll("[data-run-hint]")].map((hint) => hint.closest("[data-schedule-run]")?.getAttribute("data-schedule-run"));
  const reason = /^.*Some actions did not run: auto mode's safety check was unavailable\. This account or gateway may not support it\./;
  await t.test("the last run alone", async (t) => {
    await open(t, "settings-schedules");
    await listed();
    await expand(id);
    await until("its runs", () => document.querySelectorAll("[data-schedule-run]").length === 2);
    assert.deepEqual(hints(), [`run-${id}-2`]);
    for (const n of [1, 2]) assert.match(text(`[data-schedule-run="run-${id}-${n}"]`), reason);
    assert.doesNotMatch(text(`[data-schedule-details="${id}"]`), /Set the task's or session's/, "the page's own advice, not the server's too");
    assert.ok(button("[data-run-hint]", /^edit task$/));
  });
  await t.test("beside what else the run failed on", async (t) => {
    await open(t, "settings-schedules", {
      prepare: (state) => {
        const schedule = state.schedules.schedules.find((one) => one?.id === id)!;
        const last = state.scheduleRuns.get(id)![0]!;
        last.error = `API Error: Connection error.\n${last.error}`;
        schedule.lastRun = last;
      },
    });
    await listed();
    await expand(id);
    await until("its runs", () => document.querySelectorAll("[data-schedule-run]").length === 2);
    const said = text(`[data-schedule-run="run-${id}-2"]`);
    assert.match(said, /API Error: Connection error\. ?Some actions did not run: auto mode's/);
    assert.doesNotMatch(said, /U\+000A/);
    assert.deepEqual(hints(), [`run-${id}-2`]);
  });
  for (const [name, change] of [
    ["changed since", (schedule: Schedule) => void ((schedule.action as { permission?: string }).permission = "acceptEdits")],
    ["over", (schedule: Schedule) => void (schedule.state = "completed")],
  ] as const) {
    await t.test(name, async (t) => {
      await open(t, "settings-schedules", {
        prepare: (state) => change(state.schedules.schedules.find((one) => one?.id === id) as Schedule),
      });
      await listed();
      if (name === "over") await click(button('[data-schedules-page="list"]', /finished/i) ?? $("[data-finished-schedules] button"));
      await until("the task", () => $(`${row(id)} button[aria-expanded]`) !== null);
      await expand(id);
      await until("its runs", () => document.querySelectorAll("[data-schedule-run]").length === 2);
      assert.deepEqual(hints(), []);
      assert.match(text(`[data-schedule-run="run-${id}-2"]`), reason, "why it failed is still there");
    });
  }
});

test("a phone shows five runs first, and turning it does not start them over", async (t) => {
  const wide = window.matchMedia;
  let phone = true;
  const heard = new Set<() => void>();
  window.matchMedia = ((media: string) => ({
    media,
    get matches() {
      return media === "(max-width: 767px)" && phone;
    },
    addEventListener: (_: string, listener: () => void) => void heard.add(listener),
    removeEventListener: (_: string, listener: () => void) => void heard.delete(listener),
  })) as unknown as typeof window.matchMedia;
  t.after(() => {
    window.matchMedia = wide;
  });
  await open(t, "settings-schedules");
  await listed();
  await expand("sched-daily-digest");
  const runs = () => document.querySelectorAll("[data-schedule-run]").length;
  await until("five runs", () => runs() === 5);
  await click(button('[data-schedule-details="sched-daily-digest"]', /show earlier runs/));
  await until("five more", () => runs() === 10);
  await act(async () => {
    phone = false;
    for (const listener of heard) listener();
    await sleep(20);
  });
  assert.equal(runs(), 10);
});

test("runs that cannot be had say why, and are asked for again", async (t) => {
  const { answers } = await open(t, "settings-schedules");
  await listed();
  const runs = "GET /api/schedules/sched-daily-digest/runs";
  answers.set(runs, () => Response.json({ error: "the store is locked" }, { status: 500 }));
  await expand("sched-daily-digest");
  await until("the reason", () => /the store is locked/.test(text('[data-schedule-details="sched-daily-digest"] [role="alert"]')));
  answers.delete(runs);
  await click(button('[data-schedule-details="sched-daily-digest"]', /^retry$/));
  await until("the runs", () => $("[data-schedule-run]") !== null);
});

test("the switch changes only that, shows at once, and gives the reason when it is refused", async (t) => {
  const { answers, asked, state } = await open(t, "settings-schedules");
  await listed();
  const toggle = () => $(`${row("sched-daily-digest")} [role="switch"]`)!;
  assert.equal(toggle().getAttribute("aria-checked"), "true");
  await click(toggle());
  await until("switched off", () => toggle().getAttribute("aria-checked") === "false" && !toggle().hasAttribute("aria-disabled"));
  assert.equal(text(`${row("sched-daily-digest")} [data-schedule-next]`), "paused");
  assert.equal(state.schedules.schedules.find((s) => s.id === "sched-daily-digest")!.state, "paused");
  assert.equal(asked.filter((name) => name.startsWith("PATCH")).length, 1);

  answers.set("PATCH /api/schedules/sched-daily-digest", () => Response.json({ error: "limited_device" }, { status: 403 }));
  await click(toggle());
  await until("the refusal", () => $(`${row("sched-daily-digest")} [role="alert"]`) !== null);
  assert.match(text(`${row("sched-daily-digest")} [role="alert"]`), /do not have permission to change schedules.*limited device/i);
  assert.equal(toggle().getAttribute("aria-checked"), "false", "back to how it is");
});

test("a one-time task whose time has passed cannot be switched on", async (t) => {
  const { asked } = await open(t, "settings-schedules", {
    prepare: ({ schedules }) => {
      const at = schedules.schedules.findIndex((s) => s.id === "sched-once-cleanup");
      schedules.schedules[at] = {
        ...schedules.schedules[at]!,
        state: "paused",
        nextRunAt: null,
        trigger: { at: new Date(Date.now() - 60_000).toISOString() },
      };
    },
  });
  await listed();
  const toggle = $(`${row("sched-once-cleanup")} [role="switch"]`)!;
  assert.equal(toggle.getAttribute("aria-disabled"), "true");
  assert.equal(text(`${row("sched-once-cleanup")} [data-schedule-next]`), "paused; its time has passed");
  await click(toggle);
  assert.equal(asked.some((name) => name.startsWith("PATCH")), false);
  assert.equal(toggle.getAttribute("aria-label"), "its time has passed, so there is nothing to switch on");
});

for (const [what, status, request, attempt] of [
  ["switching", 404, "PATCH", () => click($(`${row("sched-daily-digest")} [role="switch"]`))],
  ["switching", 409, "PATCH", () => click($(`${row("sched-daily-digest")} [role="switch"]`))],
  ["running now", 404, "POST", () => choose("sched-daily-digest", "run")],
  ["running now", 409, "POST", () => choose("sched-daily-digest", "run")],
  [
    "deleting",
    404,
    "DELETE",
    async () => {
      await choose("sched-daily-digest", "delete");
      await until("the question", () => $('[role="dialog"]') !== null);
      await click(button('[role="dialog"]', /^delete$/));
    },
  ],
] as const) {
  test(`${what} a task that changed elsewhere (${status}) says so and shows it as it is now`, async (t) => {
    const { answers, asked, state } = await open(t, "settings-schedules");
    await listed();
    const path = `/api/schedules/sched-daily-digest${request === "POST" ? "/run" : ""}`;
    answers.set(`${request} ${path}`, () => Response.json({ error: "it changed elsewhere" }, { status }));
    const daily = state.schedules.schedules.find((s) => s.id === "sched-daily-digest")!;
    daily.name = "Renamed elsewhere";
    const reads = () => asked.filter((name) => name === "GET /api/schedules").length;
    const before = reads();
    await attempt();
    await until("the reason", () => rowErrors("sched-daily-digest").length === 1);
    await until("the list as it is now", () => text(row("sched-daily-digest")).includes("Renamed elsewhere"));
    assert.equal(reads(), before + 1);
  });
}

test("two things that fail for the same reason say it once", async (t) => {
  const { answers } = await open(t, "settings-schedules");
  await listed();
  const offline = () => Response.json({ error: "machine_offline" }, { status: 503 });
  answers.set("PATCH /api/schedules/sched-daily-digest", offline);
  answers.set("POST /api/schedules/sched-daily-digest/run", offline);
  await click($(`${row("sched-daily-digest")} [role="switch"]`));
  await until("the first", () => rowErrors("sched-daily-digest").length === 1);
  await choose("sched-daily-digest", "run");
  await until("the second answer", () => $('[data-schedule-details="sched-daily-digest"]') !== null);
  await act(() => sleep(50));
  assert.equal(rowErrors("sched-daily-digest").length, 1);
});

test("run now opens the runs with the new one first, from the menu and from beside them", async (t) => {
  const { asked, answers } = await open(t, "settings-schedules");
  await listed();
  await choose("sched-paused-docs", "run");
  await until("the new run", () => $('[data-schedule-details="sched-paused-docs"] [data-schedule-run]') !== null);
  assert.match(text('[data-schedule-details="sched-paused-docs"] [data-schedule-run]'), /by hand/);
  assert.equal(asked.filter((name) => name === "POST /api/schedules/sched-paused-docs/run").length, 1);

  await click($('[data-schedule-details="sched-paused-docs"] [data-schedule-run-now]'));
  await until("a second", () => document.querySelectorAll('[data-schedule-details="sched-paused-docs"] [data-schedule-run]').length === 2);

  answers.set("POST /api/schedules/sched-paused-docs/run", () => Response.json({ error: "machine_offline" }, { status: 503 }));
  await click($('[data-schedule-details="sched-paused-docs"] [data-schedule-run-now]'));
  await until("the reason", () => /this device is offline/.test(text(`${row("sched-paused-docs")} [role="alert"]`)));
});

test("delete asks first, names the task with its hidden characters, and leaves the keyboard on the page", async (t) => {
  const { asked, state } = await open(t, "settings-schedules", {
    prepare: ({ schedules }) => {
      schedules.schedules[0] = { ...schedules.schedules[0]!, name: "Daily\u202Echeck" };
    },
  });
  await listed();
  const deletes = () => asked.filter((name) => name.startsWith("DELETE")).length;
  await choose("sched-daily-digest", "delete");
  const dialog = '[role="dialog"]';
  const answer = (label: RegExp) => [...document.querySelectorAll(`${dialog} button`)].find((b) => label.test(b.textContent ?? ""));
  await until("the question", () => $(dialog) !== null);
  assert.match(text(dialog), /Daily\[U\+202E\]check/);
  assert.match(text(dialog), /Delete this task and its run records\? The sessions it started are kept\./);
  await click(answer(/^cancel$/));
  await until("the question gone", () => $(dialog) === null);
  assert.equal(deletes(), 0);

  await choose("sched-daily-digest", "delete");
  await until("the question again", () => $(dialog) !== null);
  await click(answer(/^delete$/));
  await until("the row gone", () => $(row("sched-daily-digest")) === null);
  assert.equal(deletes(), 1);
  assert.equal(state.schedules.schedules.some((s) => s.id === "sched-daily-digest"), false);
  await until("the focus", () => document.activeElement === $("[data-schedule-new]"));
});

test("a task is changed or done again from its menu, and one that is over only done again", async (t) => {
  await open(t, "settings-schedules");
  await listed();
  await click($("[data-finished-schedules] > button"));
  const offers = async (id: string) => {
    await click($(`[data-testid="actions-schedule-${id}"]`));
    await until("its menu", () => $('[role="menu"]') !== null);
    const items = [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent);
    await click($(`[data-testid="actions-schedule-${id}"]`));
    await until("its menu gone", () => $('[role="menu"]') === null);
    return items;
  };
  const all = ["run now", "edit", "duplicate", "delete"];
  assert.deepEqual(await offers("sched-daily-digest"), all);
  assert.deepEqual(await offers("sched-once-cleanup"), all, "a one-time task");
  assert.deepEqual(await offers("sched-build-runner"), all, "an ACP agent");
  assert.deepEqual(await offers("sched-standup-note"), all, "a message");
  const over = $("[data-finished-schedules] [data-schedule]")!.getAttribute("data-schedule")!;
  assert.deepEqual(await offers(over), ["run now", "duplicate", "delete"], "one that is over");

  await choose("sched-daily-digest", "edit");
  await until("the form", () => $("[data-schedule-editor=edit]") !== null);
  assert.equal($("[data-schedules-page]"), null, "on a page of its own");
});

test("a refresh that fails keeps the list and says so; a refusal shows nothing of it", async (t) => {
  const { answers, refetch } = await open(t, "settings-schedules");
  await listed();
  answers.set("GET /api/schedules", () => Response.json({ error: "the schedules could not be read" }, { status: 500 }));
  await refetch();
  await until("the notice", () => $("[data-schedules-stale]") !== null);
  assert.match(text("[data-schedules-stale]"), /the schedules could not be read/);
  assert.ok($(row("sched-daily-digest")), "the last list stays");
  answers.delete("GET /api/schedules");
  await click(button("[data-schedules-stale]", /retry/));
  await until("the notice gone", () => $("[data-schedules-stale]") === null);

  answers.set("GET /api/schedules", () => Response.json({ error: "limited_device" }, { status: 403 }));
  await refetch();
  await until("the refusal", () => $('[data-schedules-page="forbidden"]') !== null);
  assert.match(text("[data-schedules-page]"), /do not have permission to see schedules/);
  assert.equal($(row("sched-daily-digest")), null);
  assert.equal(button("[data-schedules-page]", /retry/), undefined, "asking again would not help");
});

for (const [name, answer] of [
  ["an error", () => Response.json({ error: "the schedules could not be read" }, { status: 500 })],
  ["no answer", () => Promise.reject(new TypeError("Failed to fetch"))],
] as const) {
  test(`a list that was refused stays away when the next refresh brings ${name}`, async (t) => {
    const { answers, refetch } = await open(t, "settings-schedules");
    await listed();
    answers.set("GET /api/schedules", () => Response.json({ error: "limited_device" }, { status: 403 }));
    await refetch();
    await until("the refusal", () => $('[data-schedules-page="forbidden"]') !== null);
    assert.equal($("[data-schedule-new]"), null, "no way into the form for what may not be seen");
    answers.set("GET /api/schedules", answer);
    await refetch();
    await until("the failure", () => $('[data-schedules-page="forbidden"]') === null);
    assert.equal($('[data-schedules-page="list"]'), null);
    assert.equal(document.querySelectorAll("[data-schedule]").length, 0);
    assert.equal($("[data-schedule-new]"), null);
    answers.delete("GET /api/schedules");
    await refetch();
    await listed();
  });
}

test("another device is another page: nothing of the last one's list stays, nor of a form begun there", async (t) => {
  const { goTo } = await open(t, "settings-schedules");
  await listed();
  await goTo("d-kitchen", () => Response.json({ error: "the schedules could not be read" }, { status: 500 }));
  await until("the other device's answer", () => $('[data-schedules-page="error"]') !== null);
  assert.equal(document.querySelectorAll("[data-schedule]").length, 0);

  const prompt = () => $<HTMLTextAreaElement>("[data-schedule-editor=new] [data-composer] textarea");
  await goTo("d-attic", () => Response.json({ schedules: [], total: 0 }));
  await listed();
  await click($("[data-schedule-new]"));
  await until("the form", () => prompt() !== null);
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!.call(prompt(), "For the attic only.");
    prompt()!.dispatchEvent(new window.Event("input", { bubbles: true }));
    await sleep(20);
  });
  assert.equal(prompt()?.value, "For the attic only.");
  await goTo("d-porch", () => Response.json({ schedules: [], total: 0 }));
  await until("the form, for this one", () => prompt()?.value === "");
});

test("a device that fails from the start says why, offers a retry, and does not fall back to the old list", async (t) => {
  const { state } = await open(t, "settings-schedules-error");
  await until("the reason", () => $('[data-schedules-page="error"]') !== null);
  assert.equal($("[data-scheduled-tasks-list]"), null);
  assert.equal($("[data-schedule-new]"), null);
  state.schedulesRoute = undefined;
  await click(button("[data-schedules-page]", /retry/));
  await listed();
});

test("an empty list says so and offers the first task", async (t) => {
  await open(t, "settings-schedules-empty");
  await listed();
  assert.match(text('[data-list-state="empty"]'), /no scheduled tasks yet/);
  assert.equal($("[data-schedule-count]"), null);
  assert.equal(text("[data-schedule-clock]"), "Recurring times are this device's.");
  assert.ok($("[data-schedule-new]"));
});

/**
 * Next to the date line one task alone leaves two zones a day apart, and the
 * page says nothing: these tests are in Berlin. After midday, a daily task's next
 * run is less than a day off however they move it; no clock changes that week.
 */
function afternoonInBerlin(t: TestContext) {
  const zone = process.env.TZ;
  process.env.TZ = "Europe/Berlin";
  t.after(() => {
    if (zone === undefined) delete process.env.TZ;
    else process.env.TZ = zone;
  });
  t.mock.timers.enable({ apis: ["Date"], now: Date.parse("2027-01-20T11:30:00.000Z") });
}

test("the page says whose clock it is, and how far off only when that is certain", async (t) => {
  afternoonInBerlin(t);
  const { state, refetch } = await open(t, "settings-schedules");
  await listed();
  assert.equal(text("[data-schedule-clock]"), "Recurring times are this device's.", "the same clock: nothing more to say");
  const daily = state.schedules.schedules.find((s) => s.id === "sched-daily-digest")!;
  const only = (hours: number) => {
    state.schedules = {
      schedules: [{ ...daily, nextRunAt: new Date(Date.parse(daily.nextRunAt!) - hours * 3_600_000).toISOString() }],
      total: 1,
      unsupported: [],
    };
  };
  only(3);
  await refetch();
  await until("ahead", () => /Its clock is 3 h ahead of yours\./.test(text("[data-schedule-clock]")));
  only(-2.5);
  await refetch();
  await until("behind", () => /Its clock is 2 h 30 min behind yours\./.test(text("[data-schedule-clock]")));
  assert.match(text("[data-schedule-clock]"), /yours\. One-time tasks, next runs and run records are in your time\.$/);
  // One run far off, at an hour no clock here will show: how far apart they are now is anyone's guess.
  state.schedules = {
    schedules: [{ ...daily, trigger: { cron: "0 9 1 7 *" }, nextRunAt: "2027-07-01T15:00:00.000Z" }],
    total: 1,
    unsupported: [],
  };
  await refetch();
  await until("not known", () => $('[data-schedule-clock="unknown"]') !== null);
  assert.equal(
    text("[data-schedule-clock]"),
    "Recurring times are this device's. One-time tasks, next runs and run records are in your time.",
  );
});

test("a device three hours behind, with every kind of task: the difference, and whose clock the rest is on", async (t) => {
  afternoonInBerlin(t);
  await open(t, "settings-schedules-other-clock");
  await listed();
  assert.equal(
    text("[data-schedule-clock]"),
    "Recurring times are this device's. Its clock is 3 h behind yours. One-time tasks, next runs and run records are in your time.",
  );
  assert.equal(text(`${row("sched-daily-digest")} [data-schedule-next]`), "tomorrow 12:00", "nine o'clock there");

  const { zhCN } = await import("../src/i18n/zh-CN.js");
  harness.i18next.addResourceBundle("zh-CN", "translation", zhCN);
  t.after(() => harness.i18next.changeLanguage("en"));
  await act(() => harness.i18next.changeLanguage("zh-CN"));
  assert.equal(text("[data-schedule-clock]"), "循环任务按这台设备的时间。它的时钟比你这里慢 3 小时。一次性任务、下次时间和运行记录按你这里的时间。");
});
