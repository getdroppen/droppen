/*
 * End-to-end DOM tests for Settings › Agents & accounts › MCP › Import from
 * Claude Code modal:
 * - entry button visibility (shown on ready/empty; hidden on 404/403 with zero
 *   import requests)
 * - candidate discovery display (source/transport badges, redacted URL /
 *   command + argsCount, headerNames / envNames, disabled, conflict, warnings,
 *   unsupported reason with disabled checkbox, zero secret leakage)
 * - source error banners (symlink_refused, too_large, invalid, unreadable)
 * - default pre-selection, conflict overwrite gating, custom slug id, and
 *   batch duplicate id blocking before POST
 * - import execution with runCheck toggle, per-item results (imported ready,
 *   imported disabled, skipped, failed), and immediate MCP server list refresh
 * - submit error preservation and 404 / 403 / network error graceful handling
 */
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import type { components } from "../src/api/schema.js";
import type { Transport } from "../src/lib/transport/index.js";
import { installJsdom } from "./jsdom.js";

type McpServerInfo = components["schemas"]["McpServerInfo"];
type McpImportCandidate = components["schemas"]["McpImportCandidate"];
type McpImportCandidatesResponse = components["schemas"]["McpImportCandidatesResponse"];
type McpImportRequest = components["schemas"]["McpImportRequest"];
type McpImportResponse = components["schemas"]["McpImportResponse"];

