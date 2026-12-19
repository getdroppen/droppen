/*
 * Modal for one-click import of extra MCP servers from trusted Claude Code
 * configuration files (`GET /api/mcp-servers/import/candidates` and
 * `POST /api/mcp-servers/import/run`).
 *
 * Credentials are never sent to or from the browser: the user reviews
 * secret-free metadata, selects entries (with explicit overwrite confirmation
 * for conflicts and client-side duplicate target id checks), and triggers
 * server-side import.
 */
import { ArrowsClockwiseIcon } from "@phosphor-icons/react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { errorText } from "@/api/errors";
import { Button } from "@/components/ui/button";
import { CheckboxField } from "@/components/ui/checkbox-field";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { SettingsHint, SettingsNote } from "@/features/settings/layout";
import { cn } from "@/lib/cn";
import { MAX_MCP_SERVERS } from "./mcp-model";
import { McpImportCandidateRow } from "./mcp-import-candidate-row";
import {
  buildImportRequest,
  buildInitialImportRows,
  problematicSources,
  sourceLabelKey,
  sourceStatusMessageKey,
  validateImportRows,
  type McpImportCandidatesResponse,
  type McpImportDraftRow,
  type McpImportResponse,
} from "./mcp-import-model";
import { McpImportResults } from "./mcp-import-results";
import { useImportMcpServers, useMcpImportCandidates } from "./use-mcp-servers";

const DIALOG_WIDTH = "w-[min(36rem,calc(100vw-2rem))]";

export interface McpImportModalProps {
  open: boolean;
  takenIds: ReadonlySet<string>;
  onClose: () => void;
}

