import assert from "node:assert/strict";
import test from "node:test";
import {
  classifyToolStatus,
  extractExitCode,
  formatToolDuration,
  parseDurationMeta,
  splitToolName,
  toolCategoryOf,
  toolDurationMs,
  toolSummaryOf,
} from "../src/features/sessions/tool-meta.js";
import { diffRowsFor, diffStats } from "../src/lib/diff.js";
import { transcriptItem as item } from "./session-fixtures.js";

const call = (over: Parameters<typeof item>[0] = {}) =>
  item({ kind: "tool_use", toolName: "Bash", text: "cargo test", toolUseId: "t1", ...over });
const answer = (over: Parameters<typeof item>[0] = {}) =>
  item({ kind: "tool_result", role: "user", resultOf: "t1", text: "ok", ...over });

test("toolCategoryOf maps Claude, Codex, ACP, and MCP tools to semantic categories", () => {
  // Claude
  assert.equal(toolCategoryOf("Bash"), "shell");
  assert.equal(toolCategoryOf("Monitor"), "shell");
  assert.equal(toolCategoryOf("Read"), "read");
  assert.equal(toolCategoryOf("Edit"), "edit");
  assert.equal(toolCategoryOf("MultiEdit"), "edit");
  assert.equal(toolCategoryOf("Write"), "write");
  assert.equal(toolCategoryOf("Grep"), "search");
  assert.equal(toolCategoryOf("Glob"), "search");
  assert.equal(toolCategoryOf("ToolSearch"), "search");
  assert.equal(toolCategoryOf("WebFetch"), "web");
  assert.equal(toolCategoryOf("WebSearch"), "web");
  assert.equal(toolCategoryOf("Agent"), "agent");
  assert.equal(toolCategoryOf("Task"), "agent");
  assert.equal(toolCategoryOf("SendMessage"), "message");
  assert.equal(toolCategoryOf("TodoWrite"), "checklist");
  assert.equal(toolCategoryOf("TaskCreate"), "checklist");
  assert.equal(toolCategoryOf("TaskUpdate"), "checklist");
  assert.equal(toolCategoryOf("TaskStop"), "checklist");
  assert.equal(toolCategoryOf("TaskGet"), "checklist");
  assert.equal(toolCategoryOf("AskUserQuestion"), "question");

  // Codex
  assert.equal(toolCategoryOf("exec"), "shell");
  assert.equal(toolCategoryOf("exec_command"), "shell");
  assert.equal(toolCategoryOf("shell_command"), "shell");
  assert.equal(toolCategoryOf("apply_patch"), "edit");
  assert.equal(toolCategoryOf("update_plan"), "checklist");
  assert.equal(toolCategoryOf("collaboration:spawn_agent"), "agent");
  assert.equal(toolCategoryOf("request_user_input_v2"), "question");

  // ACP
  assert.equal(toolCategoryOf("shell"), "shell");
  assert.equal(toolCategoryOf("execute"), "shell");
  assert.equal(toolCategoryOf("read"), "read");
  assert.equal(toolCategoryOf("edit"), "edit");
  assert.equal(toolCategoryOf("delete"), "edit");
  assert.equal(toolCategoryOf("move"), "edit");
  assert.equal(toolCategoryOf("search"), "search");
  assert.equal(toolCategoryOf("fetch"), "web");
  assert.equal(toolCategoryOf("think"), "other");
  assert.equal(toolCategoryOf("tool"), "other");

  // MCP
  assert.equal(toolCategoryOf("droppen-agents:send_message"), "mcp");
  assert.equal(toolCategoryOf("tracker:upsert_issue"), "mcp");
  assert.equal(toolCategoryOf("mcp__demo__list_items"), "mcp");

  // Fallback
  assert.equal(toolCategoryOf(null), "other");
  assert.equal(toolCategoryOf(""), "other");
  assert.equal(toolCategoryOf("CustomThing"), "other");
});

