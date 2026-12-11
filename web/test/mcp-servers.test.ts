import assert from "node:assert/strict";
import { test } from "node:test";
import { agentsSearch, targetProvider } from "../src/features/settings/agents/agents-tabs";
import {
  buildMcpServerPatch,
  collectHeaderInputs,
  formatStdioTarget,
  hasPatchChanges,
  isPlainHttpNonLoopback,
  mcpCheckFailed,
  mcpSignal,
  parseMcpTimeout,
  slugFromMcpName,
  validateMcpServerId,
  validateMcpUrl,
  type McpFormDraft,
  type McpServerInfo,
} from "../src/features/settings/mcp/mcp-model";

const sampleHttpServer: McpServerInfo = {
  id: "example-docs",
  name: "Example Docs",
  enabled: true,
  transport: "http",
  url: "https://mcp.example.com/v1?token=[redacted]",
  headerNames: ["Authorization", "X-Tenant"],
  envNames: [],
  agents: ["agy"],
  timeoutSecs: 45,
  createdAt: "2026-10-01T00:00:00Z",
  updatedAt: "2026-10-02T00:00:00Z",
};

const sampleStdioCloudServer: McpServerInfo = {
  id: "local-files",
  name: "Local Files",
  enabled: true,
  transport: "stdio",
  command: "npx",
  argsCount: 3,
  headerNames: [],
  envNames: ["FILES_ROOT", "API_TOKEN"],
  agents: [],
  createdAt: "2026-10-01T00:00:00Z",
  updatedAt: "2026-10-02T00:00:00Z",
};

test("MCP server id slug validation enforces format, reserved id, and uniqueness", () => {
  const taken = new Set(["existing-one"]);
  assert.equal(validateMcpServerId("", taken), "empty");
  assert.equal(validateMcpServerId("   ", taken), "empty");
  assert.equal(validateMcpServerId("MyServer", taken), "format");
  assert.equal(validateMcpServerId("-leading-dash", taken), "format");
  assert.equal(validateMcpServerId("has_underscore", taken), "format");
  assert.equal(validateMcpServerId("a".repeat(65), taken), "format");
  assert.equal(validateMcpServerId("droppen-agents", taken), "reserved");
  assert.equal(validateMcpServerId("existing-one", taken), "duplicate");
  assert.equal(validateMcpServerId("example-docs", taken), null);
  assert.equal(validateMcpServerId("0-local-mcp", taken), null);
});

test("slugFromMcpName derives valid unique slugs and avoids reserved id", () => {
  assert.equal(slugFromMcpName("Docs MCP"), "docs-mcp");
  assert.equal(slugFromMcpName("Docs MCP", new Set(["docs-mcp"])), "docs-mcp-2");
  assert.equal(slugFromMcpName("droppen-agents"), "droppen-agents-extra");
  assert.equal(slugFromMcpName("   "), "");
});

test("isPlainHttpNonLoopback warns on non-loopback http:// and allows https:// and loopback", () => {
  assert.equal(isPlainHttpNonLoopback("https://mcp.example.com/mcp"), false);
  assert.equal(isPlainHttpNonLoopback("http://localhost:8080/mcp"), false);
  assert.equal(isPlainHttpNonLoopback("http://sub.localhost:8080/mcp"), false);
  assert.equal(isPlainHttpNonLoopback("http://127.0.0.1:9000/mcp"), false);
  assert.equal(isPlainHttpNonLoopback("http://127.0.1.5:9000/mcp"), false);
  assert.equal(isPlainHttpNonLoopback("http://[::1]:9000/mcp"), false);
  assert.equal(isPlainHttpNonLoopback("http://mcp.example.com/mcp"), true);
  assert.equal(isPlainHttpNonLoopback("http://10.0.0.15:8080/mcp"), true);
  assert.equal(isPlainHttpNonLoopback("not-a-url"), false);
});

test("validateMcpUrl enforces http(s) scheme, host, and no embedded credentials", () => {
  assert.equal(validateMcpUrl(""), "empty");
  assert.equal(validateMcpUrl("ftp://example.com/mcp"), "scheme");
  assert.equal(validateMcpUrl("https://user:secret@example.com/mcp"), "userinfo");
  assert.equal(validateMcpUrl("https://mcp.example.com/has space"), "invalid");
  assert.equal(validateMcpUrl("https://mcp.example.com/mcp"), null);
  assert.equal(validateMcpUrl("http://127.0.0.1:8080/mcp"), null);
});

