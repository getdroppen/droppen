// Live DOM tests for permission picker dual-state, save rollback + error bar,
// and PermissionPendingBar Apply-now loading / applied / localized 409 / race-safe retry / timeout.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true, localStorage: true });
globalThis.AbortController = window.AbortController;
globalThis.AbortSignal = window.AbortSignal;

const { act } = await import("react");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { useComposerChoice } = await import("../src/features/sessions/composer-controls.js");
const { ComposerPermissionChip } = await import("../src/features/sessions/permission-chip.js");
const { PermissionPendingBar, permissionApplyTiming, resetPermissionApplyStore } = await import(
  "../src/features/sessions/permission-pending-bar.js"
);
const { mq } = await import("../src/lib/machines/query.js");

type Transport = import("../src/lib/transport/index.js").Transport;
type PermissionResident = import("../src/features/sessions/permission-status.js").PermissionResident;

const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function press(el: Element) {
  await act(async () => {
    el.dispatchEvent(new window.PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new window.MouseEvent("mousedown", { bubbles: true, cancelable: true, button: 0 }));
    await sleep(20);
  });
  await act(async () => {
    el.dispatchEvent(new window.PointerEvent("pointerup", { bubbles: true, cancelable: true, pointerType: "mouse", button: 0 }));
    el.dispatchEvent(new window.MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }));
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
    await sleep(20);
  });
}

function HarnessView({
  source = "claude",
  id = "s-1",
  resident,
  hasPendingApproval = false,
  onChanged = () => undefined,
}: {
  source?: "claude" | "codex" | "agy";
  id?: string;
  resident: PermissionResident | null;
  hasPendingApproval?: boolean;
  onChanged?: () => void;
}) {
  const choice = useComposerChoice(source, id, null, null, null, null, resident?.turbo ?? null, resident?.phase ?? null);
  return (
    <>
      <PermissionPendingBar
        source={source}
        id={id}
        choice={choice}
        resident={resident}
        hasPendingApproval={hasPendingApproval}
        onChanged={onChanged}
      />
      <ComposerPermissionChip
        source={source}
        choice={choice}
        resident={resident}
        hasPendingApproval={hasPendingApproval}
      />
      <ConfirmHost />
    </>
  );
}

test("saving a permission pick shows a loading dot and rolls back cleanly with a clear revert message on failure", async (t) => {
  let resolvePut!: (res: Response) => void;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "PUT" && url.pathname === "/api/composer-prefs/claude/s-rollback") {
        return new Promise<Response>((resolve) => {
          resolvePut = resolve;
        });
      }
      if (url.pathname === "/api/composer-prefs") {
        return Response.json({
          defaults: { claude: { permission: "acceptEdits" } },
          sessions: { "claude/s-rollback": { permission: "acceptEdits" } },
        });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({}, { status: 404 });
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const resident: PermissionResident = {
    phase: "idle",
    permissionMode: "acceptEdits",
    background: 0,
    scheduled: 0,
    asking: false,
    awaitingBackground: false,
  };
  const page = await harness.mountTree(<HarnessView id="s-rollback" resident={resident} />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "acceptEdits" } },
        sessions: { "claude/s-rollback": { permission: "acceptEdits" } },
      }),
  });
  t.after(() => page.unmount());

  const trigger = () => document.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  await until("permission trigger", () => trigger()?.textContent === "acceptEdits");
  assert.equal(document.querySelector("[data-permission-pending-dot]"), null, "no pending dot initially");
  assert.equal(document.querySelector("[data-permission-pending-bar]"), null, "no pending bar initially");

  // Open dropdown and pick "plan".
  await press(trigger()!);
  await until("options visible", () => document.querySelectorAll('[role="option"]').length > 0);
  const planOption = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => o.textContent?.includes("plan"));
  assert.ok(planOption, "plan option exists");

  await press(planOption);

  // While PUT is in flight: optimistic pick + saving live dot.
  await until("saving dot visible while PUT is in flight", () => document.querySelector("[data-permission-saving-dot]") !== null);
  assert.equal(trigger()?.textContent, "plan");

  // Reject PUT: picker must roll back to acceptEdits, drop pending dot/bar, and name the reverted mode.
  await act(async () => {
    resolvePut(Response.json({ error: "disk full" }, { status: 500 }));
    await sleep(40);
  });

  await until("picker rolled back to original value", () => trigger()?.textContent === "acceptEdits");
  assert.equal(document.querySelector("[data-permission-pending-dot]"), null, "no pending dot after rollback");
  assert.equal(document.querySelector("[data-permission-pending-bar]"), null, "no pending bar after rollback");
  const errBar = document.querySelector("[data-permission-save-error]");
  assert.ok(errBar, "save error bar shown");
  assert.match(errBar.textContent ?? "", /Could not save permission, reverted to acceptEdits: disk full/);
});