test("splitToolName splits MCP server:tool at the first colon and preserves non-MCP names", () => {
  assert.deepEqual(splitToolName("droppen-agents:send_message"), {
    server: "droppen-agents",
    tool: "send_message",
  });
  assert.deepEqual(splitToolName("ns:sub:op"), {
    server: "ns",
    tool: "sub:op",
  });
  assert.deepEqual(splitToolName("Bash"), { server: null, tool: "Bash" });
  assert.deepEqual(splitToolName(":leading"), { server: null, tool: ":leading" });
  assert.deepEqual(splitToolName("trailing:"), { server: null, tool: "trailing:" });
  assert.deepEqual(splitToolName(null), { server: null, tool: "" });
});

test("classifyToolStatus distinguishes rejected, failed, background, running, succeeded, and idle", () => {
    // User / policy rejections across Droppen, Claude, Codex, ACP
  for (const text of [
    "The user denied permission to use Bash.",
    "The user denied permission to use this tool.",
    "Permission request for Bash was cancelled.",
    "Permission for Bash denied by agent chief (claude/boss): wait for human approval",
    "Permission to use Write was denied (outside the workspace). This session runs under Droppen, which does not grant interactive permissions; do it another way or ask the user to.",
    "Permission to use Bash has been denied.",
    "Permission to use Bash has been auto-denied (prompts unavailable).",
    "Permission for this action was denied by the Claude Code auto mode classifier.",
    "Permission for this command was denied by a built-in Claude Code safety check",
    "The user doesn't want to proceed with this tool use. The tool use was not executed.",
    "The user doesn't want to proceed with this tool use. The tool use was rejected. To tell you how to proceed, the user said:\nuse pnpm instead",
    "The user doesn’t want to proceed",
    "Tool call was rejected by user",
    "user cancelled MCP tool call",
    "Permission denied by user",
    "Permission denied for command",
    "Approval denied by policy",
    "Sandbox denied write access",
    "PreToolUse:Bash hook error: command blocked by policy",
    "Command blocked by PreToolUse hook: disallowed flag",
    "Tool call blocked by PreToolUse hook: policy refused",
    "Blocked by hook: pre-tool-use",
    "hook_blocked: disallowed flag",
    "Tool use was cancelled",
    "Request canceled before execution",
    "Interrupted by user",
    "[Request interrupted by user for tool use]",
    "Execution aborted by user",
    "interactive requests are not supported by Droppen",
    "declined",
    "rejected",
  ]) {
    assert.deepEqual(
      classifyToolStatus(call(), answer({ isError: true, text })),
      { kind: "rejected" },
      text,
    );
  }

  // Structured permission rejection recognizes arbitrary custom user reasons and
  // empty/localized ACP outputs, while still letting a non-zero exit code win.
  assert.deepEqual(
    classifyToolStatus(
      call(),
      answer({ isError: true, text: "Please check git status first" }),
      false,
      undefined,
      true,
    ),
    { kind: "rejected" },
  );
  assert.deepEqual(
    classifyToolStatus(
      call({ toolName: "shell" }),
      answer({ isError: true, text: "no output" }),
      false,
      undefined,
      true,
    ),
    { kind: "rejected" },
  );
  assert.deepEqual(
    classifyToolStatus(
      call(),
      answer({ isError: true, text: "Exit code: 1", detail: "The user denied permission to use Bash." }),
      false,
      undefined,
      true,
    ),
    { kind: "failed", exitCode: "1" },
  );

  // Genuine failures (including OS/SSH/HTTP permission errors without an exit code,
  // upstream peer cancellation, rejection phrases inside multi-line failure output,
  // and a tool whose INPUT mentions "user rejected")
  for (const [label, res] of [
    ["EACCES without exit code", answer({ isError: true, text: "EACCES: permission denied, open '/etc/shadow'" })],
    ["SSH publickey without exit code", answer({ isError: true, text: "git@github.com: Permission denied (publickey)." })],
    ["os error 13 without exit code", answer({ isError: true, text: "Permission denied (os error 13)" })],
    ["HTTP 403 without exit code", answer({ isError: true, text: "403 Permission denied" })],
    ["bare OS Permission denied", answer({ isError: true, text: "Permission denied" })],
    ["upstream request cancelled without exit code", answer({ isError: true, text: "Error: upstream request cancelled by peer" })],
    ["ordinary failure starting with Hook ... blocked", answer({ isError: true, text: "Hook installation is blocked by a lock file" })],
    ["rejection words buried in multi-line failure detail", answer({ isError: true, text: "Build failed", detail: "tests/auth.test.ts: expected 'user rejected' to pass" })],
  ] as const) {
    assert.deepEqual(classifyToolStatus(call(), res), { kind: "failed" }, label);
  }
  assert.deepEqual(
    classifyToolStatus(call(), answer({ isError: true, text: "Exit code: 1", detail: "HTTP 502" })),
    { kind: "failed", exitCode: "1" },
  );
  assert.deepEqual(
    classifyToolStatus(call(), answer({ isError: true, text: "Exit code 1", detail: "Permission denied" })),
    { kind: "failed", exitCode: "1" },
  );
  assert.deepEqual(
    classifyToolStatus(
      call(),
      answer({ isError: true, text: "Exit code: 1", detail: "upstream request cancelled by peer" }),
    ),
    { kind: "failed", exitCode: "1" },
  );
  assert.deepEqual(
    classifyToolStatus(
      call({ toolName: "Grep", text: "user rejected", detail: "rg 'user rejected' src/" }),
      answer({ isError: true, text: "regex parse error" }),
    ),
    { kind: "failed" },
  );

  // Orphan tool_result rows inspect their own exit code and async launch ack
  assert.deepEqual(
    classifyToolStatus(answer({ isError: false, meta: "exit 1 · 0.3s", text: "failed build" }), undefined),
    { kind: "failed", exitCode: "1" },
  );
  assert.deepEqual(
    classifyToolStatus(answer({ isError: false, text: "Command running in background (id: 9)" }), undefined),
    { kind: "background" },
  );
  assert.deepEqual(
    classifyToolStatus(call(), answer({ meta: "exit 2 · 0.4s", text: "error" })),
    { kind: "failed", exitCode: "2" },
  );
  assert.deepEqual(
    classifyToolStatus(call({ isError: true }), undefined),
    { kind: "failed" },
  );

  // Background
  assert.deepEqual(
    classifyToolStatus(call(), answer({ text: "Command running in background (id: 7)" })),
    { kind: "background" },
  );
  assert.deepEqual(
    classifyToolStatus(call({ background: true }), undefined),
    { kind: "background" },
  );

  // Running vs idle
  assert.deepEqual(classifyToolStatus(call(), undefined, true), { kind: "running" });
  assert.deepEqual(classifyToolStatus(call(), undefined, false), { kind: "idle" });

  // Succeeded
  assert.deepEqual(
    classifyToolStatus(call(), answer({ text: "42 tests passed", meta: "exit 0 · 1.2s" })),
    { kind: "succeeded", exitCode: "0" },
  );
  assert.deepEqual(
    classifyToolStatus(call(), answer({ text: "ok" })),
    { kind: "succeeded" },
  );
});

