/*
 * Transport-specific form sections for the MCP server modal:
 * - `McpHttpFields`: endpoint URL with non-loopback plain-http warning, and
 *   masked dynamic HTTP header rows honoring strict edit patch semantics.
 * - `McpStdioFields`: command, multi-line/comma arguments (with cloud-hidden
 *   `argsCount` awareness), and masked multi-line `KEY=VALUE` env block.
 */
import { EyeIcon, EyeSlashIcon, PlusIcon, TrashIcon } from "@phosphor-icons/react";
import { useState, type CSSProperties, type Dispatch, type SetStateAction } from "react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { SettingField, SettingsHint, SettingsNote } from "@/features/settings/layout";
import {
  parseMcpArgsText,
  type HeaderDraftRow,
  type McpFormDraft,
  type McpServerInfo,
  type UrlValidationError,
} from "./mcp-model";

const MASKED_TEXTAREA_STYLE = { WebkitTextSecurity: "disc" } as CSSProperties;

let nextHeaderRowId = 1;
export function makeHeaderRow(name = "", value = ""): HeaderDraftRow {
  return { id: `hdr-${nextHeaderRowId++}`, name, value };
}

export function McpHttpFields({
  draft,
  setDraft,
  existing,
  urlError,
  cleartextWarn,
  incompleteHeaders,
}: {
  draft: McpFormDraft;
  setDraft: Dispatch<SetStateAction<McpFormDraft>>;
  existing: McpServerInfo | null;
  urlError: UrlValidationError | null;
  cleartextWarn: boolean;
  incompleteHeaders: boolean;
}) {
  const { t } = useTranslation();
  const isEdit = existing !== null;

  const urlErrorText =
    urlError === "scheme"
      ? t("URL must use http:// or https://")
      : urlError === "userinfo"
        ? t("put credentials in headers rather than embedding them in the URL")
        : urlError === "invalid"
          ? t("enter a valid http:// or https:// URL")
          : null;

  return (
    <>
      <SettingField
        label={t("endpoint URL")}
        hint={isEdit && !draft.urlDirty ? t("· unchanged unless edited") : undefined}
      >
        <Input
          data-mcp-url-input=""
          value={draft.url}
          onChange={(e) => setDraft((prev) => ({ ...prev, url: e.target.value, urlDirty: true }))}
          placeholder="https://mcp.example.com/mcp"
          autoComplete="off"
          spellCheck={false}
          className="font-mono"
        />
        {urlErrorText && draft.url.trim().length > 0 && (
          <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
            {urlErrorText}
          </SettingsNote>
        )}
        {cleartextWarn && (
          <div data-mcp-cleartext-warn="">
            <SettingsNote as="p" tone="warn" mono={false} className="text-xs">
              {t("Plain http:// to a non-loopback host sends configured headers in cleartext. Prefer https:// or a loopback address.")}
            </SettingsNote>
          </div>
        )}
      </SettingField>

      <div className="flex flex-col gap-1.5" data-mcp-headers-field="">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-xs text-muted">{t("HTTP headers")}</span>
          {(!isEdit || draft.headersMode === "replace") && (
            <Button
              size="sm"
              data-mcp-add-header=""
              onClick={() =>
                setDraft((prev) => ({
                  ...prev,
                  headersMode: "replace",
                  headers: [...prev.headers, makeHeaderRow()],
                }))
              }
            >
              <PlusIcon className="size-3" />
              {t("add header")}
            </Button>
          )}
        </div>

        {isEdit && draft.headersMode === "keep" && (
          <div className="flex flex-col gap-2 border border-border p-2.5">
            {existing.headerNames.length > 0 ? (
              <div className="flex flex-wrap items-center gap-1">
                <span className="text-2xs text-faint">{t("saved:")}</span>
                {existing.headerNames.map((name) => (
                  <Badge key={name}>{name}</Badge>
                ))}
              </div>
            ) : (
              <span className="text-2xs text-faint">{t("no saved headers")}</span>
            )}
            <SettingsHint>
              {t("Leave unchanged to keep saved headers. Entering new headers replaces all saved headers.")}
            </SettingsHint>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                size="sm"
                data-mcp-replace-headers=""
                onClick={() =>
                  setDraft((prev) => ({
                    ...prev,
                    headersMode: "replace",
                    headers: prev.headers.length > 0 ? prev.headers : [makeHeaderRow()],
                  }))
                }
              >
                {existing.headerNames.length > 0 ? t("replace headers") : t("add header")}
              </Button>
              {existing.headerNames.length > 0 && (
                <Button
                  size="sm"
                  variant="danger"
                  data-mcp-clear-headers=""
                  onClick={() => setDraft((prev) => ({ ...prev, headersMode: "clear", headers: [] }))}
                >
                  {t("clear all headers")}
                </Button>
              )}
            </div>
          </div>
        )}

        {isEdit && draft.headersMode === "clear" && (
          <div className="flex flex-wrap items-center justify-between gap-2 border border-border p-2.5">
            <SettingsNote as="span" tone="warn" mono={false} className="text-xs">
              {t("All saved headers will be cleared when you save.")}
            </SettingsNote>
            <Button
              size="sm"
              onClick={() => setDraft((prev) => ({ ...prev, headersMode: "keep", headers: [] }))}
            >
              {t("keep saved headers")}
            </Button>
          </div>
        )}

        {(!isEdit || draft.headersMode === "replace") && (
          <div className="flex flex-col gap-1.5">
            {isEdit && existing.headerNames.length > 0 && (
              <div className="flex flex-wrap items-center justify-between gap-2">
                <SettingsHint>
                  {t("Replaces all saved headers ({{names}}). Leave empty to keep them; use Clear to remove.", {
                    names: existing.headerNames.join(", "),
                  })}
                </SettingsHint>
                <Button
                  size="sm"
                  onClick={() => setDraft((prev) => ({ ...prev, headersMode: "keep", headers: [] }))}
                >
                  {t("keep saved headers")}
                </Button>
              </div>
            )}
            {draft.headers.map((row, idx) => (
              <div key={row.id} data-mcp-header-row={idx} className="flex items-center gap-1.5">
                <Input
                  value={row.name}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      headers: prev.headers.map((r) => (r.id === row.id ? { ...r, name: e.target.value } : r)),
                    }))
                  }
                  placeholder="Authorization"
                  aria-label={t("header name")}
                  autoComplete="off"
                  spellCheck={false}
                  className="min-w-0 flex-1 font-mono"
                />
                <Input
                  type="password"
                  value={row.value}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      headers: prev.headers.map((r) => (r.id === row.id ? { ...r, value: e.target.value } : r)),
                    }))
                  }
                  placeholder="Bearer …"
                  aria-label={t("header value")}
                  autoComplete="new-password"
                  spellCheck={false}
                  className="min-w-0 flex-1 font-mono"
                />
                <Button
                  size="sm"
                  variant="ghost"
                  aria-label={t("remove header")}
                  onClick={() =>
                    setDraft((prev) => ({
                      ...prev,
                      headers: prev.headers.filter((r) => r.id !== row.id),
                    }))
                  }
                >
                  <TrashIcon className="size-3.5" />
                </Button>
              </div>
            ))}
            {incompleteHeaders && (
              <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
                {t("each header row needs both a name and a value")}
              </SettingsNote>
            )}
          </div>
        )}
      </div>
    </>
  );
}

