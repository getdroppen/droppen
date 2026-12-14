/*
 * Tests for MCP settings agent scope checkboxes, badges, legacy custom ACP id
 * collision handling, and localized scope copy across all four shipped locales.
 */
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import type { components } from "../src/api/schema.js";
import {
  BUILTIN_MCP_AGENTS,
  formatMcpAgentLabel,
  resolveMcpAgentMap,
  resolveMcpAgentOptions,
} from "../src/features/settings/mcp/mcp-model.js";
import { ja } from "../src/i18n/ja.js";
import { zhCN } from "../src/i18n/zh-CN.js";
import { zhTW } from "../src/i18n/zh-TW.js";
import type { Transport } from "../src/lib/transport/index.js";
import { installJsdom } from "./jsdom.js";

type McpServerInfo = components["schemas"]["McpServerInfo"];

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
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { McpServersSection } = await import("../src/features/settings/mcp/mcp-servers-section.js");

interface Sent {
  method: string;
  path: string;
  body: unknown;
}

interface AcpAgentFixture {
  id: string;
  name: string;
}

interface MockState {
  servers: McpServerInfo[];
  acpAgents?: AcpAgentFixture[];
  acpFetch?: () => Promise<Response>;
}

function makeTransport(sent: Sent[], state: MockState): Transport {
  const acpAgents = state.acpAgents ?? [{ id: "bub", name: "Bub" }];
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body =
        request.method === "GET" || request.method === "DELETE"
          ? null
          : await request.json().catch(() => null);
      sent.push({ method: request.method, path: url.pathname, body });

      if (url.pathname === "/api/accounts") {
        return Response.json({
          defaultAccountId: null,
          defaultCodexAccountId: null,
          defaultAgyAccountId: null,
          accounts: [],
          local: {
            claude: { state: "signed_in", rest: [], isDefault: false },
            codex: { state: "signed_in", rest: [], isDefault: false },
            agy: { state: "unknown", rest: [], isDefault: false },
          },
        });
      }
      if (url.pathname === "/api/settings") {
        return Response.json({ serverVersion: "0.2.156" });
      }
      if (url.pathname === "/api/stats/quota") {
        return Response.json({ accounts: [], claude: null, codex: null });
      }
      if (url.pathname === "/api/accounts/limit-events") {
        return Response.json({ events: [] });
      }
      if (url.pathname === "/api/acp/agents") {
        if (state.acpFetch) return state.acpFetch();
        return Response.json({
          agents: acpAgents.map((a) => ({
            id: a.id,
            name: a.name,
            command: a.id,
            args: ["--acp"],
            envNames: [],
          })),
          presets: [],
        });
      }
      if (url.pathname === "/api/chat-provider") {
        return Response.json({ baseUrl: "", hasKey: false, model: "" });
      }
      if (url.pathname === "/api/mcp-servers" && request.method === "GET") {
        return Response.json({ servers: state.servers });
      }
      const match = /^\/api\/mcp-servers\/([^/]+)$/.exec(url.pathname);
      if (match && request.method === "PUT") {
        const id = decodeURIComponent(match[1]!);
        const patch = (body ?? {}) as Record<string, unknown>;
        const existing = state.servers.find((s) => s.id === id);
        const transport = (patch.transport as "http" | "stdio" | undefined) ?? existing?.transport ?? "http";
        const saved: McpServerInfo = {
          id,
          name: typeof patch.name === "string" ? patch.name || id : (existing?.name ?? id),
          enabled: typeof patch.enabled === "boolean" ? patch.enabled : (existing?.enabled ?? true),
          transport,
          agents: Array.isArray(patch.agents) ? (patch.agents as string[]) : (existing?.agents ?? []),
          headerNames: existing?.headerNames ?? [],
          envNames: existing?.envNames ?? [],
          ...(transport === "http" ? { url: (patch.url as string | undefined) ?? existing?.url ?? "" } : {}),
          ...(transport === "stdio"
            ? {
                command: (patch.command as string | undefined) ?? existing?.command ?? "",
                argsCount: existing?.argsCount ?? 0,
              }
            : {}),
          createdAt: existing?.createdAt ?? "2026-10-02T12:00:00Z",
          updatedAt: "2026-10-02T12:10:00Z",
        };
        state.servers = existing
          ? state.servers.map((s) => (s.id === id ? saved : s))
          : [...state.servers, saved].sort((a, b) => a.id.localeCompare(b.id));
        return Response.json(saved);
      }
      return Response.json({ error: "not_found" }, { status: 404 });
    },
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

