/*
 * stdio transport form section for the MCP server modal:
 * command, lossless per-row arguments (with cloud-hidden keep/replace/clear
 * protection), and masked multi-line `KEY=VALUE` environment block.
 */
import { EyeIcon, EyeSlashIcon, PlusIcon, TrashIcon } from "@phosphor-icons/react";
import { useState, type CSSProperties, type Dispatch, type SetStateAction } from "react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { SettingField, SettingsHint, SettingsNote } from "@/features/settings/layout";
import type { ArgDraftRow, McpFormDraft, McpServerInfo } from "./mcp-model";

const MASKED_TEXTAREA_STYLE = { WebkitTextSecurity: "disc" } as CSSProperties;

let nextArgRowId = 1;
export function makeArgRow(value = ""): ArgDraftRow {
  return { id: `arg-${nextArgRowId++}`, value };
}

export function ClearedBanner({
  message,
  keepLabel,
  onKeep,
}: {
  message: string;
  keepLabel: string;
  onKeep: () => void;
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border p-2.5">
      <SettingsNote as="span" tone="warn" mono={false} className="text-xs">
        {message}
      </SettingsNote>
      <Button size="sm" onClick={onKeep}>
        {keepLabel}
      </Button>
    </div>
  );
}

export function ReplacingBanner({
  message,
  keepLabel,
  onKeep,
}: {
  message: string;
  keepLabel: string;
  onKeep: () => void;
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-2">
      <SettingsHint>{message}</SettingsHint>
      <Button size="sm" onClick={onKeep}>
        {keepLabel}
      </Button>
    </div>
  );
}

export function McpStdioFields({
  draft,
  setDraft,
  existing,
  hasEmptyArg = false,
}: {
  draft: McpFormDraft;
  setDraft: Dispatch<SetStateAction<McpFormDraft>>;
  existing: McpServerInfo | null;
  hasEmptyArg?: boolean;
}) {
  const { t } = useTranslation();
  const [envVisible, setEnvVisible] = useState(false);
  const isEdit = existing !== null;
  const cloudHiddenArgs = isEdit && existing.transport === "stdio" && existing.args === undefined;
  const savedArgsCount = existing?.argsCount ?? 0;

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

      <div className="flex flex-col gap-1.5" data-mcp-args-field="">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-xs text-muted">{t("arguments")}</span>
          {(!cloudHiddenArgs || draft.argsMode === "replace") && (
            <Button
              size="sm"
              data-mcp-add-arg=""
              onClick={() =>
                setDraft((prev) => ({
                  ...prev,
                  argsMode: "replace",
                  args: [...prev.args, makeArgRow()],
                }))
              }
            >
              <PlusIcon className="size-3" />
              {t("add argument")}
            </Button>
          )}
        </div>

        {cloudHiddenArgs && draft.argsMode === "keep" && (
          <div className="flex flex-col gap-2 rounded-md border border-border p-2.5">
            <span className="text-2xs text-faint">
              {savedArgsCount > 0
                ? savedArgsCount === 1
                  ? t("1 saved argument (hidden on cloud device)")
                  : t("{{n}} saved arguments (hidden on cloud device)", { n: savedArgsCount })
                : t("no saved arguments")}
            </span>
            <SettingsHint>
              {t("Leave unchanged to keep saved arguments. Entering new arguments replaces all saved arguments.")}
            </SettingsHint>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                size="sm"
                data-mcp-replace-args=""
                onClick={() => setDraft((prev) => ({ ...prev, argsMode: "replace" }))}
              >
                {savedArgsCount > 0 ? t("replace arguments") : t("add argument")}
              </Button>
              {savedArgsCount > 0 && (
                <Button
                  size="sm"
                  variant="danger"
                  data-mcp-clear-args=""
                  onClick={() => setDraft((prev) => ({ ...prev, argsMode: "clear", args: [] }))}
                >
                  {t("clear all arguments")}
                </Button>
              )}
            </div>
          </div>
        )}

        {cloudHiddenArgs && draft.argsMode === "clear" && (
          <ClearedBanner
            message={t("All saved arguments will be cleared when you save.")}
            keepLabel={t("keep saved arguments")}
            onKeep={() => setDraft((prev) => ({ ...prev, argsMode: "keep", args: [] }))}
          />
        )}

        {(!cloudHiddenArgs || draft.argsMode === "replace") && (
          <div className="flex flex-col gap-1.5">
            {cloudHiddenArgs && savedArgsCount > 0 && (
              <ReplacingBanner
                message={t("Replaces all saved arguments. Leave empty to keep them; use Clear to remove.")}
                keepLabel={t("keep saved arguments")}
                onKeep={() => setDraft((prev) => ({ ...prev, argsMode: "keep", args: [] }))}
              />
            )}
            {draft.args.map((row, idx) => (
              <div key={row.id} data-mcp-arg-row={idx} className="flex items-center gap-1.5">
                <Input
                  value={row.value}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      args: prev.args.map((r) => (r.id === row.id ? { ...r, value: e.target.value } : r)),
                    }))
                  }
                  placeholder={idx === 0 ? "-y" : "@modelcontextprotocol/server-filesystem"}
                  aria-label={t("argument {{n}}", { n: idx + 1 })}
                  autoComplete="off"
                  spellCheck={false}
                  className="min-w-0 flex-1 font-mono"
                />
                <Button
                  size="sm"
                  variant="ghost"
                  aria-label={t("remove argument")}
                  data-mcp-remove-arg={idx}
                  onClick={() =>
                    setDraft((prev) => ({
                      ...prev,
                      args: prev.args.filter((r) => r.id !== row.id),
                    }))
                  }
                >
                  <TrashIcon className="size-3.5" />
                </Button>
              </div>
            ))}
            {draft.args.length === 0 && (
              <SettingsHint>
                {t("No arguments yet. Each row is passed verbatim without trimming or splitting.")}
              </SettingsHint>
            )}
            {hasEmptyArg && (
              <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
                {t("each argument row must not be empty")}
              </SettingsNote>
            )}
          </div>
        )}
      </div>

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
          <div className="flex flex-col gap-2 rounded-md border border-border p-2.5">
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
          <ClearedBanner
            message={t("All saved environment variables will be cleared when you save.")}
            keepLabel={t("keep saved variables")}
            onKeep={() => setDraft((prev) => ({ ...prev, envMode: "keep", envText: "" }))}
          />
        )}

        {(!isEdit || draft.envMode === "replace") && (
          <div className="flex flex-col gap-1.5">
            {isEdit && existing.envNames.length > 0 && (
              <ReplacingBanner
                message={t("Replaces all saved variables ({{names}}). Leave empty to keep them; use Clear to remove.", {
                  names: existing.envNames.join(", "),
                })}
                keepLabel={t("keep saved variables")}
                onKeep={() => setDraft((prev) => ({ ...prev, envMode: "keep", envText: "" }))}
              />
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