test("classifyToolStatus classifies ACP permission check failures without structured permission records", () => {
  // Short args: user denied (no structured permission record passed)
  assert.deepEqual(
    classifyToolStatus(
      call({ toolName: "run_command", text: "git status" }),
      answer({
        isError: true,
        text: 'permission check failed for run_command "git status": user denied permission for run_command(git status)',
        detail:
          'permission check failed for run_command "git status": user denied permission for run_command(git status)\nPlease choose another approach.',
      }),
    ),
    { kind: "rejected" },
  );

  // Long command truncated at the headline boundary so "user denied" is not visible on line 1
  const longCmd = Array.from({ length: 24 }, (_, i) => `step_${i + 1}`).join(" && ");
  const truncatedHeadline = `permission check failed for run_command "${longCmd.slice(0, 140)}…`;
  assert.doesNotMatch(truncatedHeadline, /user denied/i);
  assert.deepEqual(
    classifyToolStatus(
      call({ toolName: "run_command", text: longCmd }),
      answer({
        isError: true,
        text: truncatedHeadline,
        detail: `permission check failed for run_command "${longCmd}": user denied permission for run_command(${longCmd})\nAsk before retrying.`,
      }),
    ),
    { kind: "rejected" },
  );

  // Policy denial without structured permission record
  assert.deepEqual(
    classifyToolStatus(
      call({ toolName: "read_file", text: "/etc/example.conf" }),
      answer({
        isError: true,
        text: 'permission check failed for read_file "/etc/example.conf": Permission denied for read_file(/etc/example.conf). Matches hardcoded deny rule.',
      }),
    ),
    { kind: "rejected" },
  );
});