const { window, document } = installJsdom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
if (!window.HTMLElement.prototype.scrollIntoView) {
  window.HTMLElement.prototype.scrollIntoView = () => {};
}
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});
const { createRoot } = await import("react-dom/client");
const { focusManager, onlineManager, QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { AgentsSection } = await import("../src/features/settings/agents/agents-section.js");
const { mcpImportCandidatesKey } = await import("../src/features/settings/mcp/use-mcp-servers.js");

interface Sent {
  method: string;
  path: string;
  body: unknown;
}

interface MockState {
  servers: McpServerInfo[];
  listStatus?: 200 | 403 | 404;
  candidatesResponse?: McpImportCandidatesResponse;
  candidatesStatus?: number;
  candidatesError?: Record<string, unknown>;
  onCandidatesRequest?: () => { status: number; body: unknown };
  onImportRun?: (body: McpImportRequest) => { status: number; body: unknown };
}

const EXISTING_SERVER: McpServerInfo = {
  id: "example-docs",
  name: "Example Docs",
  enabled: true,
  transport: "http",
  url: "https://mcp.example.com/v1/mcp?tenant=[redacted]",
  headerNames: ["Authorization"],
  envNames: [],
  agents: [],
  createdAt: "2026-10-01T00:00:00Z",
  updatedAt: "2026-10-02T00:00:00Z",
};

const SYNTHETIC_CANDIDATES: McpImportCandidate[] = [
  {
    source: "local",
    rawName: "acme-knowledge",
    suggestedId: "acme-knowledge",
    suggestedEnabled: true,
    transport: "http",
    url: "https://mcp.acme.example/v1/mcp?key=[redacted]",
    headerNames: ["Authorization", "X-Workspace"],
    envNames: [],
    alreadyExists: false,
    duplicateInOtherSource: false,
    warnings: [],
  },
  {
    source: "local",
    rawName: "synthetic-tools",
    suggestedId: "synthetic-tools",
    suggestedEnabled: false,
    transport: "stdio",
    command: "npx",
    argsCount: 2,
    headerNames: [],
    envNames: ["TOOL_API_TOKEN"],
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
    alreadyExists: true,
    duplicateInOtherSource: false,
    warnings: [],
  },
  {
    source: "managed",
    rawName: "legacy-sse",
    suggestedId: "legacy-sse",
    suggestedEnabled: true,
    headerNames: [],
    envNames: [],
    alreadyExists: false,
    duplicateInOtherSource: false,
    warnings: [],
    unsupportedReason: "unsupported_transport",
  },
];

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function makeTransport(state: MockState, sent: Sent[]): Transport {
  const fetchFn: typeof fetch = async (input, init) => {
    const req = input instanceof Request ? input : new Request(input, init);
    const url = new URL(req.url, "http://device.test");
    const method = req.method.toUpperCase();
    let parsedBody: unknown;
    if (method !== "GET" && method !== "HEAD") {
      const text = await req.clone().text();
      if (text) {
        try {
          parsedBody = JSON.parse(text);
        } catch {
          parsedBody = text;
        }
      }
    }
    sent.push({ method, path: url.pathname, body: parsedBody });

    if (url.pathname === "/api/accounts") {
      return jsonResponse({
        defaultAccountId: null,
        defaultCodexAccountId: null,
        defaultAgyAccountId: null,
        local: {
          claude: { state: "signed_in", rest: [], isDefault: false },
          codex: { state: "unknown", rest: [], isDefault: false },
          agy: { state: "unknown", rest: [], isDefault: false },
        },
        accounts: [],
      });
    }
    if (url.pathname === "/api/stats/quota") return jsonResponse({ accounts: [], claude: null, codex: null });
    if (url.pathname === "/api/accounts/limit-events") return jsonResponse({ events: [] });
    if (url.pathname === "/api/acp/agents") return jsonResponse({ agents: [], presets: [] });
    if (url.pathname === "/api/chat-provider") return jsonResponse({ baseUrl: "", hasKey: false, model: "" });
    if (url.pathname === "/api/settings") return jsonResponse({ serverVersion: "0.2.157" });

    if (url.pathname === "/api/mcp-servers" && method === "GET") {
      if (state.listStatus === 404) return jsonResponse({ error: "not_found" }, 404);
      if (state.listStatus === 403) {
        return jsonResponse({ error: "forbidden", detail: "primary login required" }, 403);
      }
      return jsonResponse({ servers: state.servers });
    }

    if (url.pathname === "/api/mcp-servers/import/candidates" && method === "GET") {
      if (state.onCandidatesRequest) {
        const res = state.onCandidatesRequest();
        return jsonResponse(res.body, res.status);
      }
      if (state.candidatesStatus && state.candidatesStatus !== 200) {
        return jsonResponse(state.candidatesError ?? { error: "candidates_error" }, state.candidatesStatus);
      }
      return jsonResponse(
        state.candidatesResponse ?? {
          sources: [
            { source: "local", status: "ok", serverCount: 3 },
            { source: "managed", status: "ok", serverCount: 1 },
          ],
          candidates: SYNTHETIC_CANDIDATES,
        },
      );
    }

    if (url.pathname === "/api/mcp-servers/import/run" && method === "POST") {
      const body = parsedBody as McpImportRequest;
      if (state.onImportRun) {
        const res = state.onImportRun(body);
        return jsonResponse(res.body, res.status);
      }
      const results: McpImportResponse["results"] = [];
      for (const item of body.items) {
        const targetId = item.id ?? item.rawName;
        const saved: McpServerInfo = {
          id: targetId,
          name: item.rawName,
          enabled: item.rawName !== "synthetic-tools",
          transport: item.rawName === "synthetic-tools" ? "stdio" : "http",
          ...(item.rawName === "synthetic-tools"
            ? { command: "npx", argsCount: 2, headerNames: [], envNames: ["TOOL_API_TOKEN"] }
            : {
                url: "https://mcp.acme.example/v1/mcp?key=[redacted]",
                headerNames: ["Authorization", "X-Workspace"],
                envNames: [],
              }),
          agents: [],
          createdAt: "2026-10-03T00:00:00Z",
          updatedAt: "2026-10-03T00:00:00Z",
        };
        const exists = state.servers.some((s) => s.id === targetId);
        state.servers = exists
          ? state.servers.map((s) => (s.id === targetId ? saved : s))
          : [...state.servers, saved];
        results.push({
          source: item.source,
          rawName: item.rawName,
          id: targetId,
          status: "imported",
          server: saved,
          ...(body.runCheck !== false && saved.enabled
            ? {
                check: {
                  checkedAt: "2026-10-03T00:00:00Z",
                  state: "ready",
                  toolCount: 3,
                  toolNames: ["search_kb", "read_note", "list_notes"],
                },
              }
            : {}),
        });
      }
      return jsonResponse({ results });
    }

    return jsonResponse({});
  };

  return {
    fetch: fetchFn,
    socketUrl: async (path) => path,
    openSocket: () => ({
      readyState: 0,
      binaryType: "blob",
      send() {},
      close() {},
      onopen: null,
      onmessage: null,
      onclose: null,
    }),
  };
}

let mounted: { unmount: () => void; host: HTMLElement; queryClient: InstanceType<typeof QueryClient> } | null = null;

afterEach(async () => {
  if (mounted) {
    await act(async () => mounted!.unmount());
    mounted.queryClient.clear();
    mounted.host.remove();
    mounted = null;
  }
  localStorage.clear();
});

async function flush(ms = 40) {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, ms));
  });
}

