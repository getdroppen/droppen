/*
 * Plain-language one-line descriptions for built-in CLI permission modes.
 *
 * Each hint answers whether the CLI prompts for approval, whether it edits
 * files unasked, and whether it runs commands unasked — matching the exact
 * flags Droppen passes to Claude Code (`--permission-mode`, per
 * https://code.claude.com/docs/en/permission-modes) and Codex
 * (`SandboxPolicy` / `ApprovalPolicy` in `crates/droppen-provider-codex`,
 * where shell/patch prompts are never shown and only MCP tools may ask under
 * `auto` and `read-only`).
 *
 * ACP and Antigravity sessions publish their own modes and descriptions via
 * `/api/models`, so this helper intentionally returns `undefined` for them.
 */
import type { components } from "@/api/schema";

type Source = components["schemas"]["Source"];

/** English i18n keys for Claude Code's `--permission-mode` values. */
export const CLAUDE_PERMISSION_HINTS: Readonly<Record<string, string>> = {
  default: "Asks before editing files and before most commands",
  acceptEdits: "Edits project files without asking; asks before most commands",
  auto: "Edits files and runs commands without asking; a safety check blocks risky ones",
  plan: "Explores the code and writes a plan; file edits wait for your approval",
  dontAsk: "Never asks; anything not allowed in advance is denied",
  bypassPermissions: "Never asks and skips safety checks; can edit any file and run any command",
};

/** English i18n keys for Codex's sandbox / approval permission modes. */
export const CODEX_PERMISSION_HINTS: Readonly<Record<string, string>> = {
  auto: "Edits files and runs commands in the workspace sandbox without asking; some MCP tools may ask",
  "read-only": "Read-only sandbox: can read and run commands but not change files; some MCP tools may ask",
  "full-access": "No sandbox, never asks; edits any file and runs any command",
  "bypass-all": "Same as full-access here: no sandbox and never asks",
};

/** Plain-language one-line hint for a built-in Claude Code or Codex permission mode. */
export function permissionModeHint(
  source: Source,
  mode: string,
  t: (key: string) => string,
): string | undefined {
  const key =
    source === "claude"
      ? CLAUDE_PERMISSION_HINTS[mode]
      : source === "codex"
        ? CODEX_PERMISSION_HINTS[mode]
        : undefined;
  return key ? t(key) : undefined;
}

/**
 * Attach the built-in CLI hint to a permission option when none is already set.
 * Leaves ACP, Antigravity, and synthetic/unset options untouched.
 */
export function withCliPermissionHint<O extends { value: string; label: string; hint?: string; about?: string }>(
  source: Source,
  option: O,
  t: (key: string) => string,
): O {
  if (option.hint) return option;
  const hint = permissionModeHint(source, option.value, t);
  if (!hint) return option;
  return { ...option, hint, about: option.about ?? hint };
}
