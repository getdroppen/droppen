/*
 * One discovered Claude Code MCP server candidate row inside the import modal.
 *
 * Shows secret-free metadata only (source, transport, redacted target or
 * command + argsCount, headerNames / envNames, disabled/conflict states,
 * warnings, or unsupported reason), plus target slug customization and
 * explicit overwrite confirmation for selected conflicting rows.
 */
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { CheckboxField } from "@/components/ui/checkbox-field";
import { Input } from "@/components/ui/input";
import { SettingField, SettingsNote } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { RESERVED_MCP_SERVER_ID } from "./mcp-model";
import {
  isCandidateImportable,
  unsupportedReasonMessageKey,
  warningMessageKey,
  type McpImportDraftRow,
  type McpImportRowValidation,
} from "./mcp-import-model";

export interface McpImportCandidateRowProps {
  row: McpImportDraftRow;
  validation?: McpImportRowValidation;
  disabled?: boolean;
  onToggle: (selected: boolean) => void;
  onTargetIdChange: (targetId: string) => void;
  onOverwriteChange: (overwrite: boolean) => void;
}

export function McpImportCandidateRow({
  row,
  validation,
  disabled = false,
  onToggle,
  onTargetIdChange,
  onOverwriteChange,
}: McpImportCandidateRowProps) {
  const { t } = useTranslation();
  const { candidate } = row;
  const importable = isCandidateImportable(candidate);
  const targetText =
    candidate.transport === "http"
      ? (candidate.url ?? "")
      : (candidate.command ?? "");
  const credentialNames =
    candidate.transport === "http"
      ? candidate.headerNames
      : candidate.envNames;
  const trimmedId = row.targetId.trim();
  const conflictsExisting =
    validation?.conflictsExisting ?? candidate.alreadyExists;

  const slugErrorText =
    validation?.slugError === "reserved"
      ? t('"{{id}}" is reserved for Droppen’s built-in agent bus', { id: RESERVED_MCP_SERVER_ID })
      : validation?.slugError === "format" || validation?.slugError === "empty"
        ? t("use 1–64 lowercase letters, digits, or dashes, starting with a letter or digit")
        : validation?.batchDuplicate
          ? t("duplicate target id in this batch")
          : null;

  return (
    <li
      data-mcp-import-candidate={candidate.rawName}
      data-mcp-import-source={candidate.source}
      data-mcp-importable={importable ? "true" : "false"}
      className={cn(
        "flex min-w-0 flex-col gap-2 rounded-md border p-2.5",
        !importable
          ? "border-border bg-raised/40"
          : row.selected
            ? "border-border-strong bg-bg"
            : "border-border bg-bg",
      )}
    >
      <div className="flex min-w-0 items-start gap-2">
        <CheckboxField
          data-mcp-import-check={candidate.rawName}
          checked={row.selected}
          disabled={disabled || !importable}
          onCheckedChange={(checked) => onToggle(Boolean(checked))}
          className="min-w-0 flex-1"
          labelClassName="flex min-w-0 flex-1 flex-col gap-1"
          label={
            <>
              <span className="flex min-w-0 flex-wrap items-center gap-1.5">
                <span
                  className={cn(
                    "truncate text-[13px] leading-5 font-medium",
                    importable ? "text-fg" : "text-muted",
                  )}
                >
                  {candidate.rawName}
                </span>
                <Badge>{candidate.source === "local" ? t("local") : t("managed")}</Badge>
                {candidate.transport && (
                  <Badge variant="outline">
                    {candidate.transport === "http" ? "HTTP" : "stdio"}
                  </Badge>
                )}
                {!candidate.suggestedEnabled && (
                  <Badge>{t("disabled in Claude Code")}</Badge>
                )}
                {importable && conflictsExisting && (
                  <Badge data-mcp-import-conflict-badge="">{t("already exists")}</Badge>
                )}
                {!importable && <Badge>{t("cannot import")}</Badge>}
              </span>

              {(targetText || (candidate.argsCount ?? 0) > 0) && (
                <span className="flex min-w-0 flex-wrap items-center gap-1.5 font-mono text-2xs leading-4 text-faint">
                  <span className="min-w-0 truncate" title={targetText}>
                    {targetText || "—"}
                  </span>
                  {candidate.transport === "stdio" && (candidate.argsCount ?? 0) > 0 && (
                    <Badge>
                      {candidate.argsCount === 1
                        ? t("+1 arg")
                        : t("+{{n}} args", { n: candidate.argsCount })}
                    </Badge>
                  )}
                </span>
              )}
            </>
          }
        />
      </div>

      {candidate.transport && (
        <div className="flex min-w-0 flex-wrap items-center gap-1 pl-5.5 text-2xs text-faint">
          <span>{candidate.transport === "http" ? t("headers:") : t("env:")}</span>
          {credentialNames.length > 0 ? (
            credentialNames.map((name) => <Badge key={name}>{name}</Badge>)
          ) : (
            <span>{t("none")}</span>
          )}
        </div>
      )}

      {candidate.unsupportedReason && (
        <div data-mcp-import-unsupported-reason={candidate.unsupportedReason} className="pl-5.5">
          <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
            {t(unsupportedReasonMessageKey(candidate.unsupportedReason))}
          </SettingsNote>
        </div>
      )}

      {importable && candidate.warnings.length > 0 && (
        <div className="flex flex-col gap-1 pl-5.5">
          {candidate.warnings.map((warning) => (
            <div key={warning} data-mcp-import-warning={warning}>
              <SettingsNote as="p" tone="warn" mono={false} className="text-2xs">
                {t(warningMessageKey(warning))}
              </SettingsNote>
            </div>
          ))}
        </div>
      )}

      {importable && row.selected && (
        <div className="flex flex-col gap-2 border-t border-border pt-2 pl-5.5">
          <SettingField label={t("target id (slug)")}>
            <Input
              data-mcp-import-id={candidate.rawName}
              value={row.targetId}
              disabled={disabled}
              onChange={(e) => onTargetIdChange(e.target.value)}
              placeholder={candidate.suggestedId || "my-mcp-server"}
              autoComplete="off"
              spellCheck={false}
              className="max-w-72 font-mono"
            />
            {slugErrorText && (
              <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
                {slugErrorText}
              </SettingsNote>
            )}
          </SettingField>

          {conflictsExisting && (
            <div className="flex flex-col gap-1">
              <CheckboxField
                data-mcp-import-overwrite={candidate.rawName}
                checked={row.overwrite}
                disabled={disabled}
                onCheckedChange={(checked) => onOverwriteChange(Boolean(checked))}
                label={t("overwrite existing server ({{id}})", { id: trimmedId })}
              />
              {validation?.needsOverwriteConfirm && (
                <SettingsNote as="p" tone="warn" mono={false} className="text-2xs">
                  {t("Choose a different id or confirm overwriting the existing server.")}
                </SettingsNote>
              )}
            </div>
          )}
        </div>
      )}
    </li>
  );
}
