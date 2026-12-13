/*
 * End-to-end DOM tests for Settings › MCP servers:
 * list rendering, HTTP & stdio creation, strict edit patch semantics (never
 * sending null or wiping untouched credentials / cloud-hidden args),
 * connectivity checks (/check ready & error + GET /check diagnostic),
 * enable/disable toggle, delete confirmation, and 404/403 degradation.
 */
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import type { components } from "../src/api/schema.js";
import type { Transport } from "../src/lib/transport/index.js";
import { installJsdom } from "./jsdom.js";

type McpServerInfo = components["schemas"]["McpServerInfo"];
type McpServerCheck = components["schemas"]["McpServerCheck"];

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

interface MockState {
  servers: McpServerInfo[];
  listStatus?: 200 | 403 | 404 | 500;
  listError?: Record<string, unknown>;
  checkDetails?: Record<string, McpServerCheck>;
  checkDetailStatus?: number;
  nextCheck?: (id: string) => { status: number; body: unknown };
  deleteStatus?: number;
}

const HTTP_SERVER: McpServerInfo = {
  id: "example-docs",
  name: "Example Docs",
  enabled: true,
  transport: "http",
  url: "https://mcp.example.com/mcp?api_key=[redacted]",
  headerNames: ["Authorization", "X-Workspace"],
  envNames: [],
  agents: [],
  timeoutSecs: 45,
  lastCheck: {
    checkedAt: "2026-10-02T12:00:00Z",
    state: "ready",
    serverName: "example-docs-mcp",
    serverVersion: "1.0.0",
    toolCount: 2,
    toolNames: ["search_docs", "read_page"],
  },
  createdAt: "2026-10-01T00:00:00Z",
  updatedAt: "2026-10-02T00:00:00Z",
};

const STDIO_CLOUD_SERVER: McpServerInfo = {
  id: "local-repo",
  name: "Local Repo",
  enabled: true,
  transport: "stdio",
  command: "npx",
  argsCount: 3,
  headerNames: [],
  envNames: ["REPO_TOKEN"],
  agents: ["agy", "bub"],
  lastCheck: {
    checkedAt: "2026-10-02T12:00:00Z",
    state: "auth_error",
  },
  createdAt: "2026-10-01T00:00:00Z",
  updatedAt: "2026-10-02T00:00:00Z",
};

