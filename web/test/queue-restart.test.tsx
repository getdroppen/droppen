// Parked queue-head restart action ("Restart & send"), visible reason line,
// and full lifecycle states: confirm -> restarting (LiveDot + restarting reason)
// -> timed success, drop-in-flight without mislabeling as restart, server
// refusal bound to qid with full retry flow, 30s timeout lock against duplicate
// restarts, and unmount / session-switch cleanup.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { I18nextProvider } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { ja } from "../src/i18n/ja.js";
import { updatesZhCN } from "../src/i18n/updates.zh-CN.js";
import { makeI18n } from "./render.js";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, queryBody: true });
globalThis.AbortController = window.AbortController;
globalThis.AbortSignal = window.AbortSignal;
const { act } = await import("react");
const { ConfirmHost } = await import("../src/components/confirm-dialog.js");
const { DeliveryPreviews, seedDeliveryPreview, useDeliveryPreviews } = await import(
  "../src/features/sessions/delivery-preview-view.js"
);
const {
  QueueRestartTimeout,
  ServerQueue,
  ServerQueueList,
  describeParkedSettingsDiff,
  noticeInForce,
  parkedReasonText,
  queueFailureNotice,
  restartConfirmMessage,
} = await import("../src/features/sessions/server-queue.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type ResidentInfo = import("../src/features/sessions/session-activity.js").ResidentInfo;

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const click = (el: Element) => el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]');
const dialogButton = (text: string) =>
  [...(dialog()?.querySelectorAll<HTMLButtonElement>("button") ?? [])].find((b) => b.textContent === text) ?? null;

const zhI18n = makeI18n({
  lng: "zh-CN",
  resources: { "zh-CN": { translation: { ...updatesZhCN, ...zhCN } } },
  keySeparator: false,
  nsSeparator: false,
});

const enI18n = makeI18n({
  lng: "en",
  resources: { en: { translation: {} } },
  keySeparator: false,
  nsSeparator: false,
});

const zhTwI18n = makeI18n({
  lng: "zh-TW",
  resources: { "zh-TW": { translation: zhTW } },
  keySeparator: false,
  nsSeparator: false,
});

const jaI18n = makeI18n({
  lng: "ja",
  resources: { ja: { translation: ja } },
  keySeparator: false,
  nsSeparator: false,
});

const noop = () => {};

test("describeParkedSettingsDiff names permission, model, and effort changes when known", () => {
  const t = enI18n.t.bind(enI18n);
  const models = [
    { id: "model-alpha", label: "Model A", efforts: ["medium", "high"], defaultEffort: "high" },
    { id: "model-beta", label: "Model B", efforts: ["medium", "high"], defaultEffort: "medium" },
  ];
  assert.equal(
    describeParkedSettingsDiff(
      "claude",
      {
        cli: { model: "model-alpha", effort: "high", permission: "acceptEdits", at: null },
        picked: { activeModel: models[0]!, activeEffort: "high", activePermission: "plan", models },
      },
      t,
    ),
    "permission acceptEdits → plan",
  );
  assert.equal(
    describeParkedSettingsDiff(
      "claude",
      {
        cli: { model: "model-alpha", effort: "high", permission: "plan", at: null },
        picked: { activeModel: models[0]!, activeEffort: "high", activePermission: "plan", models },
      },
      t,
      "acceptEdits",
    ),
    "permission acceptEdits → plan",
    "prefers live resident.permissionMode over transcript cliChoice",
  );
  assert.equal(
    describeParkedSettingsDiff(
      "claude",
      {
        cli: { model: "model-alpha", effort: "medium", permission: "acceptEdits", at: null },
        picked: { activeModel: models[1]!, activeEffort: "high", activePermission: "plan", models },
      },
      t,
    ),
    "permission acceptEdits → plan · model Model A → Model B · effort medium → high",
  );
  assert.equal(describeParkedSettingsDiff("claude", undefined, t), null);
});

