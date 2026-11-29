import assert from "node:assert/strict";
import { test } from "node:test";
import {
  parseCrossSessionEnvelope,
  parseDecisionReceipt,
  safeHttpUrl,
  structuredSenderLabel,
  structuredUserMessageOf,
  unescapeXml,
} from "../src/features/sessions/structured-messages.js";

const DECISION_XML = `<decision id="01a22731-ff9c-756b-8879-782d5b13ed30" issue="DD-473" answered_by="user" answered_at="2026-11-29T12:56:39.421Z">
  <question>【扣费】网关侧 balance_revision 配合改动指定谁负责？
背景：S0 要求网关（apex-edge-gateway）只接受版本号更大的余额快照，需要指定网关侧负责人。
报告：/Users/kilerd/Documents/Projects/consume-research/report.md（§1）</question>
  <choice>apex-edge-gateway-d5（claude/5f052b91）（推荐）</choice>
  <reply>先按方案 A 推进，
顺便把回滚开关加上。</reply>
  <worker_or_pr>steward (DD-473 balance_revision 负责人)</worker_or_pr>
  <link>https://dont-do-production.up.railway.app/all?todo=01a2266b-9706-745f-9fe3-c5434e70f20e&amp;view=detail</link>
</decision>`;

const STATUS_XML = `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="error" subject="claude/w1" subject-name="@worker &quot;a&quot;" status="error" error="usage_limit" since="2026-11-29T00:00:00.000Z" sent="2026-11-29T00:07:00.000Z" id="q-1" depth="3">

[status] claude/w1 (@worker "a") stopped on an error (usage or quota limit).
error: usage_limit — account quota exhausted
last message: Ran tests and hit quota on final check.
waiting for: 7m (since 2026-11-29T00:00:00.000Z)
An automatic receipt from Droppen, not a message from the session: do not reply.
</cross-session-message>`;

test("unescapeXml decodes standard XML entities once without double-decoding", () => {
  assert.equal(unescapeXml("&quot;a&quot; &amp; &lt;b&gt; &apos;c&apos;"), '"a" & <b> \'c\'');
  assert.equal(unescapeXml("&amp;lt;tag&amp;gt;"), "&lt;tag&gt;");
});

test("safeHttpUrl allows only http/https links and rejects unsafe schemes", () => {
  assert.equal(
    safeHttpUrl("https://dont-do-production.up.railway.app/all?todo=123"),
    "https://dont-do-production.up.railway.app/all?todo=123",
  );
  assert.equal(safeHttpUrl("http://localhost:8700/test"), "http://localhost:8700/test");
  assert.equal(safeHttpUrl("javascript:alert(1)"), null);
  assert.equal(safeHttpUrl("data:text/html,<script>alert(1)</script>"), null);
  assert.equal(safeHttpUrl("not a url"), null);
  assert.equal(safeHttpUrl(""), null);
});

test("parses standalone dont-do <decision> XML preserving newlines and decoding entities", () => {
  const parsed = structuredUserMessageOf(DECISION_XML);
  assert.ok(parsed && parsed.kind === "decision");
  assert.equal(parsed.id, "01a22731-ff9c-756b-8879-782d5b13ed30");
  assert.equal(parsed.issue, "DD-473");
  assert.equal(parsed.answeredBy, "user");
  assert.equal(parsed.answeredAt, "2026-11-29T12:56:39.421Z");
  assert.match(parsed.question ?? "", /balance_revision 配合改动指定谁负责？\n背景：/);
  assert.deepEqual(parsed.choices, ["apex-edge-gateway-d5（claude/5f052b91）（推荐）"]);
  assert.equal(parsed.reply, "先按方案 A 推进，\n顺便把回滚开关加上。");
  assert.equal(parsed.workerOrPr, "steward (DD-473 balance_revision 负责人)");
  assert.equal(
    parsed.link,
    "https://dont-do-production.up.railway.app/all?todo=01a2266b-9706-745f-9fe3-c5434e70f20e&view=detail",
  );
  assert.equal(parsed.envelope, null);
  assert.equal(parsed.raw, DECISION_XML);
  assert.equal(structuredSenderLabel(parsed, "外部投递"), "外部投递");
});

test("parses <decision> wrapped inside <cross-session-message> and keeps envelope sender", () => {
  const wrapped = `<cross-session-message from="claude/273933a8" from-name="dont-do（代老板转达）" hop="1">\n\n${DECISION_XML}\n</cross-session-message>`;
  const parsed = structuredUserMessageOf(wrapped);
  assert.ok(parsed && parsed.kind === "decision");
  assert.equal(parsed.issue, "DD-473");
  assert.equal(parsed.envelope?.fromName, "dont-do（代老板转达）");
  assert.equal(parsed.envelope?.fromRef, "claude/273933a8");
  assert.equal(parsed.envelope?.hop, "1");
  assert.equal(parsed.raw, wrapped);
  assert.equal(structuredSenderLabel(parsed, "外部投递"), "dont-do（代老板转达）");
});

test("rejects unsafe link protocols inside <decision> while keeping rawLink", () => {
  const unsafe = `<decision issue="DD-999"><question>Pick one</question><link>javascript:alert(1)</link></decision>`;
  const parsed = parseDecisionReceipt(unsafe);
  assert.ok(parsed);
  assert.equal(parsed.link, null);
  assert.equal(parsed.rawLink, "javascript:alert(1)");
});

test("parses #743 kind=\"status\" receipt out of cross-session envelope", () => {
  const parsed = structuredUserMessageOf(STATUS_XML);
  assert.ok(parsed && parsed.kind === "status");
  assert.equal(parsed.fromName, "Droppen");
  assert.equal(parsed.event, "error");
  assert.equal(parsed.subject, "claude/w1");
  assert.equal(parsed.subjectName, '@worker "a"');
  assert.equal(parsed.status, "error");
  assert.equal(parsed.error, "usage_limit");
  assert.equal(parsed.sent, "2026-11-29T00:07:00.000Z");
  assert.equal(parsed.headline, 'claude/w1 (@worker "a") stopped on an error (usage or quota limit).');
  assert.equal(parsed.detail, "error: usage_limit — account quota exhausted");
  assert.equal(parsed.lastMessage, "Ran tests and hit quota on final check.");
  assert.equal(parsed.waitingFor, "7m (since 2026-11-29T00:00:00.000Z)");
  assert.equal(parsed.raw, STATUS_XML);
  assert.equal(structuredSenderLabel(parsed, "外部投递"), "Droppen");
});

test("parses peer <cross-session-message> envelope with from, from-name, hop, and permission", () => {
  const raw = `<cross-session-message from="claude/273933a8-568f" from-name="k8s-configs-2e" hop="3" permission="auto">\n\nLine 1\nLine 2\n</cross-session-message>`;
  const parsed = parseCrossSessionEnvelope(raw);
  assert.ok(parsed);
  assert.equal(parsed.kind, "cross_session");
  assert.equal(parsed.fromName, "k8s-configs-2e");
  assert.equal(parsed.fromRef, "claude/273933a8-568f");
  assert.equal(parsed.hop, "3");
  assert.equal(parsed.permission, "auto");
  assert.equal(parsed.body, "Line 1\nLine 2");
  assert.equal(structuredSenderLabel(parsed, "external delivery"), "k8s-configs-2e");
});

test("ordinary human messages return null and stay plain user messages", () => {
  assert.equal(structuredUserMessageOf("Please fix the failing test."), null);
  assert.equal(structuredUserMessageOf("Mentioning <decision> in prose is not a receipt."), null);
  assert.equal(structuredUserMessageOf("<decision></decision>"), null);
});
