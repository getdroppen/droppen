/*
 * Settings › Agents & accounts › MCP servers:
 *
 * Manages instance-scoped extra MCP servers (`/api/mcp-servers*`) mounted into
 * ACP and Antigravity sessions. Exports both the pure presentational view
 * (`McpServersView`) and the connected container (`McpServersSection`).
 */
import { DownloadSimpleIcon, PlusIcon } from "@phosphor-icons/react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { useAcpAgents } from "@/features/sessions/acp-agent";
import { SettingsColumn, SettingsHint, SettingsNote } from "@/features/settings/layout";
import { useApi } from "@/lib/machines/context";
import { McpImportModal } from "./mcp-import-modal";
import { MAX_MCP_SERVERS, type McpServerCheck, type McpServerInfo, type McpServerUpdate } from "./mcp-model";
import { McpServerModal, type McpAgentOption } from "./mcp-server-modal";
import { McpServerRow } from "./mcp-server-row";
import {
  useCheckMcpServer,
  useDeleteMcpServer,
  useMcpServers,
  useSaveMcpServer,
  useToggleMcpServer,
  type McpServersQueryResult,
} from "./use-mcp-servers";

export interface McpServersViewProps {
  state:
    | { kind: "loading" }
    | { kind: "unsupported" }
    | { kind: "forbidden"; message: string }
    | { kind: "error"; message: string }
    | { kind: "ready"; servers: readonly McpServerInfo[] };
  availableAgents: readonly McpAgentOption[];
  checkDetails?: Readonly<Record<string, McpServerCheck>>;
  detailWithheld?: ReadonlySet<string>;
  checkingIds?: ReadonlySet<string>;
  loadingDetailIds?: ReadonlySet<string>;
  busyIds?: ReadonlySet<string>;
  rowErrors?: Readonly<Record<string, string>>;
  onRetry?: () => void;
  onAdd: () => void;
  onImport?: () => void;
  onEdit: (server: McpServerInfo) => void;
  onDelete: (server: McpServerInfo) => void;
  onToggle: (server: McpServerInfo, enabled: boolean) => void;
  onCheck: (server: McpServerInfo) => void;
  onLoadDetail: (server: McpServerInfo) => void;
}

export function McpServersView({
  state,
  availableAgents,
  checkDetails = {},
  detailWithheld = new Set(),
  checkingIds = new Set(),
  loadingDetailIds = new Set(),
  busyIds = new Set(),
  rowErrors = {},
  onRetry,
  onAdd,
  onImport,
  onEdit,
  onDelete,
  onToggle,
  onCheck,
  onLoadDetail,
}: McpServersViewProps) {
  const { t } = useTranslation();
  const agentNames = useMemo(
    () => new Map(availableAgents.map((agent) => [agent.id, agent.name])),
    [availableAgents],
  );

  return (
    <div data-provider-panel="mcp" className="px-3 pt-3 pb-6">
      <SettingsColumn className="flex flex-col gap-3">
        <SettingsHint>
          {t("Extra MCP servers attached to ACP and Antigravity sessions on this device. Header values, environment variables, and URL query secrets are stored privately and never shown back.")}
        </SettingsHint>

        {state.kind === "loading" && (
          <p data-mcp-loading="" className="font-mono text-2xs text-faint">
            {t("loading…")}
          </p>
        )}

        {state.kind === "unsupported" && (
          <div data-mcp-unsupported="">
            <SettingsNote as="p" tone="faint" mono={false} className="text-xs">
              {t("This device’s Droppen version does not support extra MCP servers yet. Update Droppen on the device to configure MCP servers.")}
            </SettingsNote>
          </div>
        )}

        {state.kind === "forbidden" && (
          <div data-mcp-forbidden="">
            <SettingsNote as="p" tone="warn" mono={false} className="text-xs">
              {state.message || t("MCP server management requires a primary account login on a full device.")}
            </SettingsNote>
          </div>
        )}

        {state.kind === "error" && (
          <div data-mcp-error="" className="flex flex-wrap items-center gap-2">
            <SettingsNote as="span" tone="danger" mono={false} className="text-xs">
              {state.message}
            </SettingsNote>
            {onRetry && (
              <Button size="sm" onClick={onRetry}>
                {t("retry")}
              </Button>
            )}
          </div>
        )}

        {state.kind === "ready" && (
          <>
            {state.servers.length > 0 ? (
              <>
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      variant="secondary"
                      data-mcp-add=""
                      disabled={state.servers.length >= MAX_MCP_SERVERS}
                      onClick={onAdd}
                    >
                      <PlusIcon className="size-3.5" />
                      {t("add MCP server")}
                    </Button>
                    {onImport && (
                      <Button data-mcp-import="" onClick={onImport}>
                        <DownloadSimpleIcon className="size-3.5" />
                        {t("import from Claude Code")}
                      </Button>
                    )}
                  </div>
                  {state.servers.length >= MAX_MCP_SERVERS && (
                    <span className="font-mono text-2xs text-faint">
                      {t("limit reached ({{n}} servers)", { n: MAX_MCP_SERVERS })}
                    </span>
                  )}
                </div>
                <ul data-mcp-list="" className="flex flex-col gap-2.5">
                  {state.servers.map((server) => (
                    <McpServerRow
                      key={server.id}
                      server={server}
                      checkDetail={checkDetails[server.id] ?? null}
                      detailWithheld={detailWithheld.has(server.id)}
                      checking={checkingIds.has(server.id)}
                      loadingDetail={loadingDetailIds.has(server.id)}
                      busy={busyIds.has(server.id)}
                      actionError={rowErrors[server.id] ?? null}
                      agentNames={agentNames}
                      onToggle={(enabled) => onToggle(server, enabled)}
                      onCheck={() => onCheck(server)}
                      onLoadDetail={() => onLoadDetail(server)}
                      onEdit={() => onEdit(server)}
                      onDelete={() => onDelete(server)}
                    />
                  ))}
                </ul>
              </>
            ) : (
              <div data-mcp-empty="" className="flex flex-col items-start gap-2.5 border border-border p-3">
                <p className="text-xs leading-[18px] text-muted">
                  {t("No extra MCP servers configured yet. Add an HTTP endpoint or a local stdio command to make its tools available to ACP and Antigravity sessions.")}
                </p>
                <div className="flex flex-wrap items-center gap-2">
                  <Button variant="secondary" data-mcp-add="" onClick={onAdd}>
                    <PlusIcon className="size-3.5" />
                    {t("add MCP server")}
                  </Button>
                  {onImport && (
                    <Button data-mcp-import="" onClick={onImport}>
                      <DownloadSimpleIcon className="size-3.5" />
                      {t("import from Claude Code")}
                    </Button>
                  )}
                </div>
              </div>
            )}
          </>
        )}
      </SettingsColumn>
    </div>
  );
}

