// Parked queue-head restart action ("Restart & send"), visible reason line,
// and full lifecycle states: confirm -> restarting (LiveDot) -> timed success,
// server refusal with localized sans-serif prefix under the parked row, and
// 30s timeout keeping buttons locked against duplicate restarts until state changes.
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

test("parkedReasonText never says 0 background tasks in any supported language", () => {
  const locales = [
    { lang: "en", i18n: enI18n, zeroNeedle: /finishing subtask/, zeroForbidden: /0 background/ },
    { lang: "zh-CN", i18n: zhI18n, zeroNeedle: /正在等刚结束的子任务收尾/, zeroForbidden: /0 个后台任务/ },
    {
      lang: "zh-TW",
      i18n: makeI18n({ lng: "zh-TW", resources: { "zh-TW": { translation: zhTW } }, keySeparator: false, nsSeparator: false }),
      zeroNeedle: /正在等剛結束的子工作收尾/,
      zeroForbidden: /0 個背景工作/,
    },
    {
      lang: "ja",
      i18n: makeI18n({ lng: "ja", resources: { ja: { translation: ja } }, keySeparator: false, nsSeparator: false }),
      zeroNeedle: /完了直後のサブタスク/,
      zeroForbidden: /0 件のバックグラウンドタスク/,
    },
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

test("ServerQueueList draws labeled Restart & send, hides waiting badge while restarting, and anchors restart failure in sans font under the parked row", () => {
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
  assert.doesNotMatch(parkedHtml, /已送达/);
  assert.match(parkedHtml, /权限 acceptEdits → plan/);
  assert.match(parkedHtml, /2 个后台任务/);
  assert.match(parkedHtml, /超时后会自动重启/);

  const restartingHtml = renderToStaticMarkup(
    <I18nextProvider i18n={zhI18n}>
      <ServerQueueList
        source="claude"
        messages={[{ id: "q1", text: "切到 plan 模式审查", steered: false }]}
        pendingId="q1"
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
  assert.match(restartingHtml, /data-live=""/, "uses LiveDot instead of spinning SVG");
  assert.doesNotMatch(restartingHtml, /animate-spin/, "no spinning SVG while restarting");
  assert.equal(restartingHtml.match(/disabled=""/g)?.length, 2, "both Restarting and remove buttons are disabled");

  const failedNotice = queueFailureNotice(new Error("process exit timeout"), zhI18n.t.bind(zhI18n), {
    restart: true,
    rowId: "q1",
  });
  assert.equal(failedNotice.sans, true);
  assert.equal(failedNotice.rowId, "q1");
  assert.equal(failedNotice.text, "重启失败：process exit timeout");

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

test("ServerQueue shows restarting state, timed success confirmation, failure retry, and locks out duplicate restarts after 30s timeout until state changes", async (t) => {
  let mode: "ok" | "fail" | "timeout" = "ok";
  let changed = 0;
  let steerCalls = 0;
  let releaseOk: (() => void) | null = null;
  const origTimeout = AbortSignal.timeout;
  t.after(() => {
    AbortSignal.timeout = origTimeout;
  });

  const transport: Transport = {
    fetch: async (request: Request) => {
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
  function Wrapper() {
    const [res, setRes] = React.useState<ResidentInfo>(parkedResident);
    setResident = setRes;
    return (
      <I18nextProvider i18n={enI18n}>
        <ServerQueue source="claude" id="s-lifecycle" resident={res} onChanged={() => { changed += 1; }} />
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

  // 1. Click Restart & send -> confirm -> in-flight LiveDot state -> success persists after row leaves
  await act(async () => void click(restartBtn()!));
  await until("confirm dialog", () => dialogButton("restart") !== null);
  assert.match(dialog()!.textContent ?? "", /2 background tasks and 1 scheduled task/);
  await act(async () => void click(dialogButton("restart")!));
  await until("restarting state", () => restartBtn()?.getAttribute("aria-busy") === "true");
  assert.match(restartBtn()!.textContent ?? "", /Restarting…/);
  assert.equal(parkedRow()?.querySelector("[data-parked-status]"), null, "waiting badge hidden while restarting");
  assert.ok(restartBtn()!.querySelector('[data-live][data-shape="dot"]'), "LiveDot shown");
  assert.equal(document.querySelector('[data-queue-row="parked"] .animate-spin'), null, "no spinning SVG");

  // Resolve restart and remove the queue
  await act(async () => {
    releaseOk?.();
    await sleep(20);
    setResident({ ...parkedResident, queued: 0, queuedMessages: [], awaitingBackground: false, background: 0 } as unknown as ResidentInfo);
  });
  await until("success confirmation persists after row leaves", () => document.querySelector('[data-queue-notice-banner="ok"]') !== null);
  assert.match(document.querySelector('[data-queue-notice-banner="ok"]')!.textContent ?? "", /Restarted — message sent/);
  assert.equal(parkedRow(), null);

  // 2. Restore parked row and test failure -> localized prefix directly under parked row + retryable
  mode = "fail";
  await act(async () => setResident(parkedResident));
  await until("parked row restored", () => restartBtn() !== null);
  await act(async () => void click(restartBtn()!));
  await until("confirm dialog for fail", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("danger notice under parked row", () => parkedRow()?.querySelector('[data-queue-notice-banner="danger"]') !== null);
  const dangerBanner = parkedRow()!.querySelector('[data-queue-notice-banner="danger"]')!;
  assert.match(dangerBanner.textContent ?? "", /Restart failed: session process did not exit within 15s/);
  assert.match(dangerBanner.className, /\bfont-sans\b/, "failure uses body sans font");
  assert.equal(restartBtn()!.disabled, false, "button is clickable again for retry");

  // 3. Test 30s timeout -> amber notice under parked row + button locked as Restarting… + cannot trigger second restart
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
  assert.ok(changed > readsBefore, "session state re-read triggered on timeout");
  assert.equal(steerCalls, callsBeforeTimeout + 1, "exactly one steer call sent");

  // Button and remove remain disabled after timeout so user cannot trigger a second restart
  assert.equal(restartBtn()!.disabled, true, "Restarting… button remains disabled after 30s timeout");
  assert.match(restartBtn()!.textContent ?? "", /Restarting…/);
  assert.equal(dropBtn()!.disabled, true, "remove button remains disabled after 30s timeout");

  // Attempting to click again cannot open confirm or fire a second restart
  await act(async () => {
    click(restartBtn()!);
    await sleep(30);
  });
  assert.equal(dialog(), null, "no confirm dialog opens while locked after timeout");
  assert.equal(steerCalls, callsBeforeTimeout + 1, "no duplicate restart request sent after 30s timeout");

  // Once session state changes (e.g. background task count changes or row leaves), lock clears
  await act(async () => {
    setResident({ ...parkedResident, background: 1 } as unknown as ResidentInfo);
  });
  await until("lock clears when session state changes", () => restartBtn()?.disabled === false);
  assert.equal(parkedRow()?.querySelector('[data-queue-notice-banner="warn"]'), null, "stale timeout notice clears on state change");
});
