/**
 * Tool permission prompts an agent stopped to ask (`session/request_permission`
 * for ACP, `can_use_tool` for Claude Code).
 *
 * Pure, and free of React.
 */
import type { components } from "@/api/schema";
import { ApiError } from "@/api/errors";

export type SessionPermission = components["schemas"]["SessionPermission"];
export type PermissionOption = components["schemas"]["PermissionOption"];
export type PermissionOptionKind = components["schemas"]["PermissionOptionKind"];
export type PermissionState = components["schemas"]["PermissionState"];

/** The token a `409` carries when another device (or a double tap) settled it first. */
export const PERMISSION_SETTLED = "permission_settled";

/**
 * The record a card should draw: the feed's, unless this screen already heard
 * a settled outcome directly from the POST response (or a `409`).
 */
export function effectivePermission(
  record: SessionPermission | null | undefined,
  local: SessionPermission | null | undefined,
): SessionPermission | null {
  if (!local) return record ?? null;
  if (!record) return local;
  if (local.requestId !== record.requestId) return record;
  return record.state === "pending" && local.state !== "pending" ? local : record;
}

/**
 * The permission record a `409 permission_settled` refusal came back with, or
 * `null` for any other error.
 */
export function settledPermissionOf(error: unknown): SessionPermission | null {
  if (!(error instanceof ApiError) || error.code !== PERMISSION_SETTLED) return null;
  const permission = error.body.permission as Partial<SessionPermission> | null | undefined;
  if (!permission || typeof permission !== "object" || typeof permission.requestId !== "string") return null;
  if (typeof permission.state !== "string" || !Array.isArray(permission.options)) return null;
  return permission as SessionPermission;
}

/** Pending permissions in the order the agent asked them. */
export function pendingPermissionsOf(
  permissions: readonly SessionPermission[] | null | undefined,
): SessionPermission[] {
  if (!permissions?.length) return [];
  return permissions.filter((permission) => permission.state === "pending");
}

/** Whether the agent already offered an explicit reject/deny option. */
export function hasRejectOption(options: readonly PermissionOption[]): boolean {
  return options.some((option) => option.kind === "reject_once" || option.kind === "reject_always");
}

type Source = components["schemas"]["Source"];
type TranslateFn = (key: string, vars?: Record<string, unknown>) => string;

/**
 * Translate only the fixed permission option labels that Droppen itself
 * constructs for Claude Code (`allow` / `allow_always` / `deny`) and Codex
 * (`allow` / `allow_session` / `deny`). External ACP/other sources, unknown
 * IDs, mismatched kinds, or custom names are returned verbatim — never guessed.
 */
export function permissionOptionLabel(option: PermissionOption, t: TranslateFn, source?: Source): string {
  if (source !== "claude" && source !== "codex") return option.name;
  if (option.id === "allow" && option.kind === "allow_once" && option.name === "Allow") {
    return t("Allow");
  }
  if (source === "claude" && option.id === "allow_always" && option.kind === "allow_always" && option.name === "Always allow") {
    return t("Always allow");
  }
  if (source === "codex" && option.id === "allow_session" && option.kind === "allow_always" && option.name === "Allow for this session") {
    return t("Allow for this session");
  }
  if (option.id === "deny" && option.kind === "reject_once" && option.name === "Deny") {
    return t("Deny");
  }
  return option.name;
}

const CODEX_MCP_REASON = /^Allow (\S+) to run (\S+)$/;

/**
 * Translate known fixed permission reason strings for `claude` and `codex`;
 * return any other source or unrecognised reason verbatim.
 */
export function permissionReasonText(
  permission: Pick<SessionPermission, "reason" | "toolName">,
  t: TranslateFn,
  source?: Source,
): string | null {
  const reason = permission.reason;
  if (!reason) return null;
  if (source === "claude" && reason === "This command requires approval") {
    return t("This command requires approval");
  }
  if (source === "codex") {
    const match = CODEX_MCP_REASON.exec(reason);
    if (match && permission.toolName === `${match[1]}/${match[2]}`) {
      return t("Allow {{server}} to run {{tool}}", { server: match[1], tool: match[2] });
    }
  }
  return reason;
}