/** Confirmation dialog for deleting an MCP server. */
function McpDeleteDialog({
  server,
  deleting,
  error,
  onClose,
  onConfirm,
}: {
  server: McpServerInfo | null;
  deleting: boolean;
  error: string | null;
  onClose: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={server !== null} onOpenChange={(open) => !open && onClose()}>
      <DialogContent
        title={t("Delete MCP server")}
        closeLabel={t("close")}
        className="w-[min(26rem,calc(100vw-2rem))]"
      >
        {server && (
          <div data-mcp-delete-confirm={server.id} className="flex flex-col gap-3">
            <p className="text-xs leading-[18px] text-muted">
              {t("Delete {{name}} ({{id}})? Its stored headers and environment variables will be removed immediately, and new sessions will no longer attach it.", {
                name: server.name,
                id: server.id,
              })}
            </p>
            {error && (
              <SettingsNote as="p" tone="danger" mono={false} className="text-xs">
                {error}
              </SettingsNote>
            )}
            <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-border pt-3">
              <Button disabled={deleting} onClick={onClose}>
                {t("cancel")}
              </Button>
              <Button variant="danger" data-mcp-confirm-delete="" disabled={deleting} onClick={onConfirm}>
                {deleting ? t("deleting…") : t("delete")}
              </Button>
            </div>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}

function queryToViewState(
  isPending: boolean,
  error: unknown,
  data: McpServersQueryResult | undefined,
): McpServersViewProps["state"] {
  if (isPending && !data) return { kind: "loading" };
  if (error) return { kind: "error", message: errorText(error) };
  if (!data) return { kind: "loading" };
  if (data.status === "unsupported") return { kind: "unsupported" };
  if (data.status === "forbidden") return { kind: "forbidden", message: data.message };
  return { kind: "ready", servers: data.servers };
}

export function McpServersSection() {
  const api = useApi();
  const mcpQuery = useMcpServers();
  const acpQuery = useAcpAgents();
  const saveMutation = useSaveMcpServer();
  const toggleMutation = useToggleMcpServer();
  const deleteMutation = useDeleteMcpServer();
  const checkMutation = useCheckMcpServer();

  const [modal, setModal] = useState<{ open: boolean; existing: McpServerInfo | null }>({
    open: false,
    existing: null,
  });
  const [modalError, setModalError] = useState<string | null>(null);
  const [importOpen, setImportOpen] = useState(false);
  const [deletingTarget, setDeletingTarget] = useState<McpServerInfo | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [checkDetails, setCheckDetails] = useState<Record<string, McpServerCheck>>({});
  const [detailWithheld, setDetailWithheld] = useState<Set<string>>(() => new Set());
  const [checkingIds, setCheckingIds] = useState<Set<string>>(() => new Set());
  const [loadingDetailIds, setLoadingDetailIds] = useState<Set<string>>(() => new Set());
  const [busyIds, setBusyIds] = useState<Set<string>>(() => new Set());
  const [rowErrors, setRowErrors] = useState<Record<string, string>>({});

  const servers = mcpQuery.data?.status === "ok" ? mcpQuery.data.servers : [];
  const takenIds = useMemo(() => new Set(servers.map((s) => s.id)), [servers]);
  const availableAgents = useMemo<McpAgentOption[]>(
    () => (acpQuery.data?.agents ?? []).map((a) => ({ id: a.id, name: a.name })),
    [acpQuery.data?.agents],
  );

  const viewState = queryToViewState(mcpQuery.isPending, mcpQuery.error, mcpQuery.data);

  const clearRowError = (id: string) =>
    setRowErrors((prev) => {
      if (!(id in prev)) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    });

  const handleSave = (id: string, body: McpServerUpdate) => {
    setModalError(null);
    saveMutation.mutate(
      { id, body },
      {
        onSuccess: () => {
          setCheckDetails((prev) => {
            if (!(id in prev)) return prev;
            const next = { ...prev };
            delete next[id];
            return next;
          });
          setDetailWithheld((prev) => {
            if (!prev.has(id)) return prev;
            const next = new Set(prev);
            next.delete(id);
            return next;
          });
          clearRowError(id);
          setModal({ open: false, existing: null });
        },
        onError: (err) => setModalError(errorText(err)),
      },
    );
  };

  const handleToggle = (server: McpServerInfo, enabled: boolean) => {
    clearRowError(server.id);
    setBusyIds((prev) => new Set(prev).add(server.id));
    toggleMutation.mutate(
      { id: server.id, enabled },
      {
        onError: (err) => setRowErrors((prev) => ({ ...prev, [server.id]: errorText(err) })),
        onSettled: () =>
          setBusyIds((prev) => {
            const next = new Set(prev);
            next.delete(server.id);
            return next;
          }),
      },
    );
  };

  const handleCheck = (server: McpServerInfo) => {
    clearRowError(server.id);
    setCheckingIds((prev) => new Set(prev).add(server.id));
    checkMutation.mutate(server.id, {
      onSuccess: ({ id, check }) => {
        setCheckDetails((prev) => ({ ...prev, [id]: check }));
        setDetailWithheld((prev) => {
          if (!prev.has(id)) return prev;
          const next = new Set(prev);
          next.delete(id);
          return next;
        });
      },
      onError: (err) => setRowErrors((prev) => ({ ...prev, [server.id]: errorText(err) })),
      onSettled: () =>
        setCheckingIds((prev) => {
          const next = new Set(prev);
          next.delete(server.id);
          return next;
        }),
    });
  };

  const handleLoadDetail = async (server: McpServerInfo) => {
    clearRowError(server.id);
    setLoadingDetailIds((prev) => new Set(prev).add(server.id));
    try {
      const res = await api.GET("/api/mcp-servers/{id}/check", { params: { path: { id: server.id } } });
      if (res.response.status === 403) {
        setDetailWithheld((prev) => new Set(prev).add(server.id));
        return;
      }
      if (res.data) {
        setCheckDetails((prev) => ({ ...prev, [server.id]: res.data! }));
      } else if (res.response.status !== 404) {
        setRowErrors((prev) => ({ ...prev, [server.id]: errorText(new ApiError(res.error)) }));
      }
    } catch (err) {
      setRowErrors((prev) => ({ ...prev, [server.id]: errorText(err) }));
    } finally {
      setLoadingDetailIds((prev) => {
        const next = new Set(prev);
        next.delete(server.id);
        return next;
      });
    }
  };

  const handleConfirmDelete = () => {
    if (!deletingTarget) return;
    const target = deletingTarget;
    setDeleteError(null);
    deleteMutation.mutate(target.id, {
      onSuccess: () => {
        setDeletingTarget(null);
        setCheckDetails((prev) => {
          const next = { ...prev };
          delete next[target.id];
          return next;
        });
        clearRowError(target.id);
      },
      onError: (err) => setDeleteError(errorText(err)),
    });
  };

  return (
    <>
      <McpServersView
        state={viewState}
        availableAgents={availableAgents}
        checkDetails={checkDetails}
        detailWithheld={detailWithheld}
        checkingIds={checkingIds}
        loadingDetailIds={loadingDetailIds}
        busyIds={busyIds}
        rowErrors={rowErrors}
        onRetry={() => void mcpQuery.refetch()}
        onAdd={() => {
          setModalError(null);
          setModal({ open: true, existing: null });
        }}
        onImport={() => setImportOpen(true)}
        onEdit={(server) => {
          setModalError(null);
          setModal({ open: true, existing: server });
        }}
        onDelete={(server) => {
          setDeleteError(null);
          setDeletingTarget(server);
        }}
        onToggle={handleToggle}
        onCheck={handleCheck}
        onLoadDetail={(server) => void handleLoadDetail(server)}
      />

      <McpServerModal
        open={modal.open}
        existing={modal.existing}
        takenIds={takenIds}
        availableAgents={availableAgents}
        saving={saveMutation.isPending}
        error={modalError}
        onClose={() => {
          if (saveMutation.isPending) return;
          setModal({ open: false, existing: null });
        }}
        onSubmit={handleSave}
      />

      <McpImportModal
        open={importOpen}
        takenIds={takenIds}
        onClose={() => setImportOpen(false)}
      />

      <McpDeleteDialog
        server={deletingTarget}
        deleting={deleteMutation.isPending}
        error={deleteError}
        onClose={() => {
          if (deleteMutation.isPending) return;
          setDeletingTarget(null);
        }}
        onConfirm={handleConfirmDelete}
      />
    </>
  );
}
