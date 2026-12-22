// ServerQueue locks all row actions while a queue mutation is in flight so
// rapid clicks across rows cannot overwrite `pendingId`, unlock the in-flight
// row early, or dispatch concurrent mutations against the same server queue.
//
// `import * as React` because `web/test` sits outside tsconfig's `include`.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { makeI18n } from "./render.js";
import { until } from "./live-dom.js";
import { bootLiveTest, flush } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true });

const { act } = await import("react");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { ServerQueue } = await import("../src/features/sessions/server-queue.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type ResidentInfo = import("../src/features/sessions/session-activity.js").ResidentInfo;

const enI18n = makeI18n({ lng: "en", resources: { en: { translation: {} } }, keySeparator: false, nsSeparator: false });
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const dialogButton = (text: string) =>
  [...(document.querySelector('[role="dialog"]')?.querySelectorAll<HTMLButtonElement>("button") ?? [])].find(
    (b) => b.textContent === text,
  ) ?? null;

test("ServerQueue disables sibling rows and ignores concurrent clicks while a queue request is in flight", async (t) => {
  const requests: Array<{ method: string; path: string; release: () => void }> = [];

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      await new Promise<void>((resolve) => {
        requests.push({ method: request.method, path: url.pathname, release: resolve });
      });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const resident = {
    phase: "working",
    queued: 2,
    queuedMessages: [
      { id: "q-1", text: "first queued message", steered: false },
      { id: "q-2", text: "second queued message", steered: false },
    ],
    background: 0,
    scheduled: 0,
    tasks: [],
    awaitingBackground: false,
    stalled: false,
  } as unknown as ResidentInfo;

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <I18nextProvider i18n={enI18n}>
        <ServerQueue source="claude" id="s-multi" resident={resident} onChanged={() => {}} />
      </I18nextProvider>,
      { withRouter: false },
    );
  });
  t.after(() => page.unmount());

  const rows = () => [...document.querySelectorAll<HTMLElement>('[data-queue-row="queued"]')];
  const dropBtn = (i: number) => rows()[i]!.querySelector<HTMLButtonElement>('button[title="remove from queue"]')!;
  const steerBtn = (i: number) => rows()[i]!.querySelector<HTMLButtonElement>('button[title="deliver now, ahead of the turn in flight"]')!;

  assert.equal(rows().length, 2);

  // Click drop on row #1 and immediately click drop on row #2 in the same turn
  await act(async () => {
    click(dropBtn(0));
    click(dropBtn(1));
  });
  await until("first DELETE started", () => requests.length >= 1);
  await act(async () => void (await flush(25)));

  assert.equal(requests.length, 1, "only one queue mutation may run in flight at a time");
  assert.match(requests[0]!.path, /\/queue\/q-1$/);
  assert.equal(dropBtn(0).disabled, true, "in-flight row #1 stays disabled");
  assert.equal(steerBtn(0).disabled, true, "in-flight row #1 steer stays disabled");
  assert.equal(dropBtn(1).disabled, true, "sibling row #2 drop is disabled while #1 is in flight");
  assert.equal(steerBtn(1).disabled, true, "sibling row #2 steer is disabled while #1 is in flight");

  // Release row #1 -> buttons unlock and row #2 can now be acted on
  await act(async () => {
    requests[0]!.release();
    await flush(30);
  });
  await until("buttons unlock after request settles", () => dropBtn(1).disabled === false);

  await act(async () => void click(dropBtn(1)));
  await until("second DELETE starts after first settles", () => requests.length === 2);
  assert.match(requests[1]!.path, /\/queue\/q-2$/);

  await act(async () => {
    requests[1]!.release();
    await flush(20);
  });
});

