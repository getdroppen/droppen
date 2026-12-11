/*
 * Pure unit tests for Settings › Agents & accounts › MCP › Import from
 * Claude Code domain rules (`mcp-import-model.ts`) and 4-language i18n coverage.
 */
import assert from "node:assert/strict";
import test from "node:test";
import {
  buildImportRequest,
  buildInitialImportRows,
  candidateKey,
  isCandidateImportable,
  problematicSources,
  resultReasonMessageKey,
  sourceLabelKey,
  sourceStatusMessageKey,
  summarizeImportResults,
  targetConflictsExisting,
  unsupportedReasonMessageKey,
  validateImportRows,
  warningMessageKey,
  type McpImportCandidate,
  type McpImportSourceStatus,
  type McpImportUnsupportedReason,
  type McpImportWarning,
} from "../src/features/settings/mcp/mcp-import-model.js";
import { MAX_MCP_SERVERS } from "../src/features/settings/mcp/mcp-model.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";

function makeCandidate(overrides: Partial<McpImportCandidate> = {}): McpImportCandidate {
  return {
    source: "local",
    rawName: "acme-docs",
    suggestedId: "acme-docs",
    suggestedEnabled: true,
    transport: "http",
    url: "https://mcp.acme.example/v1/mcp?token=[redacted]",
    headerNames: ["Authorization"],
    envNames: [],
    alreadyExists: false,
    duplicateInOtherSource: false,
    warnings: [],
    ...overrides,
  };
}

test("buildInitialImportRows pre-selects only importable non-conflicting entries in local-first order", () => {
  const candidates: McpImportCandidate[] = [
    makeCandidate({ source: "local", rawName: "acme-docs", suggestedId: "acme-docs" }),
    makeCandidate({
      source: "managed",
      rawName: "acme-docs",
      suggestedId: "acme-docs",
      duplicateInOtherSource: true,
      warnings: ["duplicate_source"],
    }),
    makeCandidate({
      source: "local",
      rawName: "existing-server",
      suggestedId: "existing-server",
      alreadyExists: true,
    }),
    makeCandidate({
      source: "local",
      rawName: "taken-locally",
      suggestedId: "taken-locally",
      alreadyExists: false,
    }),
    makeCandidate({
      source: "local",
      rawName: "legacy-sse",
      suggestedId: "legacy-sse",
      transport: undefined,
      url: undefined,
      unsupportedReason: "unsupported_transport",
    }),
    makeCandidate({
      source: "managed",
      rawName: "managed-only",
      suggestedId: "managed-only",
      transport: "stdio",
      url: undefined,
      command: "npx",
      argsCount: 2,
      headerNames: [],
      envNames: ["TOOL_KEY"],
      warnings: ["stdio_exec"],
    }),
  ];

  const rows = buildInitialImportRows(candidates, new Set(["taken-locally"]));
  assert.equal(rows.length, 6);
  // local acme-docs selected; managed duplicate left unselected
  assert.equal(rows[0]!.selected, true);
  assert.equal(rows[1]!.selected, false);
  // alreadyExists and takenIds left unselected
  assert.equal(rows[2]!.selected, false);
  assert.equal(rows[3]!.selected, false);
  // unsupported entry left unselected
  assert.equal(rows[4]!.selected, false);
  assert.equal(isCandidateImportable(rows[4]!.candidate), false);
  // unique managed entry pre-selected
  assert.equal(rows[5]!.selected, true);
  // overwrite is never pre-enabled
  assert.equal(rows.some((r) => r.overwrite), false);
});