async function mountMcp(state: MockState) {
  const sent: Sent[] = [];
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, makeTransport(state, sent), {
    info: constantStore({
      key: LOCAL,
      name: "studio",
      state: "online" as const,
      since: 0,
      canManage: true,
      live: "live" as const,
    }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  const rootRoute = router.createRootRoute({ component: () => React.createElement(router.Outlet) });
  const settingsRoute = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "settings",
    component: () => React.createElement(AgentsSection),
  });
  const r = router.createRouter({
    routeTree: rootRoute.addChildren([settingsRoute]),
    history: router.createMemoryHistory({ initialEntries: ["/settings?section=accounts"] }),
  });
  await r.load();

  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  await act(async () => {
    root.render(
      React.createElement(
        QueryClientProvider,
        { client: queryClient },
        React.createElement(
          MachineProvider,
          { machine: LOCAL },
          React.createElement(router.RouterProvider, { router: r }),
        ),
      ),
    );
  });
  await flush(80);

  mounted = { unmount: () => root.unmount(), host, queryClient };
  return { host, sent, queryClient };
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new window.Event("input", { bubbles: true }));
  input.dispatchEvent(new window.Event("change", { bubbles: true }));
}

async function click(el: Element | null) {
  assert.ok(el, "expected element to click");
  await act(async () => {
    (el as HTMLElement).click();
  });
  await flush(50);
}

test("import entry button is hidden on 404 and 403 list states and sends zero import requests", async () => {
  for (const listStatus of [404, 403] as const) {
    const { sent } = await mountMcp({ servers: [], listStatus });
    assert.equal(document.querySelector("[data-mcp-import]"), null);
    assert.equal(
      sent.filter((r) => r.path.includes("/import/")).length,
      0,
      `must not call import routes when list returned ${listStatus}`,
    );
    act(() => mounted!.unmount());
    mounted!.queryClient.clear();
    mounted!.host.remove();
    mounted = null;
  }
});

test("candidate modal renders secret-free metadata, source errors, conflict overwrite gating, and batch duplicate id blocking", async () => {
  const { sent } = await mountMcp({
    servers: [EXISTING_SERVER],
    candidatesResponse: {
      sources: [
        { source: "local", status: "ok", serverCount: 3 },
        { source: "managed", status: "symlink_refused", serverCount: 0 },
      ],
      candidates: SYNTHETIC_CANDIDATES,
    },
  });

  await click(document.querySelector("[data-mcp-import]"));

  // Source error banner is localized and does not expose filesystem paths
  const sourceErr = document.querySelector('[data-mcp-import-source-error="managed"]');
  assert.ok(sourceErr);
  assert.match(sourceErr.textContent ?? "", /symbolic link/i);
  assert.ok(!(sourceErr.textContent ?? "").includes("/Users/"));

  // Candidate display: metadata, tags, disabled/conflict/unsupported indicators
  const knowledgeRow = document.querySelector('[data-mcp-import-candidate="acme-knowledge"]');
  assert.ok(knowledgeRow);
  assert.match(knowledgeRow.textContent ?? "", /Authorization/);
  assert.match(knowledgeRow.textContent ?? "", /X-Workspace/);
  assert.match(knowledgeRow.textContent ?? "", /key=\[redacted\]/);

  const stdioRow = document.querySelector('[data-mcp-import-candidate="synthetic-tools"]');
  assert.ok(stdioRow);
  assert.match(stdioRow.textContent ?? "", /\+2 args/);
  assert.match(stdioRow.textContent ?? "", /TOOL_API_TOKEN/);
  assert.match(stdioRow.textContent ?? "", /disabled in Claude Code/i);

  // Unsupported candidate has disabled checkbox and localized reason
  const unsupportedRow = document.querySelector('[data-mcp-import-candidate="legacy-sse"]');
  assert.ok(unsupportedRow);
  assert.ok(unsupportedRow.querySelector('[data-mcp-import-unsupported-reason="unsupported_transport"]'));
  const unsupportedCheckbox = unsupportedRow.querySelector('[data-mcp-import-check="legacy-sse"]');
  assert.equal(unsupportedCheckbox?.getAttribute("aria-disabled") ?? (unsupportedCheckbox as HTMLButtonElement | null)?.disabled ? true : false, true);

  // Existing candidate is NOT pre-selected
  const conflictCheck = document.querySelector('[data-mcp-import-check="example-docs"]');
  assert.equal(conflictCheck?.getAttribute("aria-checked"), "false");

  // Checking existing candidate disables submit until overwrite is explicitly confirmed
  await click(conflictCheck);
  const submitBtn = document.querySelector("[data-mcp-import-submit]") as HTMLButtonElement;
  assert.equal(submitBtn.disabled, true);
  assert.ok(document.querySelector('[data-mcp-import-overwrite="example-docs"]'));

  // Confirming overwrite re-enables submit
  await click(document.querySelector('[data-mcp-import-overwrite="example-docs"]'));
  assert.equal(submitBtn.disabled, false);

  // Editing target id of acme-knowledge to collide with synthetic-tools blocks submit before POST
  const idInput = document.querySelector('[data-mcp-import-id="acme-knowledge"]') as HTMLInputElement;
  assert.ok(idInput);
  await act(async () => {
    setInputValue(idInput, "synthetic-tools");
  });
  await flush(20);
  assert.equal(submitBtn.disabled, true);
  assert.match(knowledgeRow.textContent ?? "", /duplicate target id in this batch/i);

  // Zero POST /import/run requests were fired while invalid
  assert.equal(sent.filter((r) => r.path === "/api/mcp-servers/import/run").length, 0);
});

