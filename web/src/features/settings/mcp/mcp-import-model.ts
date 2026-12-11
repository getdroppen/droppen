/*
 * Pure domain helpers for Settings › Agents & accounts › MCP › Import from
 * Claude Code (`GET /api/mcp-servers/import/candidates` and
 * `POST /api/mcp-servers/import/run`).
 *
 * Zero React or DOM dependencies so selection defaults, conflict/overwrite
 * rules, batch slug-collision checks, request construction, and status/reason
 * mappings are tested directly.
 */
import type { components } from "@/api/schema";
import {
  MAX_MCP_SERVERS,
  validateMcpServerId,
  type SlugValidationError,
} from "./mcp-model";

export type ClaudeRoot = components["schemas"]["ClaudeRoot"];
export type McpImportCandidate = components["schemas"]["McpImportCandidate"];
export type McpImportCandidatesResponse = components["schemas"]["McpImportCandidatesResponse"];
export type McpImportItemRequest = components["schemas"]["McpImportItemRequest"];
export type McpImportItemResult = components["schemas"]["McpImportItemResult"];
export type McpImportItemStatus = components["schemas"]["McpImportItemStatus"];
export type McpImportRequest = components["schemas"]["McpImportRequest"];
export type McpImportResponse = components["schemas"]["McpImportResponse"];
export type McpImportSourceInfo = components["schemas"]["McpImportSourceInfo"];
export type McpImportSourceStatus = components["schemas"]["McpImportSourceStatus"];
export type McpImportUnsupportedReason = components["schemas"]["McpImportUnsupportedReason"];
export type McpImportWarning = components["schemas"]["McpImportWarning"];

export interface McpImportDraftRow {
  key: string;
  candidate: McpImportCandidate;
  selected: boolean;
  targetId: string;
  overwrite: boolean;
}

export interface McpImportRowValidation {
  slugError: Exclude<SlugValidationError, "duplicate"> | null;
  batchDuplicate: boolean;
  conflictsExisting: boolean;
  needsOverwriteConfirm: boolean;
  hasError: boolean;
}

export interface McpImportBatchValidation {
  rowErrors: Record<string, McpImportRowValidation>;
  selectedCount: number;
  batchTooLarge: boolean;
  hasBlockingErrors: boolean;
  hasDisabledSelected: boolean;
  canSubmit: boolean;
}

/** Stable composite key identifying one `(source, rawName)` candidate row. */
export function candidateKey(candidate: Pick<McpImportCandidate, "source" | "rawName">): string {
  return `${candidate.source}\0${candidate.rawName}`;
}

/** Whether a candidate can be selected and imported. */
export function isCandidateImportable(candidate: Pick<McpImportCandidate, "unsupportedReason">): boolean {
  return candidate.unsupportedReason == null;
}

/**
 * Whether a draft row's current target id collides with an already-configured
 * MCP server on this device.
 */
export function targetConflictsExisting(
  row: Pick<McpImportDraftRow, "candidate" | "targetId">,
  takenIds: ReadonlySet<string>,
): boolean {
  const trimmed = row.targetId.trim();
  if (!trimmed) return false;
  if (takenIds.has(trimmed)) return true;
  return row.candidate.alreadyExists && trimmed === row.candidate.suggestedId;
}

/**
 * Build initial selection rows from discovered candidates (`local`-first).
 *
 * Pre-selects only importable, non-conflicting entries and skips duplicate
 * `suggestedId` entries from a later source (such as `managed` when `local`
 * already claimed that id). Never pre-selects `alreadyExists` entries or
 * enables `overwrite`.
 */
export function buildInitialImportRows(
  candidates: readonly McpImportCandidate[],
  takenIds: ReadonlySet<string>,
): McpImportDraftRow[] {
  const preselectedIds = new Set<string>();
  return candidates.map((candidate) => {
    const key = candidateKey(candidate);
    const importable = isCandidateImportable(candidate);
    const conflicts = candidate.alreadyExists || takenIds.has(candidate.suggestedId);
    const validSuggested = validateMcpServerId(candidate.suggestedId) === null;
    const selected =
      importable &&
      !conflicts &&
      validSuggested &&
      !preselectedIds.has(candidate.suggestedId);
    if (selected) {
      preselectedIds.add(candidate.suggestedId);
    }
    return {
      key,
      candidate,
      selected,
      targetId: candidate.suggestedId,
      overwrite: false,
    };
  });
}