export function McpImportModal({ open, takenIds, onClose }: McpImportModalProps) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);

  return (
    <Dialog open={open} onOpenChange={(next) => !next && !busy && onClose()}>
      <DialogContent
        title={t("Import from Claude Code")}
        closeLabel={t("close")}
        className={DIALOG_WIDTH}
      >
        {open && (
          <McpImportModalBody
            takenIds={takenIds}
            onBusyChange={setBusy}
            onClose={onClose}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}

function McpImportModalBody({
  takenIds,
  onBusyChange,
  onClose,
}: {
  takenIds: ReadonlySet<string>;
  onBusyChange: (busy: boolean) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const candidatesQuery = useMcpImportCandidates(true);
  const importMutation = useImportMcpServers();

  const [rows, setRows] = useState<McpImportDraftRow[]>([]);
  const [runCheck, setRunCheck] = useState(true);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [result, setResult] = useState<McpImportResponse | null>(null);
  const takenIdsRef = useRef(takenIds);
  takenIdsRef.current = takenIds;
  const initializedRef = useRef(false);

  useEffect(() => {
    onBusyChange(importMutation.isPending);
    return () => onBusyChange(false);
  }, [importMutation.isPending, onBusyChange]);

  const candidatesData =
    candidatesQuery.data?.status === "ok" ? candidatesQuery.data.data : null;

  useEffect(() => {
    if (!candidatesData || initializedRef.current) return;
    initializedRef.current = true;
    setRows(buildInitialImportRows(candidatesData.candidates, takenIdsRef.current));
    setSubmitError(null);
  }, [candidatesData]);

  const applyFreshCandidates = (data: McpImportCandidatesResponse) => {
    initializedRef.current = true;
    setRows(buildInitialImportRows(data.candidates, takenIdsRef.current));
    setSubmitError(null);
  };

  const validation = useMemo(
    () => validateImportRows(rows, takenIds),
    [rows, takenIds],
  );

  const sourceErrors = useMemo(
    () => (candidatesData ? problematicSources(candidatesData.sources) : []),
    [candidatesData],
  );

  const handleRefresh = () => {
    if (importMutation.isPending) return;
    setSubmitError(null);
    void candidatesQuery.refetch().then((res) => {
      if (res.data?.status === "ok") {
        applyFreshCandidates(res.data.data);
      }
    });
  };

  const handleImportMore = () => {
    setResult(null);
    setSubmitError(null);
    void candidatesQuery.refetch().then((res) => {
      if (res.data?.status === "ok") {
        applyFreshCandidates(res.data.data);
      }
    });
  };

  const handleSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    if (!validation.canSubmit || importMutation.isPending) return;
    setSubmitError(null);
    const body = buildImportRequest(rows, takenIds, runCheck);
    importMutation.mutate(body, {
      onSuccess: (response) => setResult(response),
      onError: (err) => setSubmitError(errorText(err)),
    });
  };

  if (result) {
    return (
      <McpImportResults
        results={result.results}
        onImportMore={handleImportMore}
        onClose={onClose}
      />
    );
  }

  if (candidatesQuery.isPending && !candidatesQuery.data) {
    return (
      <div data-mcp-import-loading="" className="flex flex-col gap-3">
        <p className="font-mono text-2xs text-faint">
          {t("scanning Claude Code configuration…")}
        </p>
        <div className="flex justify-end border-t border-border pt-3">
          <Button onClick={onClose}>{t("close")}</Button>
        </div>
      </div>
    );
  }

  if (candidatesQuery.error) {
    return (
      <div data-mcp-import-error="" className="flex flex-col gap-3">
        <SettingsNote as="p" tone="danger" mono={false} className="text-xs">
          {errorText(candidatesQuery.error)}
        </SettingsNote>
        <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-border pt-3">
          <Button onClick={onClose}>{t("close")}</Button>
          <Button variant="primary" data-mcp-import-retry="" onClick={handleRefresh}>
            {t("retry")}
          </Button>
        </div>
      </div>
    );
  }

  if (candidatesQuery.data?.status === "unsupported") {
    return (
      <div data-mcp-import-unsupported="" className="flex flex-col gap-3">
        <SettingsNote as="p" tone="faint" mono={false} className="text-xs">
          {t("This device’s Droppen version does not support importing MCP servers from Claude Code yet. Update Droppen on the device to use one-click import.")}
        </SettingsNote>
        <div className="flex justify-end border-t border-border pt-3">
          <Button onClick={onClose}>{t("close")}</Button>
        </div>
      </div>
    );
  }

  if (candidatesQuery.data?.status === "forbidden") {
    return (
      <div data-mcp-import-forbidden="" className="flex flex-col gap-3">
        <SettingsNote as="p" tone="warn" mono={false} className="text-xs">
          {candidatesQuery.data.message ||
            t("Importing MCP servers requires a primary account login on a full device.")}
        </SettingsNote>
        <div className="flex justify-end border-t border-border pt-3">
          <Button onClick={onClose}>{t("close")}</Button>
        </div>
      </div>
    );
  }

  const submitLabel = importMutation.isPending
    ? t("importing…")
    : validation.selectedCount === 1
      ? t("import 1 server")
      : validation.selectedCount > 1
        ? t("import {{n}} servers", { n: validation.selectedCount })
        : t("import selected");

  return (
    <form data-mcp-import-modal="" onSubmit={handleSubmit} className="flex flex-col gap-3">
      <div className="flex items-start justify-between gap-2">
        <SettingsHint>
          {t("Reads trusted Claude Code configuration directly on this device. Header values, environment variables, and raw arguments are never sent to the browser.")}
        </SettingsHint>
        <Button
          size="sm"
          data-mcp-import-refresh=""
          disabled={candidatesQuery.isFetching || importMutation.isPending}
          onClick={handleRefresh}
          className="shrink-0"
        >
          <ArrowsClockwiseIcon
            className={cn("size-3", candidatesQuery.isFetching && "animate-spin")}
          />
          {t("refresh")}
        </Button>
      </div>

      {sourceErrors.length > 0 && (
        <div className="flex flex-col gap-1.5">
          {sourceErrors.map((src) => {
            const msgKey = sourceStatusMessageKey(src.status);
            if (!msgKey) return null;
            return (
              <div
                key={src.source}
                data-mcp-import-source-error={src.source}
                data-mcp-import-source-status={src.status}
              >
                <SettingsNote as="p" tone="warn" mono={false} className="text-2xs">
                  {t("{{source}}: {{reason}}", {
                    source: t(sourceLabelKey(src.source)),
                    reason: t(msgKey),
                  })}
                </SettingsNote>
              </div>
            );
          })}
        </div>
      )}

      {rows.length === 0 ? (
        <div data-mcp-import-empty="" className="rounded-md border border-border p-3">
          <p className="text-xs leading-[18px] text-muted">
            {t("No importable extra MCP servers were found in Claude Code configuration. Built-in Droppen entries and project-level configs are skipped automatically.")}
          </p>
        </div>
      ) : (
        <>
          <ul data-mcp-import-list="" className="flex flex-col gap-2">
            {rows.map((row) => (
              <McpImportCandidateRow
                key={row.key}
                row={row}
                validation={validation.rowErrors[row.key]}
                disabled={importMutation.isPending}
                onToggle={(selected) =>
                  setRows((prev) =>
                    prev.map((item) =>
                      item.key === row.key
                        ? { ...item, selected, overwrite: selected ? item.overwrite : false }
                        : item,
                    ),
                  )
                }
                onTargetIdChange={(targetId) =>
                  setRows((prev) =>
                    prev.map((item) =>
                      item.key === row.key
                        ? { ...item, targetId, overwrite: false }
                        : item,
                    ),
                  )
                }
                onOverwriteChange={(overwrite) =>
                  setRows((prev) =>
                    prev.map((item) =>
                      item.key === row.key ? { ...item, overwrite } : item,
                    ),
                  )
                }
              />
            ))}
          </ul>

          <div className="flex flex-col gap-1 border-t border-border pt-2.5">
            <CheckboxField
              data-mcp-import-run-check=""
              checked={runCheck}
              disabled={importMutation.isPending}
              onCheckedChange={(checked) => setRunCheck(Boolean(checked))}
              label={t("Test connection after import")}
            />
            <SettingsHint className="pl-5.5">
              {validation.hasDisabledSelected
                ? t("Disabled servers are imported disabled and will not be executed for connection testing.")
                : t("Disabled entries from Claude Code are skipped during connection testing.")}
            </SettingsHint>
          </div>
        </>
      )}

      {validation.batchTooLarge && (
        <SettingsNote as="p" tone="danger" mono={false} className="text-2xs">
          {t("Select at most {{n}} servers per import.", { n: MAX_MCP_SERVERS })}
        </SettingsNote>
      )}

      {submitError && (
        <div data-mcp-import-submit-error="">
          <SettingsNote as="p" tone="danger" mono={false} className="text-xs">
            {submitError}
          </SettingsNote>
        </div>
      )}

      <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-border pt-3">
        <Button disabled={importMutation.isPending} onClick={onClose}>
          {t("cancel")}
        </Button>
        {rows.length > 0 && (
          <Button
            type="submit"
            variant="primary"
            data-mcp-import-submit=""
            disabled={!validation.canSubmit || importMutation.isPending}
          >
            {submitLabel}
          </Button>
        )}
      </div>
    </form>
  );
}