test("ServerQueue unlocks buttons after a DELETE 500 failure so the user can retry", async (t) => {
  let deleteCalls = 0;
  const transport: Transport = {
    fetch: async (request: Request) => {
      if (request.method === "DELETE") {
        deleteCalls += 1;
        if (deleteCalls === 1) {
          return Response.json({ error: "internal_error" }, { status: 500 });
        }
        return Response.json({});
      }
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const resident = {
    phase: "working",
    queued: 2,
    queuedMessages: [
      { id: "q-err-1", text: "first queued message", steered: false },
      { id: "q-err-2", text: "second queued message", steered: false },
    ],
    background: 0,
    scheduled: 0,
    tasks: [],
    awaitingBackground: false,
    stalled: false,
  } as unknown as ResidentInfo;

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <I18nextProvider i18n={enI18n}>
        <ServerQueue source="claude" id="s-err" resident={resident} onChanged={() => {}} />
      </I18nextProvider>,
      { withRouter: false },
    );
  });
  t.after(() => page.unmount());

  const dropBtns = () => [...document.querySelectorAll<HTMLButtonElement>('button[title="remove from queue"]')];
  await act(async () => {
    click(dropBtns()[0]!);
    await flush(40);
  });
  await until("first DELETE returned 500", () => deleteCalls === 1);
  await until("buttons unlock after 500 error", () => dropBtns().every((b) => !b.disabled));

  await act(async () => {
    click(dropBtns()[1]!);
    await flush(40);
  });
  await until("second DELETE succeeds after retry", () => deleteCalls === 2);
});

test("ServerQueue keeps sibling rows actionable while a parked row is under the post-timeout restart lock", async (t) => {
  const dropPaths: string[] = [];
  const origTimeout = AbortSignal.timeout;
  t.after(() => {
    AbortSignal.timeout = origTimeout;
  });
  AbortSignal.timeout = () => {
    const controller = new AbortController();
    setTimeout(() => controller.abort(new DOMException("timed out", "TimeoutError")), 30);
    return controller.signal;
  };

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (request.method === "DELETE") {
        dropPaths.push(url.pathname);
        return Response.json({});
      }
      return new Promise<Response>((_resolve, reject) => {
        const sig = request.signal;
        if (sig.aborted) {
          reject(sig.reason ?? new DOMException("timed out", "TimeoutError"));
          return;
        }
        sig.addEventListener("abort", () => reject(sig.reason ?? new DOMException("timed out", "TimeoutError")), {
          once: true,
        });
      });
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const resident = {
    phase: "idle",
    queued: 2,
    queuedMessages: [
      { id: "q-parked", text: "parked settings change", steered: false },
      { id: "q-sibling", text: "ordinary follow-up", steered: false },
    ],
    background: 1,
    scheduled: 0,
    tasks: [],
    awaitingBackground: true,
    stalled: false,
  } as unknown as ResidentInfo;

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(
      <I18nextProvider i18n={enI18n}>
        <ServerQueue source="claude" id="s-lock" resident={resident} onChanged={() => {}} />
        <ConfirmHost />
      </I18nextProvider>,
      { withRouter: false },
    );
  });
  t.after(() => page.unmount());

  const parkedRow = () => document.querySelector<HTMLElement>('[data-queue-row="parked"]')!;
  const siblingRow = () => document.querySelector<HTMLElement>('[data-queue-row="queued"]')!;
  const restartBtn = () => parkedRow().querySelector<HTMLButtonElement>("[data-queue-restart]")!;
  const parkedDropBtn = () => parkedRow().querySelector<HTMLButtonElement>('button[title="remove from queue"]')!;
  const siblingDropBtn = () => siblingRow().querySelector<HTMLButtonElement>('button[title="remove from queue"]')!;

  await act(async () => void click(restartBtn()));
  await until("confirm dialog opens", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("post-timeout warning shown", () => parkedRow().querySelector('[data-queue-notice-banner="warn"]') !== null);

  assert.equal(restartBtn().disabled, true, "timed-out parked row restart button stays locked");
  assert.equal(parkedDropBtn().disabled, true, "timed-out parked row drop button stays locked");
  assert.equal(siblingDropBtn().disabled, false, "sibling row stays enabled under timed-out lock");

  await act(async () => {
    click(siblingDropBtn());
    await flush(40);
  });
  assert.deepEqual(dropPaths, ["/api/sessions/claude/s-lock/queue/q-sibling"], "sibling row DELETE succeeds while parked row is locked");
});