test("validateImportRows blocks conflicting existing entries until overwrite is confirmed or id is renamed", () => {
  const existing = makeCandidate({
    rawName: "docs",
    suggestedId: "docs",
    alreadyExists: true,
  });
  const taken = new Set(["docs"]);
  const rows = buildInitialImportRows([existing], taken);
  assert.equal(rows[0]!.selected, false);

  // User checks the conflicting entry without confirming overwrite
  const checkedOnly = [{ ...rows[0]!, selected: true }];
  const v1 = validateImportRows(checkedOnly, taken);
  assert.equal(v1.canSubmit, false);
  assert.equal(v1.rowErrors[rows[0]!.key]?.conflictsExisting, true);
  assert.equal(v1.rowErrors[rows[0]!.key]?.needsOverwriteConfirm, true);

  // User explicitly checks overwrite -> now valid
  const withOverwrite = [{ ...checkedOnly[0]!, overwrite: true }];
  const v2 = validateImportRows(withOverwrite, taken);
  assert.equal(v2.canSubmit, true);
  assert.equal(v2.rowErrors[rows[0]!.key]?.needsOverwriteConfirm, false);

  // Alternatively, user renames targetId to a free slug -> conflict clears without overwrite
  const renamed = [{ ...checkedOnly[0]!, targetId: "docs-imported", overwrite: false }];
  assert.equal(targetConflictsExisting(renamed[0]!, taken), false);
  const v3 = validateImportRows(renamed, taken);
  assert.equal(v3.canSubmit, true);
  assert.equal(v3.rowErrors[rows[0]!.key]?.conflictsExisting, false);

  // Renaming a non-conflicting candidate onto an existing server id in takenIds triggers overwrite gating
  const fresh = makeCandidate({ rawName: "fresh-tool", suggestedId: "fresh-tool", alreadyExists: false });
  const freshRows = buildInitialImportRows([fresh], taken);
  assert.equal(freshRows[0]!.selected, true);
  const renamedIntoTaken = [{ ...freshRows[0]!, targetId: "docs", overwrite: false }];
  assert.equal(targetConflictsExisting(renamedIntoTaken[0]!, taken), true);
  const v4 = validateImportRows(renamedIntoTaken, taken);
  assert.equal(v4.canSubmit, false);
  assert.equal(v4.rowErrors[freshRows[0]!.key]?.conflictsExisting, true);
  assert.equal(v4.rowErrors[freshRows[0]!.key]?.needsOverwriteConfirm, true);
  const v5 = validateImportRows([{ ...renamedIntoTaken[0]!, overwrite: true }], taken);
  assert.equal(v5.canSubmit, true);
});

test("validateImportRows enforces slug rules, reserved id, batch duplicate ids, and 32-server cap", () => {
  const a = makeCandidate({ source: "local", rawName: "alpha", suggestedId: "alpha" });
  const b = makeCandidate({ source: "managed", rawName: "beta", suggestedId: "beta", suggestedEnabled: false });
  const rows = buildInitialImportRows([a, b], new Set());

  // Duplicate target id across two selected rows in the same batch
  const dupRows = [rows[0]!, { ...rows[1]!, targetId: "alpha" }];
  const vDup = validateImportRows(dupRows, new Set());
  assert.equal(vDup.canSubmit, false);
  assert.equal(vDup.hasDisabledSelected, true);
  assert.equal(vDup.rowErrors[candidateKey(a)]?.batchDuplicate, true);
  assert.equal(vDup.rowErrors[candidateKey(b)]?.batchDuplicate, true);

  // Reserved slug and bad format
  const badRows = [
    { ...rows[0]!, targetId: "droppen-agents" },
    { ...rows[1]!, targetId: "Bad_Slug!" },
  ];
  const vBad = validateImportRows(badRows, new Set());
  assert.equal(vBad.canSubmit, false);
  assert.equal(vBad.rowErrors[candidateKey(a)]?.slugError, "reserved");
  assert.equal(vBad.rowErrors[candidateKey(b)]?.slugError, "format");

  // Batch exceeding MAX_MCP_SERVERS (32)
  const tooMany = Array.from({ length: MAX_MCP_SERVERS + 1 }, (_, i) =>
    makeCandidate({ rawName: `srv-${i}`, suggestedId: `srv-${i}` }),
  );
  const vTooMany = validateImportRows(buildInitialImportRows(tooMany, new Set()), new Set());
  assert.equal(vTooMany.batchTooLarge, true);
  assert.equal(vTooMany.canSubmit, false);
});

