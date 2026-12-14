/*
 * Add / edit modal for an extra MCP server (`PUT /api/mcp-servers/{id}`).
 *
 * Strictly enforces patch semantics on edit: untouched credentials (`url`,
 * `headers`, `env`) and cloud-hidden `args` are omitted from the request body
 * and `null` is never sent for credential fields.
 */
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { CheckboxField } from "@/components/ui/checkbox-field";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Tabs, TabsList, TabsTab } from "@/components/ui/tabs";
import { SettingField, SettingsHint, SettingsNote } from "@/features/settings/layout";
import {
  buildMcpServerPatch,
  collectArgInputs,
  collectHeaderInputs,
  hasPatchChanges,
  isPlainHttpNonLoopback,
  MAX_MCP_TIMEOUT_SECS,
  MIN_MCP_TIMEOUT_SECS,
  normalizeAgents,
  parseMcpTimeout,
  RESERVED_MCP_SERVER_ID,
  resolveMcpAgentOptions,
  slugFromMcpName,
  validateMcpServerId,
  validateMcpUrl,
  type McpAgentOption,
  type McpFormDraft,
  type McpServerInfo,
  type McpServerUpdate,
  type McpTransport,
} from "./mcp-model";
import { makeArgRow, McpHttpFields, McpStdioFields } from "./mcp-transport-fields";

export type { McpAgentOption };

const DIALOG_WIDTH = "w-[min(34rem,calc(100vw-2rem))]";

function createInitialDraft(existing: McpServerInfo | null, defaultTransport: McpTransport): McpFormDraft {
  if (!existing) {
    return {
      id: "",
      name: "",
      transport: defaultTransport,
      agents: [],
      timeoutText: "",
      url: "",
      urlDirty: false,
      headersMode: "replace",
      headers: [],
      command: "",
      argsMode: "replace",
      args: [],
      envMode: "replace",
      envText: "",
    };
  }
  const hasVisibleArgs = existing.args !== undefined;
  return {
    id: existing.id,
    name: existing.name,
    transport: existing.transport,
    agents: [...existing.agents],
    timeoutText: existing.timeoutSecs != null ? String(existing.timeoutSecs) : "",
    url: existing.url ?? "",
    urlDirty: false,
    headersMode: "keep",
    headers: [],
    command: existing.command ?? "",
    argsMode: hasVisibleArgs ? "replace" : "keep",
    args: hasVisibleArgs ? existing.args!.map((value) => makeArgRow(value)) : [],
    envMode: "keep",
    envText: "",
  };
}

export interface McpServerModalProps {
  finalFocus?: () => HTMLElement | null;
  open: boolean;
  /** `null` for creating a new server; an existing server when editing. */
  existing: McpServerInfo | null;
  /** Initial transport tab when creating (defaults to `"http"`). */
  defaultTransport?: McpTransport;
  /** Existing server ids, to catch slug collisions on create. */
  takenIds: ReadonlySet<string>;
  /** Configured custom ACP agents offered alongside built-in agents in the scope picker. */
  availableAgents: readonly McpAgentOption[];
  /** Loading status of `/api/acp/agents` so native names are never shown before legacy overrides are known. */
  agentsStatus?: "loading" | "error" | "ready";
  /** Retry callback when `/api/acp/agents` failed to load. */
  onRetryAgents?: () => void;
  saving: boolean;
  error: string | null;
  onClose: () => void;
  onSubmit: (id: string, body: McpServerUpdate) => void;
}

