/*
 * Pure metadata helpers for transcript tool-use rows and step groups:
 * semantic tool category, MCP server/tool splitting, status classification
 * (including user/policy rejections), duration parsing & formatting, and
 * human-readable single-line parameter summaries with legacy JSON fallbacks.
 */
import { asyncLaunchAckOf, type AsyncLaunchAck } from "@/features/sessions/session-activity";
import type { TranscriptItem } from "@/features/sessions/transcript-context";
import { durationBetween, formatDuration } from "@/lib/format";

export type ToolCategory =
  | "shell"
  | "read"
  | "edit"
  | "write"
  | "search"
  | "web"
  | "message"
  | "agent"
  | "checklist"
  | "question"
  | "mcp"
  | "other";

const SHELL_TOOLS = new Set([
  "bash",
  "monitor",
  "exec",
  "exec_command",
  "shell_command",
  "shell",
  "execute",
  "write_stdin",
  "terminal",
]);

const READ_TOOLS = new Set(["read", "notebookread", "read_file", "view_file"]);
const EDIT_TOOLS = new Set(["edit", "multiedit", "notebookedit", "apply_patch", "delete", "move", "patch"]);
const WRITE_TOOLS = new Set(["write", "write_file", "create_file"]);
const SEARCH_TOOLS = new Set(["grep", "glob", "toolsearch", "search", "find", "list_dir"]);
const WEB_TOOLS = new Set(["webfetch", "websearch", "fetch"]);
const MESSAGE_TOOLS = new Set(["sendmessage", "send_message"]);
const AGENT_TOOLS = new Set(["agent", "task", "subagent"]);
const CHECKLIST_TOOLS = new Set([
  "todowrite",
  "todoread",
  "taskcreate",
  "taskupdate",
  "taskstop",
  "taskget",
  "tasklist",
  "update_plan",
]);

/** Map any Claude, Codex, ACP, or MCP tool name to its semantic icon category. */
export function toolCategoryOf(toolName: string | null | undefined): ToolCategory {
  const name = toolName?.trim();
  if (!name) return "other";
  const lower = name.toLowerCase();
  if (lower.startsWith("collaboration:")) return "agent";
  if (lower === "askuserquestion" || lower.startsWith("request_user_input")) return "question";
  if (SHELL_TOOLS.has(lower)) return "shell";
  if (READ_TOOLS.has(lower)) return "read";
  if (EDIT_TOOLS.has(lower)) return "edit";
  if (WRITE_TOOLS.has(lower)) return "write";
  if (SEARCH_TOOLS.has(lower)) return "search";
  if (WEB_TOOLS.has(lower)) return "web";
  if (MESSAGE_TOOLS.has(lower)) return "message";
  if (AGENT_TOOLS.has(lower)) return "agent";
  if (CHECKLIST_TOOLS.has(lower)) return "checklist";
  if (name.includes(":") || lower.startsWith("mcp__")) return "mcp";
  return "other";
}

export interface SplitToolName {
  server: string | null;
  tool: string;
}

/**
 * Split an MCP `server:tool` identifier at its first colon so the server prefix
 * can be styled quieter than the tool name. Never translates tool names.
 */
export function splitToolName(toolName: string | null | undefined): SplitToolName {
  const name = toolName?.trim() ?? "";
  if (!name) return { server: null, tool: "" };
  const idx = name.indexOf(":");
  if (idx > 0 && idx < name.length - 1) {
    return { server: name.slice(0, idx), tool: name.slice(idx + 1) };
  }
  return { server: null, tool: name };
}

export type ToolStatusKind = "failed" | "rejected" | "running" | "background" | "succeeded" | "idle";

export interface ToolStatus {
  kind: ToolStatusKind;
  exitCode?: string;
}

/**
 * Codex carries the code in metadata; Claude can report it as the result's
 * entire headline. Never mistake a number somewhere in stdout for a code.
 */
export function extractExitCode(result?: TranscriptItem): string | undefined {
  return (
    result?.meta?.match(/(?:^| · )exit (-?\d+)(?:$| · )/i)?.[1] ??
    result?.text.match(/^Exit code:?\s+(-?\d+)\s*$/i)?.[1]
  );
}