test("parkedReasonText covers singular, plural, and zero background tasks across all four languages", () => {
  const enT = enI18n.t.bind(enI18n);
  assert.match(parkedReasonText(1, null, enT), /waiting for 1 background task to finish/);
  assert.match(parkedReasonText(2, null, enT), /waiting for 2 background tasks to finish/);
  assert.match(parkedReasonText(1, "permission acceptEdits → plan", enT), /waiting for 1 background task to finish/);
  assert.match(parkedReasonText(2, "permission acceptEdits → plan", enT), /waiting for 2 background tasks to finish/);

  for (const [lang, i18n] of [
    ["zh-CN", zhI18n],
    ["zh-TW", zhTwI18n],
    ["ja", jaI18n],
  ] as const) {
    const t = i18n.t.bind(i18n);
    assert.equal(parkedReasonText(1, null, t), parkedReasonText(2, null, t).replace("2", "1"), `${lang} without diff`);
    assert.equal(
      parkedReasonText(1, "permission acceptEdits → plan", t),
      parkedReasonText(2, "permission acceptEdits → plan", t).replace("2", "1"),
      `${lang} with diff`,
    );
  }

  const locales = [
    { lang: "en", i18n: enI18n, zeroNeedle: /finishing subtask/, zeroForbidden: /0 background/ },
    { lang: "zh-CN", i18n: zhI18n, zeroNeedle: /正在等刚结束的子任务收尾/, zeroForbidden: /0 个后台任务/ },
    { lang: "zh-TW", i18n: zhTwI18n, zeroNeedle: /正在等剛結束的子工作收尾/, zeroForbidden: /0 個背景工作/ },
    { lang: "ja", i18n: jaI18n, zeroNeedle: /完了直後のサブタスク/, zeroForbidden: /0 件のバックグラウンドタスク/ },
  ];
  for (const { lang, i18n, zeroNeedle, zeroForbidden } of locales) {
    const t = i18n.t.bind(i18n);
    const withDiff = parkedReasonText(0, "permission acceptEdits → plan", t);
    const withoutDiff = parkedReasonText(0, null, t);
    assert.match(withDiff, zeroNeedle, `${lang} with diff`);
    assert.match(withoutDiff, zeroNeedle, `${lang} without diff`);
    assert.doesNotMatch(withDiff, zeroForbidden, `${lang} must not mention 0 tasks`);
    assert.doesNotMatch(withoutDiff, zeroForbidden, `${lang} must not mention 0 tasks`);
  }
});

test("restartConfirmMessage uses exact background and resident.scheduled counts and omits scheduled when zero", () => {
  const zhT = zhI18n.t.bind(zhI18n);
  assert.match(restartConfirmMessage(2, 1, zhT), /会终止 2 个后台任务和 1 个定时任务/);
  assert.match(restartConfirmMessage(2, 0, zhT), /会终止 2 个后台任务。/);
  assert.doesNotMatch(restartConfirmMessage(2, 0, zhT), /定时任务|\/loop/);
  assert.match(restartConfirmMessage(0, 2, zhT), /会终止正在收尾的子任务和 2 个定时任务/);
  assert.match(restartConfirmMessage(0, 0, zhT), /会终止正在收尾的子任务。/);
  assert.doesNotMatch(restartConfirmMessage(0, 0, zhT), /定时任务|\/loop/);

  const enT = enI18n.t.bind(enI18n);
  assert.match(restartConfirmMessage(2, 1, enT), /2 background tasks and 1 scheduled task/);
  assert.match(restartConfirmMessage(1, 2, enT), /1 background task and 2 scheduled tasks/);
  assert.doesNotMatch(restartConfirmMessage(1, 0, enT), /scheduled task/);
  assert.match(restartConfirmMessage(0, 1, enT), /finishing subtask and 1 scheduled task/);
  assert.doesNotMatch(restartConfirmMessage(0, 0, enT), /scheduled task/);
});