test("Apply now transitions through 409 race fallback, safe retry (no duplicate POST), timeout, applied, and auto-dismiss", async (t) => {
  const prevTimeout = permissionApplyTiming.timeoutMs;
  const prevDismiss = permissionApplyTiming.appliedDismissMs;
  permissionApplyTiming.timeoutMs = 80;
  permissionApplyTiming.appliedDismissMs = 80;
  t.after(() => {
    permissionApplyTiming.timeoutMs = prevTimeout;
    permissionApplyTiming.appliedDismissMs = prevDismiss;
    resetPermissionApplyStore();
  });

  let mode: "fail-race" | "fail-working" | "hang" = "fail-race";
  let refreshCount = 0;
  let applyCalls = 0;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname === "/api/sessions/claude/s-apply/settings/apply") {
        applyCalls += 1;
        if (mode === "fail-race" || mode === "fail-working") {
          return Response.json(
            { error: "a turn is running; the new settings apply once it ends, or stop it first" },
            { status: 409 },
          );
        }
        return new Promise<Response>(() => undefined);
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  let setResident!: (r: PermissionResident | null) => void;
  function Stateful() {
    const [res, setRes] = React.useState<PermissionResident | null>({
      phase: "idle",
      permissionMode: "acceptEdits",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    });
    setResident = setRes;
    return <HarnessView id="s-apply" resident={res} onChanged={() => { refreshCount += 1; }} />;
  }

  const page = await harness.mountTree(<Stateful />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "plan" } },
        sessions: { "claude/s-apply": { permission: "plan" } },
      }),
  });
  t.after(() => page.unmount());

  const applyBtn = () => document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");
  await until("pending bar with Apply now button", () => applyBtn() !== null);
  assert.ok(document.querySelector("[data-permission-pending-dot]"), "trigger has pending dot");

  // 1. 409 when refreshed state is already idle (race): shows clear retryable message.
  await act(async () => void click(applyBtn()!));
  await until("failed state", () => bar()?.getAttribute("data-apply-state") === "failed");
  assert.match(bar()!.textContent ?? "", /Apply failed: Could not apply just now; you can retry now\./);
  assert.equal(applyBtn()?.disabled, false, "retry button stays enabled");

  // If the refreshed state updates to working, the same 409 switches to the localized turn-running message.
  await act(async () =>
    setResident({
      phase: "working",
      permissionMode: "acceptEdits",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    }),
  );
  assert.match(bar()!.textContent ?? "", /Turn in progress: takes effect on the next message after this turn ends/);
  assert.equal(applyBtn()?.disabled, true, "retry button disabled while turn runs");

  // Return to idle and double-click Retry rapidly: must send only ONE apply request, then time out.
  await act(async () =>
    setResident({
      phase: "idle",
      permissionMode: "acceptEdits",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    }),
  );
  mode = "hang";
  const beforeRefresh = refreshCount;
  await act(async () => {
    click(applyBtn()!);
    click(applyBtn()!);
  });
  await until("timed-out state", () => bar()?.getAttribute("data-apply-state") === "timed-out");
  assert.match(bar()!.textContent ?? "", /Still applying/);
  assert.equal(applyBtn()?.disabled, true, "button remains disabled after timeout");
  assert.ok(refreshCount > beforeRefresh, "session state re-read on timeout");
  assert.equal(applyCalls, 2, "double-click on retry fired only one apply POST");

  // 3. When resident subsequently exits, transitions to Applied and auto-dismisses.
  await act(async () => setResident(null));
  await until("applied state", () => bar()?.getAttribute("data-apply-state") === "applied");
  assert.match(bar()!.textContent ?? "", /Applied/);
  await until("applied banner auto-dismissed", () => bar() === null);
});

test("failed apply banner clears once permissionMode converges on picked mode and late 409 after convergence is ignored", async (t) => {
  let mode: "immediate-409" | "delayed-409" = "immediate-409";
  let resolveDelayed!: (res: Response) => void;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname === "/api/sessions/claude/s-m2/settings/apply") {
        if (mode === "delayed-409") {
          return new Promise<Response>((resolve) => {
            resolveDelayed = resolve;
          });
        }
        return Response.json(
          { error: "a turn is running; the new settings apply once it ends, or stop it first" },
          { status: 409 },
        );
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);
  t.after(() => resetPermissionApplyStore());

  let setResident!: (r: PermissionResident | null) => void;
  function Stateful() {
    const [res, setRes] = React.useState<PermissionResident | null>({
      phase: "idle",
      permissionMode: "acceptEdits",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    });
    setResident = setRes;
    return <HarnessView id="s-m2" resident={res} />;
  }

  const page = await harness.mountTree(<Stateful />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "plan" } },
        sessions: { "claude/s-m2": { permission: "plan" } },
      }),
  });
  t.after(() => page.unmount());

  const applyBtn = () => document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");
  await until("pending bar ready", () => applyBtn() !== null);

  // 1. After 409, a turn starts and restarts the process in "plan" mode -> failed banner disappears completely.
  await act(async () => void click(applyBtn()!));
  await until("failed state shown", () => bar()?.getAttribute("data-apply-state") === "failed");

  await act(async () =>
    setResident({
      phase: "working",
      permissionMode: "plan",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    }),
  );
  await until("failed banner cleared when new process runs picked mode", () => bar() === null);

  // 2. Variant: while apply is in flight, process converges to "plan" -> shows Applied; a late 409 must NOT turn it into failed.
  await act(async () =>
    setResident({
      phase: "idle",
      permissionMode: "acceptEdits",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    }),
  );
  await until("pending bar restored", () => applyBtn() !== null);
  mode = "delayed-409";
  await act(async () => void click(applyBtn()!));
  await until("applying shown", () => bar()?.getAttribute("data-apply-state") === "applying");

  await act(async () =>
    setResident({
      phase: "working",
      permissionMode: "plan",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    }),
  );
  await until("converged to applied", () => bar()?.getAttribute("data-apply-state") === "applied");

  await act(async () => {
    resolveDelayed(
      Response.json(
        { error: "a turn is running; the new settings apply once it ends, or stop it first" },
        { status: 409 },
      ),
    );
    await sleep(30);
  });
  assert.equal(bar()?.getAttribute("data-apply-state"), "applied", "late 409 must not overwrite applied state");
});

test("visual timeout keeps apply request alive so a late 409 or 200 settles timed-out", async (t) => {
  const prevTimeout = permissionApplyTiming.timeoutMs;
  const prevReqTimeout = permissionApplyTiming.requestTimeoutMs;
  const prevDismiss = permissionApplyTiming.appliedDismissMs;
  permissionApplyTiming.timeoutMs = 50;
  permissionApplyTiming.requestTimeoutMs = 5_000;
  permissionApplyTiming.appliedDismissMs = 80;
  t.after(() => {
    permissionApplyTiming.timeoutMs = prevTimeout;
    permissionApplyTiming.requestTimeoutMs = prevReqTimeout;
    permissionApplyTiming.appliedDismissMs = prevDismiss;
    resetPermissionApplyStore();
  });

  const pendingReqs: Array<{ signal: AbortSignal; resolve: (res: Response) => void }> = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname === "/api/sessions/claude/s-l1/settings/apply") {
        return new Promise<Response>((resolve) => {
          pendingReqs.push({ signal: request.signal, resolve });
        });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  let setResident!: (r: PermissionResident | null) => void;
  function Stateful() {
    const [res, setRes] = React.useState<PermissionResident | null>({
      phase: "idle",
      permissionMode: "acceptEdits",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    });
    setResident = setRes;
    return <HarnessView id="s-l1" resident={res} />;
  }

  const page = await harness.mountTree(<Stateful />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "plan" } },
        sessions: { "claude/s-l1": { permission: "plan" } },
      }),
  });
  t.after(() => page.unmount());

  const applyBtn = () => document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");
  await until("pending bar ready", () => applyBtn() !== null);

  // 1. Visual timeout fires at 50ms, but the HTTP request is NOT aborted; a late 409 settles into failed.
  await act(async () => void click(applyBtn()!));
  await until("entered timed-out hint", () => bar()?.getAttribute("data-apply-state") === "timed-out");
  assert.equal(pendingReqs.length, 1);
  assert.equal(pendingReqs[0]!.signal.aborted, false, "apply request must stay open past visual timeout");

  await act(async () => {
    pendingReqs[0]!.resolve(
      Response.json(
        { error: "a turn is running; the new settings apply once it ends, or stop it first" },
        { status: 409 },
      ),
    );
    await sleep(30);
  });
  await until("late 409 moved timed-out to failed", () => bar()?.getAttribute("data-apply-state") === "failed");
  assert.equal(applyBtn()?.disabled, false, "Retry enabled after late 409");

  // 2. Retry times out visually again, then a late 200 + resident exit moves timed-out to applied and dismisses.
  await act(async () => void click(applyBtn()!));
  await until("re-entered timed-out hint", () => bar()?.getAttribute("data-apply-state") === "timed-out");
  assert.equal(pendingReqs.length, 2);
  assert.equal(pendingReqs[1]!.signal.aborted, false);

  await act(async () => {
    pendingReqs[1]!.resolve(Response.json({ applied: "retired" }));
    setResident(null);
    await sleep(30);
  });
  await until("late 200 settled into applied", () => bar()?.getAttribute("data-apply-state") === "applied");
  await until("applied auto-dismissed", () => bar() === null);
});