function makeTransport(sent: Sent[], state: MockState): Transport {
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
        return Response.json({
          agents: [{ id: "bub", name: "Bub", command: "bub", args: ["--acp"], envNames: [] }],
          presets: [],
        });
      }
      if (url.pathname === "/api/chat-provider") {
        return Response.json({ baseUrl: "", hasKey: false, model: "" });
      }

      if (url.pathname === "/api/mcp-servers" && request.method === "GET") {
        if (state.listStatus === 500) {
          return Response.json({ error: "internal_error" }, { status: 500 });
        }
        if (state.listStatus === 404) {
          return Response.json({ error: "not_found" }, { status: 404 });
        }
        if (state.listStatus === 403) {
          return Response.json(
            state.listError ?? {
              error: "primary_credential_required",
              hint: "MCP server configuration requires a primary user credential",
            },
            { status: 403 },
          );
        }
        return Response.json({ servers: state.servers });
      }

      const match = /^\/api\/mcp-servers\/([^/]+)(\/check)?$/.exec(url.pathname);
      if (match) {
        const id = decodeURIComponent(match[1]!);
        const isCheck = Boolean(match[2]);
        if (isCheck && request.method === "GET") {
          if (state.checkDetailStatus === 403) {
            return Response.json({ error: "limited_device" }, { status: 403 });
          }
          const detail = state.checkDetails?.[id];
          if (!detail) return Response.json({ error: "no_check_recorded" }, { status: 404 });
          return Response.json(detail);
        }
        if (isCheck && request.method === "POST") {
          if (state.nextCheck) {
            const res = state.nextCheck(id);
            return Response.json(res.body, { status: res.status });
          }
          const ok: McpServerCheck = {
            checkedAt: "2026-10-02T12:05:00Z",
            state: "ready",
            serverName: "checked-mcp",
            serverVersion: "2.0.0",
            toolCount: 4,
            toolNames: ["recall", "record", "inspect", "manage"],
          };
          state.servers = state.servers.map((s) => (s.id === id ? { ...s, lastCheck: ok } : s));
          return Response.json(ok);
        }
        if (request.method === "PUT") {
          const patch = (body ?? {}) as Record<string, unknown>;
          const existing = state.servers.find((s) => s.id === id);
          const transport = (patch.transport as "http" | "stdio" | undefined) ?? existing?.transport ?? "http";
          const saved: McpServerInfo = {
            id,
            name: typeof patch.name === "string" ? patch.name || id : (existing?.name ?? id),
            enabled: typeof patch.enabled === "boolean" ? patch.enabled : (existing?.enabled ?? true),
            transport,
            agents: Array.isArray(patch.agents) ? (patch.agents as string[]) : (existing?.agents ?? []),
            headerNames: Array.isArray(patch.headers)
              ? (patch.headers as Array<{ name: string }>).map((h) => h.name)
              : (existing?.headerNames ?? []),
            envNames:
              patch.env === ""
                ? []
                : typeof patch.env === "string"
                  ? patch.env
                      .split(/\r?\n/)
                      .map((l) => l.split("=")[0]?.trim())
                      .filter((k): k is string => Boolean(k))
                  : (existing?.envNames ?? []),
            ...(transport === "http" ? { url: (patch.url as string | undefined) ?? existing?.url ?? "" } : {}),
            ...(transport === "stdio"
              ? {
                  command: (patch.command as string | undefined) ?? existing?.command ?? "",
                  ...(Array.isArray(patch.args)
                    ? { args: patch.args as string[], argsCount: (patch.args as string[]).length }
                    : existing?.args !== undefined
                      ? { args: existing.args, argsCount: existing.args.length }
                      : { argsCount: existing?.argsCount ?? 0 }),
                }
              : {}),
            ...(patch.timeoutSecs === null
              ? {}
              : typeof patch.timeoutSecs === "number"
                ? { timeoutSecs: patch.timeoutSecs }
                : existing?.timeoutSecs !== undefined
                  ? { timeoutSecs: existing.timeoutSecs }
                  : {}),
            ...(existing?.lastCheck ? { lastCheck: existing.lastCheck } : {}),
            createdAt: existing?.createdAt ?? "2026-10-02T12:00:00Z",
            updatedAt: "2026-10-02T12:10:00Z",
          };
          state.servers = existing
            ? state.servers.map((s) => (s.id === id ? saved : s))
            : [...state.servers, saved].sort((a, b) => a.id.localeCompare(b.id));
          return Response.json(saved);
        }
        if (request.method === "DELETE") {
          if (state.deleteStatus && state.deleteStatus >= 400) {
            return Response.json({ error: "forbidden" }, { status: state.deleteStatus });
          }
          state.servers = state.servers.filter((s) => s.id !== id);
          return Response.json({ accepted: true });
        }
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

async function until(label: string, ok: () => boolean, ms = 2500) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (ok()) return;
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
  assert.fail(`timed out waiting for ${label}`);
}

const $ = <T extends Element = HTMLElement>(sel: string) => document.querySelector<T>(sel);

const click = (el: Element | null) =>
  act(async () => {
    assert.ok(el, "expected control to be rendered");
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });

const setInputValue = (el: HTMLInputElement | HTMLTextAreaElement | null, value: string) =>
  act(async () => {
    assert.ok(el, "expected input/textarea to be rendered");
    const proto =
      el instanceof window.HTMLTextAreaElement
        ? window.HTMLTextAreaElement.prototype
        : window.HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, "value")!.set!;
    setter.call(el, value);
    el.dispatchEvent(new window.Event("input", { bubbles: true }));
    el.dispatchEvent(new window.Event("change", { bubbles: true }));
  });

async function openAction(id: string, action: "edit" | "delete") {
  const menu = $(`[data-mcp-menu="${id}"]`)!;
  menu.focus();
  await act(async () => {
    menu.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
  });
  const item = `[data-mcp-${action}="${id}"]`;
  await until(`${action} menu item`, () => Boolean($(item)));
  await click($(item));
}

const disclosure = (id: string) => $(`[data-mcp-server="${id}"] [data-list-summary] button[aria-controls]`)!;

