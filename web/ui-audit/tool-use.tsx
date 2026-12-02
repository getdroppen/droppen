/*
 * Synthetic transcript tool-use fixture (`?fixture=tool-use`):
 * covers collapsed and expanded StepGroups plus every tool shape, provider
 * (Claude, MCP, Codex, ACP), diff stats, duration, status (succeeded, failed,
 * rejected, running, background), collapsible long output, and Droppen's
 * status receipts as the system lines they draw as.
 *
 * 100% synthetic/fabricated data only.
 */
import "@/index.css";
import { IconContext } from "@phosphor-icons/react";
import { createRoot } from "react-dom/client";
import { applyLanguage, type LanguagePref } from "@/i18n";
import { ICON_CONTEXT } from "@/lib/icon";
import { ToolLine } from "@/features/sessions/tool-line";
import { ItemBlock, StepGroup } from "@/features/sessions/transcript-rows";
import {
  InBubbleContext,
  LiveContext,
  PairingContext,
  StepNumberContext,
  type TranscriptItem,
} from "@/features/sessions/transcript-context";
import { pairToolResults } from "@/features/sessions/transcript-groups";

const BASE_MS = Date.UTC(2026, 10, 15, 10, 0, 0);
const at = (offsetMs: number) => new Date(BASE_MS + offsetMs).toISOString();

function item(over: Partial<TranscriptItem> = {}): TranscriptItem {
  return {
    role: "assistant",
    kind: "tool_use",
    text: "",
    detail: null,
    isError: false,
    meta: null,
    question: null,
    timestamp: at(0),
    toolName: null,
    truncated: false,
    ...over,
  };
}

const LONG_OUTPUT = Array.from(
  { length: 35 },
  (_, i) =>
    `${String(i + 1).padStart(2, "0")} | ok  suite::case_${String(i + 1).padStart(2, "0")} (${12 + ((i * 7) % 45)}ms)`,
).join("\n");

// 1. Collapsed StepGroup: 5 distinct tool types (tests "+2" overflow), 1 failed, 1 rejected, total duration 8.4s.
const COLLAPSED_GROUP_ITEMS: TranscriptItem[] = [
  item({
    toolName: "Read",
    toolUseId: "cg-1",
    text: "docs/release.md",
    meta: "@1+40",
    timestamp: at(0),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "cg-1",
    text: "# Release Checklist\n- Verify tests\n- Publish notes",
    timestamp: at(400),
  }),
  item({
    toolName: "Grep",
    toolUseId: "cg-2",
    text: "retry_backoff",
    meta: "crates/worker/src",
    timestamp: at(600),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "cg-2",
    text: "crates/worker/src/pool.rs:42:const RETRY_BACKOFF_MS: u64 = 500;",
    timestamp: at(1100),
  }),
  item({
    toolName: "Edit",
    toolUseId: "cg-3",
    text: "docs/release.md",
    detail: "- cadence: monthly\n+ cadence: weekly",
    timestamp: at(1400),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "cg-3",
    text: "The file docs/release.md has been updated.",
    timestamp: at(2100),
  }),
  item({
    toolName: "Bash",
    toolUseId: "cg-4",
    text: "Verify staging health endpoint",
    detail: "curl -fsS https://staging.example.test/healthz",
    timestamp: at(2300),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "cg-4",
    text: "Exit code: 1",
    detail: "curl: (22) The requested URL returned error: 503 Service Unavailable",
    isError: true,
    timestamp: at(5100),
  }),
  item({
    toolName: "droppen-agents:send_message",
    toolUseId: "cg-5",
    text: "Restart staging worker pool",
    meta: "→ claude/a1b2c3d4-0000-4000-8000-000000000001",
    detail: JSON.stringify({
      target: "claude/a1b2c3d4-0000-4000-8000-000000000001",
      message: "Please restart the staging worker pool.",
    }, null, 2),
    timestamp: at(5400),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "cg-5",
    text: "The user doesn't want to proceed with this tool use. The tool use was not executed.",
    isError: true,
    timestamp: at(8400),
  }),
];