let root: ReturnType<typeof createRoot> | null = null;
const container = document.body.appendChild(document.createElement("div"));

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  localStorage.clear();
});

async function mount(sent: Sent[], state: MockState) {
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, makeTransport(sent, state), {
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
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const settings = router.createRoute({
    getParentRoute: () => rootRoute,
    path: "settings",
    component: () => <McpServersSection />,
  });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([settings]),
    history: router.createMemoryHistory({ initialEntries: ["/settings?section=mcp"] }),
  });
  await routes.load();
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <QueryClientProvider client={queries}>
        <MachineProvider machine={LOCAL}>
          <router.RouterProvider router={routes} />
        </MachineProvider>
      </QueryClientProvider>,
    );
  });
}

function $<T extends Element = HTMLElement>(selector: string): T | null {
  return document.querySelector<T>(selector);
}

async function until(label: string, cond: () => boolean, timeoutMs = 4000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (cond()) return;
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
  assert.fail(`timed out waiting for: ${label}`);
}

async function click(el: Element | null) {
  assert.ok(el, "click target must exist");
  await act(async () => {
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });
}

async function setInputValue(input: HTMLInputElement | null, value: string) {
  assert.ok(input, "input must exist");
  const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(input, value);
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
    input.dispatchEvent(new window.Event("change", { bubbles: true }));
  });
}

async function openAction(id: string, action: "edit" | "delete") {
  const menu = $<HTMLElement>(`[data-mcp-menu="${id}"]`)!;
  menu.focus();
  await act(async () => {
    menu.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
  });
  const item = `[data-mcp-${action}="${id}"]`;
  await until(`${action} menu item`, () => Boolean($(item)));
  await click($(item));
}

function disclosure(id: string) {
  return $(`[data-mcp-server="${id}"] [data-list-summary] button[aria-controls]`)!;
}

test("resolveMcpAgentOptions exposes built-in agents in order and marks colliding legacy custom ACP ids", () => {
  assert.deepEqual(
    BUILTIN_MCP_AGENTS.map((a) => a.id),
    ["claude", "codex", "agy"],
  );

  const normal = resolveMcpAgentOptions([{ id: "bub", name: "Bub" }], ["extra-agent"]);
  assert.deepEqual(normal, [
    { id: "claude", name: "Claude Code", legacyCustomAcp: false },
    { id: "codex", name: "Codex", legacyCustomAcp: false },
    { id: "agy", name: "Antigravity", legacyCustomAcp: false },
    { id: "bub", name: "Bub", legacyCustomAcp: false },
    { id: "extra-agent", name: "extra-agent", legacyCustomAcp: false },
  ]);

  const colliding = resolveMcpAgentOptions([
    { id: "claude", name: "Legacy Claude ACP" },
    { id: "codex", name: "codex" },
    { id: "bub", name: "Bub" },
  ]);
  assert.deepEqual(colliding, [
    { id: "claude", name: "Legacy Claude ACP", legacyCustomAcp: true },
    { id: "codex", name: "codex", legacyCustomAcp: true },
    { id: "agy", name: "Antigravity", legacyCustomAcp: false },
    { id: "bub", name: "Bub", legacyCustomAcp: false },
  ]);

  const map = resolveMcpAgentMap([
    { id: "claude", name: "Legacy Claude ACP" },
    { id: "codex", name: "codex" },
    { id: "bub", name: "Bub" },
  ]);
  assert.equal(formatMcpAgentLabel("claude", map, "custom ACP"), "Legacy Claude ACP (claude · custom ACP)");
  assert.equal(formatMcpAgentLabel("codex", map, "custom ACP"), "codex (custom ACP)");
  assert.equal(formatMcpAgentLabel("agy", map, "custom ACP"), "Antigravity");
  assert.equal(formatMcpAgentLabel("bub", map, "custom ACP"), "Bub");
  assert.equal(formatMcpAgentLabel("unknown-id", map, "custom ACP"), "unknown-id");
});

