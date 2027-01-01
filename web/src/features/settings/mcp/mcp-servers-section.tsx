/*
 * Settings › MCP servers:
 *
 * Manages instance-scoped extra MCP servers (`/api/mcp-servers*`) mounted into
 * Claude Code, Codex, Antigravity, and ACP sessions. Exports both the pure
 * presentational view (`McpServersView`) and the connected container (`McpServersSection`).
 */
import { DownloadSimpleIcon, PlugsIcon, PlusIcon } from "@phosphor-icons/react";
import { useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import { SettingsPage } from "@/features/settings/settings-page";
import { List, ListState } from "@/components/ui/list";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { useAcpAgents } from "@/features/sessions/acp-agent";
import { SETTINGS_GROUP_BOX_CLASS, SETTINGS_PROSE_MAX_WIDTH, SettingsHeader, SettingsHint, SettingsNote } from "@/features/settings/layout";
import { SectionSignals } from "@/features/settings/section-signals";
import { cn } from "@/lib/cn";
import { useApi } from "@/lib/machines/context";
import { McpImportModal } from "./mcp-import-modal";
import {
  MAX_MCP_SERVERS,
  mcpSignal,
  resolveMcpAgentMap,
  type McpServerCheck,
  type McpServerInfo,
  type McpServerUpdate,
} from "./mcp-model";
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
  /** True once `/api/acp/agents` has loaded so built-in names are safe to display. */
  agentsReady?: boolean;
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
  agentsReady = true,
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
  const resolvedAgents = useMemo(
    () => (agentsReady ? resolveMcpAgentMap(availableAgents) : new Map()),
    [agentsReady, availableAgents],
  );

  const servers = state.kind === "ready" ? state.servers : undefined;
  const atLimit = (servers?.length ?? 0) >= MAX_MCP_SERVERS;
  const count = servers?.length;
  const countText = count === undefined ? null
    : count === 0 ? t("no MCP servers yet")
    : count === 1 ? t("1 server")
    : t("{{n}} servers", { n: count });

  return (
    <SettingsPage>
      <div data-mcp-section="" className="flex flex-col gap-4">
        <SettingsHeader
          data-mcp-header=""
          headingId="provider-heading-mcp"
          icon={<PlugsIcon aria-hidden="true" className="size-4 shrink-0 text-fg" />}
          title={t("MCP servers")}
          count={countText && <span data-mcp-count="" className="font-mono text-2xs text-faint tabular-nums">{countText}</span>}
          signal={<SectionSignals signal={mcpSignal(servers)} />}
          actions={
            servers ? (
              <>
                <Button variant="primary" data-mcp-add="" disabled={atLimit} onClick={onAdd}>
                  <PlusIcon aria-hidden="true" />
                  {t("add MCP server")}
                </Button>
                {onImport && (
                  <Button data-mcp-import="" onClick={onImport}>
                    <DownloadSimpleIcon aria-hidden="true" />
                    {t("import from Claude Code")}
                  </Button>
                )}
              </>
            ) : null
          }
        />
        <div className="flex flex-col gap-1 px-0.5">
          <SettingsHint>
            {t("Extra MCP servers attached to Claude Code, Codex, Antigravity, and ACP sessions on this device. Header values, environment variables, and URL query secrets are stored privately and never shown back.")}
          </SettingsHint>
          {atLimit && <SettingsHint>{t("limit reached ({{n}} servers)", { n: MAX_MCP_SERVERS })}</SettingsHint>}
        </div>
        <div className={SETTINGS_GROUP_BOX_CLASS}>
          {state.kind === "loading" && <ListState kind="loading"><span data-mcp-loading="">{t("loading…")}</span></ListState>}
          {state.kind === "unsupported" && (
            <div data-mcp-unsupported="" className="p-3 md:p-4">
              <SettingsNote as="p" tone="faint" mono={false} className={cn("text-xs", SETTINGS_PROSE_MAX_WIDTH)}>
                {t("This device’s Droppen version does not support extra MCP servers yet. Update Droppen on the device to configure MCP servers.")}
              </SettingsNote>
            </div>
          )}
          {state.kind === "forbidden" && (
            <div data-mcp-forbidden="" className="p-3 md:p-4">
              <SettingsNote as="p" tone="warn" mono={false} className={cn("text-xs", SETTINGS_PROSE_MAX_WIDTH)}>
                {state.message || t("MCP server management requires a primary account login on a full device.")}
              </SettingsNote>
            </div>
          )}
          {state.kind === "error" && (
            <ListState kind="error" action={onRetry && <Button onClick={onRetry}>{t("retry")}</Button>}>
              <span data-mcp-error="">{state.message}</span>
            </ListState>
          )}
          {servers && (
            <List
              data-mcp-list=""
              label={t("MCP servers")}
              state={servers.length ? null : (
                <ListState kind="empty">
                  <span data-mcp-empty="" className={cn("block", SETTINGS_PROSE_MAX_WIDTH)}>
                    {t("No extra MCP servers configured yet. Add an HTTP endpoint or a local stdio command to make its tools available across your agent sessions.")}
                  </span>
                </ListState>
              )}
            >
              {servers.map((server) => (
                <McpServerRow
                  key={server.id}
                  server={server}
                  checkDetail={checkDetails[server.id] ?? null}
                  detailWithheld={detailWithheld.has(server.id)}
                  checking={checkingIds.has(server.id)}
                  loadingDetail={loadingDetailIds.has(server.id)}
                  busy={busyIds.has(server.id)}
                  actionError={rowErrors[server.id] ?? null}
                  resolvedAgents={resolvedAgents}
                  onToggle={(enabled) => onToggle(server, enabled)}
                  onCheck={() => onCheck(server)}
                  onLoadDetail={() => onLoadDetail(server)}
                  onEdit={() => onEdit(server)}
                  onDelete={() => onDelete(server)}
                />
              ))}
            </List>
          )}
        </div>
      </div>
    </SettingsPage>
  );
}