test("submitting import posts secret-free selectors, renders per-item results, and refreshes MCP list", async () => {
  const mockState: MockState = {
    servers: [EXISTING_SERVER],
    onImportRun: () => {
      const savedKnowledge: McpServerInfo = {
        id: "kb-custom",
        name: "acme-knowledge",
        enabled: true,
        transport: "http",
        url: "https://mcp.acme.example/v1/mcp?key=[redacted]",
        headerNames: ["Authorization", "X-Workspace"],
        envNames: [],
        agents: [],
        lastCheck: {
          checkedAt: "2026-10-03T00:00:00Z",
          state: "ready",
          toolCount: 2,
          toolNames: ["search_kb", "read_note"],
        },
        createdAt: "2026-10-03T00:00:00Z",
        updatedAt: "2026-10-03T00:00:00Z",
      };
      const savedDisabled: McpServerInfo = {
        id: "synthetic-tools",
        name: "synthetic-tools",
        enabled: false,
        transport: "stdio",
        command: "npx",
        argsCount: 2,
        headerNames: [],
        envNames: ["TOOL_API_TOKEN"],
        agents: [],
        createdAt: "2026-10-03T00:00:00Z",
        updatedAt: "2026-10-03T00:00:00Z",
      };
      mockState.servers = [EXISTING_SERVER, savedKnowledge, savedDisabled];
      return {
        status: 200,
        body: {
          results: [
            {
              source: "local",
              rawName: "acme-knowledge",
              id: "kb-custom",
              status: "imported",
              server: savedKnowledge,
              check: savedKnowledge.lastCheck,
            },
            {
              source: "local",
              rawName: "synthetic-tools",
              id: "synthetic-tools",
              status: "imported",
              server: savedDisabled,
            },
            {
              source: "local",
              rawName: "example-docs",
              id: "example-docs",
              status: "skipped",
              reason: "already_exists",
            },
            {
              source: "managed",
              rawName: "missing-srv",
              id: "missing-srv",
              status: "failed",
              reason: "limit_reached",
            },
          ],
        } satisfies McpImportResponse,
      };
    },
  };
  const { sent } = await mountMcp(mockState);

  await click(document.querySelector("[data-mcp-import]"));

  // Customize acme-knowledge target id to kb-custom
  const idInput = document.querySelector('[data-mcp-import-id="acme-knowledge"]') as HTMLInputElement;
  await act(async () => {
    setInputValue(idInput, "kb-custom");
  });
  await flush(20);

  // Submit import
  await click(document.querySelector("[data-mcp-import-submit]"));

  const post = sent.find((r) => r.method === "POST" && r.path === "/api/mcp-servers/import/run");
  assert.ok(post, "expected POST /api/mcp-servers/import/run");
  assert.deepEqual(post.body, {
    runCheck: true,
    items: [
      { source: "local", rawName: "acme-knowledge", id: "kb-custom" },
      { source: "local", rawName: "synthetic-tools" },
    ],
  });

  // Per-item results summary renders imported (ready + disabled), skipped, and failed
  const resultsEl = document.querySelector("[data-mcp-import-results]");
  assert.ok(resultsEl);
  assert.match(resultsEl.textContent ?? "", /2 imported/i);
  assert.match(resultsEl.textContent ?? "", /1 skipped/i);
  assert.match(resultsEl.textContent ?? "", /1 failed/i);
  assert.match(resultsEl.textContent ?? "", /ready · 2 tools/i);
  assert.match(resultsEl.textContent ?? "", /connection test was skipped/i);
  assert.match(resultsEl.textContent ?? "", /already exists/i);
  assert.match(resultsEl.textContent ?? "", /Maximum number of extra MCP servers reached/i);

  // List query was refreshed (GET /api/mcp-servers called again) and new server appears in panel
  assert.ok(
    sent.filter((r) => r.method === "GET" && r.path === "/api/mcp-servers").length >= 2,
    "expected MCP servers list to refresh after import",
  );
  await click(document.querySelector("[data-mcp-import-done]"));
  assert.ok(document.querySelector('[data-mcp-server="kb-custom"]'));
});

