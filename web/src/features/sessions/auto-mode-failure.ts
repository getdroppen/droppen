/*
 * A Claude turn that failed because auto mode could not check its tool calls:
 * how the failure text of a turn or of a scheduled run is known to say so, how
 * the page says it, and which task goes on to fail the same way.
 */
import type { Schedule, TranslateFn } from "@/features/schedule/approval-model";

/**
 * How the server's text for it begins (`UNCHECKED` in the Claude provider's
 * `auto_mode.rs`). The rest is advice, which the page gives in its own place.
 */
const SERVER_TEXT = "Some actions did not run: auto mode's safety check was unavailable.";

/** Whether `error`, of a turn or of a run, is that a call went unchecked in auto mode. */
export function leftUnchecked(error: string | null | undefined): boolean {
  return !!error?.startsWith(SERVER_TEXT);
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