test("classifyToolStatus handles Codex code-cell Script error and patch approval rejections without over-matching", () => {
  // Codex code cell: headline is "Script error:", detail carries full output or body line
  assert.deepEqual(
    classifyToolStatus(
      call({ toolName: "js", text: "exec_command" }),
      answer({
        isError: true,
        text: "Script error:",
        detail: 'Script error:\nexec_command failed: CreateProcess { message: "Rejected(\\"rejected by user\\")" }',
      }),
    ),
    { kind: "rejected" },
  );
  assert.deepEqual(
    classifyToolStatus(
      call({ toolName: "js", text: "exec_command" }),
      answer({
        isError: true,
        text: "Script error:",
        detail: 'exec_command failed: CreateProcess { message: "Rejected(\\"rejected by user\\")" }',
      }),
    ),
    { kind: "rejected" },
  );

  // Codex patch approval rejection
  assert.deepEqual(
    classifyToolStatus(
      call({ toolName: "apply_patch", text: "notes.txt" }),
      answer({
        isError: true,
        text: "patch rejected: writing outside of the project; rejected by user approval settings",
      }),
    ),
    { kind: "rejected" },
  );

  // Ordinary Script error failures stay "failed" (never unanchored search)
  for (const [label, detail] of [
    ["approval request failed", 'Script error:\nexec_command failed: CreateProcess { message: "approval request failed" }'],
    ["SSH permission denied in cell", "Script error:\nssh: Permission denied (publickey)"],
    ["HTTP 403 in cell", "Script error:\nError: HTTP 403 Permission denied"],
    ["rejection phrase buried below error line", 'Script error:\nTypeError: bad arg\nexec_command failed: CreateProcess { message: "Rejected(\\"rejected by user\\")" }'],
  ] as const) {
    assert.deepEqual(
      classifyToolStatus(
        call({ toolName: "js", text: "exec_command" }),
        answer({ isError: true, text: "Script error:", detail }),
      ),
      { kind: "failed" },
      label,
    );
  }
});