/** Validate every selected row and overall batch constraints prior to POST. */
export function validateImportRows(
  rows: readonly McpImportDraftRow[],
  takenIds: ReadonlySet<string>,
): McpImportBatchValidation {
  const idCounts = new Map<string, number>();
  let selectedCount = 0;
  let hasDisabledSelected = false;

  for (const row of rows) {
    if (!row.selected || !isCandidateImportable(row.candidate)) continue;
    selectedCount += 1;
    if (!row.candidate.suggestedEnabled) {
      hasDisabledSelected = true;
    }
    const trimmed = row.targetId.trim();
    if (trimmed) {
      idCounts.set(trimmed, (idCounts.get(trimmed) ?? 0) + 1);
    }
  }

  const rowErrors: Record<string, McpImportRowValidation> = {};
  let hasBlockingErrors = false;

  for (const row of rows) {
    if (!row.selected || !isCandidateImportable(row.candidate)) continue;
    const trimmed = row.targetId.trim();
    const rawSlugError = validateMcpServerId(trimmed);
    const slugError = rawSlugError === "duplicate" ? null : rawSlugError;
    const batchDuplicate = Boolean(trimmed) && (idCounts.get(trimmed) ?? 0) > 1;
    const conflictsExisting = slugError === null && targetConflictsExisting(row, takenIds);
    const needsOverwriteConfirm = conflictsExisting && !row.overwrite;
    const hasError = slugError !== null || batchDuplicate || needsOverwriteConfirm;
    if (hasError) hasBlockingErrors = true;
    rowErrors[row.key] = {
      slugError,
      batchDuplicate,
      conflictsExisting,
      needsOverwriteConfirm,
      hasError,
    };
  }

  const batchTooLarge = selectedCount > MAX_MCP_SERVERS;
  const canSubmit = selectedCount > 0 && !batchTooLarge && !hasBlockingErrors;

  return {
    rowErrors,
    selectedCount,
    batchTooLarge,
    hasBlockingErrors,
    hasDisabledSelected,
    canSubmit,
  };
}

/**
 * Build a minimal, secret-free `POST /api/mcp-servers/import/run` payload.
 *
 * Includes only `(source, rawName)` selectors plus optional customized `id`
 * and explicit `overwrite: true` (never paths, URLs, headers, args, or env).
 */
export function buildImportRequest(
  rows: readonly McpImportDraftRow[],
  takenIds: ReadonlySet<string>,
  runCheck: boolean,
): McpImportRequest {
  const items: McpImportItemRequest[] = [];
  for (const row of rows) {
    if (!row.selected || !isCandidateImportable(row.candidate)) continue;
    const trimmedId = row.targetId.trim();
    const item: McpImportItemRequest = {
      source: row.candidate.source,
      rawName: row.candidate.rawName,
    };
    if (trimmedId && trimmedId !== row.candidate.suggestedId) {
      item.id = trimmedId;
    }
    if (targetConflictsExisting(row, takenIds) && row.overwrite) {
      item.overwrite = true;
    }
    items.push(item);
  }
  return { items, runCheck };
}

/** Sources that returned an actionable scan failure (excludes `ok` and `missing`). */
export function problematicSources(sources: readonly McpImportSourceInfo[]): McpImportSourceInfo[] {
  return sources.filter((src) => src.status !== "ok" && src.status !== "missing");
}

/** Count imported, skipped, and failed items in a batch import response. */
export function summarizeImportResults(results: readonly McpImportItemResult[]): {
  imported: number;
  skipped: number;
  failed: number;
} {
  let imported = 0;
  let skipped = 0;
  let failed = 0;
  for (const item of results) {
    if (item.status === "imported") imported += 1;
    else if (item.status === "skipped") skipped += 1;
    else failed += 1;
  }
  return { imported, skipped, failed };
}

/** Localized i18n key describing a Claude Code source root (no filesystem paths). */
export function sourceLabelKey(source: ClaudeRoot): string {
  switch (source) {
    case "managed":
      return "managed Claude Code";
    case "local":
    case null:
      return "local Claude Code";
  }
}