test("add modal lists Claude Code and Codex checkboxes and saves selected agent scopes", async () => {
  const sent: Sent[] = [];
  await mount(sent, { servers: [] });
  await until("empty MCP panel", () => Boolean($("[data-mcp-empty]")));

  await click($("[data-mcp-add]"));
  await until("add modal with agent options", () => Boolean($('[data-mcp-agent-option="bub"]')));

  const optionIds = [...document.querySelectorAll("[data-mcp-agent-option]")].map((el) =>
    el.getAttribute("data-mcp-agent-option"),
  );
  assert.deepEqual(optionIds, ["claude", "codex", "agy", "bub"]);

  const modalText = $('[data-mcp-modal="add"]')!.textContent!;
  assert.match(modalText, /All sessions/);
  assert.match(modalText, /Claude Code/);
  assert.match(modalText, /Codex/);
  assert.match(modalText, /Antigravity/);
  assert.match(modalText, /Bub/);
  assert.match(
    $("[data-mcp-agent-scope-hint]")!.textContent!,
    /Leave all specific agents unchecked to attach to all sessions\./,
  );
  assert.equal($("[data-mcp-legacy-acp-hint]"), null);
  assert.equal($("[data-mcp-agent-all]")!.getAttribute("aria-checked"), "true");

  // Save with Claude Code selected
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Claude Docs");
  await setInputValue($<HTMLInputElement>("[data-mcp-url-input]"), "https://claude-docs.example.com/mcp");
  await click($('[data-mcp-agent-option="claude"]'));
  assert.equal($("[data-mcp-agent-all]")!.getAttribute("aria-checked"), "false");
  assert.equal($('[data-mcp-agent-option="claude"]')!.getAttribute("aria-checked"), "true");

  await click($("[data-mcp-submit]"));
  await until("claude-docs row", () => Boolean($('[data-mcp-server="claude-docs"]')));

  const claudePut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/claude-docs");
  assert.deepEqual((claudePut?.body as Record<string, unknown>).agents, ["claude"]);

  await click(disclosure("claude-docs"));
  assert.match($('[data-mcp-server="claude-docs"]')!.textContent!, /Claude Code/);

  // Save a second server with Codex selected
  await click($("[data-mcp-add]"));
  await until("second add modal", () => Boolean($('[data-mcp-modal="add"]')));
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Codex Tools");
  await setInputValue($<HTMLInputElement>("[data-mcp-url-input]"), "https://codex-tools.example.com/mcp");
  await click($('[data-mcp-agent-option="codex"]'));
  await click($("[data-mcp-submit]"));
  await until("codex-tools row", () => Boolean($('[data-mcp-server="codex-tools"]')));

  const codexPut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/codex-tools");
  assert.deepEqual((codexPut?.body as Record<string, unknown>).agents, ["codex"]);

  await click(disclosure("codex-tools"));
  assert.match($('[data-mcp-server="codex-tools"]')!.textContent!, /Codex/);
});

test("unchecking specific agents reverts to all sessions and saves an empty agents array", async () => {
  const sent: Sent[] = [];
  const server: McpServerInfo = {
    id: "scoped-docs",
    name: "Scoped Docs",
    enabled: true,
    transport: "http",
    url: "https://scoped.example.com/mcp",
    headerNames: [],
    envNames: [],
    agents: ["claude", "codex"],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-02T00:00:00Z",
  };
  await mount(sent, { servers: [server] });
  await until("scoped-docs row", () => Boolean($('[data-mcp-server="scoped-docs"]')));

  await openAction("scoped-docs", "edit");
  await until("edit modal", () => Boolean($('[data-mcp-modal="edit"]')));

  assert.equal($("[data-mcp-agent-all]")!.getAttribute("aria-checked"), "false");
  assert.equal($('[data-mcp-agent-option="claude"]')!.getAttribute("aria-checked"), "true");
  assert.equal($('[data-mcp-agent-option="codex"]')!.getAttribute("aria-checked"), "true");

  // Uncheck both -> All sessions automatically re-checks
  await click($('[data-mcp-agent-option="claude"]'));
  await click($('[data-mcp-agent-option="codex"]'));
  assert.equal($("[data-mcp-agent-all]")!.getAttribute("aria-checked"), "true");

  await click($("[data-mcp-submit]"));
  await until("edit modal closed", () => !$('[data-mcp-modal="edit"]'));

  const editPut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/scoped-docs");
  assert.deepEqual(editPut?.body, { agents: [] });

  await click(disclosure("scoped-docs"));
  assert.match($('[data-mcp-server="scoped-docs"]')!.textContent!, /all sessions/);
});

