/*
 * Structured user-role messages (`?fixture=structured-messages`):
 * renders real `<ItemBlock>` rows for an ordinary human USER turn alongside
 * all three structured API/agent-bus message types:
 *   1. `<decision …>…</decision>` (dont-do owner decision receipt)
 *   2. `<cross-session-message …>` (peer envelope with from-name, from, hop)
 *   3. `<cross-session-message … kind="status" …>` (#743 status receipts)
 *
 * Accepts `&lang=zh-CN|en` and `&theme=light|dark`.
 */
import { createRoot } from "react-dom/client";
import type { components } from "@/api/schema";
import { ItemBlock } from "@/features/sessions/transcript-rows";
import { applyLanguage, type LanguagePref } from "@/i18n";

type TranscriptItem = components["schemas"]["TranscriptItem"];

const row = (over: Partial<TranscriptItem>): TranscriptItem => ({
  role: "user",
  kind: "text",
  text: "",
  detail: null,
  isError: false,
  meta: null,
  question: null,
  timestamp: "2026-11-29T12:56:40.000Z",
  toolName: null,
  truncated: false,
  ...over,
});

const ITEMS: ReadonlyArray<{ id: string; item: TranscriptItem }> = [
  {
    id: "human",
    item: row({
      timestamp: "2026-11-29T12:50:00.000Z",
      text: "先整理一下这三个模块的风险点，确认后我再批。",
    }),
  },
  {
    id: "decision",
    item: row({
      timestamp: "2026-11-29T12:56:40.000Z",
      text: `<decision id="01a22731-ff9c-756b-8879-782d5b13ed30" issue="DD-473" answered_by="user" answered_at="2026-11-29T12:56:39.421Z">
  <question>【扣费】网关侧 balance_revision 配合改动指定谁负责？
背景：S0 要求网关（apex-edge-gateway）只接受版本号更大的余额快照，需要指定网关侧负责人。
报告：/Users/kilerd/Documents/Projects/consume-research/report.md（§1）</question>
  <choice>apex-edge-gateway-d5（claude/5f052b91）（推荐）</choice>
  <reply>按推荐方案推进，注意两件事：
1. 先上灰度开关，默认关闭；
2. 补齐版本回退的单测再提 PR。</reply>
  <worker_or_pr>steward (DD-473 balance_revision 负责人 · PR #744)</worker_or_pr>
  <link>https://dont-do-production.up.railway.app/all?todo=01a2266b-9706-745f-9fe3-c5434e70f20e</link>
</decision>`,
    }),
  },
  {
    id: "cross-session",
    item: row({
      timestamp: "2026-11-29T12:58:12.000Z",
      text: `<cross-session-message from="claude/273933a8-568f-4293-b678-70822559efbf" from-name="k8s-configs-2e" hop="3">

请基于最新 \`main\` 开分支并完成以下检查：
- 确认决策卡片在桌面端和手机端都不溢出
- 保留「查看原文」展开按钮，不改动给 agent 的原始输入
</cross-session-message>`,
    }),
  },
  {
    id: "status-ok",
    item: row({
      timestamp: "2026-11-29T13:02:05.000Z",
      text: `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="turn_end" subject="claude/5f052b91" subject-name="@apex-edge-gateway-d5" status="idle" sent="2026-11-29T13:02:05.000Z">

[status] claude/5f052b91 (@apex-edge-gateway-d5) finished its turn.
last message: Added balance_revision monotonicity guard and 6 unit tests; CI green.
An automatic receipt from Droppen, not a message from the session.
</cross-session-message>`,
    }),
  },
  {
    id: "status-error",
    item: row({
      timestamp: "2026-11-29T13:05:18.000Z",
      text: `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="error" subject="claude/w1" subject-name="@soak-runner" status="error" error="usage_limit" since="2026-11-29T12:58:18.000Z" sent="2026-11-29T13:05:18.000Z">

[status] claude/w1 (@soak-runner) stopped on an error (usage or quota limit).
error: usage_limit — account resting until 14:00
last message: Running integration suite (14/20)…
An automatic receipt from Droppen, not a message from the session.
</cross-session-message>`,
    }),
  },
];

function StructuredMessagesFixture() {
  return (
    <div data-fixture-root="" className="mx-auto max-w-3xl bg-bg">
      {ITEMS.map(({ id, item }) => (
        <div key={id} data-audit-row={id}>
          <ItemBlock item={item} />
        </div>
      ))}
    </div>
  );
}

export async function mountStructuredMessages(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "zh-CN");
  document.documentElement.style.height = "auto";
  document.body.style.height = "auto";
  document.body.style.overflow = "visible";
  const root = document.getElementById("root")!;
  root.style.height = "auto";
  root.style.overflow = "visible";
  createRoot(root).render(<StructuredMessagesFixture />);
}