export function McpStdioFields({
  draft,
  setDraft,
  existing,
}: {
  draft: McpFormDraft;
  setDraft: Dispatch<SetStateAction<McpFormDraft>>;
  existing: McpServerInfo | null;
}) {
  const { t } = useTranslation();
  const [envVisible, setEnvVisible] = useState(false);
  const isEdit = existing !== null;
  const cloudHiddenArgs =
    isEdit && existing.transport === "stdio" && existing.args === undefined && (existing.argsCount ?? 0) > 0;
  const cloudArgsKept = cloudHiddenArgs && parseMcpArgsText(draft.argsText).length === 0;

  return (
    <>
      <SettingField label={t("command")}>
        <Input
          data-mcp-command-input=""
          value={draft.command}
          onChange={(e) => setDraft((prev) => ({ ...prev, command: e.target.value }))}
          placeholder="npx"
          autoComplete="off"
          spellCheck={false}
          className="font-mono"
        />
      </SettingField>

      <SettingField
        label={t("arguments")}
        hint={
          cloudArgsKept
            ? t("· {{n}} saved (hidden on cloud device; enter a new list to replace)", { n: existing.argsCount })
            : t("· one argument per line")
        }
      >
        <Textarea
          data-mcp-args-input=""
          rows={3}
          value={draft.argsText}
          onChange={(e) => setDraft((prev) => ({ ...prev, argsText: e.target.value, argsDirty: true }))}
          placeholder={cloudArgsKept ? "••••••••" : "-y\n@modelcontextprotocol/server-filesystem"}
          autoComplete="off"
          spellCheck={false}
          className="py-1.5 font-mono"
        />
      </SettingField>

      <div className="flex flex-col gap-1.5" data-mcp-env-field="">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-xs text-muted">{t("environment (one KEY=VALUE per line)")}</span>
          {(!isEdit || draft.envMode === "replace") && (
            <button
              type="button"
              onClick={() => setEnvVisible((v) => !v)}
              className="inline-flex items-center gap-1 font-mono text-2xs text-muted hover:text-fg"
            >
              {envVisible ? <EyeSlashIcon className="size-3" /> : <EyeIcon className="size-3" />}
              {envVisible ? t("hide values") : t("show values")}
            </button>
          )}
        </div>

        {isEdit && draft.envMode === "keep" && (
          <div className="flex flex-col gap-2 border border-border p-2.5">
            {existing.envNames.length > 0 ? (
              <div className="flex flex-wrap items-center gap-1">
                <span className="text-2xs text-faint">{t("saved:")}</span>
                {existing.envNames.map((name) => (
                  <Badge key={name}>{name}</Badge>
                ))}
              </div>
            ) : (
              <span className="text-2xs text-faint">{t("no saved environment variables")}</span>
            )}
            <SettingsHint>
              {t("Leave unchanged to keep saved variables. Entering a new block replaces all saved variables.")}
            </SettingsHint>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                size="sm"
                data-mcp-replace-env=""
                onClick={() => setDraft((prev) => ({ ...prev, envMode: "replace" }))}
              >
                {existing.envNames.length > 0 ? t("replace variables") : t("set variables")}
              </Button>
              {existing.envNames.length > 0 && (
                <Button
                  size="sm"
                  variant="danger"
                  data-mcp-clear-env=""
                  onClick={() => setDraft((prev) => ({ ...prev, envMode: "clear", envText: "" }))}
                >
                  {t("clear variables")}
                </Button>
              )}
            </div>
          </div>
        )}

        {isEdit && draft.envMode === "clear" && (
          <div className="flex flex-wrap items-center justify-between gap-2 border border-border p-2.5">
            <SettingsNote as="span" tone="warn" mono={false} className="text-xs">
              {t("All saved environment variables will be cleared when you save.")}
            </SettingsNote>
            <Button
              size="sm"
              onClick={() => setDraft((prev) => ({ ...prev, envMode: "keep", envText: "" }))}
            >
              {t("keep saved variables")}
            </Button>
          </div>
        )}

        {(!isEdit || draft.envMode === "replace") && (
          <div className="flex flex-col gap-1.5">
            {isEdit && existing.envNames.length > 0 && (
              <div className="flex flex-wrap items-center justify-between gap-2">
                <SettingsHint>
                  {t("Replaces all saved variables ({{names}}). Leave empty to keep them; use Clear to remove.", {
                    names: existing.envNames.join(", "),
                  })}
                </SettingsHint>
                <Button
                  size="sm"
                  onClick={() => setDraft((prev) => ({ ...prev, envMode: "keep", envText: "" }))}
                >
                  {t("keep saved variables")}
                </Button>
              </div>
            )}
            <Textarea
              data-mcp-env-input=""
              rows={3}
              value={draft.envText}
              onChange={(e) => setDraft((prev) => ({ ...prev, envText: e.target.value, envMode: "replace" }))}
              placeholder="API_KEY=…"
              autoComplete="off"
              spellCheck={false}
              style={envVisible ? undefined : MASKED_TEXTAREA_STYLE}
              className="py-1.5 font-mono"
            />
          </div>
        )}
      </div>
    </>
  );
}