test("submit error shows clear message and preserves user selections and custom ids", async () => {
  await mountMcp({
    servers: [EXISTING_SERVER],
    onImportRun: () => ({ status: 500, body: { error: "disk_full", detail: "temporary write failure" } }),
  });

  await click(document.querySelector("[data-mcp-import]"));
  const idInput = document.querySelector('[data-mcp-import-id="acme-knowledge"]') as HTMLInputElement;
  await act(async () => {
    setInputValue(idInput, "preserved-id");
  });
  await flush(20);

  await click(document.querySelector("[data-mcp-import-submit]"));

  const errEl = document.querySelector("[data-mcp-import-submit-error]");
  assert.ok(errEl);
  assert.match(errEl.textContent ?? "", /temporary write failure|disk_full/i);
  // Selection and custom id are preserved
  const stillInput = document.querySelector('[data-mcp-import-id="acme-knowledge"]') as HTMLInputElement;
  assert.equal(stillInput.value, "preserved-id");
});

test("candidates 404, 403, empty state, and retryable error degrade gracefully", async () => {
  // 404 unsupported import route on older server
  await mountMcp({ servers: [], candidatesStatus: 404 });
  await click(document.querySelector("[data-mcp-import]"));
  assert.ok(document.querySelector("[data-mcp-import-unsupported]"));
  assert.match(document.querySelector("[data-mcp-import-unsupported]")!.textContent ?? "", /Update Droppen/i);

  act(() => mounted!.unmount());
  mounted!.queryClient.clear();
  mounted!.host.remove();
  mounted = null;

  // 403 primary credential required
  await mountMcp({
    servers: [],
    candidatesStatus: 403,
    candidatesError: { error: "primary_credential_required", hint: "primary credential required" },
  });
  await click(document.querySelector("[data-mcp-import]"));
  assert.ok(document.querySelector("[data-mcp-import-forbidden]"));
  assert.match(document.querySelector("[data-mcp-import-forbidden]")!.textContent ?? "", /primary credential required/i);

  act(() => mounted!.unmount());
  mounted!.queryClient.clear();
  mounted!.host.remove();
  mounted = null;

  // 500 error followed by retry -> empty candidates state
  let attempts = 0;
  await mountMcp({
    servers: [],
    onCandidatesRequest: () => {
      attempts += 1;
      if (attempts === 1) {
        return { status: 500, body: { error: "scan_failed", detail: "transient error" } };
      }
      return {
        status: 200,
        body: {
          sources: [
            { source: "local", status: "missing", serverCount: 0 },
            { source: "managed", status: "missing", serverCount: 0 },
          ],
          candidates: [],
        },
      };
    },
  });
  await click(document.querySelector("[data-mcp-import]"));
  assert.ok(document.querySelector("[data-mcp-import-error]"));
  await click(document.querySelector("[data-mcp-import-retry]"));
  assert.ok(document.querySelector("[data-mcp-import-empty]"));
  assert.equal(attempts, 2);
});

