/*
 * HTTP transport form section for the MCP server modal (and barrel re-export
 * of `McpStdioFields` / `makeArgRow`): endpoint URL with non-loopback
 * plain-http warning, and masked dynamic HTTP header rows honoring strict edit
 * patch semantics.
 */
import { PlusIcon, TrashIcon } from "@phosphor-icons/react";
import type { Dispatch, SetStateAction } from "react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { SettingField, SettingsHint, SettingsNote } from "@/features/settings/layout";
import type { HeaderDraftRow, McpFormDraft, McpServerInfo, UrlValidationError } from "./mcp-model";
import { ClearedBanner, makeArgRow, McpStdioFields, ReplacingBanner } from "./mcp-stdio-fields";

export { makeArgRow, McpStdioFields };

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
          <div className="flex flex-col gap-2 rounded-md border border-border p-2.5">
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
          <ClearedBanner
            message={t("All saved headers will be cleared when you save.")}
            keepLabel={t("keep saved headers")}
            onKeep={() => setDraft((prev) => ({ ...prev, headersMode: "keep", headers: [] }))}
          />
        )}

        {(!isEdit || draft.headersMode === "replace") && (
          <div className="flex flex-col gap-1.5">
            {isEdit && existing.headerNames.length > 0 && (
              <ReplacingBanner
                message={t("Replaces all saved headers ({{names}}). Leave empty to keep them; use Clear to remove.", {
                  names: existing.headerNames.join(", "),
                })}
                keepLabel={t("keep saved headers")}
                onKeep={() => setDraft((prev) => ({ ...prev, headersMode: "keep", headers: [] }))}
              />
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