/** A device whose session `id` is in `acceptEdits`; each change waits there until the test answers it. */
function slowDevice(id: string) {
  const path = `/api/composer-prefs/claude/${id}`;
  const device = {
    /** What the device has. */
    permission: "acceptEdits",
    /** The changes it was asked for, in order. */
    asked: [] as string[],
    /** The changes it has not answered. */
    waiting: [] as { save: () => void; refuse: (reason: string, status?: number) => void }[],
    most: 0,
    /** Whether a change is saved as soon as it is asked for. */
    fast: false,
    prefs: () => ({
      defaults: { claude: { permission: device.permission } },
      sessions: { [`claude/${id}`]: { permission: device.permission } },
    }),
  };
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "PUT" && url.pathname === path) {
        const { permission } = (await request.json()) as { permission: string };
        device.asked.push(permission);
        if (device.fast) {
          device.permission = permission;
          return Response.json(device.prefs());
        }
        return new Promise<Response>((resolve) => {
          device.waiting.push({
            save: () => {
              device.permission = permission;
              resolve(Response.json(device.prefs()));
            },
            refuse: (reason, status = 500) => resolve(Response.json({ error: reason }, { status })),
          });
          device.most = Math.max(device.most, device.waiting.length);
        });
      }
      if (url.pathname === "/api/composer-prefs") return Response.json(device.prefs());
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({}, { status: 404 });
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);
  return device;
}

/** The menu of a session that is idle in `acceptEdits`. */
async function mountMenu(t: import("node:test").TestContext, id: string) {
  const resident: PermissionResident = {
    phase: "idle",
    permissionMode: "acceptEdits",
    background: 0,
    scheduled: 0,
    asking: false,
    awaitingBackground: false,
  };
  const page = await harness.mountTree(<HarnessView id={id} resident={resident} />, { withRouter: false, flushMs: 40 });
  t.after(() => page.unmount());
  const trigger = () => document.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  await until("the menu", () => trigger()?.textContent === "acceptEdits");
  return {
    shown: () => trigger()?.textContent,
    saving: () => document.querySelector("[data-permission-saving-dot]") !== null,
    error: () => document.querySelector("[data-permission-save-error]")?.textContent ?? null,
    async pick(name: string) {
      await press(trigger()!);
      await until("options open", () => document.querySelectorAll('[role="option"]').length > 0);
      const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => o.textContent?.includes(name));
      assert.ok(option, `option ${name} exists`);
      await press(option);
    },
  };
}

/** The device's answer to the change it was asked for first, and what the page does with it. */
async function answer(device: ReturnType<typeof slowDevice>, how: (change: ReturnType<typeof slowDevice>["waiting"][number]) => void) {
  await act(async () => {
    how(device.waiting.shift()!);
    await sleep(60);
  });
}

test("a pick made while another is on its way goes after it, and the first one's failure is not said to be the second's", async (t) => {
  const device = slowDevice("s-queue");
  const menu = await mountMenu(t, "s-queue");
  await menu.pick("plan");
  await until("plan on its way", () => menu.shown() === "plan" && device.asked.length === 1);
  await menu.pick("auto");
  await until("auto shown", () => menu.shown() === "auto");
  assert.deepEqual(device.asked, ["plan"], "one at a time");

  await answer(device, (change) => change.refuse("stale write failed"));
  await until("auto on its way", () => device.asked.length === 2);
  assert.deepEqual(device.asked, ["plan", "auto"]);
  assert.equal(menu.shown(), "auto");
  assert.ok(menu.saving());
  assert.equal(menu.error(), null);

  await answer(device, (change) => change.save());
  await until("saved", () => !menu.saving());
  assert.equal(menu.shown(), "auto");
  assert.equal(menu.error(), null);
  assert.equal(device.most, 1);
});

test("two picks that both fail leave the mode the device has", async (t) => {
  const device = slowDevice("s-both");
  const menu = await mountMenu(t, "s-both");
  await menu.pick("plan");
  await menu.pick("auto");
  await until("auto shown", () => menu.shown() === "auto");
  await answer(device, (change) => change.refuse("disk full"));
  await until("auto on its way", () => device.asked.length === 2);
  await answer(device, (change) => change.refuse("disk still full"));
  await until("the failure", () => menu.error() !== null);
  assert.equal(menu.shown(), "acceptEdits");
  assert.match(menu.error()!, /Could not save permission, reverted to acceptEdits: disk still full/);
  assert.equal(menu.saving(), false);
  assert.equal(device.most, 1);
});

test("a pick that fails after one that was saved goes back to the saved one", async (t) => {
  const device = slowDevice("s-second");
  const menu = await mountMenu(t, "s-second");
  await menu.pick("plan");
  await menu.pick("auto");
  await answer(device, (change) => change.save());
  await until("auto on its way", () => device.asked.length === 2);
  assert.equal(menu.shown(), "auto", "the pick on its way, not the one just saved");
  await answer(device, (change) => change.refuse("disk full"));
  await until("the failure", () => menu.error() !== null);
  assert.equal(menu.shown(), "plan");
  assert.match(menu.error()!, /reverted to plan: disk full/);
});