test("legacy custom ACP agents with built-in ids render without duplicate checkboxes and are clearly distinguished", async () => {
  const sent: Sent[] = [];
  const server: McpServerInfo = {
    id: "legacy-scoped",
    name: "Legacy Scoped",
    enabled: true,
    transport: "http",
    url: "https://legacy.example.com/mcp",
    headerNames: [],
    envNames: [],
    agents: ["claude", "codex", "agy"],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-02T00:00:00Z",
  };
  await mount(sent, {
    servers: [server],
    acpAgents: [
      { id: "claude", name: "Claude Bridge" },
      { id: "codex", name: "codex" },
      { id: "bub", name: "Bub" },
    ],
  });
  await until("legacy-scoped row", () => Boolean($('[data-mcp-server="legacy-scoped"]')));
  await until("legacy ACP agents loaded", () => sent.some((s) => s.path === "/api/acp/agents"));

  // Expanded row distinguishes colliding legacy custom ACP agents from native built-ins
  await click(disclosure("legacy-scoped"));
  await until("legacy custom ACP badge rendered", () =>
    /Claude Bridge \(claude · custom ACP\)/.test($('[data-mcp-server="legacy-scoped"]')!.textContent ?? ""),
  );
  const rowText = $('[data-mcp-server="legacy-scoped"]')!.textContent!;
  assert.match(rowText, /Claude Bridge \(claude · custom ACP\)/);
  assert.match(rowText, /codex \(custom ACP\)/);
  assert.match(rowText, /Antigravity/);

  // Open edit modal: zero duplicate checkboxes, colliding entries carry custom ACP tag & hint
  await openAction("legacy-scoped", "edit");
  await until("edit modal", () => Boolean($('[data-mcp-modal="edit"]')));

  const claudeBoxes = document.querySelectorAll('[data-mcp-agent-option="claude"]');
  const codexBoxes = document.querySelectorAll('[data-mcp-agent-option="codex"]');
  const agyBoxes = document.querySelectorAll('[data-mcp-agent-option="agy"]');
  assert.equal(claudeBoxes.length, 1, "must not duplicate claude checkbox");
  assert.equal(codexBoxes.length, 1, "must not duplicate codex checkbox");
  assert.equal(agyBoxes.length, 1, "must not duplicate agy checkbox");

  assert.equal(claudeBoxes[0]!.getAttribute("data-mcp-legacy-acp"), "true");
  assert.equal(codexBoxes[0]!.getAttribute("data-mcp-legacy-acp"), "true");
  assert.equal(agyBoxes[0]!.getAttribute("data-mcp-legacy-acp"), null);

  assert.match(claudeBoxes[0]!.closest("label")!.textContent!, /Claude Bridge \(claude · custom ACP\)/);
  assert.match(codexBoxes[0]!.closest("label")!.textContent!, /codex \(custom ACP\)/);
  assert.doesNotMatch(agyBoxes[0]!.closest("label")!.textContent!, /custom ACP/);

  const legacyHint = $("[data-mcp-legacy-acp-hint]");
  assert.ok(legacyHint, "explains legacy custom ACP id precedence");
  assert.match(legacyHint!.textContent!, /claude, codex/);
  assert.doesNotMatch(
    legacyHint!.textContent!,
    /leave all specific agents unchecked/i,
    "must not repeat the all-sessions unchecked hint",
  );
});

test("hides specific agent checkboxes and native names while /api/acp/agents is loading", async () => {
  const sent: Sent[] = [];
  let resolveAcp!: (res: Response) => void;
  const acpPromise = new Promise<Response>((resolve) => {
    resolveAcp = resolve;
  });
  const server: McpServerInfo = {
    id: "pending-acp-server",
    name: "Pending ACP Server",
    enabled: true,
    transport: "http",
    url: "https://pending.example.com/mcp",
    headerNames: [],
    envNames: [],
    agents: ["claude"],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-02T00:00:00Z",
  };
  await mount(sent, {
    servers: [server],
    acpFetch: () => acpPromise,
  });
  await until("pending-acp-server row", () => Boolean($('[data-mcp-server="pending-acp-server"]')));

  // Row badge must not claim native "Claude Code" before ACP agents load
  await click(disclosure("pending-acp-server"));
  const rowWhileLoading = $('[data-mcp-server="pending-acp-server"]')!.textContent!;
  assert.doesNotMatch(rowWhileLoading, /Claude Code/);
  assert.match(rowWhileLoading, /\bclaude\b/);

  // Modal shows loading state and zero specific agent checkboxes (never "Claude Code")
  await openAction("pending-acp-server", "edit");
  await until("edit modal loading agents", () => Boolean($("[data-mcp-agents-loading]")));
  assert.equal(document.querySelectorAll("[data-mcp-agent-option]").length, 0);
  assert.doesNotMatch($('[data-mcp-modal="edit"]')!.textContent!, /Claude Code|Codex|Antigravity/);

  // Once ACP agents resolve with a legacy `claude` custom agent, it renders accurately without flashing native name
  await act(async () => {
    resolveAcp(
      Response.json({
        agents: [{ id: "claude", name: "Claude Bridge", command: "claude", args: ["--acp"], envNames: [] }],
        presets: [],
      }),
    );
  });
  await until("legacy claude option rendered", () => Boolean($('[data-mcp-agent-option="claude"]')));
  const claudeBox = $('[data-mcp-agent-option="claude"]')!;
  assert.equal(claudeBox.getAttribute("data-mcp-legacy-acp"), "true");
  assert.match(claudeBox.closest("label")!.textContent!, /Claude Bridge \(claude · custom ACP\)/);
  assert.doesNotMatch($('[data-mcp-modal="edit"]')!.textContent!, /Claude Code/);
});