/** Confirmation dialog for deleting an MCP server. */
function McpDeleteDialog({
  server,
  deleting,
  error,
  onClose,
  onConfirm,
  finalFocus,
}: {
  server: McpServerInfo | null;
  deleting: boolean;
  error: string | null;
  onClose: () => void;
  onConfirm: () => void;
  finalFocus: () => HTMLElement | null;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open={server !== null} onOpenChange={(open) => !open && onClose()}>
      <DialogContent
        finalFocus={finalFocus}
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
  const { t } = useTranslation();
  // The menu item that opened the dialog unmounts as soon as it is selected.
  const returnTo = useRef<string | null>(null);
  const finalFocus = () =>
    [...document.querySelectorAll<HTMLElement>("[data-mcp-menu]")].find((button) => button.dataset.mcpMenu === returnTo.current)
      ?? document.querySelector<HTMLElement>("[data-mcp-add]");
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
  const agentsStatus: "loading" | "error" | "ready" =
    acpQuery.isPending || (acpQuery.isError && acpQuery.isFetching)
      ? "loading"
      : acpQuery.isError || !acpQuery.data
        ? "error"
        : "ready";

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
      } else if (res.response.status === 404) {
        setRowErrors((prev) => ({ ...prev, [server.id]: t("No diagnostic recorded.") }));
      } else {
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
        agentsReady={agentsStatus === "ready"}
        checkDetails={checkDetails}
        detailWithheld={detailWithheld}
        checkingIds={checkingIds}
        loadingDetailIds={loadingDetailIds}
        busyIds={busyIds}
        rowErrors={rowErrors}
        onRetry={() => void mcpQuery.refetch()}
        onAdd={() => {
          returnTo.current = null;
          setModalError(null);
          setModal({ open: true, existing: null });
        }}
        onImport={() => setImportOpen(true)}
        onEdit={(server) => {
          returnTo.current = server.id;
          setModalError(null);
          setModal({ open: true, existing: server });
        }}
        onDelete={(server) => {
          returnTo.current = server.id;
          setDeleteError(null);
          setDeletingTarget(server);
        }}
        onToggle={handleToggle}
        onCheck={handleCheck}
        onLoadDetail={(server) => void handleLoadDetail(server)}
      />

      <McpServerModal
        finalFocus={finalFocus}
        open={modal.open}
        existing={modal.existing}
        takenIds={takenIds}
        availableAgents={availableAgents}
        agentsStatus={agentsStatus}
        onRetryAgents={() => void acpQuery.refetch()}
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
        finalFocus={finalFocus}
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