/**
 * Explain where a persistent "always allow" choice writes and what scope it
 * covers, strictly for Droppen's known built-in Claude and Codex options.
 * Unknown ACP/other sources return `null` rather than guessing.
 */
export function alwaysAllowNote(options: readonly PermissionOption[], t: TranslateFn, source?: Source): string | null {
  if (
    source === "claude" &&
    options.some((o) => o.id === "allow_always" && o.kind === "allow_always" && o.name === "Always allow")
  ) {
    return t(
      "“Always allow” does what Claude Code suggests for this request, sometimes more than one of these: save a rule in this project's .claude/settings.local.json; allow access to the folder until this session's process exits or restarts; stop asking before editing or deleting project files until your next message starts running.",
    );
  }
  if (
    source === "codex" &&
    options.some((o) => o.id === "allow_session" && o.kind === "allow_always" && o.name === "Allow for this session")
  ) {
    return t(
      "“Allow for this session” applies only to this tool until this session's process exits or restarts, and is not saved to Codex config.",
    );
  }
  return null;
}

/** Label of the option the user chose, if any. */
export function selectedOptionName(permission: SessionPermission, t?: TranslateFn, source?: Source): string | null {
  if (!permission.selectedOptionId) return null;
  const option = permission.options.find((o) => o.id === permission.selectedOptionId);
  if (!option) return permission.selectedOptionId;
  return t ? permissionOptionLabel(option, t, source) : option.name;
}

/** Whether a settled permission prompt ended in a rejection or cancellation. */
export function isRejectedPermission(permission: SessionPermission): boolean {
  if (permission.state === "cancelled") return true;
  if (permission.state !== "resolved" || !permission.selectedOptionId) return false;
  const chosen = permission.options.find((option) => option.id === permission.selectedOptionId);
  return chosen?.kind === "reject_once" || chosen?.kind === "reject_always";
}

/** Notice shown when a permission was already settled before this screen's decision landed. */
export function beatenPermissionText(permission: SessionPermission, t: TranslateFn, ownDoubt = false): string {
  if (permission.state === "cancelled") return t("This permission prompt was already cancelled.");
  if (permission.state === "resolved" && permission.selectedOptionId) {
    const chosen = permission.options.find((option) => option.id === permission.selectedOptionId);
    if (chosen?.kind === "allow_once" || chosen?.kind === "allow_always") {
      return ownDoubt ? t("This was already allowed.") : t("Another device already allowed this.");
    }
    if (chosen?.kind === "reject_once" || chosen?.kind === "reject_always") {
      return ownDoubt ? t("This was already denied.") : t("Another device already denied this.");
    }
  }
  return ownDoubt ? t("This was already answered.") : t("Another device already answered this.");
}

const NO_REJECTED_TOOL_CALLS: ReadonlySet<string> = new Set();

/**
 * Tool call ids whose interactive permission prompt was rejected or cancelled.
 *
 * Evaluated oldest-first (matching the server's order) so a later record for
 * the same tool call id wins. Returns a shared empty set when none exist.
 */
export function rejectedToolCallIdsOf(
  permissions: readonly SessionPermission[] | null | undefined,
): ReadonlySet<string> {
  if (!permissions?.length) return NO_REJECTED_TOOL_CALLS;
  let ids: Set<string> | null = null;
  for (const permission of permissions) {
    const id = permission.toolCallId;
    if (!id) continue;
    if (isRejectedPermission(permission)) {
      ids ??= new Set();
      ids.add(id);
    } else if (ids) {
      ids.delete(id);
    }
  }
  return ids && ids.size > 0 ? ids : NO_REJECTED_TOOL_CALLS;
}
