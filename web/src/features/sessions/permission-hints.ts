/*
 * Plain-language descriptions for built-in CLI permission modes.
 *
 * Each hint matches what Droppen actually passes to the CLI:
 * - Claude Code (`--permission-mode`, per
 *   https://code.claude.com/docs/en/permission-modes): `acceptEdits` edits,
 *   moves and deletes project files without asking; `auto` runs without asking
 *   while a safety check blocks what it judges risky (not guaranteed); `plan`
 *   does not edit files directly, has no ExitPlanMode approval step in Droppen
 *   (`resident/spawn.rs:45`), and commands run during planning can still
 *   change files; `dontAsk` reads files and runs pre-allowed actions, denying
 *   the rest.
 * - Codex (`SandboxPolicy` / `ApprovalPolicy` in `crates/droppen-provider-codex`
 *   and `droppen-drive/src/mcp/host.rs`): the sandbox covers Codex commands;
 *   MCP tools run outside the sandbox and only some ask first under `auto` and
 *   `read-only`.
 *
 * ACP and Antigravity sessions publish their own modes and descriptions via
 * `/api/models`, so this helper intentionally returns `undefined` for them.
 */
import type { components } from "@/api/schema";

type Source = components["schemas"]["Source"];

/** English i18n keys for Claude Code's `--permission-mode` values. */
export const CLAUDE_PERMISSION_HINTS: Readonly<Record<string, string>> = {
  default: "Asks before editing files and before most commands",
  acceptEdits: "Edits, moves and deletes project files without asking; asks before most other commands",
  auto: "Edits files and runs commands without asking; blocks what a safety check judges risky, which can miss things",
  plan: "Explores and writes a plan; doesn't edit files directly, but commands it runs can still change them",
  dontAsk: "Never asks; reads files and runs what you allowed in advance, denies the rest",
  bypassPermissions: "Never asks and skips safety checks; can edit any file and run any command",
};

/** English i18n keys for Codex's sandbox / approval permission modes. */
export const CODEX_PERMISSION_HINTS: Readonly<Record<string, string>> = {
  auto: "Edits files and runs commands in the workspace sandbox without asking; MCP tools run outside it, and only some ask first",
  "read-only": "Commands can read but not change files; MCP tools run outside the sandbox, and only some ask first",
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