test("explicit overwrite toggle, runCheck=false toggle, and failed check error display work end-to-end", async () => {
  const { sent } = await mountMcp({
    servers: [EXISTING_SERVER],
    onImportRun: (body) => ({
      status: 200,
      body: {
        results: body.items.map((item) => ({
          source: item.source,
          rawName: item.rawName,
          id: item.id ?? item.rawName,
          status: "imported" as const,
          server: {
            ...EXISTING_SERVER,
            id: item.id ?? item.rawName,
            name: item.rawName,
          },
          ...(item.rawName === "example-docs"
            ? {
                check: {
                  checkedAt: "2026-10-03T00:00:00Z",
                  state: "auth_error" as const,
                  error: "HTTP 401 Unauthorized: token redacted",
                },
              }
            : {}),
        })),
      },
    }),
  });

  await click(document.querySelector("[data-mcp-import]"));
  // Uncheck synthetic-tools, check example-docs and explicitly confirm overwrite
  await click(document.querySelector('[data-mcp-import-check="synthetic-tools"]'));
  await click(document.querySelector('[data-mcp-import-check="example-docs"]'));
  await click(document.querySelector('[data-mcp-import-overwrite="example-docs"]'));
  // Uncheck runCheck
  await click(document.querySelector("[data-mcp-import-run-check]"));

  await click(document.querySelector("[data-mcp-import-submit]"));

  const post = sent.find((r) => r.method === "POST" && r.path === "/api/mcp-servers/import/run");
  assert.ok(post);
  assert.deepEqual(post.body, {
    runCheck: false,
    items: [
      { source: "local", rawName: "acme-knowledge" },
      { source: "local", rawName: "example-docs", overwrite: true },
    ],
  });
  const resultsEl = document.querySelector("[data-mcp-import-results]");
  assert.ok(resultsEl);
  assert.match(resultsEl.textContent ?? "", /authentication error/i);
  assert.match(resultsEl.textContent ?? "", /HTTP 401 Unauthorized: token redacted/);
});

test("window refocus, reconnect, and background refetch never reset user selections, custom ids, or submit errors", async () => {
  const { sent, queryClient } = await mountMcp({
    servers: [EXISTING_SERVER],
    onImportRun: () => ({ status: 500, body: { error: "disk_full", hint: "temporary write failure" } }),
  });

  await click(document.querySelector("[data-mcp-import]"));
  const initialCandidateGets = sent.filter((r) => r.path === "/api/mcp-servers/import/candidates").length;
  assert.equal(initialCandidateGets, 1);

  // User unticks synthetic-tools, customizes acme-knowledge id, and triggers a submit error
  await click(document.querySelector('[data-mcp-import-check="synthetic-tools"]'));
  assert.equal(
    document.querySelector('[data-mcp-import-check="synthetic-tools"]')?.getAttribute("aria-checked"),
    "false",
  );
  const idInput = document.querySelector('[data-mcp-import-id="acme-knowledge"]') as HTMLInputElement;
  await act(async () => {
    setInputValue(idInput, "kept-after-refocus");
  });
  await flush(20);
  await click(document.querySelector("[data-mcp-import-submit]"));
  assert.ok(document.querySelector("[data-mcp-import-submit-error]"));

  try {
    // Switching windows/tabs and reconnecting must NOT refetch or wipe edits
    await act(async () => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
      onlineManager.setOnline(false);
      onlineManager.setOnline(true);
    });
    await flush(60);

    assert.equal(
      sent.filter((r) => r.path === "/api/mcp-servers/import/candidates").length,
      1,
      "focus/reconnect must not trigger background candidate refetch",
    );

    // Even an explicit background query invalidation must NOT reset draft rows or submit error
    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: mcpImportCandidatesKey(LOCAL) });
    });
    await flush(60);
    assert.ok(
      sent.filter((r) => r.path === "/api/mcp-servers/import/candidates").length >= 2,
      "invalidation triggered background refetch",
    );

    assert.equal(
      document.querySelector('[data-mcp-import-check="synthetic-tools"]')?.getAttribute("aria-checked"),
      "false",
      "unticked server must remain unticked after background refetch",
    );
    assert.equal(
      (document.querySelector('[data-mcp-import-id="acme-knowledge"]') as HTMLInputElement).value,
      "kept-after-refocus",
      "custom id must remain intact after background refetch",
    );
    assert.ok(
      document.querySelector("[data-mcp-import-submit-error]"),
      "submit error must remain visible after background refetch",
    );

    // Explicit Refresh button DOES reset rows cleanly
    await click(document.querySelector("[data-mcp-import-refresh]"));
    assert.equal(
      document.querySelector('[data-mcp-import-check="synthetic-tools"]')?.getAttribute("aria-checked"),
      "true",
    );
    assert.equal(
      (document.querySelector('[data-mcp-import-id="acme-knowledge"]') as HTMLInputElement).value,
      "acme-knowledge",
    );
    assert.equal(document.querySelector("[data-mcp-import-submit-error]"), null);
  } finally {
    focusManager.setFocused(undefined);
    onlineManager.setOnline(true);
  }
});

