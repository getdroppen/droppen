// The presses that used to ask through `window.confirm` / `window.prompt`,
// with the browser's own dialogs answering as the macOS app's WKWebView does:
// at once, and no. There the rename did nothing and the restart never
// happened, and nobody was shown a thing. Asked in the app's own dialog
// (`components/confirm-dialog.tsx`), they reach the device once answered.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true });
// Base UI's context menu listens with `{ signal }`, which jsdom only takes from its own realm.
globalThis.AbortController = window.AbortController;
globalThis.AbortSignal = window.AbortSignal;
const { act } = await import("react");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { PermissionPendingBar } = await import("../src/features/sessions/permission-pending-bar.js");
const { TerminalsView } = await import("../src/features/terminals/terminals-view.js");
const { ServerQueue } = await import("../src/features/sessions/server-queue.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type ResidentInfo = import("../src/features/sessions/session-activity.js").ResidentInfo;

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 40) => act(async () => void (await sleep(ms)));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]');
const dialogButton = (text: string) => [...(dialog()?.querySelectorAll<HTMLButtonElement>("button") ?? [])].find((b) => b.textContent === text) ?? null;

// The browser's dialogs as WKWebView has them: answered at once, with no.
window.confirm = () => false;
window.prompt = () => null;

interface Sent {
  method: string;
  path: string;
  body: unknown;
}

function device(sent: Sent[], reads: Record<string, unknown>): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (request.method === "GET") return Response.json(reads[url.pathname] ?? {});
      sent.push({ method: request.method, path: url.pathname, body: await request.json().catch(() => null) });
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
}

test("renaming a terminal asks for its name in the app's dialog, and renames it", async (t) => {
  const sent: Sent[] = [];
  harness.openLocalMachine(
    device(sent, {
      "/api/terminals": { terminals: [{ id: "t-1", title: "build", cwd: "/home/demo/app", createdAt: "2026-12-01T10:00:00Z" }] },
    }),
  );
  const page = await harness.mountTree(
    <>
      <TerminalsView />
      <ConfirmHost />
    </>,
    { flushMs: 60 },
  );
  t.after(() => page.unmount());
  const row = () => [...document.querySelectorAll("button")].find((b) => b.textContent?.includes("build"));
  await until("the terminal listed", () => row() !== undefined);
  await act(async () => {
    row()!.dispatchEvent(new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 20, clientY: 20 }));
    await sleep(30);
  });
  const rename = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent === "rename");
  await until("the row's menu to offer rename", () => rename() !== undefined);
  await act(async () => void click(rename()!));
  await until("the app to ask for the name itself, rather than a browser prompt WKWebView never shows", () => dialog()?.querySelector("input") != null);
  const field = dialog()!.querySelector<HTMLInputElement>("input")!;
  assert.equal(field.value, "build", "starting from the current one");
  const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setValue.call(field, "deploy logs");
    field.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  await act(async () => void click(dialogButton("rename")!));
  await until("the rename to reach the device", () => sent.length > 0);
  await settle();
  assert.deepEqual(sent, [{ method: "PATCH", path: "/api/terminals/t-1", body: { title: "deploy logs" } }]);
});

test("a queued message that needs a restart asks in the app's dialog first, and restarts only on yes", async (t) => {
  const sent: Sent[] = [];
  harness.openLocalMachine(device(sent, {}));
  // Parked behind background work: sending it means restarting the session.
  const resident = {
    phase: "idle",
    queued: 1,
    queuedMessages: [{ id: "q-1", text: "switch to the other model", steered: false }],
    background: 2,
    tasks: [],
    awaitingBackground: true,
    stalled: false,
  } as unknown as ResidentInfo;
  // Mounted inside `act`, so the dialog host is listening before the first press.
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <>
        <ServerQueue source="claude" id="s-restart" resident={resident} onChanged={() => undefined} />
        <ConfirmHost />
      </>,
      { withRouter: false },
    );
  });
  t.after(() => page.unmount());
  const restart = document.querySelector<HTMLButtonElement>('button[title="restart the session now and send this message"]');
  assert.ok(restart, "the restart press");

  await act(async () => void click(restart));
  await until("the question, asked in the app, not by a browser confirm WKWebView answers no to unseen", () => dialog() !== null);
  assert.match(dialog()!.textContent ?? "", /kills the 2 background tasks/, "naming the cost");
  assert.doesNotMatch(dialog()!.textContent ?? "", /scheduled task/i, "omits scheduled tasks when count is zero");
  await act(async () => void click(dialogButton("cancel")!));
  await settle();
  assert.deepEqual(sent, [], "no: nothing restarts");

  await act(async () => void click(restart));
  await until("the question asked again", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("the restart to reach the device", () => sent.length > 0);
  await settle();
  assert.deepEqual(sent.map((s) => `${s.method} ${s.path}`), ["POST /api/sessions/claude/s-restart/queue/q-1/steer"], "yes: it restarts");
});

