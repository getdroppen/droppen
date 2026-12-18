/*
 * Per-item summary view shown after `POST /api/mcp-servers/import/run` completes.
 *
 * Displays imported / skipped / failed counts, redacted connectivity check
 * outcomes (tool counts or redacted errors), and localized failure/skip
 * explanations without leaking raw backend codes or credentials.
 */
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { StatusWord } from "@/features/settings/agents/status-word";
import { SettingsHint, SettingsNote } from "@/features/settings/layout";
import { mcpCheckFailed, mcpServerStatus } from "./mcp-model";
import { McpStatusWord } from "./mcp-server-row";
import {
  resultReasonMessageKey,
  summarizeImportResults,
  type McpImportItemResult,
} from "./mcp-import-model";

export interface McpImportResultsProps {
  results: readonly McpImportItemResult[];
  onImportMore: () => void;
  onClose: () => void;
}

export function McpImportResults({ results, onImportMore, onClose }: McpImportResultsProps) {
  const { t } = useTranslation();
  const counts = summarizeImportResults(results);

  return (
    <div data-mcp-import-results="" className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-border pb-2 text-xs">
        <StatusWord tone={counts.imported > 0 ? "ok" : "muted"}>
          {counts.imported === 1
            ? t("1 imported")
            : t("{{n}} imported", { n: counts.imported })}
        </StatusWord>
        {counts.skipped > 0 && (
          <StatusWord tone="muted">
            {counts.skipped === 1
              ? t("1 skipped")
              : t("{{n}} skipped", { n: counts.skipped })}
          </StatusWord>
        )}
        {counts.failed > 0 && (
          <StatusWord tone="danger">
            {counts.failed === 1
              ? t("1 failed")
              : t("{{n}} failed", { n: counts.failed })}
          </StatusWord>
        )}
      </div>

      <ul className="flex flex-col gap-2">
        {results.map((item) => {
          const reasonKey = resultReasonMessageKey(item.reason);
          const check = item.check ?? null;
          const checkFailed = Boolean(check && mcpCheckFailed(check));
          const readyTools =
            check?.state === "ready" && check.toolNames?.length
              ? check.toolNames.join(", ")
              : "";
          const disabledSkippedCheck =
            item.status === "imported" && !check && item.server?.enabled === false;

          return (
            <li
              key={`${item.source}:${item.rawName}:${item.id}`}
              data-mcp-import-result={item.id}
              data-mcp-import-result-status={item.status}
              className="flex min-w-0 flex-col gap-1.5 rounded-md border border-border p-2.5"
            >
              <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                  <span className="truncate text-[13px] leading-5 font-medium text-fg">
                    {item.server?.name ?? item.rawName}
                  </span>
                  {(item.server?.name ?? item.rawName) !== item.id && (
                    <span className="truncate font-mono text-2xs text-faint">{item.id}</span>
                  )}
                  <Badge>{item.source === "local" ? t("local") : t("managed")}</Badge>
                </div>
                {item.status === "imported" ? (
                  <StatusWord tone="ok">{t("imported")}</StatusWord>
                ) : item.status === "skipped" ? (
                  <StatusWord tone="muted">{t("import skipped")}</StatusWord>
                ) : (
                  <StatusWord tone="danger">{t("failed")}</StatusWord>
                )}
              </div>

              {item.status === "imported" && check && (
                <div className="flex flex-col gap-1">
                  <McpStatusWord status={mcpServerStatus(check)} />
                  {readyTools && (
                    <div
                      className="truncate font-mono text-2xs leading-4 text-faint"
                      title={readyTools}
                    >
                      {readyTools}
                    </div>
                  )}
                  {checkFailed && check.error && (
                    <pre className="max-h-28 overflow-y-auto rounded-sm bg-raised px-2 py-1 font-mono text-2xs leading-4 break-words whitespace-pre-wrap text-danger select-text">
                      {check.error}
                    </pre>
                  )}
                </div>
              )}

              {disabledSkippedCheck && (
                <SettingsHint>
                  {t("Imported disabled — connection test was skipped.")}
                </SettingsHint>
              )}

              {reasonKey && (
                <SettingsNote
                  as="p"
                  tone={item.status === "skipped" ? "warn" : "danger"}
                  mono={false}
                  className="text-2xs"
                >
                  {t(reasonKey)}
                </SettingsNote>
              )}
            </li>
          );
        })}
      </ul>

      <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-border pt-3">
        <Button data-mcp-import-more="" onClick={onImportMore}>
          {t("import more")}
        </Button>
        <Button variant="primary" data-mcp-import-done="" onClick={onClose}>
          {t("done")}
        </Button>
      </div>
    </div>
  );
}