/** The session `id` shown in two places at once, and what each says of its mode. */
async function inTwoPlaces(t: import("node:test").TestContext, id: string) {
  const choices: ReturnType<typeof useComposerChoice>[] = [];
  /** Every failure either place has said, at any moment. */
  const said: string[] = [];
  function Place({ n }: { n: number }) {
    const choice = useComposerChoice("claude", id, null, null, null, null, null, "idle");
    choices[n] = choice;
    if (choice.permissionSaveError) said.push(choice.permissionSaveError);
    return null;
  }
  const page = await harness.mountTree(<><Place n={0} /><Place n={1} /></>, { withRouter: false, flushMs: 40 });
  t.after(() => page.unmount());
  const both = (active: string, saving: boolean) =>
    choices.every((one) => one.activePermission === active && one.permissionSaving === saving);
  await until("the mode", () => both("acceptEdits", false));
  return {
    page,
    both,
    said,
    errors: () => choices.map((one) => one.permissionSaveError),
    choose: (n: number, mode: string) => act(async () => choices[n]!.setPermission(mode)),
    putAway: (n: number) =>
      act(async () => {
        choices[n]!.clearPermissionSaveError();
        await sleep(20);
      }),
  };
}

test("a session shown twice says of a pick on its way the same in both places", async (t) => {
  const device = slowDevice("s-twice");
  const { page, both, errors, choose } = await inTwoPlaces(t, "s-twice");
  await choose(0, "plan");
  await until("plan in both", () => both("plan", true));
  await answer(device, (change) => change.refuse("disk full"));
  await until("back in both", () => both("acceptEdits", false));
  assert.deepEqual(errors(), ["disk full", null], "told where it was picked");

  await choose(1, "auto");
  await until("auto in both", () => both("auto", true));
  assert.deepEqual(errors(), [null, null], "nothing went back to auto");
  await choose(0, "auto");
  await answer(device, (change) => change.save());
  await until("saved in both", () => both("auto", false));
  assert.deepEqual(device.asked, ["plan", "auto"], "the same pick from the other place is that pick");
  assert.deepEqual(errors(), [null, null], "plan's failure is over, now that auto was picked");
  // What the page remembers of auto goes after a while; what it knows of plan stays gone.
  await act(async () => {
    const cache = page.queryClient.getMutationCache();
    for (const pick of cache.getAll()) cache.remove(pick);
    await sleep(40);
  });
  assert.deepEqual(errors(), [null, null]);
});

test("a pick that fails while a later one waits in another place is said in neither", async (t) => {
  const device = slowDevice("s-behind");
  const { both, errors, choose } = await inTwoPlaces(t, "s-behind");
  await choose(0, "plan");
  await until("plan in both", () => both("plan", true));
  await choose(1, "auto");
  await until("auto in both", () => both("auto", true));
  await answer(device, (change) => change.refuse("disk full"));
  await until("auto on its way", () => device.asked.length === 2);
  await answer(device, (change) => change.save());
  await until("saved in both", () => both("auto", false));
  await act(() => sleep(60));
  assert.deepEqual(errors(), [null, null]);
});

test("a failure is not said once more when the later pick is saved at once", async (t) => {
  const device = slowDevice("s-fast");
  const { both, errors, said, choose } = await inTwoPlaces(t, "s-fast");
  await choose(0, "plan");
  await answer(device, (change) => change.refuse("disk full"));
  await until("the failure", () => errors()[0] === "disk full");
  said.length = 0;
  device.fast = true;
  await choose(1, "auto");
  await until("saved in both", () => both("auto", false));
  assert.deepEqual(said, []);
});

test("a failure is not said of the session shown next in the same place", async (t) => {
  const device = slowDevice("s-here");
  let choice!: ReturnType<typeof useComposerChoice>;
  let show!: (id: string) => void;
  const said: (string | null)[] = [];
  function Place() {
    const [id, setId] = React.useState("s-here");
    show = setId;
    choice = useComposerChoice("claude", id, null, null, null, null, null, "idle");
    if (id === "s-there") said.push(choice.permissionSaveError);
    return null;
  }
  const page = await harness.mountTree(<Place />, { withRouter: false, flushMs: 40 });
  t.after(() => page.unmount());
  await act(async () => choice.setPermission("plan"));
  await until("plan on its way", () => device.asked.length === 1);
  await answer(device, (change) => change.refuse("disk full"));
  await until("the failure", () => choice.permissionSaveError === "disk full");
  await act(async () => {
    show("s-there");
    await sleep(40);
  });
  assert.ok(said.length > 0);
  assert.deepEqual(said.filter(Boolean), []);
});

test("the last pick's failure is said where it was made, until it is put away", async (t) => {
  const device = slowDevice("s-last");
  const { both, errors, choose, putAway } = await inTwoPlaces(t, "s-last");
  await choose(0, "plan");
  await choose(1, "auto");
  await answer(device, (change) => change.save());
  await until("auto on its way", () => device.asked.length === 2);
  await answer(device, (change) => change.refuse("disk full"));
  await until("back to plan in both", () => both("plan", false));
  assert.deepEqual(errors(), [null, "disk full"]);
  await putAway(1);
  assert.deepEqual(errors(), [null, null]);
});

test("the mode another device chose meanwhile is what a failed pick goes back to", async (t) => {
  const device = slowDevice("s-elsewhere");
  const menu = await mountMenu(t, "s-elsewhere");
  await menu.pick("auto");
  await until("auto on its way", () => device.asked.length === 1);
  device.permission = "plan";
  await answer(device, (change) => change.refuse("disk full"));
  await until("the failure", () => menu.error() !== null);
  assert.equal(menu.shown(), "plan");
  assert.match(menu.error()!, /reverted to plan: disk full/);
});

test("a 404 for a pick in the menu is told in the device's words", async (t) => {
  const device = slowDevice("s-words");
  const menu = await mountMenu(t, "s-words");
  await menu.pick("auto");
  await until("auto on its way", () => device.asked.length === 1);
  await answer(device, (change) => change.refuse("no such agent", 404));
  await until("the failure", () => menu.error() !== null);
  assert.match(menu.error()!, /reverted to acceptEdits: no such agent/);
});