test("lists HTTP and stdio MCP servers with redacted targets, header/env tags, cloud argsCount, and signals", async () => {
  const sent: Sent[] = [];
  await mount(sent, {
    servers: [HTTP_SERVER, STDIO_CLOUD_SERVER],
    checkDetails: {
      "local-repo": {
        checkedAt: "2026-10-02T12:00:00Z",
        state: "auth_error",
        error: "HTTP 401 Unauthorized: token expired",
      },
    },
  });

  await until("MCP rows", () => document.querySelectorAll("[data-mcp-server]").length === 2);

  assert.ok($("ul[data-mcp-list] > li[data-mcp-server]"));
  const requests = sent.length;
  for (const id of ["example-docs", "local-repo"]) {
    assert.equal(disclosure(id).getAttribute("aria-expanded"), "false");
    await click(disclosure(id));
    assert.equal(disclosure(id).getAttribute("aria-expanded"), "true");
  }
  await click(disclosure("example-docs"));
  assert.ok($('[data-mcp-server="example-docs"] [data-list-details]')?.hidden);
  assert.equal(disclosure("local-repo").getAttribute("aria-expanded"), "true");
  await click(disclosure("example-docs"));
  assert.equal(sent.length, requests, "expanding and collapsing never fetches diagnostics or runs a check");
  const httpRow = $('[data-mcp-server="example-docs"]')!;
  assert.match(httpRow.textContent!, /Example Docs/);
  assert.match(httpRow.textContent!, /HTTP/);
  assert.match(httpRow.textContent!, /https:\/\/mcp\.example\.com\/mcp\?api_key=\[redacted\]/);
  assert.match(httpRow.textContent!, /Authorization/);
  assert.match(httpRow.textContent!, /X-Workspace/);
  assert.match(httpRow.textContent!, /all ACP & Antigravity agents/);
  assert.match(httpRow.textContent!, /ready · 2 tools/);
  assert.match(httpRow.textContent!, /search_docs, read_page/);

  const stdioRow = $('[data-mcp-server="local-repo"]')!;
  assert.match(stdioRow.textContent!, /Local Repo/);
  assert.match(stdioRow.textContent!, /stdio/);
  assert.match(stdioRow.textContent!, /npx/);
  assert.match(stdioRow.textContent!, /\+3 args/, "cloud view falls back to argsCount");
  assert.match(stdioRow.textContent!, /REPO_TOKEN/);
  assert.match(stdioRow.textContent!, /Antigravity/);
  assert.match(stdioRow.textContent!, /Bub/);
  assert.match(stdioRow.textContent!, /authentication error/);

  assert.equal($('[data-mcp-header] [data-signal="failed"]')?.textContent, "1 cannot run");

  const viewDiagBtn = [...stdioRow.querySelectorAll("button")].find((b) =>
    /view diagnostic/i.test(b.textContent ?? ""),
  );
  await click(viewDiagBtn ?? null);
  await until("diagnostic error", () => Boolean($('[data-mcp-server="local-repo"] [data-mcp-check-error]')));
  assert.match($('[data-mcp-server="local-repo"] [data-mcp-check-error]')!.textContent!, /HTTP 401 Unauthorized/);
  assert.ok(sent.some((s) => s.method === "GET" && s.path === "/api/mcp-servers/local-repo/check"));
});