test("stdio args rows preserve non-empty leading/trailing spaces and commas verbatim and omit empty rows", () => {
  const localStdioWithEdgeArgs: McpServerInfo = {
    id: "verbatim-mcp",
    name: "Verbatim MCP",
    enabled: true,
    transport: "stdio",
    command: "my-mcp",
    args: [" foo ", "--include=a,b", "/path/My Docs"],
    argsCount: 3,
    headerNames: [],
    envNames: [],
    agents: [],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-02T00:00:00Z",
  };
  const draft: McpFormDraft = {
    id: localStdioWithEdgeArgs.id,
    name: localStdioWithEdgeArgs.name,
    transport: "stdio",
    agents: [],
    timeoutText: "",
    url: "",
    urlDirty: false,
    headersMode: "keep",
    headers: [],
    command: "my-mcp",
    argsMode: "replace",
    args: [
      { id: "a1", value: " foo " },
      { id: "a2", value: "--include=a,b" },
      { id: "a3", value: "/path/My Docs" },
    ],
    envMode: "keep",
    envText: "",
  };

  // Create preserves every non-empty argument verbatim (leading/trailing spaces & commas)
  assert.deepEqual(buildMcpServerPatch(draft, null).args, [
    " foo ",
    "--include=a,b",
    "/path/My Docs",
  ]);

  // Empty argument row on create is never emitted as `[""]`
  assert.equal(
    "args" in buildMcpServerPatch({ ...draft, args: [{ id: "a1", value: "" }] }, null),
    false,
  );

  // Untouched local edit detects exact equality and omits `args` without trimming/mutating
  assert.deepEqual(buildMcpServerPatch(draft, localStdioWithEdgeArgs), {});
  assert.equal(hasPatchChanges(buildMcpServerPatch(draft, localStdioWithEdgeArgs)), false);

  // Clearing all rows locally emits `args: []`
  assert.deepEqual(
    buildMcpServerPatch({ ...draft, args: [] }, localStdioWithEdgeArgs),
    { args: [] },
  );
});

test("formatStdioTarget handles explicit args and cloud argsCount-only summaries", () => {
  assert.deepEqual(
    formatStdioTarget({ command: "npx", args: ["-y", "pkg"], argsCount: 2 }),
    { text: "npx -y pkg", hiddenArgsCount: 0 },
  );
  assert.deepEqual(
    formatStdioTarget({ command: "npx", args: undefined, argsCount: 3 }),
    { text: "npx", hiddenArgsCount: 3 },
  );
  assert.deepEqual(
    formatStdioTarget({ command: "/usr/local/bin/mcp", args: [], argsCount: 0 }),
    { text: "/usr/local/bin/mcp", hiddenArgsCount: 0 },
  );
});

test("timeout validation accepts blank or integer 1..=300 only", () => {
  assert.deepEqual(parseMcpTimeout(""), { value: null, error: null });
  assert.deepEqual(parseMcpTimeout("1"), { value: 1, error: null });
  assert.deepEqual(parseMcpTimeout("300"), { value: 300, error: null });
  assert.deepEqual(parseMcpTimeout("0"), { value: null, error: "invalid" });
  assert.deepEqual(parseMcpTimeout("301"), { value: null, error: "invalid" });
  assert.deepEqual(parseMcpTimeout("15.5"), { value: null, error: "invalid" });
  assert.deepEqual(parseMcpTimeout("abc"), { value: null, error: "invalid" });
});

test("buildMcpServerPatch creates clean HTTP and stdio payloads without null credential fields", () => {
  const httpDraft: McpFormDraft = {
    id: "docs",
    name: "Docs MCP",
    transport: "http",
    agents: ["agy", "bub", "agy"],
    timeoutText: "60",
    url: "https://mcp.example.com/mcp",
    urlDirty: true,
    headersMode: "replace",
    headers: [
      { id: "1", name: "Authorization", value: "Bearer tok-123" },
      { id: "2", name: "", value: "" },
    ],
    command: "",
    argsMode: "replace",
    args: [],
    envMode: "replace",
    envText: "",
  };
  const httpBody = buildMcpServerPatch(httpDraft, null);
  assert.deepEqual(httpBody, {
    transport: "http",
    enabled: true,
    name: "Docs MCP",
    agents: ["agy", "bub"],
    timeoutSecs: 60,
    url: "https://mcp.example.com/mcp",
    headers: [{ name: "Authorization", value: "Bearer tok-123" }],
  });
  assert.equal("env" in httpBody, false);

  const stdioDraft: McpFormDraft = {
    id: "local-mcp",
    name: "",
    transport: "stdio",
    agents: [],
    timeoutText: "",
    url: "",
    urlDirty: false,
    headersMode: "replace",
    headers: [],
    command: "npx",
    argsMode: "replace",
    args: [
      { id: "a1", value: "-y" },
      { id: "a2", value: "@example/mcp" },
    ],
    envMode: "replace",
    envText: "TOKEN=secret-val",
  };
  const stdioBody = buildMcpServerPatch(stdioDraft, null);
  assert.deepEqual(stdioBody, {
    transport: "stdio",
    enabled: true,
    agents: [],
    command: "npx",
    args: ["-y", "@example/mcp"],
    env: "TOKEN=secret-val",
  });
  assert.equal("url" in stdioBody, false);
  assert.equal("headers" in stdioBody, false);
});