test("a pick the device made, its answer lost on the way, is not said to have failed", async (t) => {
  const device = slowDevice("s-lost");
  const menu = await mountMenu(t, "s-lost");
  await menu.pick("auto");
  await until("auto on its way", () => device.asked.length === 1);
  device.permission = "auto";
  await answer(device, (change) => change.refuse("the connection was lost"));
  await until("over", () => !menu.saving());
  assert.equal(menu.shown(), "auto");
  assert.equal(menu.error(), null);
});

test("hanging apply request hits request timeout cap and enters retryable failed state with localized reason", async (t) => {
  const prevTimeout = permissionApplyTiming.timeoutMs;
  const prevReqTimeout = permissionApplyTiming.requestTimeoutMs;
  const prevDismiss = permissionApplyTiming.appliedDismissMs;
  permissionApplyTiming.timeoutMs = 40;
  permissionApplyTiming.requestTimeoutMs = 120;
  permissionApplyTiming.appliedDismissMs = 80;
  t.after(() => {
    permissionApplyTiming.timeoutMs = prevTimeout;
    permissionApplyTiming.requestTimeoutMs = prevReqTimeout;
    permissionApplyTiming.appliedDismissMs = prevDismiss;
    resetPermissionApplyStore();
  });

  let applyCalls = 0;
  let lastSignal: AbortSignal | null = null;
  let mode: "hang" | "network-error" | "succeed" = "hang";
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname === "/api/sessions/claude/s-cap/settings/apply") {
        applyCalls += 1;
        lastSignal = request.signal;
        if (mode === "hang") return new Promise<Response>(() => undefined);
        if (mode === "network-error") throw new TypeError("Failed to fetch");
        return Response.json({ applied: "notNeeded" });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const resident: PermissionResident = {
    phase: "idle",
    permissionMode: "acceptEdits",
    background: 0,
    scheduled: 0,
    asking: false,
    awaitingBackground: false,
  };
  const page = await harness.mountTree(<HarnessView id="s-cap" resident={resident} />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "plan" } },
        sessions: { "claude/s-cap": { permission: "plan" } },
      }),
  });
  t.after(() => page.unmount());

  const applyBtn = () => document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");
  await until("pending bar ready", () => applyBtn() !== null);

  // 1. Hanging request first hits 30s visual hint (40ms), then hits 60s abort cap (120ms) -> failed + Retry enabled.
  await act(async () => void click(applyBtn()!));
  await until("visual timed-out hint", () => bar()?.getAttribute("data-apply-state") === "timed-out");
  await until("request timeout cap settles into failed", () => bar()?.getAttribute("data-apply-state") === "failed");
  assert.equal(lastSignal?.aborted, true, "request AbortSignal aborted at cap");
  assert.match(bar()!.textContent ?? "", /Apply failed: No reply received; you can retry\./);
  assert.equal(applyBtn()?.disabled, false, "Retry enabled after request timeout cap");

  // 2. Network error also enters localized retryable failed state.
  mode = "network-error";
  await act(async () => void click(applyBtn()!));
  await until("network error enters failed", () => applyCalls === 2 && bar()?.getAttribute("data-apply-state") === "failed");
  assert.match(bar()!.textContent ?? "", /Apply failed: No reply received; you can retry\./);
  assert.equal(applyBtn()?.disabled, false, "Retry enabled after network error");

  // 3. Subsequent retry succeeds cleanly.
  mode = "succeed";
  await act(async () => void click(applyBtn()!));
  await until("retry succeeds", () => bar()?.getAttribute("data-apply-state") === "applied");
  assert.equal(applyCalls, 3);
});

test("in-flight apply lock survives unmounting and remounting the session view without allowing a duplicate POST", async (t) => {
  const prevTimeout = permissionApplyTiming.timeoutMs;
  const prevReqTimeout = permissionApplyTiming.requestTimeoutMs;
  permissionApplyTiming.timeoutMs = 50;
  permissionApplyTiming.requestTimeoutMs = 5_000;
  t.after(() => {
    permissionApplyTiming.timeoutMs = prevTimeout;
    permissionApplyTiming.requestTimeoutMs = prevReqTimeout;
    resetPermissionApplyStore();
  });

  let applyCalls = 0;
  let resolveApply!: (res: Response) => void;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname === "/api/sessions/claude/s-remount/settings/apply") {
        applyCalls += 1;
        return new Promise<Response>((resolve) => {
          resolveApply = resolve;
        });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const resident: PermissionResident = {
    phase: "idle",
    permissionMode: "acceptEdits",
    background: 0,
    scheduled: 0,
    asking: false,
    awaitingBackground: false,
  };

  let setShowSession!: (show: boolean) => void;
  function NavHost() {
    const [show, setShow] = React.useState(true);
    setShowSession = setShow;
    return show ? <HarnessView id="s-remount" resident={resident} /> : <div data-other-session="">other</div>;
  }

  const page = await harness.mountTree(<NavHost />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "plan" } },
        sessions: { "claude/s-remount": { permission: "plan" } },
      }),
  });
  t.after(() => page.unmount());

  const applyBtn = () => document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");
  await until("pending bar ready", () => applyBtn() !== null);

  // Start apply and wait until timed-out hint is active.
  await act(async () => void click(applyBtn()!));
  await until("timed-out active", () => bar()?.getAttribute("data-apply-state") === "timed-out");
  assert.equal(applyCalls, 1);

  // Simulate navigating to another session (unmounting PermissionPendingBar) and returning.
  await act(async () => setShowSession(false));
  await until("switched away", () => document.querySelector("[data-other-session]") !== null);

  await act(async () => setShowSession(true));
  await until("remounted still locked in timed-out", () => bar()?.getAttribute("data-apply-state") === "timed-out");
  assert.equal(applyBtn()?.disabled, true, "button remains disabled after remount");

  // Attempting to click the disabled button must not issue a second apply POST.
  await act(async () => void click(applyBtn()!));
  await sleep(30);
  assert.equal(applyCalls, 1, "still only one apply POST after unmount/remount");

  // Resolving the original request settles cleanly.
  await act(async () => {
    resolveApply(Response.json({ applied: "notNeeded" }));
    await sleep(30);
  });
  await until("original request settles into applied", () => bar()?.getAttribute("data-apply-state") === "applied");
});