test("creates HTTP and stdio MCP servers, warns on non-loopback plain http://, and masks header inputs", async () => {
  const sent: Sent[] = [];
  await mount(sent, { servers: [] });
  await until("empty MCP panel", () => Boolean($("[data-mcp-empty]")));

  // Create HTTP server
  await click($("[data-mcp-add]"));
  await until("add modal", () => Boolean($('[data-mcp-modal="add"]')));

  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Team Docs");
  assert.equal($<HTMLInputElement>("[data-mcp-id-input]")!.value, "team-docs");

  // Non-loopback plain http:// shows cleartext warning
  await setInputValue($<HTMLInputElement>("[data-mcp-url-input]"), "http://remote.example.com/mcp");
  assert.ok($("[data-mcp-cleartext-warn]"), "plain http:// non-loopback shows cleartext warning");

  // Switching to https:// clears the warning
  await setInputValue($<HTMLInputElement>("[data-mcp-url-input]"), "https://remote.example.com/mcp");
  assert.equal($("[data-mcp-cleartext-warn]"), null, "https:// clears cleartext warning");

  // Add masked header row
  await click($("[data-mcp-add-header]"));
  const hdrRow = $('[data-mcp-header-row="0"]')!;
  const [nameInput, valueInput] = [...hdrRow.querySelectorAll<HTMLInputElement>("input")];
  assert.equal(valueInput!.type, "password", "header value input is masked");
  await setInputValue(nameInput!, "Authorization");
  await setInputValue(valueInput!, "Bearer super-secret");
  await setInputValue($<HTMLInputElement>("[data-mcp-timeout-input]"), "90");

  await click($("[data-mcp-submit]"));
  await until("HTTP server added", () => Boolean($('[data-mcp-server="team-docs"]')));

  const httpPut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/team-docs");
  assert.deepEqual(httpPut?.body, {
    transport: "http",
    enabled: true,
    name: "Team Docs",
    agents: [],
    timeoutSecs: 90,
    url: "https://remote.example.com/mcp",
    headers: [{ name: "Authorization", value: "Bearer super-secret" }],
  });

  // Create stdio server
  await click($("[data-mcp-add]"));
  await until("add modal reopened", () => Boolean($('[data-mcp-modal="add"]')));
  await click($('[data-mcp-transport-tab="stdio"]'));
  await until("stdio command field", () => Boolean($("[data-mcp-command-input]")));

  await setInputValue($<HTMLInputElement>("[data-mcp-id-input]"), "fs-tools");
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "FS Tools");
  await setInputValue($<HTMLInputElement>("[data-mcp-command-input]"), "npx");
  await click($("[data-mcp-add-arg]"));
  await setInputValue($<HTMLInputElement>('[data-mcp-arg-row="0"] input'), "-y");
  await click($("[data-mcp-add-arg]"));
  await setInputValue($<HTMLInputElement>('[data-mcp-arg-row="1"] input'), "@example/fs-mcp");
  await setInputValue($<HTMLTextAreaElement>("[data-mcp-env-input]"), "ROOT=/workspace");

  await click($("[data-mcp-submit]"));
  await until("stdio server added", () => Boolean($('[data-mcp-server="fs-tools"]')));

  const stdioPut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/fs-tools");
  assert.deepEqual(stdioPut?.body, {
    transport: "stdio",
    enabled: true,
    name: "FS Tools",
    agents: [],
    command: "npx",
    args: ["-y", "@example/fs-mcp"],
    env: "ROOT=/workspace",
  });
});

test("editing preserves untouched credentials and cloud-hidden args (strict patch semantics)", async () => {
  const sent: Sent[] = [];
  await mount(sent, { servers: [HTTP_SERVER, STDIO_CLOUD_SERVER] });
  await until("MCP rows", () => document.querySelectorAll("[data-mcp-server]").length === 2);

  // Edit HTTP server name only -> url and headers MUST be omitted (never null)
  await openAction("example-docs", "edit");
  await until("edit modal", () => Boolean($('[data-mcp-modal="edit"]')));
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Docs Updated");
  await click($("[data-mcp-submit]"));
  await until("modal closed after HTTP edit", () => !$('[data-mcp-modal="edit"]'));

  const httpEdit = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/example-docs");
  assert.deepEqual(httpEdit?.body, { name: "Docs Updated" });

  // Edit stdio server name only -> cloud-hidden args and env MUST be omitted
  await openAction("local-repo", "edit");
  await until("stdio edit modal", () => Boolean($('[data-mcp-modal="edit"]')));
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Repo Updated");
  await click($("[data-mcp-submit]"));
  await until("modal closed after stdio edit", () => !$('[data-mcp-modal="edit"]'));

  const stdioEdit = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/local-repo");
  assert.deepEqual(stdioEdit?.body, { name: "Repo Updated" });
});