test("buildMcpServerPatch edit mode preserves untouched credentials and cloud-hidden args (never sends null)", () => {
  const untouchedHttpDraft: McpFormDraft = {
    id: sampleHttpServer.id,
    name: "Example Docs Renamed",
    transport: "http",
    agents: ["agy"],
    timeoutText: "45",
    url: sampleHttpServer.url!,
    urlDirty: false,
    headersMode: "keep",
    headers: [],
    command: "",
    argsMode: "keep",
    args: [],
    envMode: "keep",
    envText: "",
  };
  const nameOnlyPatch = buildMcpServerPatch(untouchedHttpDraft, sampleHttpServer);
  assert.deepEqual(nameOnlyPatch, { name: "Example Docs Renamed" });
  assert.equal("url" in nameOnlyPatch, false, "untouched masked url must be omitted");
  assert.equal("headers" in nameOnlyPatch, false, "untouched headers must be omitted");
  assert.equal("env" in nameOnlyPatch, false, "env must not appear on http patch");

  // No changes at all
  const identicalHttpDraft: McpFormDraft = { ...untouchedHttpDraft, name: sampleHttpServer.name };
  assert.equal(hasPatchChanges(buildMcpServerPatch(identicalHttpDraft, sampleHttpServer)), false);

  // Clearing timeout emits null; clearing headers emits []
  const clearHeadersAndTimeout = buildMcpServerPatch(
    { ...identicalHttpDraft, timeoutText: "", headersMode: "clear" },
    sampleHttpServer,
  );
  assert.deepEqual(clearHeadersAndTimeout, { timeoutSecs: null, headers: [] });

  // Cloud-hidden stdio args + untouched env must be omitted when editing name
  const cloudStdioDraft: McpFormDraft = {
    id: sampleStdioCloudServer.id,
    name: "Files Renamed",
    transport: "stdio",
    agents: [],
    timeoutText: "",
    url: "",
    urlDirty: false,
    headersMode: "keep",
    headers: [],
    command: "npx",
    argsMode: "keep",
    args: [],
    envMode: "keep",
    envText: "",
  };
  const cloudPatch = buildMcpServerPatch(cloudStdioDraft, sampleStdioCloudServer);
  assert.deepEqual(cloudPatch, { name: "Files Renamed" });
  assert.equal("args" in cloudPatch, false, "cloud-hidden args must not be wiped");
  assert.equal("env" in cloudPatch, false, "untouched env must be omitted");

  // Explicitly clearing env sends empty string, never null
  const clearEnvPatch = buildMcpServerPatch(
    { ...cloudStdioDraft, name: sampleStdioCloudServer.name, envMode: "clear" },
    sampleStdioCloudServer,
  );
  assert.deepEqual(clearEnvPatch, { env: "" });
});