// 2. Expanded StepGroup: all representative Claude & MCP tool shapes.
const EXPANDED_GROUP_ITEMS: TranscriptItem[] = [
  item({
    toolName: "droppen-agents:send_message",
    toolUseId: "eg-1",
    text: "claude/a1b2c3d4-0000-4000-8000-000000000001",
    detail: JSON.stringify(
      {
        target: "claude/a1b2c3d4-0000-4000-8000-000000000001",
        message: "Please summarize the release checklist before Friday.",
      },
      null,
      2,
    ),
    timestamp: at(10_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-1",
    text: '{"deliveryStatus":"delivered","qid":"q-01"}',
    timestamp: at(10_420),
  }),
  item({
    toolName: "droppen-agents:send_message",
    toolUseId: "eg-2",
    text: "Notify release worker to verify staging",
    meta: "→ claude/a1b2c3d4-0000-4000-8000-000000000001",
    detail: JSON.stringify(
      {
        target: "claude/a1b2c3d4-0000-4000-8000-000000000001",
        toolSummary: "Notify release worker to verify staging",
        message: "Run the smoke checks against staging build #412.",
      },
      null,
      2,
    ),
    timestamp: at(10_500),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-2",
    text: '{"deliveryStatus":"queued","queuePosition":1}',
    timestamp: at(10_950),
  }),
  item({
    toolName: "tracker:upsert_issue",
    toolUseId: "eg-3",
    text: "Fix retry backoff in worker pool",
    detail: JSON.stringify(
      {
        id: "ENG-404",
        title: "Fix retry backoff in worker pool",
        priority: "high",
        labels: ["reliability", "worker"],
      },
      null,
      2,
    ),
    timestamp: at(11_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-3",
    text: '{"issue":"ENG-404","status":"updated","url":"https://tracker.example.test/ENG-404"}',
    timestamp: at(11_620),
  }),
  item({
    toolName: "Bash",
    toolUseId: "eg-4",
    text: "Check workspace status",
    detail: "git status --short && git rev-parse --abbrev-ref HEAD",
    timestamp: at(12_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-4",
    text: "M docs/release.md\nfeat/demo-release",
    timestamp: at(12_340),
  }),
  item({
    toolName: "Bash",
    toolUseId: "eg-5",
    text: "$ git status --short",
    timestamp: at(12_500),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-5",
    text: "M docs/release.md",
    timestamp: at(12_710),
  }),
  item({
    toolName: "Read",
    toolUseId: "eg-6",
    text: "docs/release.md",
    meta: "@120+40",
    timestamp: at(13_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-6",
    text: "120  ## Rollback steps\n121  1. Pause the release train.\n122  2. Revert the staging tag.",
    timestamp: at(13_180),
  }),
  item({
    toolName: "Edit",
    toolUseId: "eg-7",
    text: "docs/release.md",
    timestamp: at(14_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-7",
    text: "The file docs/release.md has been updated.",
    structuredPatch: [
      {
        oldStart: 12,
        oldLines: 5,
        newStart: 12,
        newLines: 9,
        lines: [
          " ## Retry policy",
          "-max_attempts = 2",
          "-backoff_ms = 250",
          "+max_attempts = 4",
          "+backoff_ms = 500",
          "+jitter = true",
          "+cap_ms = 8000",
          "+# Keep total retry budget under 15 seconds.",
          "+timeout_ms = 15000",
          " ",
        ],
      },
    ],
    timestamp: at(14_480),
  }),
  item({
    toolName: "Write",
    toolUseId: "eg-8",
    text: "docs/changelog-draft.md",
    detail: "# v0.9.0 Draft\n\n- Improved retry backoff with jitter.\n- Updated release checklist.",
    timestamp: at(15_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-8",
    text: "File created successfully at: docs/changelog-draft.md",
    timestamp: at(15_220),
  }),
  item({
    toolName: "Grep",
    toolUseId: "eg-9",
    text: "retry_backoff",
    meta: "crates/worker/src",
    timestamp: at(15_400),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-9",
    text: "crates/worker/src/pool.rs:42:const RETRY_BACKOFF_MS: u64 = 500;\ncrates/worker/src/pool.rs:91:    sleep(RETRY_BACKOFF_MS).await;",
    timestamp: at(15_640),
  }),
  item({
    toolName: "Agent",
    toolUseId: "eg-10",
    text: "Audit release scripts for missing flags",
    meta: "Explore",
    detail: "Inspect scripts/release/*.sh and verify every invocation passes --strict.",
    timestamp: at(16_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-10",
    text: "Checked 4 release scripts; all pass --strict.",
    timestamp: at(30_000),
  }),
  item({
    toolName: "Bash",
    toolUseId: "eg-11",
    text: "Run release smoke test",
    detail: "./scripts/smoke-test.sh --env staging",
    timestamp: at(31_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-11",
    text: "Exit code: 1",
    detail: "FAIL smoke::health_check\nexpected HTTP 200, got HTTP 502 from staging.example.test",
    isError: true,
    timestamp: at(33_400),
  }),
  item({
    toolName: "Bash",
    toolUseId: "eg-12",
    text: "Force-push release tag",
    detail: "git push --force origin v0.9.0-rc1",
    timestamp: at(34_000),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "eg-12",
    text: "The user doesn't want to proceed with this tool use. The tool use was not executed.",
    isError: true,
    timestamp: at(34_800),
  }),
];

// 3. Mixed StepGroup (3 thinking + 3 Bash) for per-row hover & expand/collapse isolation checks.
const MIXED_STEP_ITEMS: TranscriptItem[] = [
  item({
    kind: "thinking",
    text: "First thought: inspect repository state before running any checks.",
    timestamp: at(35_000),
  }),
  item({
    toolName: "Bash",
    toolUseId: "mx-1",
    text: "Inspect git status",
    detail: "git status --short",
    timestamp: at(35_300),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "mx-1",
    text: "M docs/release.md",
    timestamp: at(35_550),
  }),
  item({
    kind: "thinking",
    text: "Second thought: check the lint targets before starting the test suite.",
    timestamp: at(36_000),
  }),
  item({
    toolName: "Bash",
    toolUseId: "mx-2",
    text: "Run web linter",
    detail: "pnpm lint:web",
    timestamp: at(36_200),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "mx-2",
    text: "Checked 552 files. No fixes applied.",
    timestamp: at(36_600),
  }),
  item({
    kind: "thinking",
    text: "Third thought: review the diff summary and prepare the final note.",
    timestamp: at(37_000),
  }),
  item({
    toolName: "Bash",
    toolUseId: "mx-3",
    text: "Show diff summary",
    detail: "git diff --stat",
    timestamp: at(37_200),
  }),
  item({
    role: "user",
    kind: "tool_result",
    resultOf: "mx-3",
    text: "1 file changed, 6 insertions(+), 2 deletions(-)",
    timestamp: at(37_500),
  }),
];

// 4. Standalone rows: running, background, long output (35 lines), ACP shell & edit, Codex exec.
const RUNNING_CALL = item({
  toolName: "Bash",
  toolUseId: "st-run",
  text: "Run integration test suite",
  detail: "pnpm --filter @example/suite test:integration",
  timestamp: at(40_000),
});

const BACKGROUND_CALL = item({
  toolName: "Bash",
  toolUseId: "st-bg",
  text: "Tail staging worker logs",
  detail: "kubectl logs -f deploy/worker --tail=100",
  background: true,
  timestamp: at(41_000),
});
const BACKGROUND_RESULT = item({
  role: "user",
  kind: "tool_result",
  resultOf: "st-bg",
  text: "Command running in background (id: 14)",
  timestamp: at(41_250),
});

const LONG_OUTPUT_CALL = item({
  toolName: "Bash",
  toolUseId: "st-long",
  text: "Run full unit test matrix",
  detail: "cargo test --workspace -- --nocapture",
  timestamp: at(42_000),
});
const LONG_OUTPUT_RESULT = item({
  role: "user",
  kind: "tool_result",
  resultOf: "st-long",
  text: "35 tests passed",
  detail: LONG_OUTPUT,
  timestamp: at(45_200),
});

const ACP_SHELL_CALL = item({
  toolName: "shell",
  toolUseId: "st-acp-shell",
  text: "cargo clippy --workspace --all-targets",
  detail: "cargo clippy --workspace --all-targets",
  timestamp: at(46_000),
});
const ACP_SHELL_RESULT = item({
  role: "user",
  kind: "tool_result",
  resultOf: "st-acp-shell",
  text: "Finished dev profile [unoptimized + debuginfo] target(s) in 0.82s",
  meta: "exit 0 · 820ms",
  timestamp: at(46_820),
});

const ACP_EDIT_CALL = item({
  toolName: "edit",
  toolUseId: "st-acp-edit",
  text: "docs/release.md",
  detail: "- status: draft\n+ status: ready\n+ owner: release-bot",
  timestamp: at(47_000),
});
const ACP_EDIT_RESULT = item({
  role: "user",
  kind: "tool_result",
  resultOf: "st-acp-edit",
  text: "Updated docs/release.md",
  timestamp: at(47_190),
});

const CODEX_EXEC_CALL = item({
  toolName: "exec",
  toolUseId: "st-codex-exec",
  text: "Run web unit tests",
  meta: "/workspace/demo",
  detail: "pnpm --filter @droppen/web test",
  timestamp: at(48_000),
});
const CODEX_EXEC_RESULT = item({
  role: "user",
  kind: "tool_result",
  resultOf: "st-codex-exec",
  text: "18 tests passed, 0 failed",
  meta: "exit 0 · 1.4s",
  timestamp: at(49_400),
});

const ALL_PAIRED = pairToolResults([
  ...COLLAPSED_GROUP_ITEMS,
  ...EXPANDED_GROUP_ITEMS,
  ...MIXED_STEP_ITEMS,
]);

// 5. Droppen's status receipts, which draw as system lines: an idle turn's
// end the hold limit sent, an error and a wait on a person.
const RECEIPT_OPEN = (event: string, status: string, extra = "") =>
  `<cross-session-message from="droppen" from-name="Droppen" kind="status" event="${event}" subject="claude/7d1e" subject-name="@builder" status="${status}"${extra} since="2026-11-15T09:52:00.000Z" sent="2026-11-15T09:57:10.000Z" id="r-1" depth="2">`;
const STATUS_RECEIPTS: TranscriptItem[] = [
  `${RECEIPT_OPEN("turn_end", "idle", ' held="5m" busy-children="1"')}\n\n<status-receipt>\n<session ref="claude/7d1e" name="@builder"/>\n<state event="turn_end" status="idle" for="5m"/>\n<held reason="hold_cap" for="5m" busy-children="1"/>\n<last-line truncated="false">Dispatched the lint fixes to @checker; waiting for its report.</last-line>\n</status-receipt>\n</cross-session-message>`,
  `${RECEIPT_OPEN("error", "error", ' error="usage_limit"')}\n\n<status-receipt>\n<session ref="claude/7d1e" name="@builder"/>\n<state event="error" status="error" for="5m"/>\n<error kind="usage_limit">You've hit your session limit · resets 2:30am</error>\n</status-receipt>\n</cross-session-message>`,
  `${RECEIPT_OPEN("waiting", "waiting_permission")}\n\n<status-receipt>\n<session ref="claude/7d1e" name="@builder"/>\n<state event="waiting" status="waiting_permission" for="5m"/>\n<waiting-on kind="permission" request-id="perm-1">Bash: npm publish</waiting-on>\n</status-receipt>\n</cross-session-message>`,
].map((text) => item({ role: "user", kind: "text", text }));

function ToolUseFixture() {
  return (
    <IconContext.Provider value={ICON_CONTEXT}>
      <PairingContext.Provider value={ALL_PAIRED}>
        <InBubbleContext.Provider value={false}>
          <LiveContext.Provider value={false}>
            <div data-fixture-root="" className="mx-auto max-w-3xl bg-bg py-4">
              <section data-audit-row="collapsed-group" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Collapsed StepGroup (5 tools, failed + rejected)</div>
                <div className="border-t border-border">
                  <StepGroup items={COLLAPSED_GROUP_ITEMS} base={0} />
                </div>
              </section>

              <section data-audit-row="mixed-steps" data-audit-mixed-steps="" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Mixed StepGroup (3 thinking + 3 Bash)</div>
                <div className="border-t border-border">
                  <StepGroup items={MIXED_STEP_ITEMS} base={50} />
                </div>
              </section>

              <section data-audit-row="expanded-group" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Expanded StepGroup (MCP, Bash, Read, Edit, Write, Grep, Agent, Failed, Rejected)</div>
                <div className="border-t border-border">
                  <StepGroup items={EXPANDED_GROUP_ITEMS} base={100} live />
                </div>
              </section>

              <section data-audit-row="status-receipts" className="mb-4">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Status receipts (held turn end, error, waiting)</div>
                <div className="border-t border-border">
                  {STATUS_RECEIPTS.map((receipt, i) => (
                    <ItemBlock key={i} item={receipt} />
                  ))}
                </div>
              </section>

              <section data-audit-row="standalone-rows">
                <div className="mb-1 px-4 font-mono text-2xs text-muted">Standalone states &amp; providers (Running, Background, Long output, ACP, Codex)</div>
                <div className="border-t border-border">
                  <StepNumberContext.Provider value={null}>
                    <div data-tool-case="running">
                      <ToolLine item={RUNNING_CALL} live />
                    </div>
                    <div data-tool-case="background">
                      <ToolLine item={BACKGROUND_CALL} result={BACKGROUND_RESULT} />
                    </div>
                    <div data-tool-case="long-output">
                      <ToolLine item={LONG_OUTPUT_CALL} result={LONG_OUTPUT_RESULT} />
                    </div>
                    <div data-tool-case="acp-shell">
                      <ToolLine item={ACP_SHELL_CALL} result={ACP_SHELL_RESULT} />
                    </div>
                    <div data-tool-case="acp-edit">
                      <ToolLine item={ACP_EDIT_CALL} result={ACP_EDIT_RESULT} />
                    </div>
                    <div data-tool-case="codex-exec">
                      <ToolLine item={CODEX_EXEC_CALL} result={CODEX_EXEC_RESULT} />
                    </div>
                  </StepNumberContext.Provider>
                </div>
              </section>
            </div>
          </LiveContext.Provider>
        </InBubbleContext.Provider>
      </PairingContext.Provider>
    </IconContext.Provider>
  );
}

export async function mountToolUse(query: URLSearchParams): Promise<void> {
  await applyLanguage((query.get("lang") as LanguagePref | null) ?? "en");
  createRoot(document.getElementById("root")!).render(<ToolUseFixture />);
}