test("tests connection (ready and error), toggles enabled state, and deletes with confirmation", async () => {
  const sent: Sent[] = [];
  let checkCount = 0;
  await mount(sent, {
    servers: [HTTP_SERVER],
    nextCheck: () => {
      checkCount += 1;
      if (checkCount === 1) {
        return {
          status: 200,
          body: {
            checkedAt: "2026-10-02T12:15:00Z",
            state: "ready",
            serverName: "docs-live",
            toolCount: 5,
            toolNames: ["search", "read", "list"],
          },
        };
      }
      return {
        status: 200,
        body: {
          checkedAt: "2026-10-02T12:16:00Z",
          state: "unreachable",
          error: "connection refused (127.0.0.1:9999)",
        },
      };
    },
  });
  await until("row ready", () => Boolean($('[data-mcp-server="example-docs"]')));

  // Run check -> ready with 5 tools
  await click(disclosure("example-docs"));
  await click($('[data-mcp-check="example-docs"]'));
  await until("5 tools shown", () => /ready · 5 tools/.test($('[data-mcp-server="example-docs"]')!.textContent!));
  assert.match($('[data-mcp-server="example-docs"] [data-mcp-tools]')!.textContent!, /docs-live.*search, read, list/);

  // Run check again -> unreachable with redacted error
  await click($('[data-mcp-check="example-docs"]'));
  await until("unreachable error shown", () =>
    Boolean($('[data-mcp-server="example-docs"] [data-mcp-check-error]')),
  );
  assert.match($('[data-mcp-server="example-docs"] [data-mcp-check-error]')!.textContent!, /connection refused/);

  // Toggle enabled -> minimal { enabled: false }
  await click($('[data-testid="mcp-toggle-example-docs"]'));
  await until("disabled toggle sent", () =>
    sent.some((s) => s.method === "PUT" && s.path === "/api/mcp-servers/example-docs"),
  );
  const toggleReq = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/example-docs");
  assert.deepEqual(toggleReq?.body, { enabled: false });

  // Delete with confirmation
  await openAction("example-docs", "delete");
  await until("delete confirmation dialog", () => Boolean($('[data-mcp-delete-confirm="example-docs"]')));
  await click($("[data-mcp-confirm-delete]"));
  await until("server removed", () => !$('[data-mcp-server="example-docs"]') && Boolean($("[data-mcp-empty]")));
  assert.ok(sent.some((s) => s.method === "DELETE" && s.path === "/api/mcp-servers/example-docs"));
});

test("replace mode with empty inputs and cloud-hidden args cleared back do not wipe saved credentials, and whitespace header values block submit", async () => {
  const sent: Sent[] = [];
  await mount(sent, { servers: [HTTP_SERVER, STDIO_CLOUD_SERVER] });
  await until("MCP rows", () => document.querySelectorAll("[data-mcp-server]").length === 2);

  // HTTP edit: click Replace headers, leave empty -> submit stays disabled; rename only omits `headers`
  await openAction("example-docs", "edit");
  await until("HTTP edit modal", () => Boolean($('[data-mcp-modal="edit"]')));
  await click($("[data-mcp-replace-headers]"));
  assert.equal(
    $<HTMLButtonElement>("[data-mcp-submit]")!.disabled,
    true,
    "clicking replace headers without entering values must not enable saving an empty replacement",
  );
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Docs Safe Rename");
  assert.equal($<HTMLButtonElement>("[data-mcp-submit]")!.disabled, false);
  await click($("[data-mcp-submit]"));
  await until("HTTP modal closed", () => !$('[data-mcp-modal="edit"]'));
  const httpPut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/example-docs");
  assert.deepEqual(httpPut?.body, { name: "Docs Safe Rename" });

  // stdio edit: click Replace variables with comment-only block + click Replace arguments with 0 rows -> omit both
  await openAction("local-repo", "edit");
  await until("stdio edit modal", () => Boolean($('[data-mcp-modal="edit"]')));
  await click($("[data-mcp-replace-env]"));
  await setInputValue($<HTMLTextAreaElement>("[data-mcp-env-input]"), "# comment only\n   ");
  await click($("[data-mcp-replace-args]"));
  assert.equal(
    $<HTMLButtonElement>("[data-mcp-submit]")!.disabled,
    true,
    "comment-only env and empty cloud-hidden args replacement must not enable saving destructive wipes",
  );
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Repo Safe Rename");
  await click($("[data-mcp-submit]"));
  await until("stdio modal closed", () => !$('[data-mcp-modal="edit"]'));
  const stdioPut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/local-repo");
  assert.deepEqual(stdioPut?.body, { name: "Repo Safe Rename" });

  // Whitespace-only header value must be rejected as incomplete
  await click($("[data-mcp-add]"));
  await until("add modal", () => Boolean($('[data-mcp-modal="add"]')));
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "WS Header");
  await setInputValue($<HTMLInputElement>("[data-mcp-url-input]"), "https://mcp.example.com/mcp");
  await click($("[data-mcp-add-header]"));
  const [hdrName, hdrVal] = [...$('[data-mcp-header-row="0"]')!.querySelectorAll<HTMLInputElement>("input")];
  await setInputValue(hdrName!, "Authorization");
  await setInputValue(hdrVal!, "   ");
  assert.equal(
    $<HTMLButtonElement>("[data-mcp-submit]")!.disabled,
    true,
    "whitespace-only header value must block submission",
  );
});