test("switching permission mid-apply shows pending bar for the new pick instead of Applied when the old target converges", async (t) => {
  t.after(() => resetPermissionApplyStore());

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname === "/api/sessions/claude/s-repick/settings/apply") {
        return new Promise<Response>(() => undefined);
      }
      if (request.method === "PUT" && url.pathname === "/api/composer-prefs/claude/s-repick") {
        const body = (await request.json()) as { permission?: string };
        const permission = body.permission ?? "dontAsk";
        return Response.json({
          defaults: { claude: { permission } },
          sessions: { "claude/s-repick": { permission, updatedAt: new Date().toISOString() } },
        });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  let setResident!: (r: PermissionResident | null) => void;
  function Stateful() {
    const [res, setRes] = React.useState<PermissionResident | null>({
      phase: "idle",
      permissionMode: "acceptEdits",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    });
    setResident = setRes;
    return <HarnessView id="s-repick" resident={res} />;
  }

  const page = await harness.mountTree(<Stateful />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "plan" } },
        sessions: { "claude/s-repick": { permission: "plan" } },
      }),
  });
  t.after(() => page.unmount());

  const trigger = () => document.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  const applyBtn = () => document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");
  await until("pending bar for plan ready", () => applyBtn() !== null && trigger()?.textContent === "plan");

  // Start applying "plan".
  await act(async () => void click(applyBtn()!));
  await until("applying state active", () => bar()?.getAttribute("data-apply-state") === "applying");

  // While applying "plan", user picks "dontAsk" (lock stays active).
  await press(trigger()!);
  await until("options open", () => document.querySelectorAll('[role="option"]').length > 0);
  const dontAskOpt = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) =>
    o.textContent?.includes("dontAsk"),
  );
  assert.ok(dontAskOpt, "dontAsk option exists");
  await press(dontAskOpt);
  await until("picker switched to dontAsk while still applying", () => trigger()?.textContent === "dontAsk");
  assert.equal(bar()?.getAttribute("data-apply-state"), "applying", "in-flight lock held across repick");

  // Process converges on the old target ("plan"): must NOT show "Applied"; must show pending bar for "dontAsk".
  await act(async () =>
    setResident({
      phase: "idle",
      permissionMode: "plan",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    }),
  );
  await until("idle pending bar shown for new pick dontAsk", () => bar()?.getAttribute("data-apply-state") === "idle");
  assert.match(bar()!.textContent ?? "", /Selected dontAsk, process still running plan/);
  assert.equal(applyBtn()?.disabled, false, "Apply now enabled for dontAsk");
});

test("Claude unavailable mode hides pending dot and Apply now, marks dropdown hints, and transitions to pending on repick", async (t) => {
  t.after(() => resetPermissionApplyStore());

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "PUT" && url.pathname === "/api/composer-prefs/claude/s-unavail") {
        const body = (await request.json()) as { permission?: string };
        const permission = body.permission ?? "plan";
        return Response.json({
          defaults: { claude: { permission } },
          sessions: { "claude/s-unavail": { permission, updatedAt: new Date().toISOString() } },
        });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  let setResident!: (r: PermissionResident | null) => void;
  function Stateful() {
    const [res, setRes] = React.useState<PermissionResident | null>({
      phase: "idle",
      permissionMode: "default",
      requestedPermissionMode: "auto",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    });
    setResident = setRes;
    return <HarnessView id="s-unavail" resident={res} />;
  }

  const page = await harness.mountTree(<Stateful />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "auto" } },
        sessions: { "claude/s-unavail": { permission: "auto" } },
      }),
  });
  t.after(() => page.unmount());

  const trigger = () => document.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  const dot = () => document.querySelector("[data-permission-pending-dot]");
  const applyBtn = () => document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");

  await until("unavailable bar rendered", () => bar()?.getAttribute("data-permission-notice-kind") === "claude-unavailable");
  assert.equal(dot(), null, "no pending dot when mode is unavailable");
  assert.equal(applyBtn(), null, "no Apply now button when mode is unavailable");
  assert.equal(bar()?.getAttribute("data-signal"), "warn");
  assert.match(bar()!.textContent ?? "", /auto is not supported by the current model; process is running default/);

  // Open dropdown: auto is marked Unavailable.
  await press(trigger()!);
  await until("options open", () => document.querySelectorAll('[role="option"]').length > 0);
  const optionsAfterDowngrade = [...document.querySelectorAll<HTMLElement>('[role="option"]')].map((o) => ({
    text: o.textContent ?? "",
    hint: o.querySelector("[data-option-hint]")?.textContent ?? null,
  }));
  assert.ok(
    optionsAfterDowngrade.some((o) => o.text.startsWith("auto") && o.hint?.startsWith("Unavailable · ")),
    `expected auto marked Unavailable, got ${JSON.stringify(optionsAfterDowngrade)}`,
  );

  // When the running effective mode is one of the dropdown options, it is marked "In effect" alongside "Unavailable".
  await act(async () =>
    setResident({
      phase: "idle",
      permissionMode: "acceptEdits",
      requestedPermissionMode: "auto",
      background: 0,
      scheduled: 0,
      asking: false,
      awaitingBackground: false,
    }),
  );
  await until("acceptEdits marked In effect", () =>
    [...document.querySelectorAll<HTMLElement>('[role="option"]')].some(
      (o) =>
        (o.textContent ?? "").startsWith("acceptEdits") &&
        (o.querySelector("[data-option-hint]")?.textContent ?? "").startsWith("In effect · "),
    ),
  );
  const optionsWithBoth = [...document.querySelectorAll<HTMLElement>('[role="option"]')].map((o) => ({
    text: o.textContent ?? "",
    hint: o.querySelector("[data-option-hint]")?.textContent ?? null,
  }));
  assert.ok(optionsWithBoth.some((o) => o.text.startsWith("auto") && o.hint?.startsWith("Unavailable · ")));
  assert.ok(optionsWithBoth.some((o) => o.text.startsWith("acceptEdits") && o.hint?.startsWith("In effect · ")));

  // Choosing another mode ("plan") transitions cleanly to pending + Apply now.
  const planOpt = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) =>
    o.textContent?.includes("plan"),
  );
  assert.ok(planOpt, "plan option exists");
  await press(planOpt);
  await until("pending bar with Apply now shown for plan", () => bar()?.getAttribute("data-permission-notice-kind") === "claude-idle");
  assert.ok(dot() !== null, "pending dot appears once repicked to a different mode");
  assert.ok(applyBtn() !== null && !applyBtn()!.disabled, "Apply now appears and is enabled");
});

