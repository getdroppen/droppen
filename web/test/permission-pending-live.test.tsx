// Live DOM tests for permission picker dual-state, save rollback + error bar,
// and PermissionPendingBar Apply-now loading / applied / failed / 30s timeout.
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
const { PermissionPendingBar, permissionApplyTiming } = await import("../src/features/sessions/permission-pending-bar.js");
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
  onChanged = () => undefined,
}: {
  source?: "claude" | "codex" | "agy";
  id?: string;
  resident: PermissionResident | null;
  onChanged?: () => void;
}) {
  const choice = useComposerChoice(source, id, null, null, null, null, resident?.turbo ?? null, resident?.phase ?? null);
  return (
    <>
      <PermissionPendingBar source={source} id={id} choice={choice} resident={resident} onChanged={onChanged} />
      <ComposerPermissionChip source={source} choice={choice} resident={resident} />
      <ConfirmHost />
    </>
  );
}

test("saving a permission pick shows a loading dot and rolls back with an error message on failure", async (t) => {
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

  // Open dropdown and pick "plan".
  await press(trigger()!);
  await until("options visible", () => document.querySelectorAll('[role="option"]').length > 0);
  const planOption = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((o) => o.textContent?.includes("plan"));
  assert.ok(planOption, "plan option exists");

  await press(planOption);

  // While PUT is in flight: optimistic pick + saving live dot.
  await until("saving dot visible while PUT is in flight", () => document.querySelector("[data-permission-saving-dot]") !== null);
  assert.equal(trigger()?.textContent, "plan");

  // Reject PUT: picker must roll back to acceptEdits and display save error.
  await act(async () => {
    resolvePut(Response.json({ error: "disk full" }, { status: 500 }));
    await sleep(40);
  });

  await until("picker rolled back to original value", () => trigger()?.textContent === "acceptEdits");
  const errBar = document.querySelector("[data-permission-save-error]");
  assert.ok(errBar, "save error bar shown");
  assert.match(errBar.textContent ?? "", /Could not save permission:.*disk full/);
});

test("Apply now transitions through loading, applied, auto-dismiss, failure retry, and timeout", async (t) => {
  const prevTimeout = permissionApplyTiming.timeoutMs;
  const prevDismiss = permissionApplyTiming.appliedDismissMs;
  permissionApplyTiming.timeoutMs = 80;
  permissionApplyTiming.appliedDismissMs = 80;
  t.after(() => {
    permissionApplyTiming.timeoutMs = prevTimeout;
    permissionApplyTiming.appliedDismissMs = prevDismiss;
  });

  let mode: "ok" | "fail" | "hang" = "fail";
  let refreshCount = 0;
  let applyCalls = 0;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "POST" && url.pathname === "/api/sessions/claude/s-apply/settings/apply") {
        applyCalls += 1;
        if (mode === "fail") {
          return Response.json({ error: "turn started right before apply" }, { status: 409 });
        }
        if (mode === "hang") {
          return new Promise<Response>(() => undefined);
        }
        return Response.json({ applied: "retired" });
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

  // 1. Failure shows localized prefix + server reason and Retry button.
  await act(async () => void click(applyBtn()!));
  await until("failed state", () => bar()?.getAttribute("data-apply-state") === "failed");
  assert.match(bar()!.textContent ?? "", /Apply failed:.*turn started right before apply/);
  assert.equal(applyBtn()?.disabled, false, "retry button stays enabled");

  // 2. Timeout shows amber warning, refreshes session state, and keeps button disabled.
  mode = "hang";
  const beforeRefresh = refreshCount;
  await act(async () => void click(applyBtn()!));
  await until("timed-out state", () => bar()?.getAttribute("data-apply-state") === "timed-out");
  assert.match(bar()!.textContent ?? "", /Still applying/);
  assert.equal(applyBtn()?.disabled, true, "button remains disabled after timeout");
  assert.ok(refreshCount > beforeRefresh, "session state re-read on timeout");

  // 3. When resident subsequently exits, transitions to Applied and auto-dismisses.
  await act(async () => setResident(null));
  await until("applied state", () => bar()?.getAttribute("data-apply-state") === "applied");
  assert.match(bar()!.textContent ?? "", /Applied/);
  await until("applied banner auto-dismissed", () => bar() === null);
  assert.equal(applyCalls, 2);
});
