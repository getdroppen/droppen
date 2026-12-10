/*
 * One configured extra MCP server card/row in Settings › Agents & accounts › MCP.
 *
 * Shows transport badge, redacted target (`url` or `command` + `args`/`argsCount`),
 * configured header/env names (never values), agent scope, enable/disable switch,
 * connectivity check status with redacted diagnostics, and inline actions.
 */
import { ArrowsClockwiseIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { agoKey } from "@/features/settings/agents/agents-tabs";
import { StatusWord } from "@/features/settings/agents/status-word";
import { SettingsHint, SettingsNote } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import {
  formatStdioTarget,
  mcpCheckFailed,
  mcpServerStatus,
  type McpServerCheck,
  type McpServerInfo,
  type McpServerStatus,
} from "./mcp-model";

function useAgo() {
  const { t } = useTranslation();
  return (iso: string) => {
    const { key, n } = agoKey(iso);
    return t(key, { n });
  };
}

/** Check outcome as a compact drafting-sheet status word. */
export function McpStatusWord({ status }: { status: McpServerStatus }) {
  const { t } = useTranslation();
  switch (status.kind) {
    case "ready": {
      const count = status.check.toolCount;
      const text =
        count == null
          ? t("ready to use")
          : count === 1
            ? t("ready · 1 tool")
            : t("ready · {{n}} tools", { n: count });
      return <StatusWord tone="ok">{text}</StatusWord>;
    }
    case "checking":
      return <StatusWord tone="muted">{t("testing connection…")}</StatusWord>;
    case "unchecked":
      return <StatusWord tone="faint">{t("not checked yet")}</StatusWord>;
    case "auth_error":
      return <StatusWord tone="danger">{t("authentication error")}</StatusWord>;
    case "unreachable":
      return <StatusWord tone="danger">{t("unreachable")}</StatusWord>;
    case "protocol_error":
      return <StatusWord tone="danger">{t("protocol error")}</StatusWord>;
    case "failed":
      return <StatusWord tone="danger">{t("check failed")}</StatusWord>;
  }
}

function agentDisplayName(id: string, agentNames: ReadonlyMap<string, string>): string {
  if (id === "agy") return "Antigravity";
  return agentNames.get(id) ?? id;
}

export interface McpServerRowProps {
  server: McpServerInfo;
  /** Full check detail (with redacted `error`), when fetched or just run. */
  checkDetail?: McpServerCheck | null;
  /** Non-null when `GET /check` returned 403 on a limited device. */
  detailWithheld?: boolean;
  /** Currently running `POST /api/mcp-servers/{id}/check`. */
  checking?: boolean;
  /** Currently loading `GET /api/mcp-servers/{id}/check`. */
  loadingDetail?: boolean;
  /** Currently toggling or deleting this server. */
  busy?: boolean;
  /** Inline error from a toggle or check request. */
  actionError?: string | null;
  /** Known ACP agent id → display name map for friendly scope tags. */
  agentNames: ReadonlyMap<string, string>;
  onToggle: (enabled: boolean) => void;
  onCheck: () => void;
  onLoadDetail: () => void;
  onEdit: () => void;
  onDelete: () => void;
}

export function McpServerRow({
  server,
  checkDetail,
  detailWithheld = false,
  checking = false,
  loadingDetail = false,
  busy = false,
  actionError = null,
  agentNames,
  onToggle,
  onCheck,
  onLoadDetail,
  onEdit,
  onDelete,
}: McpServerRowProps) {
  const { t } = useTranslation();
  const ago = useAgo();
  const effectiveCheck = checkDetail ?? server.lastCheck ?? null;
  const status = mcpServerStatus(effectiveCheck, checking);
  const stdioTarget = server.transport === "stdio" ? formatStdioTarget(server) : null;
  const targetText = server.transport === "http" ? (server.url ?? "") : (stdioTarget?.text ?? "");
  const credentialNames = server.transport === "http" ? server.headerNames : server.envNames;
  const failed = Boolean(effectiveCheck && mcpCheckFailed(effectiveCheck));
  const readyMeta =
    effectiveCheck?.state === "ready"
      ? [
          [effectiveCheck.serverName, effectiveCheck.serverVersion].filter(Boolean).join(" "),
          effectiveCheck.toolNames?.length ? effectiveCheck.toolNames.join(", ") : "",
        ]
          .filter(Boolean)
          .join(" · ")
      : "";

  return (
    <li
      data-mcp-server={server.id}
      data-mcp-transport={server.transport}
      data-mcp-enabled={server.enabled ? "true" : "false"}
      className="flex min-w-0 flex-col gap-2.5 border border-border p-3"
    >
      <div className="flex min-w-0 items-start justify-between gap-2">
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 flex-wrap items-center gap-1.5">
            <span
              className={cn(
                "truncate text-[13px] leading-5 font-medium",
                server.enabled ? "text-fg" : "text-muted",
              )}
            >
              {server.name}
            </span>
            <Badge variant="outline">{server.transport === "http" ? "HTTP" : "stdio"}</Badge>
            {server.name !== server.id && (
              <span className="truncate font-mono text-2xs text-faint">{server.id}</span>
            )}
            {server.timeoutSecs != null && (
              <Badge>{t("timeout {{n}}s", { n: server.timeoutSecs })}</Badge>
            )}
          </div>
          <div className="mt-1 flex min-w-0 flex-wrap items-center gap-1.5 font-mono text-2xs leading-4 text-faint">
            <span className="min-w-0 truncate" title={targetText}>
              {targetText || "—"}
            </span>
            {stdioTarget && stdioTarget.hiddenArgsCount > 0 && (
              <Badge>
                {stdioTarget.hiddenArgsCount === 1
                  ? t("+1 arg")
                  : t("+{{n}} args", { n: stdioTarget.hiddenArgsCount })}
              </Badge>
            )}
          </div>
        </div>
        <Switch
          on={server.enabled}
          blocked={busy}
          label={server.enabled ? t("enabled") : t("disabled")}
          testId={`mcp-toggle-${server.id}`}
          onChange={onToggle}
        />
      </div>

      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-2xs text-faint">
        <span className="inline-flex min-w-0 flex-wrap items-center gap-1">
          <span>{server.transport === "http" ? t("headers:") : t("env:")}</span>
          {credentialNames.length > 0 ? (
            credentialNames.map((name) => <Badge key={name}>{name}</Badge>)
          ) : (
            <span>{server.transport === "http" ? t("none") : t("none")}</span>
          )}
        </span>
        <span className="inline-flex min-w-0 flex-wrap items-center gap-1">
          <span>{t("agents:")}</span>
          {server.agents.length > 0 ? (
            server.agents.map((agentId) => (
              <Badge key={agentId}>{agentDisplayName(agentId, agentNames)}</Badge>
            ))
          ) : (
            <span>{t("all ACP & Antigravity agents")}</span>
          )}
        </span>
      </div>

      <div className="flex min-w-0 flex-col gap-1.5">
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
          <McpStatusWord status={status} />
          {effectiveCheck && (
            <span className="shrink-0 font-mono text-2xs text-faint">
              {t("checked {{ago}}", { ago: ago(effectiveCheck.checkedAt) })}
            </span>
          )}
        </div>
        {readyMeta && (
          <div
            data-mcp-tools=""
            className="truncate font-mono text-2xs leading-4 text-faint"
            title={readyMeta}
          >
            {readyMeta}
          </div>
        )}
        {failed && effectiveCheck?.error && (
          <pre
            data-signal="failed"
            data-mcp-check-error=""
            className="max-h-36 overflow-y-auto bg-raised px-2 py-1 font-mono text-2xs leading-4 break-words whitespace-pre-wrap text-danger select-text"
          >
            {effectiveCheck.error}
          </pre>
        )}
        {failed && !effectiveCheck?.error && !detailWithheld && (
          <div>
            <button
              type="button"
              disabled={loadingDetail}
              onClick={onLoadDetail}
              className="font-mono text-2xs text-muted underline underline-offset-2 hover:text-fg disabled:opacity-40"
            >
              {loadingDetail ? t("loading diagnostic…") : t("view diagnostic")}
            </button>
          </div>
        )}
        {failed && detailWithheld && (
          <SettingsHint data-mcp-withheld="">
            {t("only a full device can see why it failed")}
          </SettingsHint>
        )}
        {actionError && (
          <SettingsNote as="p" tone="danger" mono={false} className="text-xs">
            {actionError}
          </SettingsNote>
        )}
      </div>

      <div className="flex flex-wrap items-center gap-1.5 border-t border-border pt-2">
        <Button
          size="sm"
          data-mcp-check={server.id}
          disabled={busy || checking}
          onClick={onCheck}
        >
          <ArrowsClockwiseIcon className="size-3" />
          {t("test connection")}
        </Button>
        <Button
          size="sm"
          data-mcp-edit={server.id}
          disabled={busy}
          onClick={onEdit}
        >
          {t("edit…")}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          data-mcp-delete={server.id}
          disabled={busy}
          onClick={onDelete}
          className="ml-auto"
        >
          {t("delete…")}
        </Button>
      </div>
    </li>
  );
}
