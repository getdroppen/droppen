import type { components } from "@/api/schema";
import type { Clock } from "./datasets/common";
import type { MockServerState } from "./mock-transport";

type Server = components["schemas"]["McpServerInfo"];
type Check = components["schemas"]["McpServerCheck"];
export type McpMode = "empty" | "mixed" | "checking" | "error" | "long";

/** Synthetic list, private diagnostic responses and import candidates for the same device. */
export function createMcpData(clock: Clock, mode: McpMode) {
  const long = mode === "long";
  const checkedAt = clock.minutesAgo(3);
  const ready: Check = {
    checkedAt,
    state: "ready",
    protocolVersion: "2025-03-26",
    serverName: "example-docs-mcp",
    serverVersion: "1.2.0",
    toolCount: long ? 24 : 4,
    toolNames: long
      ? Array.from({ length: 24 }, (_, i) => `search_example_documentation_collection_${i}`)
      : ["search_docs", "read_page", "list_sections", "get_changelog"],
  };
  const failed: Check = {
    checkedAt,
    state: "auth_error",
    error: "HTTP 401 Unauthorized: bearer token expired or revoked",
  };
  const common = {
    headerNames: [],
    envNames: [],
    agents: [],
    createdAt: clock.isoOffset(-7 * 86_400_000),
    updatedAt: clock.isoOffset(-3_600_000),
  };
  const servers: Server[] = mode === "empty" ? [] : [
    {
      ...common,
      id: "example-docs",
      name: long ? "Example documentation ".padEnd(64, "A") : "Example Docs",
      transport: "http",
      enabled: true,
      url: long ? `https://example.com/${"x".repeat(2020)}` : "https://mcp.example.com/v1/mcp?tenant=[redacted]",
      headerNames: long ? ["Authorization", `X-${"Workspace".repeat(12)}`] : ["Authorization", "X-Workspace-Id"],
      timeoutSecs: 45,
      lastCheck: mode === "error" ? failed : ready,
    },
    {
      ...common,
      id: "local-repo-tools",
      name: "Local Repo Tools",
      transport: "stdio",
      enabled: true,
      command: long ? `/opt/${"example/".repeat(40)}server` : "npx",
      args: ["-y", "@example/mcp-repo-tools", "--readonly"],
      argsCount: 3,
      envNames: long ? ["REPO_API_TOKEN", "EXAMPLE_".repeat(14)] : ["REPO_API_TOKEN"],
      agents: ["claude", "codex", "agy", "bub"],
      lastCheck: mode === "error" ? undefined : failed,
    },
    {
      ...common,
      id: "archive",
      name: "Archive",
      transport: "stdio",
      enabled: false,
      command: "example-archive",
      argsCount: 2,
      agents: ["example-agent"],
      lastCheck: mode === "error" ? { checkedAt, state: "unreachable", error: "Connection refused" } : undefined,
    },
  ];
  const mcpCheckDetails = new Map<string, Check>();
  for (const server of servers) {
    if (!server.lastCheck) continue;
    mcpCheckDetails.set(server.id, server.lastCheck);
    // The server list only carries the summary, even for a failed check.
    server.lastCheck = { ...server.lastCheck };
    delete server.lastCheck.error;
  }
  const mcpImportCandidates: MockServerState["mcpImportCandidates"] = {
    sources: [
      { source: "local", status: "ok", serverCount: 3 },
      { source: "managed", status: "ok", serverCount: 1 },
    ],
    candidates: [
      {
        source: "local",
        rawName: "acme-knowledge",
        suggestedId: "acme-knowledge",
        suggestedEnabled: true,
        transport: "http",
        url: "https://mcp.acme.example/v1/mcp?workspace=[redacted]",
        headerNames: ["Authorization", "X-Org-Id"],
        envNames: [],
        alreadyExists: false,
        duplicateInOtherSource: false,
        warnings: [],
      },
      {
        source: "local",
        rawName: "synthetic-sqlite",
        suggestedId: "synthetic-sqlite",
        suggestedEnabled: true,
        transport: "stdio",
        command: "npx",
        argsCount: 2,
        headerNames: [],
        envNames: ["SQLITE_MODE"],
        alreadyExists: false,
        duplicateInOtherSource: false,
        warnings: ["stdio_exec"],
      },
      {
        source: "local",
        rawName: "example-docs",
        suggestedId: "example-docs",
        suggestedEnabled: true,
        transport: "http",
        url: "https://mcp.example.com/v1/mcp?tenant=[redacted]",
        headerNames: ["Authorization"],
        envNames: [],
        alreadyExists: mode !== "empty",
        duplicateInOtherSource: false,
        warnings: [],
      },
      {
        source: "managed",
        rawName: "legacy-sse-bridge",
        suggestedId: "legacy-sse-bridge",
        suggestedEnabled: true,
        headerNames: [],
        envNames: [],
        alreadyExists: false,
        duplicateInOtherSource: false,
        warnings: [],
        unsupportedReason: "unsupported_transport",
      },
    ],
  };
  return {
    mcpServers: { servers },
    mcpCheckDetails,
    mcpImportCandidates,
    mcpCheckDelay: mode === "checking" ? { id: "example-docs", ms: 10_000 } : undefined,
  };
}