/**
 * Pre-execution permission, approval, hook, and user-rejection messages across
 * Droppen (web/phone deny & cancel, cross-session agent deny, non-interactive
 * fallback, Codex interactive refusal), Claude Code CLI (TUI deny with or
 * without custom user reason, auto-mode/safety-check/don't-ask denials,
 * PreToolUse hook errors, user interrupts), Codex (declined/rejected status,
 * PreToolUse hook blocks, patch approval rejection, user cancelled MCP calls,
 * code-cell `Script error:` command rejections), and ACP pre-execution
 * permission check failures (user or policy denial).
 *
 * Anchored to the start of the result headline (plus the immediate next line
 * of a Codex `Script error:` detail) so an ordinary command or tool failure
 * whose output mentions "permission denied" (EACCES, SSH publickey, HTTP 403)
 * or "request cancelled" (upstream peer cancel) stays "failed".
 */
const REJECTED_RE = new RegExp(
  [
    // Droppen Claude Code web/phone Deny & Cancel (`permissions.rs`)
    String.raw`^the user denied permission to use\b`,
    String.raw`^permission request for .+ was cancell?ed\.?$`,
    // Droppen cross-session `answer_permission` Deny (`agents/routes.rs`)
    String.raw`^permission for .+ denied by agent\b`,
    // Droppen non-interactive denial (`questions.rs`) & Claude CLI auto-mode/safety/don't-ask denials
    String.raw`^permission to use .+ (?:was|has been) (?:auto-)?denied\b`,
    String.raw`^permission for this (?:action|command) was denied by\b`,
    // Droppen Codex unexpected approval refusal (`codex/app_server.rs`)
    String.raw`^interactive requests are not supported by droppen\b`,
    // ACP pre-execution permission check failure (user or policy denial)
    String.raw`^permission check failed for `,
    // Claude CLI TUI rejection (with or without custom user reason) & generic user rejections
    String.raw`^(?:the )?user doesn['’]t want to proceed\b`,
    String.raw`^(?:the )?user (?:rejected|declined|denied|cancell?ed)\b`,
    String.raw`^(?:(?:tool|tool call|tool use|command|exec command|patch|operation|action|request) (?:was )?)?(?:rejected|declined|denied|aborted) by (?:the )?user\b`,
    String.raw`^execution aborted by (?:the )?user\b`,
    // Codex patch approval rejection
    String.raw`^patch rejected: .*rejected by user approval settings\b`,
    // Explicit permission/approval/sandbox/hook rejections (never bare OS/SSH/HTTP "Permission denied")
    String.raw`^permission denied (?:by (?:the )?(?:user|policy|agent|hook)|for (?:command|tool|this tool|the tool))\b`,
    String.raw`^(?:approval|sandbox) denied\b`,
    String.raw`^PreToolUse:\S+ hook error\b`,
    String.raw`^(?:command|tool call) blocked by PreToolUse hook\b`,
    String.raw`^blocked by hook\b`,
    String.raw`^hook_blocked\b`,
    // Pre-execution cancellation / user interruption
    String.raw`^tool (?:use|call) was cancell?ed\b`,
    String.raw`^request (?:was )?cancell?ed(?:\s+before execution|\s+by (?:the )?user)?\.?$`,
    String.raw`^\[?(?:request )?interrupted by (?:the )?user\b`,
    // Codex FileChange bare terminal status when stderr/stdout were empty (`codex_tools.rs`)
    String.raw`^(?:declined|rejected)$`,
  ].join("|"),
  "i",
);