test("classifyToolStatus preserves every genuine rejection wording that main classified as rejected", () => {
  const baselineRejections: readonly { label: string; text: string; detail?: string }[] = [
    {
      label: "Claude TUI deny without reason",
      text: "The user doesn't want to proceed with this tool use. The tool use was not executed.",
    },
    {
      label: "Claude TUI deny with reason",
      text: "The user doesn't want to proceed with this tool use. The tool use was rejected. To tell you how to proceed, the user said:\nuse another flag",
    },
    {
      label: "Generic user rejected",
      text: "User rejected the tool call",
    },
    {
      label: "Generic rejected by user",
      text: "Tool call was rejected by user",
    },
    {
      label: "ACP policy deny",
      text: 'permission check failed for read_file "/etc/example.conf": Permission denied for read_file(/etc/example.conf). Matches hardcoded deny rule.',
    },
    {
      label: "Codex code-cell Script error user rejection",
      text: "Script error:",
      detail: 'Script error:\nexec_command failed: CreateProcess { message: "Rejected(\\"rejected by user\\")" }',
    },
    {
      label: "Codex patch approval settings rejection",
      text: "patch rejected: writing outside of the project; rejected by user approval settings",
    },
    {
      label: "Explicit permission denied by user",
      text: "Permission denied by user",
    },
    {
      label: "Approval denied",
      text: "Approval denied by policy",
    },
    {
      label: "Sandbox denied",
      text: "Sandbox denied write access",
    },
    {
      label: "Blocked by hook",
      text: "Blocked by hook: pre-tool-use",
    },
    {
      label: "hook_blocked",
      text: "hook_blocked: disallowed flag",
    },
    {
      label: "Tool use was cancelled",
      text: "Tool use was cancelled",
    },
    {
      label: "Request cancelled",
      text: "Request cancelled",
    },
    {
      label: "Interrupted by user",
      text: "[Request interrupted by user for tool use]",
    },
  ];
  for (const entry of baselineRejections) {
    assert.deepEqual(
      classifyToolStatus(
        call(),
        answer({ isError: true, text: entry.text, detail: entry.detail }),
      ),
      { kind: "rejected" },
      entry.label,
    );
  }
});

test("extractExitCode ignores exit code mentions inside ordinary stdout", () => {
  assert.equal(extractExitCode(answer({ text: "The previous run had Exit code 1" })), undefined);
  assert.equal(extractExitCode(answer({ text: "Exit code: 127" })), "127");
  assert.equal(extractExitCode(answer({ meta: "1.4s · exit 0" })), "0");
});

test("toolDurationMs and formatToolDuration read timestamps and result.meta cleanly", () => {
  assert.equal(parseDurationMeta("exit 0 · 1.4s"), 1400);
  assert.equal(parseDurationMeta("350ms · exit 0"), 350);
  assert.equal(parseDurationMeta("2m 5s"), 125_000);
  assert.equal(parseDurationMeta("2m5s"), 125_000);
  assert.equal(parseDurationMeta("1h 10m"), 4_200_000);
  assert.equal(parseDurationMeta("exit 0"), null);

  // Timestamp beats meta when both exist
  assert.equal(
    toolDurationMs(
      call({ timestamp: "2026-11-15T10:00:00.000Z" }),
      answer({ timestamp: "2026-11-15T10:00:00.340Z", meta: "exit 0 · 9.9s" }),
    ),
    340,
  );
  // Falls back to meta when timestamps are absent
  assert.equal(
    toolDurationMs(call({ timestamp: null }), answer({ timestamp: null, meta: "exit 0 · 1.4s" })),
    1400,
  );

  assert.equal(formatToolDuration(null), null);
  assert.equal(formatToolDuration(45), null);
  assert.equal(formatToolDuration(99), null);
  assert.equal(formatToolDuration(100), "100ms");
  assert.equal(formatToolDuration(340), "340ms");
  assert.equal(formatToolDuration(994), "994ms");
  assert.equal(formatToolDuration(995), "1.0s");
  assert.equal(formatToolDuration(1000), "1.0s");
  assert.equal(formatToolDuration(2430), "2.4s");
  assert.equal(formatToolDuration(9940), "9.9s");
  assert.equal(formatToolDuration(9950), "10s");
  assert.equal(formatToolDuration(10_400), "10s");
  assert.equal(formatToolDuration(59_499), "59s");
  assert.equal(formatToolDuration(59_500), "1m");
  assert.equal(formatToolDuration(59_600), "1m");
  assert.equal(formatToolDuration(92_000), "1m32s");
  assert.equal(formatToolDuration(92 * 60_000), "92m");
});