test("buildImportRequest emits only secret-free schema selectors and explicit overwrite flags", () => {
  const c1 = makeCandidate({ source: "local", rawName: "One Server", suggestedId: "one-server" });
  const c2 = makeCandidate({
    source: "managed",
    rawName: "Existing",
    suggestedId: "existing",
    alreadyExists: true,
    transport: "stdio",
    url: undefined,
    command: "npx",
    argsCount: 4,
    headerNames: [],
    envNames: ["SECRET_KEY"],
  });
  const c3 = makeCandidate({
    source: "local",
    rawName: "Rename Conflict",
    suggestedId: "rename-conflict",
    alreadyExists: true,
  });

  const taken = new Set(["existing", "rename-conflict"]);
  const rows = [
    { key: candidateKey(c1), candidate: c1, selected: true, targetId: "one-server", overwrite: false },
    { key: candidateKey(c2), candidate: c2, selected: true, targetId: "existing", overwrite: true },
    // Renamed away from conflict -> even if overwrite flag were stale, must NOT emit overwrite: true
    { key: candidateKey(c3), candidate: c3, selected: true, targetId: "rename-fresh", overwrite: true },
  ];

  const req = buildImportRequest(rows, taken, false);
  assert.deepEqual(req, {
    runCheck: false,
    items: [
      { source: "local", rawName: "One Server" },
      { source: "managed", rawName: "Existing", overwrite: true },
      { source: "local", rawName: "Rename Conflict", id: "rename-fresh" },
    ],
  });
  // Zero credentials, commands, URLs, or paths in serialized request
  const serialized = JSON.stringify(req);
  assert.ok(!serialized.includes("SECRET_KEY"));
  assert.ok(!serialized.includes("https://"));
  assert.ok(!serialized.includes("npx"));
  assert.ok(!serialized.includes(".claude.json"));
});

test("problematicSources, summarizeImportResults, and all enum message keys translate in zh-CN, zh-TW, and ja", () => {
  const badSources = problematicSources([
    { source: "local", status: "ok", serverCount: 2 },
    { source: "managed", status: "missing", serverCount: 0 },
    { source: "managed", status: "symlink_refused", serverCount: 0 },
  ]);
  assert.equal(badSources.length, 1);
  assert.equal(badSources[0]!.status, "symlink_refused");

  assert.deepEqual(
    summarizeImportResults([
      { source: "local", rawName: "a", id: "a", status: "imported" },
      { source: "local", rawName: "b", id: "b", status: "skipped", reason: "already_exists" },
      { source: "managed", rawName: "c", id: "c", status: "failed", reason: "limit_reached" },
    ]),
    { imported: 1, skipped: 1, failed: 1 },
  );

  const statuses: McpImportSourceStatus[] = [
    "ok",
    "missing",
    "unreadable",
    "invalid",
    "too_large",
    "symlink_refused",
  ];
  const reasons: McpImportUnsupportedReason[] = [
    "unsupported_transport",
    "env_template_unsupported",
    "oauth_unsupported",
    "unsupported_field",
    "denied_header",
    "denied_env_key",
    "invalid_url",
    "invalid_command",
    "invalid_headers",
    "invalid_args",
    "invalid_env",
    "invalid_name",
    "invalid_config",
  ];
  const warnings: McpImportWarning[] = ["cleartext_http", "stdio_exec", "duplicate_source"];
  const resultReasons = [
    "already_exists",
    "source_missing",
    "source_symlink_refused",
    "source_too_large",
    "source_invalid",
    "source_unreadable",
    "not_found",
    "reserved_or_loop",
    "conflict",
    "limit_reached",
    "internal_error",
    "unknown_future_code",
    ...reasons,
  ];

  const keys = new Set<string>([
    sourceLabelKey("local"),
    sourceLabelKey("managed"),
    ...statuses.map(sourceStatusMessageKey).filter((k): k is string => k !== null),
    ...reasons.map(unsupportedReasonMessageKey),
    ...warnings.map(warningMessageKey),
    ...resultReasons.map(resultReasonMessageKey).filter((k): k is string => k !== null),
  ]);

  for (const key of keys) {
    assert.ok(key in zhCN, `missing zh-CN translation for ${JSON.stringify(key)}`);
    assert.ok(key in zhTW, `missing zh-TW translation for ${JSON.stringify(key)}`);
    assert.ok(key in ja, `missing ja translation for ${JSON.stringify(key)}`);
  }
});