test("shows error and retry without native checkboxes when /api/acp/agents fails", async () => {
  const sent: Sent[] = [];
  let shouldFail = true;
  const server: McpServerInfo = {
    id: "failed-acp-server",
    name: "Failed ACP Server",
    enabled: true,
    transport: "http",
    url: "https://failed.example.com/mcp",
    headerNames: [],
    envNames: [],
    agents: ["claude"],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-02T00:00:00Z",
  };
  await mount(sent, {
    servers: [server],
    acpFetch: async () => {
      if (shouldFail) {
        return Response.json({ error: "internal_error" }, { status: 500 });
      }
      return Response.json({
        agents: [{ id: "claude", name: "Claude Bridge", command: "claude", args: ["--acp"], envNames: [] }],
        presets: [],
      });
    },
  });
  await until("failed-acp-server row", () => Boolean($('[data-mcp-server="failed-acp-server"]')));

  // Row badge must not claim native "Claude Code" when ACP list failed
  await click(disclosure("failed-acp-server"));
  assert.doesNotMatch($('[data-mcp-server="failed-acp-server"]')!.textContent!, /Claude Code/);

  // Modal shows inline error + retry button and zero specific agent checkboxes
  await openAction("failed-acp-server", "edit");
  await until("agents load error", () => Boolean($("[data-mcp-agents-error]")));
  assert.equal(document.querySelectorAll("[data-mcp-agent-option]").length, 0);
  assert.doesNotMatch($('[data-mcp-modal="edit"]')!.textContent!, /Claude Code|Codex|Antigravity/);
  assert.match($("[data-mcp-agents-error]")!.textContent!, /Could not load agents\./);

  // Clicking retry reloads ACP agents and displays accurate options
  shouldFail = false;
  await click($("[data-mcp-agents-retry]"));
  await until("reloaded agent options", () => Boolean($('[data-mcp-agent-option="claude"]')));
  assert.equal($("[data-mcp-agents-error]"), null);
  assert.match($('[data-mcp-agent-option="claude"]')!.closest("label")!.textContent!, /Claude Bridge \(claude · custom ACP\)/);
  assert.match($('[data-mcp-agent-option="codex"]')!.closest("label")!.textContent!, /Codex \(codex\)/);
});

test("all four locales cover updated MCP agent scope copy without Codex permission disclaimers", () => {
  const requiredKeys = [
    "Extra MCP servers attached to Claude Code, Codex, Antigravity, and ACP sessions on this device. Header values, environment variables, and URL query secrets are stored privately and never shown back.",
    "No extra MCP servers configured yet. Add an HTTP endpoint or a local stdio command to make its tools available across your agent sessions.",
    "all sessions",
    "All sessions",
    "Leave all specific agents unchecked to attach to all sessions.",
    "loading agents…",
    "Could not load agents.",
    "custom ACP",
    "Custom ACP agents with built-in ids ({{ids}}) match only that custom agent until removed.",
  ] as const;

  for (const [locale, table] of [
    ["zh-CN", zhCN],
    ["zh-TW", zhTW],
    ["ja", ja],
  ] as const) {
    for (const key of requiredKeys) {
      const value = table[key];
      assert.ok(typeof value === "string" && value.trim().length > 0, `${locale} missing translation for: ${key}`);
      assert.doesNotMatch(value, /full-access|workspace-write|read-only/i, `${locale} must not mention Codex sandbox modes`);
    }
  }
});