test("stdio per-row arguments preserve leading/trailing spaces verbatim and block empty argument rows on create and cloud replace", async () => {
  const sent: Sent[] = [];
  await mount(sent, { servers: [STDIO_CLOUD_SERVER] });
  await until("MCP row", () => Boolean($('[data-mcp-server="local-repo"]')));

  // Cloud-hidden edit: replace arguments + add empty row -> submit disabled, never sends {"args":[""]}
  await openAction("local-repo", "edit");
  await until("cloud edit modal", () => Boolean($('[data-mcp-modal="edit"]')));
  await click($("[data-mcp-replace-args]"));
  await click($("[data-mcp-add-arg]"));
  assert.equal(
    $<HTMLButtonElement>("[data-mcp-submit]")!.disabled,
    true,
    "empty argument row in cloud replace mode must block submission",
  );
  assert.match($("[data-mcp-args-field]")!.textContent!, /each argument row must not be empty/);
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Repo Safe");
  assert.equal(
    $<HTMLButtonElement>("[data-mcp-submit]")!.disabled,
    true,
    "empty argument row must keep save blocked even when another field changed",
  );
  await click($('[data-mcp-remove-arg="0"]'));
  assert.equal($<HTMLButtonElement>("[data-mcp-submit]")!.disabled, false);
  await click($("[data-mcp-submit]"));
  await until("cloud edit modal closed", () => !$('[data-mcp-modal="edit"]'));
  const cloudPut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/local-repo");
  assert.deepEqual(cloudPut?.body, { name: "Repo Safe" });

  // Create stdio server: empty arg row blocks submit; non-empty rows preserve leading/trailing spaces & commas verbatim
  await click($("[data-mcp-add]"));
  await until("add modal", () => Boolean($('[data-mcp-modal="add"]')));
  await click($('[data-mcp-transport-tab="stdio"]'));
  await until("stdio command field", () => Boolean($("[data-mcp-command-input]")));

  await setInputValue($<HTMLInputElement>("[data-mcp-id-input]"), "verbatim-args");
  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Verbatim Args");
  await setInputValue($<HTMLInputElement>("[data-mcp-command-input]"), "my-mcp");
  await click($("[data-mcp-add-arg]"));
  assert.equal(
    $<HTMLButtonElement>("[data-mcp-submit]")!.disabled,
    true,
    "new stdio server with an empty argument row must block submission",
  );
  await setInputValue($<HTMLInputElement>('[data-mcp-arg-row="0"] input'), " foo ");
  await click($("[data-mcp-add-arg]"));
  await setInputValue($<HTMLInputElement>('[data-mcp-arg-row="1"] input'), "--include=a,b");

  await click($("[data-mcp-submit]"));
  await until("verbatim server created", () => Boolean($('[data-mcp-server="verbatim-args"]')));

  const createPut = sent.find((s) => s.method === "PUT" && s.path === "/api/mcp-servers/verbatim-args");
  assert.deepEqual(createPut?.body, {
    transport: "stdio",
    enabled: true,
    name: "Verbatim Args",
    agents: [],
    command: "my-mcp",
    args: [" foo ", "--include=a,b"],
  });

  // Reopen edit -> exact rows shown verbatim, submit disabled when untouched, rename omits args
  await openAction("verbatim-args", "edit");
  await until("edit modal reopened", () => Boolean($('[data-mcp-modal="edit"]')));
  assert.equal($<HTMLInputElement>('[data-mcp-arg-row="0"] input')!.value, " foo ");
  assert.equal($<HTMLInputElement>('[data-mcp-arg-row="1"] input')!.value, "--include=a,b");
  assert.equal($<HTMLButtonElement>("[data-mcp-submit]")!.disabled, true);

  await setInputValue($<HTMLInputElement>("[data-mcp-name-input]"), "Verbatim Renamed");
  await click($("[data-mcp-submit]"));
  await until("edit modal closed", () => !$('[data-mcp-modal="edit"]'));

  const editPuts = sent.filter((s) => s.method === "PUT" && s.path === "/api/mcp-servers/verbatim-args");
  assert.deepEqual(editPuts[1]?.body, { name: "Verbatim Renamed" });
});