/** A Claude session in acceptEdits with one background task, `picked` picked, its permission dropdown open. */
async function openRunningDropdown(t: { after: (fn: () => void) => void }, id: string, picked = "acceptEdits") {
  t.after(() => resetPermissionApplyStore());

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const idle: PermissionResident = {
    phase: "idle",
    permissionMode: "acceptEdits",
    background: 1,
    scheduled: 0,
    asking: false,
    awaitingBackground: false,
  };
  let setResident!: (r: PermissionResident | null) => void;
  function Stateful() {
    const [res, setRes] = React.useState<PermissionResident | null>(idle);
    setResident = setRes;
    return <HarnessView id={id} resident={res} />;
  }
  const page = await harness.mountTree(<Stateful />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "acceptEdits" } },
        sessions: { [`claude/${id}`]: { permission: picked } },
      }),
  });
  t.after(() => page.unmount());

  const trigger = () => document.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  const hints = () =>
    [...document.querySelectorAll<HTMLElement>('[role="option"]')].map((o) => ({
      text: o.textContent ?? "",
      hint: o.querySelector("[data-option-hint]")?.textContent ?? null,
    }));
  await until("permission trigger", () => trigger()?.textContent === picked);
  await press(trigger()!);
  await until("options open", () => hints().length > 1);
  return {
    hints,
    stopTasks: () => act(async () => setResident({ ...idle, background: 0 })),
  };
}

test("with background tasks running, the Claude dropdown says running commands finish on every other mode", async (t) => {
  const { hints, stopTasks } = await openRunningDropdown(t, "s-running");

  const note = "running commands finish";
  const options = hints();
  assert.ok(options.some((o) => o.text.startsWith("plan") && o.hint?.endsWith(` · ${note}`)), JSON.stringify(options));
  assert.ok(options.some((o) => o.text.startsWith("dontAsk") && o.hint?.endsWith(` · ${note}`)), JSON.stringify(options));
  assert.ok(options.some((o) => o.text.startsWith("acceptEdits") && !o.hint?.includes(note)), JSON.stringify(options));

  await stopTasks();
  await until("no note once nothing runs", () => hints().length > 1 && hints().every((o) => !o.hint?.includes(note)));
});

test("the Claude dropdown widens to 26rem to fit plain-language mode hints without clipping", async (t) => {
  const { hints, stopTasks } = await openRunningDropdown(t, "s-wide");
  // The open list is the one element sized against the space left in the viewport.
  const listClass = () => document.querySelector<HTMLElement>('[class*="var(--available-width)"]')?.className ?? "";

  assert.ok(listClass().includes("max-w-[min(var(--available-width),26rem)]"), listClass());
  assert.ok(!listClass().includes("max-w-[min(var(--available-width),20rem)]"), listClass());

  await stopTasks();
  await until("running note cleared while mode hints stay", () => hints().length > 1 && hints().every((o) => !o.hint?.includes("running")));
  assert.ok(listClass().includes("max-w-[min(var(--available-width),26rem)]"), listClass());
});

test("Claude dropdown hints wrap cleanly onto their own line with and without running commands", async (t) => {
  const { stopTasks } = await openRunningDropdown(t, "s-wrap", "bypassPermissions");
  const hints = () =>
    [...document.querySelectorAll<HTMLElement>("[data-option-hint]")].map((hint) => ({
      text: hint.textContent ?? "",
      wraps: hint.classList.contains("whitespace-normal"),
    }));

  // The longest a row gets: a mode picked and not yet in force, beside its description and the running commands note.
  assert.ok(
    hints().some((hint) => hint.text.startsWith("Pending · ") && hint.text.endsWith(" · running commands finish")),
    JSON.stringify(hints()),
  );
  assert.ok(hints().every((hint) => hint.wraps), JSON.stringify(hints()));

  await stopTasks();
  await until("the note gone once nothing runs", () => hints().length > 0 && hints().every((hint) => !hint.text.includes("running")));
  assert.ok(hints().every((hint) => hint.wraps), JSON.stringify(hints()));
});

test("downgraded Claude marks default In effect alongside auto Unavailable, and picking default clears notice without restarting", async (t) => {
  let savedPermission: string | null = null;
  let applyCalls = 0;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "PUT" && url.pathname === "/api/composer-prefs/claude/s-down-default") {
        const body = (await request.json()) as { permission?: string };
        savedPermission = body.permission ?? null;
        return Response.json({
          defaults: { claude: { permission: savedPermission ?? "default" } },
          sessions: { "claude/s-down-default": { permission: savedPermission ?? "default" } },
        });
      }
      if (request.method === "POST" && /\/settings\/apply$/.test(url.pathname)) {
        applyCalls += 1;
        return Response.json({ applied: "retired" });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const resident: PermissionResident = {
    phase: "idle",
    permissionMode: "default",
    requestedPermissionMode: "auto",
    background: 0,
    scheduled: 0,
    asking: false,
    awaitingBackground: false,
  };

  const page = await harness.mountTree(<HarnessView id="s-down-default" resident={resident} />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "auto" } },
        sessions: { "claude/s-down-default": { permission: "auto" } },
      }),
  });
  t.after(() => page.unmount());

  const trigger = () => document.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  const dot = () => document.querySelector("[data-permission-pending-dot]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");

  await until("unavailable bar rendered", () => bar()?.getAttribute("data-permission-notice-kind") === "claude-unavailable");
  await press(trigger()!);
  await until("options open", () => document.querySelectorAll('[role="option"]').length > 0);
  const rowsBefore = [...document.querySelectorAll<HTMLElement>('[role="option"]')].map((o) => ({
    text: o.textContent ?? "",
    hint: o.querySelector("[data-option-hint]")?.textContent ?? null,
  }));
  assert.ok(
    rowsBefore.some((o) => o.text.startsWith("default") && o.hint?.startsWith("In effect · ")),
    `expected default marked In effect, got ${JSON.stringify(rowsBefore)}`,
  );
  assert.ok(
    rowsBefore.some((o) => o.text.startsWith("auto") && o.hint?.startsWith("Unavailable · ")),
    `expected auto marked Unavailable, got ${JSON.stringify(rowsBefore)}`,
  );

  // Pick default: notice clears, no pending dot, no settings/apply call.
  const defaultOpt = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) =>
    (o.textContent ?? "").startsWith("default"),
  );
  assert.ok(defaultOpt, "default option exists");
  await press(defaultOpt);
  await until("bar cleared after picking default", () => bar() === null && trigger()?.textContent === "default");
  assert.equal(savedPermission, "default");
  assert.equal(applyCalls, 0, "no restart when process is already running default");
  assert.equal(dot(), null, "no pending dot after picking default");
  assert.equal(trigger()?.getAttribute("data-signal"), null, "default is not dangerous");

  // Reopen dropdown: no option carries a status prefix anymore (only its base mode hint).
  await press(trigger()!);
  await until("options reopened", () => document.querySelectorAll('[role="option"]').length > 0);
  const rowsAfter = [...document.querySelectorAll<HTMLElement>('[role="option"]')].map((o) => ({
    text: o.textContent ?? "",
    hint: o.querySelector("[data-option-hint]")?.textContent ?? null,
  }));
  assert.ok(
    rowsAfter.every((o) => o.hint && !o.hint.startsWith("In effect") && !o.hint.startsWith("Unavailable") && !o.hint.startsWith("Pending")),
    `expected only base hints once default is selected, got ${JSON.stringify(rowsAfter)}`,
  );
});