test("toolSummaryOf keeps command-only Bash commands, compacts long paths, and extracts legacy MCP JSON", () => {
  // Command-only Bash strips `$ ` and keeps the command visible
  assert.deepEqual(toolSummaryOf(call({ text: "$ git status --short" })), {
    text: "git status --short",
    title: "$ git status --short",
    hint: null,
  });

  // Read preserves path and @range hint
  assert.deepEqual(
    toolSummaryOf(call({ toolName: "Read", text: "docs/release.md", meta: "@120+40" })),
    { text: "docs/release.md", title: "docs/release.md @120+40", hint: "@120+40" },
  );

  // Very long file path is compacted to last 3 segments while title keeps full path
  const longPath = "/workspace/services/platform/packages/worker/src/features/retry/backoff.ts";
  const longSummary = toolSummaryOf(call({ toolName: "Edit", text: longPath }));
  assert.equal(longSummary.text, "…/features/retry/backoff.ts");
  assert.equal(longSummary.title, longPath);

  // Legacy MCP call with bare session ref in text + JSON detail
  const legacyMcp = toolSummaryOf(
    call({
      toolName: "droppen-agents:send_message",
      text: "claude/a1b2c3d4-0000-4000-8000-000000000001",
      detail: JSON.stringify({
        target: "claude/a1b2c3d4-0000-4000-8000-000000000001",
        message: "Please summarize the release checklist.\nSecond line.",
      }),
    }),
  );
  assert.equal(legacyMcp.text, "Please summarize the release checklist.");
  assert.equal(legacyMcp.hint, "→ claude/a1b2c3d4");

  // Legacy MCP call with raw JSON in text
  const rawJson = toolSummaryOf(
    call({
      toolName: "tracker:upsert_issue",
      text: JSON.stringify({ title: "Fix worker backoff", description: "Details" }),
    }),
  );
  assert.equal(rawJson.text, "Fix worker backoff");

  // Priority order: toolSummary beats description and message
  const priority = toolSummaryOf(
    call({
      toolName: "tracker:upsert_issue",
      text: "",
      detail: JSON.stringify({
        message: "fallback message",
        description: "desc",
        toolSummary: "Update release ticket",
      }),
    }),
  );
  assert.equal(priority.text, "Update release ticket");

  // Modern MCP call with readable text + `→ target` meta
  const modernMcp = toolSummaryOf(
    call({
      toolName: "droppen-agents:send_message",
      text: "Notify release worker",
      meta: "→ claude/a1b2c3d4-0000-4000-8000-000000000001",
    }),
  );
  assert.equal(modernMcp.text, "Notify release worker");
  assert.equal(modernMcp.hint, "→ claude/a1b2c3d4");

  // Avoid duplicating toolName when text === toolName
  assert.deepEqual(toolSummaryOf(call({ toolName: "Read", text: "Read" })), {
    text: "",
    title: "Read",
    hint: null,
  });

  // Never misclassify slash paths/patterns like "http/2" or "docs/add" as session refs
  assert.deepEqual(
    toolSummaryOf(call({ toolName: "Grep", text: "http/2", detail: '{"message":"should not replace"}' })),
    { text: "http/2", title: "http/2", hint: null },
  );
  assert.deepEqual(
    toolSummaryOf(call({ toolName: "Write", text: "docs/add", detail: '{"title":"json file body"}' })),
    { text: "docs/add", title: "docs/add", hint: null },
  );

  // Redact Fernet ciphertext blobs inside legacy JSON summaries
  const fernet = "gAAAAABnExampleCiphertextTokenPayload1234567890==";
  const redacted = toolSummaryOf(
    call({
      toolName: "droppen-agents:send_message",
      text: "claude/a1b2c3d4-0000-4000-8000-000000000001",
      detail: JSON.stringify({ message: fernet }),
    }),
  );
  assert.equal(redacted.text, `<encrypted ${fernet.length} chars>`);
  assert.equal(redacted.hint, "→ claude/a1b2c3d4");
});

test("diffRowsFor supports ACP lowercase edit tool with naive -/+ detail", () => {
  const rows = diffRowsFor("edit", "- status: draft\n+ status: ready\n+ owner: bot", undefined);
  assert.ok(rows, "ACP edit renders as a structured diff");
  assert.deepEqual(diffStats(rows), { adds: 2, dels: 1 });
});
