/*
 * One configured extra MCP server row in Settings › MCP servers.
 *
 * Shows transport badge, redacted target (`url` or `command` + `args`/`argsCount`),
 * configured header/env names (never values), agent scope, enable/disable switch,
 * connectivity check status with redacted diagnostics, and row actions.
 */
import { ArrowsClockwiseIcon, DotsThreeIcon, PencilSimpleIcon, TrashIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ListRow } from "@/components/ui/list";
import { Switch } from "@/components/ui/switch";
import { agoKey } from "@/features/settings/agents/agents-tabs";
import { StatusWord } from "@/features/settings/agents/status-word";
import { SettingsHint, SettingsNote } from "@/features/settings/layout";
import {
  formatMcpAgentLabel,
  formatStdioTarget,
  mcpCheckFailed,
  mcpServerStatus,
  type McpServerCheck,
  type McpServerInfo,
  type McpServerStatus,
  type ResolvedMcpAgentOption,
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
  /** Resolved built-in and ACP agent lookup map for friendly scope tags. */
  resolvedAgents: ReadonlyMap<string, ResolvedMcpAgentOption>;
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
  resolvedAgents,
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

  const name = server.name === server.id ? server.name : `${server.name} (${server.id})`;
  const timeout = server.timeoutSecs != null ? t("timeout {{n}}s", { n: server.timeoutSecs }) : null;
  const hiddenArgs = stdioTarget?.hiddenArgsCount ?? 0;
  const target = [
    targetText || "—",
    hiddenArgs === 1 ? t("+1 arg") : hiddenArgs ? t("+{{n}} args", { n: hiddenArgs }) : null,
  ].filter(Boolean).join(" ");

  return (
    <ListRow
      data-mcp-server={server.id}
      data-mcp-transport={server.transport}
      data-mcp-enabled={String(server.enabled)}
      leading={<Badge variant="outline">{server.transport === "http" ? "HTTP" : "stdio"}</Badge>}
      title={<span className={server.enabled ? "text-fg" : "text-muted"}>{server.name}</span>}
      badges={server.name !== server.id || timeout ? (
        <>
          {server.name !== server.id && <span className="truncate font-mono text-2xs text-faint">{server.id}</span>}
          {timeout && <Badge>{timeout}</Badge>}
        </>
      ) : null}
      secondary={target}
      status={
        <div role="status" data-mcp-status={status.kind}>
          <McpStatusWord status={status} />
          {actionError && <SettingsNote as="p" tone="danger" mono={false} className="text-xs">{actionError}</SettingsNote>}
        </div>
      }
      meta={effectiveCheck && t("checked {{ago}}", { ago: ago(effectiveCheck.checkedAt) })}
      toggle={
        <Switch
          on={server.enabled}
          blocked={busy}
          labelHidden
          label={t("Enable {{name}}", { name })}
          testId={`mcp-toggle-${server.id}`}
          onChange={onToggle}
        />
      }
      actions={
        <>
          <Button
            data-mcp-check={server.id}
            disabled={busy || checking}
            aria-label={t("Test connection · {{name}}", { name })}
            onClick={onCheck}
          >
            <ArrowsClockwiseIcon aria-hidden="true" />
            {t("test connection")}
          </Button>
          <DropdownMenu>
            <DropdownMenuTrigger
              data-mcp-menu={server.id}
              disabled={busy}
              aria-label={t("More actions for {{name}}", { name })}
              render={<Button variant="ghost" className="w-7 px-0 pointer-coarse:size-9" />}
            >
              <DotsThreeIcon aria-hidden="true" />
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem data-mcp-edit={server.id} disabled={busy} onClick={onEdit}>
                <PencilSimpleIcon aria-hidden="true" />
                {t("edit…")}
              </DropdownMenuItem>
              <DropdownMenuItem
                data-mcp-delete={server.id}
                data-signal="failed"
                className="mt-1 border-t border-border text-danger"
                disabled={busy}
                onClick={onDelete}
              >
                <TrashIcon aria-hidden="true" />
                {t("delete…")}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </>
      }
      detailsLabel={t("Details for {{name}}", { name })}
      details={
        <div className="flex min-w-0 flex-col gap-1.5 wrap-anywhere text-muted">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="text-fg">{server.name}</span>
            <span className="font-mono text-2xs">{server.id}</span>
            {timeout && <Badge>{timeout}</Badge>}
          </div>
          <code className="text-2xs whitespace-pre-wrap">{target}</code>
          <div className="flex flex-wrap items-center gap-1">
            <span>{server.transport === "http" ? t("headers:") : t("env:")}</span>
            {credentialNames.length
              ? credentialNames.map((key) => <Badge key={key} className="max-w-full whitespace-normal">{key}</Badge>)
              : t("none")}
          </div>
          <div className="flex flex-wrap items-center gap-1">
            <span>{t("agents:")}</span>
            {server.agents.length
              ? server.agents.map((id) => (
                  <Badge key={id} className="max-w-full whitespace-normal">
                    {formatMcpAgentLabel(id, resolvedAgents, t("custom ACP"))}
                  </Badge>
                ))
              : t("all sessions")}
          </div>
          {readyMeta && <div data-mcp-tools="" className="font-mono text-2xs">{readyMeta}</div>}
          {failed && effectiveCheck?.error && (
            <pre
              data-signal="failed"
              data-mcp-check-error=""
              className="max-h-36 overflow-y-auto rounded-sm bg-raised px-2 py-1 font-mono text-2xs whitespace-pre-wrap text-danger"
            >
              {effectiveCheck.error}
            </pre>
          )}
          {failed && !effectiveCheck?.error && !detailWithheld && (
            <Button className="w-fit" data-mcp-diagnostic="" disabled={loadingDetail} onClick={onLoadDetail}>
              {loadingDetail ? t("loading diagnostic…") : t("view diagnostic")}
            </Button>
          )}
          {failed && detailWithheld && (
            <SettingsHint data-mcp-withheld="">{t("only a full device can see why it failed")}</SettingsHint>
          )}
        </div>
      }
    />
  );
}
