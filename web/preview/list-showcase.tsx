import { DotsThreeIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { List, ListRow, ListState } from "@/components/ui/list";
import { Switch } from "@/components/ui/switch";
import type { PreviewLang } from "./url-state";

const copy = {
  en: {
    normal: "Normal", compact: "Compact", states: "List states", server: "Server",
    ready: "Ready · 6 tools", failed: "Connection timed out", disabled: "Disabled", unchecked: "Not checked",
    ago: "2 min ago", now: "Just now", test: "Test", retry: "Retry", more: "More actions", details: "Details",
    enable: "Enable", disable: "Disable", clear: "Clear result", target: "Target", timeout: "Timeout",
    empty: "No servers yet.", loading: "Loading servers…", unavailable: "Couldn’t load servers.",
  },
  "zh-CN": {
    normal: "普通", compact: "紧凑", states: "列表状态", server: "服务器",
    ready: "就绪 · 6 个工具", failed: "连接超时", disabled: "已停用", unchecked: "未检查",
    ago: "2 分钟前", now: "刚刚", test: "测试", retry: "重试", more: "更多操作", details: "详情",
    enable: "启用", disable: "停用", clear: "清除结果", target: "目标", timeout: "超时",
    empty: "还没有服务器。", loading: "正在加载服务器…", unavailable: "无法加载服务器。",
  },
  "zh-TW": {
    normal: "一般", compact: "緊湊", states: "清單狀態", server: "伺服器",
    ready: "就緒 · 6 個工具", failed: "連線逾時", disabled: "已停用", unchecked: "尚未檢查",
    ago: "2 分鐘前", now: "剛剛", test: "測試", retry: "重試", more: "更多操作", details: "詳細資料",
    enable: "啟用", disable: "停用", clear: "清除結果", target: "目標", timeout: "逾時",
    empty: "還沒有伺服器。", loading: "正在載入伺服器…", unavailable: "無法載入伺服器。",
  },
  ja: {
    normal: "標準", compact: "コンパクト", states: "リストの状態", server: "サーバー",
    ready: "準備完了 · ツール 6 件", failed: "接続がタイムアウトしました", disabled: "無効", unchecked: "未確認",
    ago: "2 分前", now: "たった今", test: "テスト", retry: "再試行", more: "その他の操作", details: "詳細",
    enable: "有効にする", disable: "無効にする", clear: "結果を消去", target: "接続先", timeout: "タイムアウト",
    empty: "サーバーはまだありません。", loading: "サーバーを読み込み中…", unavailable: "サーバーを読み込めませんでした。",
  },
};

type Copy = typeof copy.en;

const examples = [
  { id: "A", type: "HTTP", target: "https://example.com/tools" },
  { id: "B", type: "stdio", target: "example-server --stdio" },
  { id: "C", type: "HTTP", target: `https://example.com/${"long-path-".repeat(12)}tools` },
];

function ExampleRow({ t, server }: { t: Copy; server: (typeof examples)[number] }) {
  const disabled = server.id === "C";
  const name = `${t.server} ${server.id}${disabled ? ` · ${"example-".repeat(8)}archive` : ""}`;
  const [enabled, setEnabled] = useState(!disabled);
  const [result, setResult] = useState(server.id === "B" ? "failed" : "ready");
  const failed = result === "failed";
  const action = failed ? t.retry : t.test;
  return (
    <ListRow
      title={name}
      leading={<Badge variant="outline">{server.type}</Badge>}
      badges={<Badge>30 s</Badge>}
      secondary={server.target}
      status={
        <span role="status">
          {!enabled ? t.disabled : failed ? null : result === "clear" ? t.unchecked : t.ready}
        </span>
      }
      error={enabled && failed && t.failed}
      meta={enabled && result !== "clear" && (result === "tested" ? t.now : t.ago)}
      toggle={<Switch labelHidden label={`${t.enable} · ${name}`} on={enabled} blocked={disabled} onChange={setEnabled} />}
      actions={
        <>
          <Button disabled={disabled} aria-label={`${action} · ${name}`} onClick={() => setResult("tested")}>
            {action}
          </Button>
          <DropdownMenu>
            <DropdownMenuTrigger
              disabled={disabled}
              aria-label={`${t.more} · ${name}`}
              render={<Button variant="ghost" className="dp-list-menu" />}
            >
              <DotsThreeIcon aria-hidden="true" />
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem onClick={() => setEnabled(!enabled)}>{enabled ? t.disable : t.enable}</DropdownMenuItem>
              <DropdownMenuItem disabled={result === "clear"} onClick={() => setResult("clear")}>{t.clear}</DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </>
      }
      detailsLabel={`${t.details} · ${name}`}
      details={
        <dl className="dp-list-details">
          <dt>{server.type}</dt><dd>{name}</dd>
          <dt>{t.target}</dt><dd><code>{server.target}</code></dd>
          <dt>{t.timeout}</dt><dd>30 s</dd>
        </dl>
      }
    />
  );
}

export function ListShowcase({ lang }: { lang: PreviewLang }) {
  const t = copy[lang];
  const [enabled, setEnabled] = useState(true);
  const [retry, setRetry] = useState(false);
  return (
    <main className="dp-list-showcase">
      <section>
        <h2>{t.normal}</h2>
        <List label={t.normal}>
          {examples.map((server) => <ExampleRow key={server.id} server={server} t={t} />)}
        </List>
      </section>
      <section>
        <h2>{t.compact}</h2>
        <List label={t.compact} density="compact">
          <ListRow title={`${t.server} D`} toggle={
            <Switch labelHidden label={`${t.enable} · ${t.server} D`} on={enabled} onChange={setEnabled} />
          } />
          <ListRow title={`${t.server} E`} />
        </List>
      </section>
      <section>
        <h2>{t.states}</h2>
        <ListState kind="empty">{t.empty}</ListState>
        <ListState kind="loading">{t.loading}</ListState>
        {retry ? (
          <List label={t.states} density="compact"><ListRow title={`${t.server} F`} /></List>
        ) : (
          <ListState kind="error" action={<Button onClick={() => setRetry(true)}>{t.retry}</Button>}>
            {t.unavailable}
          </ListState>
        )}
      </section>
    </main>
  );
}