export function McpServerModal(props: McpServerModalProps) {
  const { open, existing, onClose } = props;
  const { t } = useTranslation();
  const title = existing
    ? t("Edit MCP server · {{name}}", { name: existing.name })
    : t("Add MCP server");

  return (
    <Dialog open={open} onOpenChange={(next) => !next && onClose()}>
      <DialogContent finalFocus={props.finalFocus} title={title} closeLabel={t("close")} className={DIALOG_WIDTH}>
        {open && (
          <McpServerForm
            key={existing ? `edit:${existing.id}` : `new:${props.defaultTransport ?? "http"}`}
            {...props}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}

function McpServerForm({
  existing,
  defaultTransport = "http",
  takenIds,
  availableAgents,
  agentsStatus = "ready",
  onRetryAgents,
  saving,
  error,
  onClose,
  onSubmit,
}: McpServerModalProps) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState<McpFormDraft>(() => createInitialDraft(existing, defaultTransport));
  const [idTouched, setIdTouched] = useState(false);
  const [customAgentInput, setCustomAgentInput] = useState("");
  const isEdit = existing !== null;

  const slugError = isEdit ? null : validateMcpServerId(draft.id, takenIds);
  const urlError =
    draft.transport === "http" && (!isEdit || draft.urlDirty)
      ? validateMcpUrl(draft.url)
      : null;
  const cleartextWarn = draft.transport === "http" && isPlainHttpNonLoopback(draft.url);
  const commandError =
    draft.transport === "stdio" && !draft.command.trim() ? "empty" : null;
  const headerValidation =
    draft.transport === "http" && (!isEdit || draft.headersMode === "replace")
      ? collectHeaderInputs(draft.headers)
      : { headers: [], incomplete: false };
  const argValidation =
    draft.transport === "stdio" && (!isEdit || existing.args !== undefined || draft.argsMode === "replace")
      ? collectArgInputs(draft.args)
      : { args: [], hasEmpty: false };
  const timeoutParsed = parseMcpTimeout(draft.timeoutText);
  const patch = buildMcpServerPatch(draft, existing);

  const canSubmit =
    !saving &&
    slugError === null &&
    urlError === null &&
    commandError === null &&
    !headerValidation.incomplete &&
    !argValidation.hasEmpty &&
    timeoutParsed.error === null &&
    (!isEdit || hasPatchChanges(patch));

  const allAgentOptions =
    agentsStatus === "ready" ? resolveMcpAgentOptions(availableAgents, draft.agents) : [];
  const legacyCollidingIds = allAgentOptions
    .filter((opt) => opt.legacyCustomAcp)
    .map((opt) => opt.id);

  const toggleAgent = (agentId: string, checked: boolean) => {
    setDraft((prev) => {
      const next = checked
        ? normalizeAgents([...prev.agents, agentId])
        : prev.agents.filter((item) => item !== agentId);
      return { ...prev, agents: next };
    });
  };

  const addCustomAgent = () => {
    const added = normalizeAgents(customAgentInput.split(/[\s,]+/));
    if (added.length === 0) return;
    setDraft((prev) => ({ ...prev, agents: normalizeAgents([...prev.agents, ...added]) }));
    setCustomAgentInput("");
  };

  const handleSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    if (!canSubmit) return;
    const targetId = isEdit ? existing.id : draft.id.trim();
    onSubmit(targetId, patch);
  };

  const slugErrorText =
    slugError === "reserved"
      ? t('"{{id}}" is reserved for Droppen’s built-in agent bus', { id: RESERVED_MCP_SERVER_ID })
      : slugError === "duplicate"
        ? t("an MCP server with this id already exists")
        : slugError === "format"
          ? t("use 1–64 lowercase letters, digits, or dashes, starting with a letter or digit")
          : null;

  return (
    <form data-mcp-modal={isEdit ? "edit" : "add"} onSubmit={handleSubmit} className="flex flex-col gap-3">
      {isEdit ? (
        <div className="flex flex-wrap items-center gap-2 border-b border-border pb-2.5 text-2xs text-faint">
          <span>{t("transport")}</span>
          <Badge variant="outline">{existing.transport === "http" ? "HTTP" : "stdio"}</Badge>
          <span className="ml-2">{t("id")}</span>
          <span className="font-mono text-fg">{existing.id}</span>
        </div>
      ) : (
        <div className="flex flex-col gap-1">
          <span className="text-xs text-muted">{t("transport")}</span>
          <Tabs
            value={draft.transport}
            onValueChange={(value) => {
              const next = value === "stdio" ? "stdio" : "http";
              setDraft((prev) => ({ ...prev, transport: next }));
            }}
          >
            <TabsList>
              <TabsTab value="http" data-mcp-transport-tab="http">
                HTTP
              </TabsTab>
              <TabsTab value="stdio" data-mcp-transport-tab="stdio">
                stdio
              </TabsTab>
            </TabsList>
          </Tabs>
        </div>
      )}

      <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)] gap-2 max-md:grid-cols-1">
        {!isEdit && (
          <SettingField label={t("id (slug)")}>
            <Input
              data-mcp-id-input=""
              value={draft.id}
              onChange={(e) => {
                setIdTouched(true);
                setDraft((prev) => ({ ...prev, id: e.target.value }));
              }}
              placeholder="my-mcp-server"
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
            />
            {slugErrorText && (draft.id.length > 0 || idTouched) && (
              <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
                {slugErrorText}
              </SettingsNote>
            )}
          </SettingField>
        )}
        <SettingField label={t("display name")} className={isEdit ? "col-span-2 max-md:col-span-1" : undefined}>
          <Input
            data-mcp-name-input=""
            value={draft.name}
            onChange={(e) => {
              const nextName = e.target.value;
              setDraft((prev) => ({
                ...prev,
                name: nextName,
                ...(!isEdit && !idTouched ? { id: slugFromMcpName(nextName, takenIds) } : {}),
              }));
            }}
            placeholder={t("Docs MCP")}
            autoComplete="off"
            spellCheck={false}
          />
        </SettingField>
      </div>

      {draft.transport === "http" ? (
        <McpHttpFields
          draft={draft}
          setDraft={setDraft}
          existing={existing}
          urlError={urlError}
          cleartextWarn={cleartextWarn}
          incompleteHeaders={headerValidation.incomplete}
        />
      ) : (
        <McpStdioFields
          draft={draft}
          setDraft={setDraft}
          existing={existing}
          hasEmptyArg={argValidation.hasEmpty}
        />
      )}

      <div className="flex flex-col gap-1.5 border-t border-border pt-2.5">
        <span className="text-xs text-muted">{t("agent scope")}</span>
        <CheckboxField
          data-mcp-agent-all=""
          checked={draft.agents.length === 0}
          onCheckedChange={(checked) => {
            if (checked) setDraft((prev) => ({ ...prev, agents: [] }));
          }}
          label={t("All sessions")}
        />
        {agentsStatus === "loading" ? (
          <SettingsHint data-mcp-agents-loading="" className="pl-1">
            {t("loading agents…")}
          </SettingsHint>
        ) : agentsStatus === "error" ? (
          <div data-mcp-agents-error="" className="flex flex-wrap items-center gap-2 pl-1">
            <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
              {t("Could not load agents.")}
            </SettingsNote>
            {onRetryAgents && (
              <Button size="sm" data-mcp-agents-retry="" onClick={onRetryAgents}>
                {t("retry")}
              </Button>
            )}
          </div>
        ) : (
          <div className="flex flex-wrap gap-x-4 gap-y-1.5 pl-1">
            {allAgentOptions.map((opt) => (
              <CheckboxField
                key={opt.id}
                data-mcp-agent-option={opt.id}
                data-mcp-legacy-acp={opt.legacyCustomAcp ? "true" : undefined}
                checked={draft.agents.includes(opt.id)}
                onCheckedChange={(checked) => toggleAgent(opt.id, Boolean(checked))}
                label={
                  opt.legacyCustomAcp ? (
                    opt.name === opt.id ? (
                      <span>
                        <span className="font-mono">{opt.id}</span>{" "}
                        <span className="text-faint">({t("custom ACP")})</span>
                      </span>
                    ) : (
                      <span>
                        {opt.name}{" "}
                        <span className="text-faint">
                          (<span className="font-mono">{opt.id}</span> · {t("custom ACP")})
                        </span>
                      </span>
                    )
                  ) : opt.name === opt.id ? (
                    <span className="font-mono">{opt.id}</span>
                  ) : (
                    <span>
                      {opt.name} <span className="font-mono text-faint">({opt.id})</span>
                    </span>
                  )
                }
              />
            ))}
          </div>
        )}
        <SettingsHint data-mcp-agent-scope-hint="">
          {t("Leave all specific agents unchecked to attach to all sessions.")}
        </SettingsHint>
        {legacyCollidingIds.length > 0 && (
          <SettingsHint data-mcp-legacy-acp-hint="">
            {t(
              "Custom ACP agents with built-in ids ({{ids}}) match only that custom agent until removed.",
              { ids: legacyCollidingIds.join(", ") },
            )}
          </SettingsHint>
        )}
        <div className="flex items-center gap-1.5">
          <Input
            data-mcp-custom-agent-input=""
            value={customAgentInput}
            onChange={(e) => setCustomAgentInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                addCustomAgent();
              }
            }}
            placeholder={t("add custom agent id…")}
            autoComplete="off"
            spellCheck={false}
            className="font-mono"
          />
          <Button size="sm" onClick={addCustomAgent} disabled={!customAgentInput.trim()}>
            {t("add")}
          </Button>
        </div>
      </div>

      <SettingField
        label={t("timeout (seconds)")}
        hint={t("· optional ({{min}}–{{max}}, default 30)", { min: MIN_MCP_TIMEOUT_SECS, max: MAX_MCP_TIMEOUT_SECS })}
      >
        <Input
          data-mcp-timeout-input=""
          inputMode="numeric"
          value={draft.timeoutText}
          onChange={(e) => setDraft((prev) => ({ ...prev, timeoutText: e.target.value }))}
          placeholder="30"
          autoComplete="off"
          spellCheck={false}
          className="max-w-40 font-mono"
        />
        {timeoutParsed.error && (
          <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
            {t("enter a whole number from {{min}} to {{max}}", { min: MIN_MCP_TIMEOUT_SECS, max: MAX_MCP_TIMEOUT_SECS })}
          </SettingsNote>
        )}
      </SettingField>

      {error && (
        <SettingsNote as="p" tone="danger" mono={false} className="text-xs">
          {error}
        </SettingsNote>
      )}

      <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-border pt-3">
        <Button disabled={saving} onClick={onClose}>
          {t("cancel")}
        </Button>
        <Button type="submit" variant="primary" data-mcp-submit="" disabled={!canSubmit}>
          {saving ? t("saving…") : isEdit ? t("save changes") : t("add server")}
        </Button>
      </div>
    </form>
  );
}