test("already-exists badge tracks live target id conflicts and renaming resets overwrite confirmation", async () => {
  const secondExisting: McpServerInfo = {
    ...EXISTING_SERVER,
    id: "second-existing",
    name: "Second Existing",
  };
  await mountMcp({ servers: [EXISTING_SERVER, secondExisting] });

  await click(document.querySelector("[data-mcp-import]"));
  const docsRow = document.querySelector('[data-mcp-import-candidate="example-docs"]')!;
  const kbRow = document.querySelector('[data-mcp-import-candidate="acme-knowledge"]')!;
  const submitBtn = document.querySelector("[data-mcp-import-submit]") as HTMLButtonElement;

  // Initially example-docs shows "already exists", acme-knowledge does not
  assert.match(docsRow.textContent ?? "", /already exists/i);
  assert.doesNotMatch(kbRow.textContent ?? "", /already exists/i);

  // Check example-docs, confirm overwrite, then rename to another existing server id -> overwrite must reset!
  await click(document.querySelector('[data-mcp-import-check="example-docs"]'));
  assert.equal(submitBtn.disabled, true);
  await click(document.querySelector('[data-mcp-import-overwrite="example-docs"]'));
  assert.equal(
    document.querySelector('[data-mcp-import-overwrite="example-docs"]')?.getAttribute("aria-checked"),
    "true",
  );
  assert.equal(submitBtn.disabled, false);

  const docsIdInput = document.querySelector('[data-mcp-import-id="example-docs"]') as HTMLInputElement;
  await act(async () => {
    setInputValue(docsIdInput, "second-existing");
  });
  await flush(20);
  assert.equal(
    document.querySelector('[data-mcp-import-overwrite="example-docs"]')?.getAttribute("aria-checked"),
    "false",
    "renaming target id must reset overwrite checkbox",
  );
  assert.equal(submitBtn.disabled, true, "must require fresh overwrite confirmation for the new target id");
  assert.match(docsRow.textContent ?? "", /already exists/i);

  // Renaming example-docs to a free slug clears the "already exists" badge and re-enables submit
  await act(async () => {
    setInputValue(docsIdInput, "example-docs-copy");
  });
  await flush(20);
  assert.doesNotMatch(docsRow.textContent ?? "", /already exists/i);
  assert.equal(document.querySelector('[data-mcp-import-overwrite="example-docs"]'), null);
  assert.equal(submitBtn.disabled, false);

  // Renaming a new candidate (acme-knowledge) onto an existing server id shows badge, requires overwrite, and blocks submit
  const kbIdInput = document.querySelector('[data-mcp-import-id="acme-knowledge"]') as HTMLInputElement;
  await act(async () => {
    setInputValue(kbIdInput, "example-docs");
  });
  await flush(20);
  assert.match(kbRow.textContent ?? "", /already exists/i);
  assert.ok(document.querySelector('[data-mcp-import-overwrite="acme-knowledge"]'));
  assert.equal(submitBtn.disabled, true);

  await click(document.querySelector('[data-mcp-import-overwrite="acme-knowledge"]'));
  assert.equal(submitBtn.disabled, false);
});