const SCRIPT_ERROR_HEADLINE_RE = /^script error:$/i;
const SCRIPT_ERROR_REJECTED_RE = /^exec_command failed.*Rejected\(.*rejected by user/i;

function nextLineAfterScriptError(text: string, detail?: string | null): string | null {
  const textLines = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  if (!textLines[0] || !SCRIPT_ERROR_HEADLINE_RE.test(textLines[0])) return null;
  if (textLines[1]) return textLines[1];
  const detailLines = (detail ?? "")
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  if (!detailLines[0]) return null;
  return SCRIPT_ERROR_HEADLINE_RE.test(detailLines[0]) ? (detailLines[1] ?? null) : detailLines[0];
}

function looksRejected(item: TranscriptItem, result?: TranscriptItem): boolean {
  // For a tool call, only inspect its result — never its input arguments (e.g.
  // a Grep pattern or Bash script mentioning "user rejected" or "permission denied").
  const target = item.kind === "tool_use" ? result : item;
  if (!target) return false;
  const text = target.text.trim();
  if (text && REJECTED_RE.test(text)) return true;
  const scriptErrorNext = nextLineAfterScriptError(text, target.detail);
  if (scriptErrorNext && SCRIPT_ERROR_REJECTED_RE.test(scriptErrorNext)) return true;
  // Inspect detail only when the headline is empty or a placeholder so a
  // multi-line command failure containing rejection words stays failed.
  if (!text || text === "(empty)" || text === "no output") {
    const detail = target.detail?.trim();
    if (detail && REJECTED_RE.test(detail)) return true;
  }
  return false;
}

/**
 * Classify a tool call's live or terminal status.
 * Separates user/policy rejections from execution failures so a denied command
 * reads in amber ("rejected") instead of red ("failed").
 */
export function classifyToolStatus(
  item: TranscriptItem,
  result?: TranscriptItem,
  live = false,
  ack?: AsyncLaunchAck | null,
  permissionRejected = false,
): ToolStatus {
  const isUse = item.kind === "tool_use";
  const exitSource = isUse ? result : item;
  const exitCode = extractExitCode(exitSource);
  const nonZeroExit = exitCode !== undefined && Number(exitCode) !== 0;
  const errored = item.isError || result?.isError === true || nonZeroExit;
  if (errored) {
    // A non-zero exit code means the command actually ran and failed; never
    // reclassify it as a pre-execution rejection.
    const kind = nonZeroExit
      ? "failed"
      : permissionRejected || looksRejected(item, result)
        ? "rejected"
        : "failed";
    return exitCode !== undefined ? { kind, exitCode } : { kind };
  }
  const launchAck = ack !== undefined ? ack : exitSource ? asyncLaunchAckOf(exitSource) : null;
  if (launchAck || (item.background && !result)) {
    return { kind: "background" };
  }
  if (isUse && !result && live) {
    return { kind: "running" };
  }
  if (isUse && result !== undefined) {
    return exitCode !== undefined ? { kind: "succeeded", exitCode } : { kind: "succeeded" };
  }
  return exitCode !== undefined ? { kind: "idle", exitCode } : { kind: "idle" };
}

/** Parse a duration segment inside `result.meta` (e.g. `exit 0 · 1.4s`, `350ms`, `2m 5s`). */
export function parseDurationMeta(meta: string | null | undefined): number | null {
  if (!meta) return null;
  for (const part of meta.split("·")) {
    const token = part.trim();
    if (!token) continue;
    const ms = /^(\d+(?:\.\d+)?)\s*ms$/i.exec(token);
    if (ms) return Math.round(Number(ms[1]));
    const hm = /^(\d+)\s*h\s*(\d+)\s*m$/i.exec(token);
    if (hm) return (Number(hm[1]) * 60 + Number(hm[2])) * 60_000;
    const minSec = /^(\d+)\s*m\s*(\d+(?:\.\d+)?)\s*s$/i.exec(token);
    if (minSec) return Math.round((Number(minSec[1]) * 60 + Number(minSec[2])) * 1000);
    const minOnly = /^(\d+(?:\.\d+)?)\s*m$/i.exec(token);
    if (minOnly) return Math.round(Number(minOnly[1]) * 60_000);
    const secOnly = /^(\d+(?:\.\d+)?)\s*s$/i.exec(token);
    if (secOnly) return Math.round(Number(secOnly[1]) * 1000);
  }
  return null;
}

/** Elapsed wall time for a tool call, from timestamps first and `result.meta` second. */
export function toolDurationMs(item: TranscriptItem, result?: TranscriptItem): number | null {
  const elapsed = durationBetween(item.timestamp, result?.timestamp ?? null);
  if (elapsed !== null) return elapsed;
  return parseDurationMeta(result?.meta ?? (item.kind !== "tool_use" ? item.meta : null));
}

/**
 * Compact duration string for tool rows and step groups.
 * Sub-100ms calls stay quiet so instant reads don't add noise.
 */
export function formatToolDuration(ms: number | null): string | null {
  if (ms === null || !Number.isFinite(ms) || ms < 100) return null;
  if (ms < 995) return `${Math.round(ms)}ms`;
  if (ms < 9_950) return `${(ms / 1000).toFixed(1)}s`;
  if (ms < 59_500) return `${Math.round(ms / 1000)}s`;
  return formatDuration(Math.round(ms / 1000) * 1000);
}

export interface StepGroupOutcomes {
  failedCount: number;
  rejectedCount: number;
  duration: string | null;
}

/** Count failed/rejected calls and wall-clock span across a folded step group. */
export function summarizeStepGroupOutcomes(
  items: readonly TranscriptItem[],
  resultFor: ReadonlyMap<string, TranscriptItem>,
  consumed: ReadonlySet<TranscriptItem>,
  externalResults?: ReadonlyMap<string, TranscriptItem>,
  rejectedToolCalls?: ReadonlySet<string>,
): StepGroupOutcomes {
  let failedCount = 0;
  let rejectedCount = 0;
  let minMs = Number.POSITIVE_INFINITY;
  let maxMs = Number.NEGATIVE_INFINITY;
  const recordTs = (ts: string | null | undefined) => {
    if (!ts) return;
    const ms = Date.parse(ts);
    if (Number.isNaN(ms)) return;
    if (ms < minMs) minMs = ms;
    if (ms > maxMs) maxMs = ms;
  };
  for (const item of items) {
    recordTs(item.timestamp);
    if (item.kind === "tool_use") {
      const result = item.toolUseId
        ? (resultFor.get(item.toolUseId) ?? externalResults?.get(item.toolUseId))
        : undefined;
      recordTs(result?.timestamp);
      const status = classifyToolStatus(
        item,
        result,
        false,
        undefined,
        Boolean(item.toolUseId && rejectedToolCalls?.has(item.toolUseId)),
      );
      if (status.kind === "failed") failedCount++;
      else if (status.kind === "rejected") rejectedCount++;
    } else if (item.kind === "tool_result" && !consumed.has(item)) {
      const status = classifyToolStatus(
        item,
        undefined,
        false,
        undefined,
        Boolean(item.resultOf && rejectedToolCalls?.has(item.resultOf)),
      );
      if (status.kind === "failed") failedCount++;
      else if (status.kind === "rejected") rejectedCount++;
    }
  }
  const duration = formatToolDuration(
    Number.isFinite(minMs) && Number.isFinite(maxMs) && maxMs >= minMs ? maxMs - minMs : null,
  );
  return { failedCount, rejectedCount, duration };
}

const SUMMARY_JSON_KEYS = [
  "toolSummary",
  "title",
  "subject",
  "summary",
  "description",
  "message",
  "content",
  "text",
  "reason",
  "query",
  "pattern",
  "file_path",
  "path",
  "url",
] as const;

const BARE_SESSION_REF_RE = /^(?:claude|codex|acp|agent)\/[0-9a-f]{8,}(?:-[0-9a-f]{4,}){0,4}$/i;
const UUID_SUFFIX_RE = /^([^/]+\/)([0-9a-f]{8})-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function firstLine(text: string): string {
  return text.trim().split(/\r?\n/, 1)[0]?.trim() ?? "";
}

function shortRef(ref: string): string {
  const m = UUID_SUFFIX_RE.exec(ref.trim());
  return m ? `${m[1]}${m[2]}` : ref.trim();
}

function compactPath(raw: string): string {
  if (raw.length <= 60) return raw;
  const parts = raw.split("/").filter(Boolean);
  if (parts.length <= 3) return raw;
  return `…/${parts.slice(-3).join("/")}`;
}

function redactFernet(text: string): string {
  const trimmed = text.trim();
  if (trimmed.startsWith("gAAAAA") && !/\s/.test(trimmed)) {
    return `<encrypted ${trimmed.length} chars>`;
  }
  return text;
}

function extractJsonSummary(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return null;
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return null;
  const obj = parsed as Record<string, unknown>;
  for (const key of SUMMARY_JSON_KEYS) {
    const val = obj[key];
    if (typeof val === "string") {
      const line = firstLine(redactFernet(val));
      if (line) return line;
    }
  }
  return null;
}

export interface ToolSummary {
  /** Primary one-line summary shown next to the tool name (may be empty if redundant). */
  text: string;
  /** Full uncompacted string for the hover tooltip. */
  title: string;
  /** Optional compact secondary hint (e.g. `@120+40`, `→ claude/a1b2c3d4`, search path). */
  hint: string | null;
}

/**
 * Derive a crisp 1-line parameter summary for a tool row, handling:
 * - command-only shell calls (`$ git status`) without dropping the command
 * - file paths (compacting only very long paths, keeping full path in `title`)
 * - Read range annotations (`@offset+limit`)
 * - legacy MCP rows whose `text` is empty, raw JSON, or a bare session UUID ref
 * - deduplication when `item.text === item.toolName`
 */
export function toolSummaryOf(item: TranscriptItem): ToolSummary {
  const rawText = (item.text ?? "").trim();
  const toolName = item.toolName?.trim() ?? "";
  if (item.kind !== "tool_use") {
    return { text: rawText, title: rawText, hint: null };
  }

  // Command-only shell calls (`$ git status --short`): strip `$ ` and keep the command visible.
  if (rawText.startsWith("$ ")) {
    const cmd = firstLine(rawText.slice(2));
    return { text: cmd, title: rawText, hint: null };
  }

  const category = toolCategoryOf(toolName);

  // Avoid repeating `toolName` as its own summary (`Read  Read`).
  if (rawText && rawText === toolName) {
    const fromDetail = extractJsonSummary(item.detail);
    return fromDetail
      ? { text: fromDetail, title: fromDetail, hint: null }
      : { text: "", title: toolName, hint: null };
  }

  // Legacy MCP / JSON / bare session-ref fallback (never rewrite file/search arguments).
  const allowLegacyFallback =
    category !== "read" && category !== "edit" && category !== "write" && category !== "search";
  const isBareRef = allowLegacyFallback && BARE_SESSION_REF_RE.test(rawText);
  const isRawJson = allowLegacyFallback && rawText.startsWith("{") && rawText.endsWith("}");
  if (allowLegacyFallback && (!rawText || isRawJson || isBareRef)) {
    const extracted =
      (isRawJson ? extractJsonSummary(rawText) : null) ?? extractJsonSummary(item.detail);
    if (extracted) {
      const hint = isBareRef
        ? `→ ${shortRef(rawText)}`
        : item.meta?.trim().startsWith("→ ")
          ? `→ ${shortRef(item.meta.trim().slice(2))}`
          : null;
      return {
        text: extracted,
        title: isBareRef ? `${extracted} (${rawText})` : extracted,
        hint,
      };
    }
    if (isBareRef) {
      return { text: shortRef(rawText), title: rawText, hint: null };
    }
  }

  // File paths for Read / Edit / Write.
  if ((category === "read" || category === "edit" || category === "write") && rawText) {
    const line = firstLine(rawText);
    const compact = compactPath(line);
    const metaTrim = item.meta?.trim() ?? "";
    const rangeHint = category === "read" && /^@\d+/.test(metaTrim) ? metaTrim : null;
    return {
      text: compact,
      title: rangeHint ? `${line} ${rangeHint}` : line,
      hint: rangeHint,
    };
  }

  const line = firstLine(rawText);
  const metaTrim = item.meta?.trim() ?? "";
  if (metaTrim.startsWith("→ ")) {
    return {
      text: line,
      title: `${line} ${metaTrim}`,
      hint: `→ ${shortRef(metaTrim.slice(2))}`,
    };
  }
  if (category === "search" && metaTrim && !metaTrim.startsWith("$ ")) {
    return {
      text: line,
      title: `${line} (${metaTrim})`,
      hint: compactPath(metaTrim),
    };
  }

  return { text: line, title: rawText || toolName, hint: null };
}