test("gracefully degrades on 404 (older server) and 403 (forbidden) without crashing", async () => {
  const sent404: Sent[] = [];
  await mount(sent404, { servers: [], listStatus: 404 });
  await until("404 unsupported notice", () => Boolean($("[data-mcp-unsupported]")));
  assert.equal($("[data-mcp-add]"), null, "add button is hidden when server does not support MCP");

  await act(async () => root?.unmount());
  root = null;

  const sent403: Sent[] = [];
  await mount(sent403, { servers: [], listStatus: 403 });
  await until("403 forbidden notice", () => Boolean($("[data-mcp-forbidden]")));
  assert.match($("[data-mcp-forbidden]")!.textContent!, /primary user credential/i);
});

test("row summaries, details, accessible names and menus expose credential names only", async () => {
  const http = { ...HTTP_SERVER, headers: [{ name: "Authorization", value: "header-sentinel" }] };
  const stdio = { ...STDIO_CLOUD_SERVER, env: "REPO_TOKEN=env-sentinel" };
  await mount([], { servers: [http, stdio] });
  await until("both servers", () => document.querySelectorAll("[data-mcp-server]").length === 2);
  for (const id of [http.id, stdio.id]) {
    assert.doesNotMatch(document.body.innerHTML, /header-sentinel|env-sentinel/);
    await click(disclosure(id));
    assert.match(disclosure(id).getAttribute("aria-label")!, new RegExp(id));
    assert.match($(`[data-mcp-menu="${id}"]`)!.getAttribute("aria-label")!, new RegExp(id));
  }
  await openAction(http.id, "edit");
  await until("edit modal", () => Boolean($('[data-mcp-modal="edit"]')));
  assert.doesNotMatch(document.body.innerHTML, /header-sentinel|env-sentinel/);
});

test("the server limit blocks adding but keeps import available for overwrites", async () => {
  await mount([], { servers: Array.from({ length: 32 }, (_, i) => ({ ...HTTP_SERVER, id: `docs-${i}` })) });
  await until("server limit", () => Boolean($("[data-mcp-add]")));
  assert.equal($<HTMLButtonElement>("[data-mcp-add]")!.disabled, true);
  assert.equal($<HTMLButtonElement>("[data-mcp-import]")!.disabled, false);
  assert.match($("[data-mcp-section]")!.textContent!, /limit reached \(32 servers\)/);
});

test("a limited device only requests a diagnostic on demand and shows the restriction", async () => {
  const sent: Sent[] = [];
  await mount(sent, { servers: [STDIO_CLOUD_SERVER], checkDetailStatus: 403 });
  await until("failed row", () => Boolean($("[data-mcp-server]")));
  await click(disclosure("local-repo"));
  assert.equal(sent.some((s) => s.path.endsWith("/check")), false);
  await click($("[data-mcp-diagnostic]"));
  await until("diagnostic withheld", () => Boolean($("[data-mcp-withheld]")));
  assert.deepEqual(sent.filter((s) => s.path.endsWith("/check")).map((s) => s.method), ["GET"]);
});

test("a missing diagnostic is explained without running a check", async () => {
  const sent: Sent[] = [];
  await mount(sent, { servers: [STDIO_CLOUD_SERVER] });
  await until("failed row", () => Boolean($("[data-mcp-server]")));
  await click(disclosure("local-repo"));
  await click($("[data-mcp-diagnostic]"));
  await until("no diagnostic", () => /No diagnostic recorded/.test($("[data-list-summary]")!.textContent!));
  assert.deepEqual(sent.filter((s) => s.path.endsWith("/check")).map((s) => s.method), ["GET"]);
});

test("a failed list request shows Retry without an empty list or actions until recovery", async () => {
  const sent: Sent[] = [];
  const state: MockState = { servers: [HTTP_SERVER], listStatus: 500 };
  await mount(sent, state);
  await until("list error", () => Boolean($("[data-mcp-error]")));
  assert.equal(Boolean($("[data-mcp-empty], [data-mcp-list], [data-mcp-add], [data-mcp-import]")), false);
  state.listStatus = 200;
  await click($("[data-list-state] button"));
  await until("list recovered", () => Boolean($("[data-mcp-server]")));
  assert.equal(Boolean($("[data-mcp-error]")), false);
  assert.deepEqual(sent.filter((s) => s.path === "/api/mcp-servers").map((s) => s.method), ["GET", "GET"]);
});