test("ServerQueueList draws amber parked reason only when parked, switches reason while restarting, and keeps Restart & send during drop", () => {
  // Not parked: no parked reason drawn
  const normalHtml = renderToStaticMarkup(
    <I18nextProvider i18n={enI18n}>
      <ServerQueueList
        source="claude"
        messages={[{ id: "q1", text: "ordinary queued message", steered: false }]}
        pendingId={null}
        restartId={null}
        parkedReason={null}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.doesNotMatch(normalHtml, /data-parked-reason/);
  assert.doesNotMatch(normalHtml, /data-queue-restart/);

  // Parked: amber text-warn reason line, labeled button, waiting badge
  const parkedHtml = renderToStaticMarkup(
    <I18nextProvider i18n={zhI18n}>
      <ServerQueueList
        source="claude"
        messages={[{ id: "q1", text: "切到 plan 模式审查", steered: false }]}
        pendingId={null}
        restartId="q1"
        parkedReason={parkedReasonText(2, "权限 acceptEdits → plan", zhI18n.t.bind(zhI18n))}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.match(parkedHtml, /重启并发送/);
  assert.match(parkedHtml, /等待后台任务/);
  assert.doesNotMatch(parkedHtml, /已收下/);
  assert.doesNotMatch(parkedHtml, /data-queue-busy-hint/);
  assert.match(parkedHtml, /data-parked-reason=""[^>]*text-warn/);
  assert.match(parkedHtml, /权限 acceptEdits → plan/);
  assert.match(parkedHtml, /2 个后台任务/);
  assert.match(parkedHtml, /超时后会自动重启/);

  // Dropping (DELETE in flight): buttons disabled, does NOT mislabel as restarting
  const droppingHtml = renderToStaticMarkup(
    <I18nextProvider i18n={zhI18n}>
      <ServerQueueList
        source="claude"
        messages={[{ id: "q1", text: "切到 plan 模式审查", steered: false }]}
        pendingId="q1"
        pendingAction="drop"
        restartId="q1"
        parkedReason={parkedReasonText(2, "权限 acceptEdits → plan", zhI18n.t.bind(zhI18n))}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.match(droppingHtml, /重启并发送/, "drop keeps Restart & send label");
  assert.doesNotMatch(droppingHtml, /正在重启…/, "drop never shows Restarting…");
  assert.doesNotMatch(droppingHtml, /data-live=""/, "drop never shows LiveDot");
  assert.match(droppingHtml, /等待后台任务/, "drop keeps waiting badge visible");
  assert.match(droppingHtml, /2 个后台任务/, "drop keeps parked reason text");
  assert.equal(droppingHtml.match(/disabled=""/g)?.length, 2, "both buttons disabled during drop");

  // Restarting: LiveDot + Restarting…, hides waiting badge, switches reason line to restarting copy
  const restartingHtml = renderToStaticMarkup(
    <I18nextProvider i18n={zhI18n}>
      <ServerQueueList
        source="claude"
        messages={[{ id: "q1", text: "切到 plan 模式审查", steered: false }]}
        pendingId="q1"
        pendingAction="restart"
        restartId="q1"
        parkedReason={parkedReasonText(2, null, zhI18n.t.bind(zhI18n))}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.match(restartingHtml, /正在重启…/);
  assert.doesNotMatch(restartingHtml, /等待后台任务/, "hides waiting badge once restart is active");
  assert.match(restartingHtml, /正在重启，会话进程会用这条消息要的设置重新起来/, "switches reason line while restarting");
  assert.doesNotMatch(restartingHtml, /2 个后台任务/, "no longer claims to wait on background tasks while restarting");
  assert.match(restartingHtml, /data-live=""/, "uses LiveDot instead of spinning SVG");
  assert.doesNotMatch(restartingHtml, /animate-spin/, "no spinning SVG while restarting");
  assert.equal(restartingHtml.match(/disabled=""/g)?.length, 2, "both Restarting and remove buttons are disabled");

  // Failure notice: bound to qid + rowId, sans font, anchored directly under parked row
  const failedNotice = queueFailureNotice(new Error("process exit timeout"), zhI18n.t.bind(zhI18n), {
    restart: true,
    rowId: "q1",
  });
  assert.equal(failedNotice.sans, true);
  assert.equal(failedNotice.qid, "q1", "bound to qid so it clears when the row leaves");
  assert.equal(failedNotice.rowId, "q1");
  assert.equal(failedNotice.text, "重启失败：process exit timeout");
  assert.equal(noticeInForce(failedNotice, [{ id: "q2" }]), null, "clears once q1 leaves the queue");

  const failedHtml = renderToStaticMarkup(
    <I18nextProvider i18n={zhI18n}>
      <ServerQueueList
        source="claude"
        messages={[
          { id: "q1", text: "切到 plan 模式审查", steered: false },
          { id: "q2", text: "后面的排队消息", steered: false },
        ]}
        pendingId={null}
        restartId="q1"
        parkedReason={parkedReasonText(2, null, zhI18n.t.bind(zhI18n))}
        notice={failedNotice}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.match(failedHtml, /font-sans[^"]*text-danger[^>]*>重启失败：process exit timeout/);
  assert.ok(
    failedHtml.indexOf("重启失败：process exit timeout") < failedHtml.indexOf("后面的排队消息"),
    "failure notice renders directly under the parked row, before subsequent rows",
  );
});

test("queueFailureNotice maps QueueRestartTimeout to amber warning, not danger", () => {
  const notice = queueFailureNotice(new QueueRestartTimeout(), (k) => k, { restart: true, rowId: "q1" });
  assert.equal(notice.tone, "warn");
  assert.equal(notice.rowId, "q1");
  assert.match(notice.text, /Still restarting/);
  assert.equal(notice.qid, undefined);
  assert.deepEqual(noticeInForce(notice, []), notice, "survives queue emptying");
});

test("ServerQueue handles drop vs restart, failure retry to success, row-exit failure cleanup, 30s timeout lock, and session switch", async (t) => {
  let mode: "ok" | "fail" | "timeout" = "ok";
  let holdDrop = false;
  let changed = 0;
  let steerCalls = 0;
  let dropCalls = 0;
  let releaseOk: (() => void) | null = null;
  let releaseDrop: (() => void) | null = null;
  const origTimeout = AbortSignal.timeout;
  t.after(() => {
    AbortSignal.timeout = origTimeout;
  });

  const transport: Transport = {
    fetch: async (request: Request) => {
      if (request.method === "DELETE") {
        dropCalls += 1;
        if (holdDrop) {
          await new Promise<void>((resolve) => {
            releaseDrop = resolve;
          });
        }
        return Response.json({});
      }
      steerCalls += 1;
      if (mode === "ok") {
        await new Promise<void>((resolve) => {
          releaseOk = resolve;
        });
        return Response.json({});
      }
      if (mode === "fail") {
        return Response.json(
          { error: "restart_failed", hint: "session process did not exit within 15s" },
          { status: 409 },
        );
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
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const parkedResident = {
    phase: "idle",
    queued: 2,
    queuedMessages: [
      { id: "q-1", text: "run plan review", steered: false },
      { id: "q-2", text: "second queued follow-up", steered: false },
    ],
    background: 2,
    scheduled: 1,
    tasks: [],
    awaitingBackground: true,
    stalled: false,
  } as unknown as ResidentInfo;

  let setResident!: (r: ResidentInfo) => void;
  let setSessionId!: (id: string) => void;
  function Wrapper() {
    const [res, setRes] = React.useState<ResidentInfo>(parkedResident);
    const [sid, setSid] = React.useState("s-lifecycle");
    setResident = setRes;
    setSessionId = setSid;
    return (
      <I18nextProvider i18n={enI18n}>
        <ServerQueue source="claude" id={sid} resident={res} onChanged={() => { changed += 1; }} />
        <ConfirmHost />
      </I18nextProvider>
    );
  }

  let page!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    page = await harness.mountTree(<Wrapper />, { withRouter: false });
  });
  t.after(() => page.unmount());

  const parkedRow = () => document.querySelector<HTMLElement>('[data-queue-row="parked"]');
  const restartBtn = () => document.querySelector<HTMLButtonElement>("[data-queue-restart]");
  const dropBtn = () => parkedRow()?.querySelector<HTMLButtonElement>('button[title="remove from queue"]') ?? null;

  // 0. L1: Dropping parked row disables buttons without showing Restarting… or hiding waiting badge
  holdDrop = true;
  await act(async () => void click(dropBtn()!));
  await until("drop in flight disables buttons", () => restartBtn()?.disabled === true);
  assert.equal(dropCalls, 1);
  assert.match(restartBtn()!.textContent ?? "", /Restart & send/, "drop keeps Restart & send text");
  assert.equal(restartBtn()!.querySelector('[data-live]'), null, "drop does not show LiveDot");
  assert.ok(parkedRow()?.querySelector("[data-parked-status]"), "drop keeps waiting badge");
  assert.match(parkedRow()?.querySelector("[data-parked-reason]")?.textContent ?? "", /2 background tasks/);
  await act(async () => {
    releaseDrop?.();
    await sleep(20);
  });
  await until("drop finishes and buttons re-enable", () => restartBtn()?.disabled === false);
  holdDrop = false;

  // 1. Failure -> verify localized sans-serif notice -> L2: row leaves clears failure banner
  mode = "fail";
  await act(async () => void click(restartBtn()!));
  await until("confirm dialog for fail", () => dialogButton("restart") !== null);
  assert.match(dialog()!.textContent ?? "", /2 background tasks and 1 scheduled task/);
  await act(async () => void click(dialogButton("restart")!));
  await until("danger notice under parked row", () => parkedRow()?.querySelector('[data-queue-notice-banner="danger"]') !== null);
  const dangerBanner = parkedRow()!.querySelector('[data-queue-notice-banner="danger"]')!;
  assert.match(dangerBanner.textContent ?? "", /Restart failed: session process did not exit within 15s/);
  assert.match(dangerBanner.className, /\bfont-sans\b/, "failure uses body sans font");
  assert.equal(restartBtn()!.disabled, false, "button is clickable again for retry");

  // L2: When q-1 leaves the queue on its own, the failure banner disappears instead of falling to the bottom
  await act(async () => {
    setResident({
      ...parkedResident,
      queued: 1,
      queuedMessages: [{ id: "q-2", text: "second queued follow-up", steered: false }],
      awaitingBackground: false,
    } as unknown as ResidentInfo);
  });
  await until("failure banner clears when parked row leaves", () => document.querySelector('[data-queue-notice-banner="danger"]') === null);

  // 2. L6b: Failure followed by actual second click retry -> second POST -> restarting (L4 reason) -> success
  await act(async () => setResident(parkedResident));
  await until("parked row restored", () => restartBtn() !== null);
  const callsBeforeFailRetry = steerCalls;
  await act(async () => void click(restartBtn()!));
  await until("confirm fail attempt", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("fail banner shown before retry", () => parkedRow()?.querySelector('[data-queue-notice-banner="danger"]') !== null);
  assert.equal(steerCalls, callsBeforeFailRetry + 1);

  // Retry: click Restart & send a second time and succeed
  mode = "ok";
  await act(async () => void click(restartBtn()!));
  await until("confirm dialog for retry", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("restarting state on retry", () => restartBtn()?.getAttribute("aria-busy") === "true");
  assert.equal(steerCalls, callsBeforeFailRetry + 2, "second POST .../steer sent on retry");
  assert.match(restartBtn()!.textContent ?? "", /Restarting…/);
  assert.equal(parkedRow()?.querySelector("[data-parked-status]"), null, "waiting badge hidden while restarting");
  assert.match(
    parkedRow()?.querySelector("[data-parked-reason]")?.textContent ?? "",
    /restarting — the session is coming back/,
    "L4: reason line switches to restarting copy",
  );
  assert.ok(restartBtn()!.querySelector('[data-live][data-shape="dot"]'), "LiveDot shown");
  assert.equal(document.querySelector('[data-queue-row="parked"] .animate-spin'), null, "no spinning SVG");

  await act(async () => {
    releaseOk?.();
    await sleep(20);
    setResident({ ...parkedResident, queued: 0, queuedMessages: [], awaitingBackground: false, background: 0 } as unknown as ResidentInfo);
  });
  await until("success confirmation persists after row leaves", () => document.querySelector('[data-queue-notice-banner="ok"]') !== null);
  assert.match(document.querySelector('[data-queue-notice-banner="ok"]')!.textContent ?? "", /Restarted — message sent/);
  assert.equal(parkedRow(), null);

  // Session switch hides notice belonging to the previous session
  await act(async () => setSessionId("s-other"));
  await until("notice hidden on another session", () => document.querySelector('[data-queue-notice-banner="ok"]') === null);

  // 3. Test 30s timeout -> amber notice under parked row + L4 restarting reason + locked against duplicate restarts
  await act(async () => {
    setSessionId("s-lifecycle");
    setResident(parkedResident);
  });
  await until("parked row back for timeout test", () => restartBtn() !== null);
  mode = "timeout";
  AbortSignal.timeout = () => {
    const controller = new AbortController();
    setTimeout(() => controller.abort(new DOMException("timed out", "TimeoutError")), 40);
    return controller.signal;
  };
  const readsBefore = changed;
  const callsBeforeTimeout = steerCalls;
  await act(async () => void click(restartBtn()!));
  await until("confirm dialog for timeout", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("amber timeout notice under parked row", () => parkedRow()?.querySelector('[data-queue-notice-banner="warn"]') !== null);
  assert.match(parkedRow()!.querySelector('[data-queue-notice-banner="warn"]')!.textContent ?? "", /Still restarting/);
  assert.match(
    parkedRow()!.querySelector("[data-parked-reason]")?.textContent ?? "",
    /restarting — the session is coming back/,
    "L4: reason line stays on restarting copy during 30s lock",
  );
  assert.ok(changed > readsBefore, "session state re-read triggered on timeout");
  assert.equal(steerCalls, callsBeforeTimeout + 1, "exactly one steer call sent");
  assert.equal(restartBtn()!.disabled, true, "Restarting… button remains disabled after 30s timeout");
  assert.equal(dropBtn()!.disabled, true, "remove button remains disabled after 30s timeout");

  await act(async () => {
    click(restartBtn()!);
    await sleep(30);
  });
  assert.equal(dialog(), null, "no confirm dialog opens while locked after timeout");
  assert.equal(steerCalls, callsBeforeTimeout + 1, "no duplicate restart request sent after 30s timeout");

  // Once session state changes, lock clears and reason line restores to waiting copy
  await act(async () => {
    setResident({ ...parkedResident, background: 1 } as unknown as ResidentInfo);
  });
  await until("lock clears when session state changes", () => restartBtn()?.disabled === false);
  assert.equal(parkedRow()?.querySelector('[data-queue-notice-banner="warn"]'), null, "stale timeout notice clears on state change");
  assert.match(parkedRow()?.querySelector("[data-parked-reason]")?.textContent ?? "", /1 background task/);
});

test("ServerQueue does not schedule timers or setState when unmounted while a restart request is in flight", async (t) => {
  let release!: () => void;
  let changed = 0;
  const origSetTimeout = globalThis.setTimeout;
  const scheduledAfterUnmount: number[] = [];
  let unmounted = false;
  t.after(() => {
    globalThis.setTimeout = origSetTimeout;
  });

  const transport: Transport = {
    fetch: async () => {
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const resident = {
    phase: "idle",
    queued: 1,
    queuedMessages: [{ id: "q-unmount", text: "switch permission", steered: false }],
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
        <ServerQueue source="claude" id="s-unmount" resident={resident} onChanged={() => { changed += 1; }} />
        <ConfirmHost />
      </I18nextProvider>,
      { withRouter: false },
    );
  });

  await act(async () => void click(document.querySelector("[data-queue-restart]")!));
  await until("confirm dialog opens", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("restart in flight", () => document.querySelector('[data-queue-restart][aria-busy="true"]') !== null);

  // Unmount while mutation is still in flight, then intercept 4000ms timer registrations
  await act(async () => page.unmount());
  unmounted = true;
  globalThis.setTimeout = ((fn: TimerHandler, ms?: number, ...args: unknown[]) => {
    if (unmounted && ms === 4_000) scheduledAfterUnmount.push(ms);
    return origSetTimeout(fn, ms, ...args);
  }) as typeof setTimeout;

  await act(async () => {
    release();
    await sleep(40);
  });
  assert.deepEqual(scheduledAfterUnmount, [], "no 4s success timer scheduled after unmount");
  assert.equal(changed, 0, "onChanged not called after unmount");
});

test("ServerQueue notifies onDropped after unmount so remounting does not show a ghost delivery preview", async (t) => {
  let releaseDrop!: () => void;
  const dropped: string[] = [];

  const transport: Transport = {
    fetch: async (request: Request) => {
      assert.equal(request.method, "DELETE");
      await new Promise<void>((resolve) => {
        releaseDrop = resolve;
      });
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const sessionKey = "local:claude:s-drop-unmount";
  seedDeliveryPreview(sessionKey, {
    id: "local:drop-unmount",
    text: "queued before drop",
    after: 0,
    sending: false,
    queueId: "q-drop-unmount",
    seenInQueue: true,
  });

  function Harness({ resident }: { resident: ResidentInfo }) {
    const delivery = useDeliveryPreviews(
      sessionKey,
      { items: [], startIndex: 0, totalItems: 0, queue: resident.queuedMessages },
      true,
    );
    return (
      <I18nextProvider i18n={enI18n}>
        <DeliveryPreviews messages={delivery.previews} />
        <ServerQueue
          source="claude"
          id="s-drop-unmount"
          resident={resident}
          onChanged={noop}
          onDropped={(queueId) => {
            dropped.push(queueId);
            delivery.change({ type: "drop", queueId });
          }}
        />
      </I18nextProvider>
    );
  }

  const withQueued = {
    phase: "idle",
    queued: 1,
    queuedMessages: [{ id: "q-drop-unmount", text: "queued before drop", steered: false }],
    background: 0,
    scheduled: 0,
    tasks: [],
    awaitingBackground: false,
    stalled: false,
  } as unknown as ResidentInfo;

  let first!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    first = await harness.mountTree(<Harness resident={withQueued} />, { withRouter: false });
  });

  const dropBtn = document.querySelector<HTMLButtonElement>('button[title="remove from queue"]');
  assert.ok(dropBtn, "remove button rendered");
  await act(async () => void click(dropBtn));
  await until("DELETE in flight disables remove button", () => dropBtn.disabled === true);

  // Unmount while DELETE is still in flight, then let DELETE succeed.
  await act(async () => first.unmount());
  await act(async () => {
    releaseDrop();
    await sleep(40);
  });
  assert.deepEqual(dropped, ["q-drop-unmount"], "onDropped still runs after unmount");

  // Remount with the dropped row gone from the server queue: no ghost preview appears.
  const afterDrop = { ...withQueued, queued: 0, queuedMessages: [] } as unknown as ResidentInfo;
  let remounted!: Awaited<ReturnType<typeof harness.mountTree>>;
  await act(async () => {
    remounted = await harness.mountTree(<Harness resident={afterDrop} />, { withRouter: false });
  });
  t.after(() => remounted.unmount());

  assert.doesNotMatch(document.body.textContent ?? "", /sent — waiting for transcript/, "no ghost waiting preview");
  assert.doesNotMatch(document.body.textContent ?? "", /queued before drop/, "dropped message text does not reappear");
});
