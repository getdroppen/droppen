import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import i18next from "i18next";
import { initReactI18next } from "react-i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { OutboxList } from "../src/features/sessions/outbox-list.js";
import { DeliveryPreviews } from "../src/features/sessions/delivery-preview-view.js";
import { ServerQueueList, queuedRowState, showQueueBusyHint } from "../src/features/sessions/server-queue.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import { ja } from "../src/i18n/ja.js";
import type { OutgoingMessage } from "../src/features/sessions/send-receipts.js";
import type { ResidentInfo } from "../src/features/sessions/session-activity.js";
import { makeI18n } from "./render.js";
import { I18nextProvider } from "react-i18next";

void i18next.use(initReactI18next).init({
  lng: "zh-CN",
  resources: { "zh-CN": { translation: zhCN } },
  keySeparator: false,
  nsSeparator: false,
});

const noop = () => {};
const outbox = (queue: OutgoingMessage[]) =>
  renderToStaticMarkup(
    <OutboxList
      queue={queue}
      paused={false}
      steering={false}
      headAction="send"
      checking={false}
      onSendHead={noop}
      onSteerHead={noop}
      onResend={noop}
      onCheck={noop}
      onRemove={noop}
    />,
  );

test("the local queue labels each message, in the words the spec gives", () => {
  const html = outbox([
    { clientMessageId: "a", text: "first", state: "unknown" },
    { clientMessageId: "b", text: "second" },
    { clientMessageId: "c", text: "third", state: "unsent" },
  ]);
  assert.match(html, /data-delivery="unknown"/);
  assert.match(html, /未知/);
  assert.match(html, /发出去了但没收到回应，不知道服务端收到没有/, "the title says what unknown means");
  assert.match(html, /已保存/);
  assert.match(html, /只在这台设备上，还没发出/);
  assert.match(html, /未送达，可安全重发/);
  assert.match(html, /正在向服务端确认状态未知的消息是否已送达/, "an unknown head says why nothing behind it moves");
  assert.match(html, /用同一消息 ID 重发/, "the resend of an unsent message keeps its id");
});

test("a message in flight is the preview's to show, not the queue's", () => {
  assert.equal(outbox([{ clientMessageId: "a", text: "going", state: "sending" }]), "");
});

test("server queue rows carry their receipt, and a row nobody named is delivered", () => {
  const messages = [
    { id: "q1", text: "named", steered: false },
    { id: "q2", text: "unnamed", steered: false },
    { id: "q3", text: "steered", steered: true },
  ];
  const receipts = [{ clientMessageId: "c1", status: "queued" as const, qid: "q1", at: "2026-10-01T00:00:00.000Z" }];
  assert.equal(queuedRowState(messages[0]!, receipts, "claude"), "delivered");
  assert.equal(queuedRowState(messages[1]!, receipts, "claude"), "delivered");
  assert.equal(queuedRowState(messages[2]!, receipts, "claude"), "executed", "in claude's stdin is handed over");
  assert.equal(queuedRowState(messages[2]!, receipts, "codex"), "delivered", "codex has not acknowledged it yet");
  const html = renderToStaticMarkup(
    <ServerQueueList
      source="claude"
      messages={messages}
      receipts={receipts}
      pendingId={null}
      restartId={null}
      notice={null}
      onSteer={noop}
      onDrop={noop}
    />,
  );
  assert.match(html, /已收下/);
  assert.match(html, /服务端已收下，在它的队列里等/);
  assert.match(html, /已执行/);
});

test("the preview says accepted or executed, and offers a way back only for a dropped message", () => {
  const html = renderToStaticMarkup(
    <DeliveryPreviews
      messages={[
        { id: "d", text: "queued one", after: 0, sending: false, receipt: "queued" },
        { id: "e", text: "running one", after: 0, sending: false, receipt: "sent" },
      ]}
      onRequeue={noop}
      onDismiss={noop}
    />,
  );
  assert.match(html, /已收下/);
  assert.match(html, /服务端已收下，在它的队列里等/);
  assert.match(html, /已执行/);
  assert.doesNotMatch(html, /<button/, "nothing to do about a message that is fine");

  const dropped = renderToStaticMarkup(
    <DeliveryPreviews
      messages={[{ id: "f", text: "dropped", after: 0, sending: false, receipt: "failed", resend: { text: "dropped" } }]}
      onRequeue={noop}
      onDismiss={noop}
    />,
  );
  assert.match(dropped, /放回待发队列/);
  assert.match(dropped, /<button/);
});

