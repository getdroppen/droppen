/*
 * A Claude turn that failed after auto mode could not check its tool calls:
 * how the failure text of a turn or of a scheduled run is known to say so, how
 * the page says it, and which task goes on to fail the same way.
 */
import type { Schedule, TranslateFn } from "@/features/schedule/approval-model";

/**
 * How the server's text for it begins (`UNCHECKED` in the Claude provider's
 * `auto_mode.rs`). The rest is advice, which the page gives in its own place.
 */
const SERVER_TEXT = "Some actions did not run: auto mode's safety check was unavailable.";

/**
 * What `error`, of a turn or of a run, says: whether a call went unchecked in
 * auto mode, and what else the turn failed on. The server gives the first a
 * line of its own, the last.
 */
export function failureParts(error: string | null | undefined): { unchecked: boolean; other: string | null } {
  const lines = (error ?? "").split("\n");
  if (!lines[lines.length - 1]!.startsWith(SERVER_TEXT)) return { unchecked: false, other: error || null };
  return { unchecked: true, other: lines.slice(0, -1).join("\n") || null };
}

export function uncheckedText(t: TranslateFn): string {
  return t("Some actions did not run: auto mode's safety check was unavailable. This account or gateway may not support it.");
}

/** Whether the task's next run starts in auto mode too: named, or left unset, which for Claude means the same. */
export function runsInAutoMode(schedule: Schedule): boolean {
  const { action, state } = schedule;
  if (state === "completed" || state === "expired") return false;
  return action.kind === "start_session" && action.source === "claude" && (action.permission || "auto") === "auto";
}
