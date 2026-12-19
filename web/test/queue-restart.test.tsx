// Parked queue-head restart action ("Restart & send"), visible reason line,
// and full lifecycle states: confirm -> restarting (LiveDot) -> timed success,
// server refusal with retry, and 30s timeout with session state re-read.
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
        cli: { model: "model-alpha", effort: "medium", permission: "acceptEdits", at: null },
        picked: { activeModel: models[1]!, activeEffort: "high", activePermission: "plan", models },
      },
      t,
    ),
    "permission acceptEdits → plan · model Model A → Model B · effort medium → high",
  );
  assert.equal(
    describeParkedSettingsDiff(
      "claude",
      {
        cli: { model: "model-alpha", effort: "high", permission: "plan", at: null },
        picked: { activeModel: models[0]!, activeEffort: "high", activePermission: "plan", models },
      },
      t,
    ),
    null,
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

test("restartConfirmMessage names scheduled tasks alongside background count", () => {
  const t = zhI18n.t.bind(zhI18n);
  assert.match(restartConfirmMessage(2, t), /2 个后台任务.*\/loop/);
  assert.match(restartConfirmMessage(1, t), /1 个后台任务.*\/loop/);
  assert.match(restartConfirmMessage(0, t), /正在收尾的子任务.*\/loop/);
});

test("ServerQueueList draws labeled Restart & send, waiting status, visible reason, and LiveDot while restarting", () => {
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
  assert.match(restartingHtml, /data-live=""/, "uses LiveDot instead of spinning SVG");
  assert.doesNotMatch(restartingHtml, /animate-spin/, "no spinning SVG while restarting");
  assert.equal(restartingHtml.match(/disabled=""/g)?.length, 2, "both Restarting and remove buttons are disabled");
});

test("queueFailureNotice maps QueueRestartTimeout to amber warning, not danger", () => {
  const notice = queueFailureNotice(new QueueRestartTimeout(), (k) => k);
  assert.equal(notice.tone, "warn");
  assert.match(notice.text, /Still restarting/);
  assert.equal(notice.qid, undefined);
  assert.deepEqual(noticeInForce(notice, []), notice, "survives queue emptying");
});

test("ServerQueue shows restarting state, timed success confirmation after row leaves, failure retry, and timeout state re-read", async (t) => {
  let mode: "ok" | "fail" | "timeout" = "ok";
  let changed = 0;
  let releaseOk: (() => void) | null = null;
  const origTimeout = AbortSignal.timeout;
  t.after(() => {
    AbortSignal.timeout = origTimeout;
  });

  const transport: Transport = {
    fetch: async (request: Request) => {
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
    queued: 1,
    queuedMessages: [{ id: "q-1", text: "run plan review", steered: false }],
    background: 2,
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

  // 1. Click Restart & send -> confirm -> in-flight LiveDot state -> success persists after row leaves
  const restartBtn = () => document.querySelector<HTMLButtonElement>("[data-queue-restart]");
  await act(async () => void click(restartBtn()!));
  await until("confirm dialog", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("restarting state", () => restartBtn()?.getAttribute("aria-busy") === "true");
  assert.match(restartBtn()!.textContent ?? "", /Restarting…/);
  assert.ok(restartBtn()!.querySelector('[data-live][data-shape="dot"]'), "LiveDot shown");
  assert.equal(document.querySelector('[data-queue-row="parked"] .animate-spin'), null, "no spinning SVG");

  // Resolve restart and remove the row from resident
  await act(async () => {
    releaseOk?.();
    await sleep(20);
    setResident({ ...parkedResident, queued: 0, queuedMessages: [], awaitingBackground: false, background: 0 } as unknown as ResidentInfo);
  });
  await until("success confirmation persists after row leaves", () => document.querySelector('[data-queue-notice-banner="ok"]') !== null);
  assert.match(document.querySelector('[data-queue-notice-banner="ok"]')!.textContent ?? "", /Restarted — message sent/);
  assert.equal(document.querySelector('[data-queue-row="parked"]'), null);

  // 2. Restore parked row and test failure -> server error in danger + button re-enabled for retry
  mode = "fail";
  await act(async () => setResident(parkedResident));
  await until("parked row restored", () => restartBtn() !== null);
  await act(async () => void click(restartBtn()!));
  await until("confirm dialog for fail", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("danger notice", () => document.querySelector('[data-queue-notice-banner="danger"]') !== null);
  assert.match(document.querySelector('[data-queue-notice-banner="danger"]')!.textContent ?? "", /session process did not exit within 15s/);
  assert.equal(restartBtn()!.disabled, false, "button is clickable again for retry");

  // 3. Test 30s timeout -> amber warn notice + onChanged() re-read
  mode = "timeout";
  AbortSignal.timeout = () => {
    const controller = new AbortController();
    setTimeout(() => controller.abort(new DOMException("timed out", "TimeoutError")), 40);
    return controller.signal;
  };
  const readsBefore = changed;
  await act(async () => void click(restartBtn()!));
  await until("confirm dialog for timeout", () => dialogButton("restart") !== null);
  await act(async () => void click(dialogButton("restart")!));
  await until("amber timeout notice", () => document.querySelector('[data-queue-notice-banner="warn"]') !== null);
  assert.match(document.querySelector('[data-queue-notice-banner="warn"]')!.textContent ?? "", /Still restarting/);
  assert.ok(changed > readsBefore, "session state re-read triggered on timeout");
});