test("applying a pending permission with background or scheduled tasks asks in the app's dialog first", async (t) => {
  const sent: Sent[] = [];
  harness.openLocalMachine(device(sent, {}));
  const resident = {
    phase: "idle",
    permissionMode: "acceptEdits",
    queued: 0,
    queuedMessages: [],
    background: 2,
    scheduled: 1,
    tasks: [],
    awaitingBackground: false,
    stalled: false,
  } as unknown as ResidentInfo;
  const choice = {
    permissionOptions: [{ value: "acceptEdits", label: "acceptEdits" }, { value: "plan", label: "plan" }],
    activePermission: "plan",
    permissionSaveError: null,
    clearPermissionSaveError: () => undefined,
    turboRestarting: false,
  };
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <>
        <PermissionPendingBar source="claude" id="s-apply" choice={choice} resident={resident} onChanged={() => undefined} />
        <ConfirmHost />
      </>,
      { withRouter: false },
    );
  });
  t.after(() => page.unmount());
  const apply = document.querySelector<HTMLButtonElement>("[data-permission-apply-button]");
  assert.ok(apply, "the apply-now press");

  await act(async () => void click(apply));
  await until("the confirm dialog opens in the app", () => dialog() !== null);
  assert.match(dialog()!.textContent ?? "", /2 background tasks and 1 scheduled task/, "names both counts");
  await act(async () => void click(dialogButton("cancel")!));
  await settle();
  assert.deepEqual(sent, [], "cancel: settings are not applied");

  await act(async () => void click(apply));
  await until("the confirm dialog opens again", () => dialogButton("Apply now") !== null);
  await act(async () => void click(dialogButton("Apply now")!));
  await until("settings/apply reaches the device", () => sent.length > 0);
  await settle();
  assert.deepEqual(sent.map((s) => `${s.method} ${s.path}`), ["POST /api/sessions/claude/s-apply/settings/apply"]);
});

test("a parked restart dialog names real resident.scheduled count when present, and omits it when zero", async (t) => {
  const sent: Sent[] = [];
  harness.openLocalMachine(device(sent, {}));
  const baseResident = {
    phase: "idle",
    queued: 1,
    queuedMessages: [{ id: "q-sched", text: "switch to plan mode", steered: false }],
    background: 2,
    scheduled: 1,
    tasks: [],
    awaitingBackground: true,
    stalled: false,
  } as unknown as ResidentInfo;
  let setRes!: (next: ResidentInfo) => void;
  function Harness() {
    const [res, update] = React.useState<ResidentInfo>(baseResident);
    setRes = update;
    return (
      <>
        <ServerQueue source="claude" id="s-restart-sched" resident={res} onChanged={() => undefined} />
        <ConfirmHost />
      </>
    );
  }
  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Harness />, { withRouter: false });
  });
  t.after(() => page.unmount());
  const restart = () => document.querySelector<HTMLButtonElement>("[data-queue-restart]");
  assert.ok(restart(), "the labeled restart-and-send button");

  // scheduled === 1: dialog names both counts
  await act(async () => void click(restart()!));
  await until("the in-app confirm dialog opens", () => dialog() !== null);
  assert.match(dialog()!.textContent ?? "", /2 background tasks and 1 scheduled task/, "names exact background and scheduled counts");
  await act(async () => void click(dialogButton("cancel")!));
  await until("confirm dialog closes", () => dialog() === null);

  // scheduled === 0: dialog omits scheduled tasks completely
  await act(async () => setRes({ ...baseResident, scheduled: 0 } as unknown as ResidentInfo));
  await act(async () => void click(restart()!));
  await until("confirm dialog opens with scheduled === 0", () => dialog() !== null);
  const zeroText = dialog()!.textContent ?? "";
  assert.match(zeroText, /2 background tasks/, "still names background tasks");
  assert.doesNotMatch(zeroText, /scheduled task/i, "omits scheduled tasks when count is zero");
  await act(async () => void click(dialogButton("cancel")!));
  await settle();
  assert.deepEqual(sent, [], "no: nothing restarts");
});