/** Localized i18n key for a non-ok, non-missing source scan status. */
export function sourceStatusMessageKey(status: McpImportSourceStatus): string | null {
  switch (status) {
    case "ok":
    case "missing":
      return null;
    case "symlink_refused":
      return "Refused to read this configuration file because it is a symbolic link.";
    case "too_large":
      return "Configuration file exceeds the 8 MiB size limit and was skipped.";
    case "invalid":
      return "Configuration file could not be parsed as valid Claude Code JSON.";
    case "unreadable":
      return "Configuration file could not be opened or is not a regular file.";
  }
}

/** Localized i18n key explaining why a candidate cannot be imported. */
export function unsupportedReasonMessageKey(reason: McpImportUnsupportedReason): string {
  switch (reason) {
    case "unsupported_transport":
      return "Unsupported transport type (only HTTP and stdio servers can be imported).";
    case "env_template_unsupported":
      return "Uses unexpanded ${VAR} environment templates, which cannot be imported automatically.";
    case "oauth_unsupported":
      return "Uses an OAuth configuration block, which cannot be imported automatically.";
    case "unsupported_field":
      return "Uses a Claude Code option that Droppen does not support (such as cwd or headersHelper).";
    case "denied_header":
      return "Includes a reserved HTTP header name that Droppen does not allow.";
    case "denied_env_key":
      return "Includes a reserved environment variable name that Droppen does not allow.";
    case "invalid_url":
      return "Endpoint URL is invalid, uses an unsupported scheme, or embeds credentials.";
    case "invalid_command":
      return "Stdio command is missing or uses a relative path with slashes.";
    case "invalid_headers":
      return "HTTP headers are malformed or exceed the maximum count.";
    case "invalid_args":
      return "Stdio arguments are malformed or exceed the maximum count.";
    case "invalid_env":
      return "Environment variables are malformed, multi-line, or exceed the maximum count.";
    case "invalid_name":
      return "Server name is too long, contains control characters, or cannot form a valid id.";
    case "invalid_config":
      return "Server configuration is malformed or mixes HTTP and stdio fields.";
  }
}

/** Localized i18n key for a non-blocking candidate warning. */
export function warningMessageKey(warning: McpImportWarning): string {
  switch (warning) {
    case "cleartext_http":
      return "Plain http:// to a non-loopback host sends configured headers in cleartext.";
    case "stdio_exec":
      return "Runs a local command on this device when attached to sessions.";
    case "duplicate_source":
      return "Also defined in the other Claude Code configuration source.";
  }
}

/** Localized i18n key for a per-item skipped/failed reason code from `/import/run`. */
export function resultReasonMessageKey(reason: string | undefined): string | null {
  if (!reason) return null;
  switch (reason) {
    case "already_exists":
      return "Skipped because an MCP server with this id already exists.";
    case "source_missing":
      return "The Claude Code configuration file is no longer present.";
    case "source_symlink_refused":
      return "Refused to read the configuration file because it is a symbolic link.";
    case "source_too_large":
      return "The configuration file exceeds the 8 MiB size limit.";
    case "source_invalid":
      return "The configuration file is no longer valid Claude Code JSON.";
    case "source_unreadable":
      return "The configuration file could not be read.";
    case "not_found":
      return "This server entry was no longer found in the Claude Code configuration file.";
    case "reserved_or_loop":
      return "Refused because this entry points to Droppen’s built-in bus or proxy.";
    case "conflict":
      return "Could not overwrite the existing entry because it could not be updated safely.";
    case "limit_reached":
      return "Maximum number of extra MCP servers reached on this device.";
    case "internal_error":
      return "An internal error occurred while saving this MCP server.";
    case "unsupported_transport":
    case "env_template_unsupported":
    case "oauth_unsupported":
    case "unsupported_field":
    case "denied_header":
    case "denied_env_key":
    case "invalid_url":
    case "invalid_command":
    case "invalid_headers":
    case "invalid_args":
    case "invalid_env":
    case "invalid_name":
    case "invalid_config":
      return unsupportedReasonMessageKey(reason);
    default:
      return "Could not import this server.";
  }
}