test("ServerQueueList hides steer button for agy and acp while keeping it for claude and codex", () => {
  const messages = [{ id: "q1", text: "queued follow-up", steered: false }];
  const renderFor = (source: "claude" | "codex" | "agy" | "acp") =>
    renderToStaticMarkup(
      <ServerQueueList
        source={source}
        messages={messages}
        pendingId={null}
        restartId={null}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />,
    );

  const agyHtml = renderFor("agy");
  assert.doesNotMatch(agyHtml, /插队递送|立即将这条消息递送到当前 Codex 回合/, "agy hides steer button");
  assert.match(agyHtml, /title="从队列移除"/, "agy keeps remove-from-queue button");

  const acpHtml = renderFor("acp");
  assert.doesNotMatch(acpHtml, /插队递送|立即将这条消息递送到当前 Codex 回合/, "acp hides steer button");
  assert.match(acpHtml, /title="从队列移除"/, "acp keeps remove-from-queue button");

  const claudeHtml = renderFor("claude");
  assert.match(claudeHtml, /title="插队递送：/, "claude keeps steer button");

  const codexHtml = renderFor("codex");
  assert.match(codexHtml, /title="立即将这条消息递送到当前 Codex 回合"/, "codex keeps steer button");
});

test("ReceiptBadge delivered state renders localized accepted label and hover title in all four locales", () => {
  const cases = [
    ["en", {}, "accepted", "accepted by the server — waiting in its queue"],
    ["zh-CN", zhCN, "已收下", "服务端已收下，在它的队列里等"],
    ["zh-TW", zhTW, "已收下", "伺服器已收下，在它的佇列裡等待"],
    ["ja", ja, "受付済み", "サーバーが受け付けました — キューで順番待ち中"],
  ] as const;
  for (const [lng, bundle, label, title] of cases) {
    const inst = makeI18n({ lng, resources: { [lng]: { translation: bundle } }, keySeparator: false, nsSeparator: false });
    const queueHtml = renderToStaticMarkup(
      <I18nextProvider i18n={inst}>
        <ServerQueueList
          source="agy"
          messages={[{ id: "q1", text: "follow-up", steered: false }]}
          receipts={[{ clientMessageId: "c1", status: "queued", qid: "q1", at: "2026-10-01T00:00:00.000Z" }]}
          pendingId={null}
          restartId={null}
          notice={null}
          onSteer={noop}
          onDrop={noop}
        />
      </I18nextProvider>,
    );
    const previewHtml = renderToStaticMarkup(
      <I18nextProvider i18n={inst}>
        <DeliveryPreviews
          messages={[{ id: "p1", text: "follow-up", after: 0, sending: false, receipt: "queued" }]}
          onRequeue={noop}
          onDismiss={noop}
        />
      </I18nextProvider>,
    );
    for (const html of [queueHtml, previewHtml]) {
      assert.ok(html.includes(label), `${lng}: includes label ${label}`);
      assert.ok(html.includes(`title="${title}"`), `${lng}: includes title ${title}`);
    }
  }
});

test("showQueueBusyHint shows only on an active resident turn with non-steered queued messages and suppresses steered-only, null-resident, parked, holding, starting, permission, and question states", () => {
  const waiting = [{ id: "q1", text: "next", steered: false }];
  const steeredOnly = [{ id: "q-steer", text: "steered", steered: true }];
  const mixed = [
    { id: "q-steer", text: "steered", steered: true },
    { id: "q-wait", text: "waiting", steered: false },
  ];
  const baseResident = (over: Partial<ResidentInfo> = {}): ResidentInfo =>
    ({
      phase: "working",
      queued: 1,
      queuedMessages: waiting,
      background: 0,
      tasks: [],
      awaitingBackground: false,
      stalled: false,
      asking: false,
      turnStartedAt: "2026-10-01T00:00:00.000Z",
      ...over,
    }) as ResidentInfo;

  assert.equal(showQueueBusyHint({ messages: waiting, resident: baseResident() }), true, "working turn with queued message");
  assert.equal(showQueueBusyHint({ messages: [], resident: baseResident({ queued: 0, queuedMessages: [] }) }), false, "empty queue");
  assert.equal(
    showQueueBusyHint({ messages: steeredOnly, resident: baseResident({ queuedMessages: steeredOnly }) }),
    false,
    "steered-only queue suppresses busy hint",
  );
  assert.equal(
    showQueueBusyHint({ messages: mixed, resident: baseResident({ queued: 2, queuedMessages: mixed }) }),
    true,
    "mixed steered and ordinary queued messages keep busy hint",
  );
  assert.equal(
    showQueueBusyHint({ messages: waiting, resident: baseResident({ phase: "idle", awaitingBackground: true }) }),
    false,
    "Claude parked / awaitingBackground (idle)",
  );
  assert.equal(
    showQueueBusyHint({ messages: waiting, resident: baseResident({ phase: "working", awaitingBackground: true }) }),
    false,
    "Claude awaitingBackground even if phase is working",
  );
  assert.equal(
    showQueueBusyHint({ messages: waiting, resident: baseResident({ phase: "idle" }) }),
    false,
    "agy rate-limit holding keeps resident phase idle",
  );
  assert.equal(
    showQueueBusyHint({ messages: waiting, resident: baseResident({ phase: "starting" }) }),
    false,
    "starting phase suppresses busy hint",
  );
  assert.equal(
    showQueueBusyHint({ messages: waiting, resident: baseResident(), blockedByPrompt: true }),
    false,
    "pending permission or question suppresses busy hint",
  );
  assert.equal(
    showQueueBusyHint({ messages: waiting, resident: baseResident({ asking: true }) }),
    false,
    "resident.asking suppresses busy hint",
  );
  assert.equal(
    showQueueBusyHint({ messages: waiting, resident: null }),
    false,
    "null resident always returns false",
  );
});

test("ServerQueueList renders the busy hint header across all sources for non-steered queues and hides it when false, parked, or steered-only", () => {
  const zh = makeI18n({ lng: "zh-CN", resources: { "zh-CN": { translation: zhCN } }, keySeparator: false, nsSeparator: false });
  const messages = [{ id: "q1", text: "queued follow-up", steered: false }];
  for (const source of ["claude", "codex", "agy", "acp"] as const) {
    const shown = renderToStaticMarkup(
      <I18nextProvider i18n={zh}>
        <ServerQueueList
          source={source}
          messages={messages}
          busyHint
          pendingId={null}
          restartId={null}
          notice={null}
          onSteer={noop}
          onDrop={noop}
        />
      </I18nextProvider>,
    );
    assert.match(shown, /data-queue-busy-hint=""/, `${source}: busy hint element rendered`);
    assert.match(shown, /agent 正忙，本回合结束后依次执行/, `${source}: zh-CN busy hint text`);
  }

  const steeredOnlyHtml = renderToStaticMarkup(
    <I18nextProvider i18n={zh}>
      <ServerQueueList
        source="claude"
        messages={[{ id: "q-s", text: "steered only", steered: true }]}
        busyHint
        pendingId={null}
        restartId={null}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.doesNotMatch(steeredOnlyHtml, /data-queue-busy-hint/, "steered-only queue suppresses busy hint");

  const mixedHtml = renderToStaticMarkup(
    <I18nextProvider i18n={zh}>
      <ServerQueueList
        source="claude"
        messages={[
          { id: "q-s", text: "steered first", steered: true },
          { id: "q-w", text: "normal second", steered: false },
        ]}
        busyHint
        pendingId={null}
        restartId={null}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.match(mixedHtml, /data-queue-busy-hint=""/, "mixed steered + normal queue shows busy hint");

  const hidden = renderToStaticMarkup(
    <I18nextProvider i18n={zh}>
      <ServerQueueList
        source="agy"
        messages={messages}
        busyHint={false}
        pendingId={null}
        restartId={null}
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.doesNotMatch(hidden, /data-queue-busy-hint/);
  assert.doesNotMatch(hidden, /本回合结束后依次执行/);

  const parked = renderToStaticMarkup(
    <I18nextProvider i18n={zh}>
      <ServerQueueList
        source="claude"
        messages={messages}
        busyHint
        pendingId={null}
        restartId="q1"
        parkedReason="waiting"
        notice={null}
        onSteer={noop}
        onDrop={noop}
      />
    </I18nextProvider>,
  );
  assert.doesNotMatch(parked, /data-queue-busy-hint/, "parked head suppresses busy hint even if busyHint prop is true");
});