test("replace mode with empty headers or empty/comment-only env omits the credential field instead of clearing it", () => {
  const httpReplaceEmpty: McpFormDraft = {
    id: sampleHttpServer.id,
    name: sampleHttpServer.name,
    transport: "http",
    agents: [...sampleHttpServer.agents],
    timeoutText: String(sampleHttpServer.timeoutSecs),
    url: sampleHttpServer.url!,
    urlDirty: false,
    headersMode: "replace",
    headers: [{ id: "1", name: "", value: "" }],
    command: "",
    argsMode: "keep",
    args: [],
    envMode: "keep",
    envText: "",
  };
  assert.deepEqual(buildMcpServerPatch(httpReplaceEmpty, sampleHttpServer), {});
  assert.equal(hasPatchChanges(buildMcpServerPatch(httpReplaceEmpty, sampleHttpServer)), false);

  const httpReplaceEmptyWithRename = buildMcpServerPatch(
    { ...httpReplaceEmpty, name: "Renamed Only" },
    sampleHttpServer,
  );
  assert.deepEqual(httpReplaceEmptyWithRename, { name: "Renamed Only" });
  assert.equal("headers" in httpReplaceEmptyWithRename, false);

  const stdioReplaceBase: McpFormDraft = {
    id: sampleStdioCloudServer.id,
    name: sampleStdioCloudServer.name,
    transport: "stdio",
    agents: [],
    timeoutText: "",
    url: "",
    urlDirty: false,
    headersMode: "keep",
    headers: [],
    command: sampleStdioCloudServer.command!,
    argsMode: "keep",
    args: [],
    envMode: "replace",
    envText: "",
  };
  assert.deepEqual(buildMcpServerPatch(stdioReplaceBase, sampleStdioCloudServer), {});
  assert.deepEqual(
    buildMcpServerPatch({ ...stdioReplaceBase, envText: "\uFEFF# just a comment\n   # another\n  " }, sampleStdioCloudServer),
    {},
  );
  assert.deepEqual(
    buildMcpServerPatch({ ...stdioReplaceBase, envText: "# comment\nAPI_KEY=abc" }, sampleStdioCloudServer),
    { env: "# comment\nAPI_KEY=abc" },
  );
});

test("editing cloud-hidden stdio args in replace mode with 0 or empty rows omits args; clear mode sends []", () => {
  const base: McpFormDraft = {
    id: sampleStdioCloudServer.id,
    name: sampleStdioCloudServer.name,
    transport: "stdio",
    agents: [],
    timeoutText: "",
    url: "",
    urlDirty: false,
    headersMode: "keep",
    headers: [],
    command: sampleStdioCloudServer.command!,
    argsMode: "replace",
    args: [],
    envMode: "keep",
    envText: "",
  };
  const emptyReplace = buildMcpServerPatch(base, sampleStdioCloudServer);
  assert.deepEqual(emptyReplace, {});
  assert.equal("args" in emptyReplace, false);

  const emptyRowReplace = buildMcpServerPatch(
    { ...base, args: [{ id: "a1", value: "" }] },
    sampleStdioCloudServer,
  );
  assert.deepEqual(emptyRowReplace, {});
  assert.equal("args" in emptyRowReplace, false);

  const explicitClear = buildMcpServerPatch({ ...base, argsMode: "clear" }, sampleStdioCloudServer);
  assert.deepEqual(explicitClear, { args: [] });

  const replaced = buildMcpServerPatch(
    {
      ...base,
      args: [
        { id: "a1", value: " -y " },
        { id: "a2", value: "--flag=a,b" },
      ],
    },
    sampleStdioCloudServer,
  );
  assert.deepEqual(replaced, { args: [" -y ", "--flag=a,b"] });
});

test("collectHeaderInputs rejects empty and whitespace-only header values", () => {
  assert.deepEqual(
    collectHeaderInputs([
      { id: "1", name: "Authorization", value: " Bearer x " },
      { id: "2", name: "", value: "" },
      { id: "3", name: "   ", value: "   " },
    ]),
    { headers: [{ name: "Authorization", value: "Bearer x" }], incomplete: false },
  );
  assert.equal(
    collectHeaderInputs([{ id: "1", name: "Authorization", value: "" }]).incomplete,
    true,
  );
  assert.deepEqual(
    collectHeaderInputs([{ id: "1", name: "Authorization", value: "   " }]),
    { headers: [], incomplete: true },
  );
  assert.equal(
    collectHeaderInputs([{ id: "1", name: "", value: "Bearer x" }]).incomplete,
    true,
  );
});

test("mcpSignal counts only enabled servers whose last check failed, and deep links target mcp", () => {
  const ready = { ...sampleHttpServer, lastCheck: { checkedAt: "2026-10-02T00:00:00Z", state: "ready" as const } };
  const failing = { ...sampleHttpServer, id: "broken", enabled: true, lastCheck: { checkedAt: "2026-10-02T00:00:00Z", state: "auth_error" as const } };
  const disabledFailing = { ...failing, id: "disabled-broken", enabled: false };
  assert.equal(mcpCheckFailed(ready.lastCheck), false);
  assert.equal(mcpCheckFailed(failing.lastCheck), true);
  assert.deepEqual(mcpSignal([ready, failing, disabledFailing]), { warn: 0, danger: 1 });

  assert.equal(targetProvider({ provider: "mcp" }), "mcp");
  assert.equal(targetProvider({ tab: "mcp" }), null, "legacy tab param does not accept mcp");
  assert.deepEqual(agentsSearch("mcp"), { section: "accounts", provider: "mcp" });
});