test("API-stored default renders default on the trigger with no pending bar or dot", async (t) => {
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (url.pathname === "/api/composer-prefs") {
        return Response.json({
          defaults: { claude: { permission: "acceptEdits" } },
          sessions: { "claude/s-stored-default": { permission: "default" } },
        });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const page = await harness.mountTree(
    <HarnessView
      id="s-stored-default"
      resident={{
        phase: "idle",
        permissionMode: "default",
        background: 0,
        scheduled: 0,
        asking: false,
        awaitingBackground: false,
      }}
    />,
    {
      withRouter: false,
      flushMs: 40,
      seed: (q) =>
        q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
          defaults: { claude: { permission: "acceptEdits" } },
          sessions: { "claude/s-stored-default": { permission: "default" } },
        }),
    },
  );
  t.after(() => page.unmount());

  const trigger = () => document.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  await until("permission trigger shows default", () => trigger()?.textContent === "default");
  assert.equal(trigger()?.getAttribute("data-signal"), null, "default is not marked dangerous");
  assert.equal(document.querySelector("[data-permission-pending-dot]"), null, "no pending dot");
  assert.equal(document.querySelector("[data-permission-pending-bar]"), null, "no pending bar");
});

test("a Claude process taken over in another mode than picked is pending with Apply now, not unavailable", async (t) => {
  t.after(() => resetPermissionApplyStore());
  let applyCalls = 0;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "PUT" && url.pathname === "/api/composer-prefs/claude/s-taken-over") {
        const body = (await request.json()) as { permission?: string };
        const permission = body.permission ?? "plan";
        return Response.json({
          defaults: { claude: { permission } },
          sessions: { "claude/s-taken-over": { permission, updatedAt: new Date().toISOString() } },
        });
      }
      if (request.method === "POST" && /\/settings\/apply$/.test(url.pathname)) {
        applyCalls += 1;
        return Response.json({ applied: "retired" });
      }
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "fallback" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  // What the server publishes for a process whose own word it cannot vouch
  // for: the mode the process says it runs in, and no mode as asked for.
  const takenOver: PermissionResident = {
    phase: "idle",
    permissionMode: "acceptEdits",
    background: 0,
    scheduled: 0,
    asking: false,
    awaitingBackground: false,
  };
  let setResident!: (r: PermissionResident | null) => void;
  function Stateful() {
    const [res, setRes] = React.useState<PermissionResident | null>(takenOver);
    setResident = setRes;
    return <HarnessView id="s-taken-over" resident={res} />;
  }
  const page = await harness.mountTree(<Stateful />, {
    withRouter: false,
    flushMs: 40,
    seed: (q) =>
      q.setQueryData(mq(harness.LOCAL, "composer-prefs"), {
        defaults: { claude: { permission: "acceptEdits" } },
        sessions: { "claude/s-taken-over": { permission: "acceptEdits" } },
      }),
  });
  t.after(() => page.unmount());

  const trigger = () => document.querySelector<HTMLElement>('[role="combobox"][aria-label="permission"]');
  const dot = () => document.querySelector("[data-permission-pending-dot]");
  const applyBtn = () => document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  const bar = () => document.querySelector<HTMLElement>("[data-permission-pending-bar]");
  const options = () =>
    [...document.querySelectorAll<HTMLElement>('[role="option"]')].map((o) => ({
      text: o.textContent ?? "",
      hint: o.querySelector("[data-option-hint]")?.textContent ?? null,
    }));

  await until("the trigger shows acceptEdits", () => trigger()?.textContent === "acceptEdits");
  assert.equal(bar(), null, "nothing pending while the pick is the mode in force");

  const planOption = () =>
    [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => (o.textContent ?? "").startsWith("plan"));
  await press(trigger()!);
  await until("options open", () => options().length > 0);
  assert.ok(planOption(), "plan option exists");
  await press(planOption()!);

  await until("the pending bar for plan", () => bar()?.getAttribute("data-permission-notice-kind") === "claude-idle");
  assert.match(bar()!.textContent ?? "", /Selected plan, process still running acceptEdits; restarts on the next message\./);
  assert.doesNotMatch(bar()!.textContent ?? "", /not supported by the current model/);
  assert.ok(dot() !== null, "the pick is marked pending");
  await press(trigger()!);
  await until("options reopened", () => options().length > 0);
  assert.ok(options().some((o) => o.text.startsWith("acceptEdits") && o.hint?.startsWith("In effect · ")), JSON.stringify(options()));
  assert.ok(options().some((o) => o.text.startsWith("plan") && o.hint?.startsWith("Pending · ")), JSON.stringify(options()));
  assert.ok(options().every((o) => !o.hint?.startsWith("Unavailable")), JSON.stringify(options()));
  await press(planOption()!);

  // Naming plan as asked for is how the server marks the CLI's own downgrade,
  // which a restart cannot cure: that pair still reads as unavailable.
  await act(async () => setResident({ ...takenOver, requestedPermissionMode: "plan" }));
  await until("the unavailable bar", () => bar()?.getAttribute("data-permission-notice-kind") === "claude-unavailable");
  assert.equal(applyBtn(), null, "no Apply now for a downgrade");
  await act(async () => setResident(takenOver));
  await until("pending again", () => bar()?.getAttribute("data-permission-notice-kind") === "claude-idle");

  assert.ok(applyBtn() !== null && !applyBtn()!.disabled, "Apply now is offered and enabled");
  await press(applyBtn()!);
  await until("Apply now posts the apply", () => applyCalls === 1);
});
