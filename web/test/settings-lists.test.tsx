// Framed settings lists: accounts, scheduled tasks, signed-in devices, and MCP
// servers all sit inside the shared flat framed group box (`SETTINGS_GROUP_BOX_CLASS`)
// using shared `List` / `ListRow` / `ListState` primitives without nested boxes.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { I18nextProvider } from "react-i18next";
import { until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";
import { makeI18n } from "./render.js";
import { AccessSection } from "../src/features/settings/access-section.js";
import { McpServersView } from "../src/features/settings/mcp/mcp-servers-section.js";
import { cloudKey } from "../src/features/link/link-settings.js";
import { LOCAL } from "../src/lib/machines/key.js";
import { mq } from "../src/lib/machines/query.js";

const harness = await bootLiveTest({ act: true, queryBody: true, localStorage: true });
const { act } = await import("react");
const { AccountsSection } = await import("../src/features/settings/accounts-section.js");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");
type Transport = import("../src/lib/transport/index.js").Transport;

const i18n = makeI18n({ lng: "en", resources: { en: { translation: {} } } });

function renderAccessWithSessions(sessions: Array<{
  id: string;
  username: string;
  label: string | null;
  current: boolean;
  createdAt: string;
  lastSeenAt: string;
  expiresAt: string;
}>): string {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, retryOnMount: false, gcTime: Infinity } } });
  client.setQueryData(mq(LOCAL, "auth-status"), { authRequired: true, setupRequired: false, user: "me", desktopApp: false });
  client.setQueryData(mq(LOCAL, "auth-sessions"), sessions);
  client.setQueryData(cloudKey(LOCAL), {
    state: "none",
    localAuth: true,
    canManage: true,
    hub: "wss://hub.example",
    hubWeb: "https://hub.example",
    owner: "me",
    accounts: [{ user: "me", owner: true, remote: true }],
    aggregator: { enabled: false },
    account: null,
    machine: { hostname: "laptop", id: "m-1", fingerprint: "cc dd" },
    link: null,
  });
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <QueryClientProvider client={client}>
        <AccessSection />
      </QueryClientProvider>
    </I18nextProvider>,
  );
  client.clear();
  return html;
}

test("signed-in devices use a framed List/ListRow with no table and preserve screen-reader semantics", () => {
  const html = renderAccessWithSessions([
    {
      id: "sess-1",
      username: "me",
      label: "Desktop Browser (workstation)",
      current: true,
      createdAt: "2026-10-01T00:00:00Z",
      lastSeenAt: "2026-10-19T05:00:00Z",
      expiresAt: "2026-11-18T00:00:00Z",
    },
    {
      id: "sess-2",
      username: "me",
      label: "Mobile Safari",
      current: false,
      createdAt: "2026-10-10T00:00:00Z",
      lastSeenAt: "2026-10-19T04:00:00Z",
      expiresAt: "2026-11-10T00:00:00Z",
    },
  ]);
  assert.doesNotMatch(html, /<table\b/, "sessions list must not use an HTML table");
  assert.match(html, /data-settings-group-box="" class="overflow-hidden rounded-md border border-border bg-card"/);
  assert.doesNotMatch(html, /shadow-card/);
  assert.match(html, /<ul[^>]*data-sessions-list=""[^>]*aria-label="signed-in devices"[^>]*data-density="compact"/);
  assert.equal(html.match(/data-auth-session="/g)?.length, 2);
  assert.equal(html.match(/data-list-summary=""/g)?.length, 2);
  assert.match(html, /Desktop Browser \(workstation\)/);
  assert.match(html, /this device/);
  assert.match(html, /since /);
  assert.match(html, /seen /);
  assert.match(html, /expires in /);
  assert.match(html, /aria-label="sign this device out: Desktop Browser \(workstation\)"/);
  assert.match(html, /aria-label="revoke this session: Mobile Safari"/);
  assert.match(html, /sign out everywhere else/);
});

test("single current signed-in session renders one ListRow without the revoke-others button", () => {
  const html = renderAccessWithSessions([
    {
      id: "sess-1",
      username: "me",
      label: "Desktop Browser",
      current: true,
      createdAt: "2026-10-01T00:00:00Z",
      lastSeenAt: "2026-10-19T05:00:00Z",
      expiresAt: "2026-11-18T00:00:00Z",
    },
  ]);
  assert.equal(html.match(/data-auth-session="/g)?.length, 1);
  assert.doesNotMatch(html, /sign out everywhere else/);
});

test("empty signed-in sessions list uses shared ListState inside the framed group box", () => {
  const html = renderAccessWithSessions([]);
  assert.match(html, /data-list-state="empty"/);
  assert.match(html, /no other logins/);
});

test("MCP servers list shares the exact flat framed group box and List/ListRow structure", () => {
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <McpServersView
        state={{
          kind: "ready",
          servers: [
            {
              id: "files",
              name: "files",
              transport: "http",
              enabled: true,
              url: "https://mcp.example.test/v1/files",
              headerNames: [],
              envNames: [],
              agents: [],
              createdAt: "2026-10-01T00:00:00Z",
              updatedAt: "2026-10-01T00:00:00Z",
            },
          ],
        }}
        availableAgents={[]}
        onAdd={() => undefined}
        onEdit={() => undefined}
        onDelete={() => undefined}
        onToggle={() => undefined}
        onCheck={() => undefined}
        onLoadDetail={() => undefined}
      />
    </I18nextProvider>,
  );
  assert.match(html, /class="overflow-hidden rounded-md border border-border bg-card"/);
  assert.match(html, /data-mcp-list=""/);
  assert.match(html, /data-list-summary=""/);
  assert.doesNotMatch(html, /shadow-card/);
});

test("ScheduleSection renders tasks in a framed List/ListRow and keeps inline edit free of nested boxes", async (t) => {
  const tasks = [
    {
      id: "task-1",
      name: "Nightly audit",
      source: "claude",
      expr: "0 2 * * *",
      cwd: "/home/dev/work",
      prompt: "Run checks",
      enabled: true,
      skipIfBusy: true,
      lastStatus: "ok",
      nextRunAt: "2099-01-01T02:00:00Z",
      createdAt: "2026-10-01T00:00:00Z",
      updatedAt: "2026-10-01T00:00:00Z",
    },
  ];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (url.pathname === "/api/scheduled-tasks") return Response.json({ tasks });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/dev/work"] });
      if (url.pathname === "/api/models") return Response.json({ models: [], source: "cache" });
      if (url.pathname === "/api/accounts") {
        return Response.json({
          accounts: [],
          defaultAccountId: null,
          defaultCodexAccountId: null,
          local: { claude: { state: "signed_in", rest: [], isDefault: true }, codex: { state: "signed_in", rest: [], isDefault: true } },
        });
      }
      if (url.pathname === "/api/accounts/start") return Response.json({ accountId: null, reason: "local", model: null, placed: false });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const page = await harness.mountTree(<ScheduleSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("scheduled task ListRow", () => document.querySelectorAll("[data-scheduled-task]").length === 1);
  const list = document.querySelector<HTMLElement>("[data-scheduled-tasks-list]");
  assert.ok(list, "renders shared List");
  assert.equal(list.tagName, "UL");
  assert.equal(list.getAttribute("data-density"), "compact");
  const box = list.closest<HTMLElement>("[data-settings-group-box]");
  assert.ok(box, "scheduled tasks list sits inside framed group box");
  assert.match(box.className, /rounded-md/);
  assert.match(box.className, /\bborder-border\b/);
  assert.match(box.className, /\bbg-card\b/);
  assert.ok(document.querySelector("[data-scheduled-task='task-1'] [data-list-summary]"), "task row uses ListRow summary");

  // Open inline edit form: mounts inside ListRow panel with zero nested box border/radius.
  const editBtn = document.querySelector<HTMLButtonElement>('button[aria-label="edit task"]')!;
  await act(async () => {
    editBtn.click();
  });
  await until("inline edit TaskForm", () => !!document.querySelector('[data-task-form="edit"]'));
  const editForm = document.querySelector<HTMLElement>('[data-task-form="edit"]')!;
  const panel = editForm.closest<HTMLElement>("[data-list-panel]");
  assert.ok(panel, "inline edit mounts inside ListRow panel");
  assert.doesNotMatch(editForm.className, /\brounded-md\b/, "inline edit form must not draw a nested rounded box");
  assert.doesNotMatch(editForm.className, /\bborder\b/, "inline edit form must not draw a nested border");

  // Open add-new form outside the list box: draws its own framed box, not nested inside any group box.
  const addBtn = [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    /add scheduled task/i.test(b.textContent ?? ""),
  )!;
  await act(async () => {
    addBtn.click();
  });
  await until("add TaskForm", () => !!document.querySelector('[data-task-form="add"]'));
  const addForm = document.querySelector<HTMLElement>('[data-task-form="add"]')!;
  assert.equal(addForm.closest("[data-settings-group-box]"), null, "add form sits outside the list box");
  assert.match(addForm.className, /\brounded-md\b/);
  assert.match(addForm.className, /\bborder\b/);
});

test("AccountsSection renders unified sortable accounts inside a framed List/ListRow", async (t) => {
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (url.pathname === "/api/accounts") {
        return Response.json({
          accounts: [
            {
              id: "acc-1",
              label: "Primary",
              kind: "oauth_token",
              provider: "claude",
              usageEnabled: true,
              rotation: true,
              rest: [],
              createdAt: "2026-10-01T00:00:00Z",
              updatedAt: "2026-10-01T00:00:00Z",
            },
          ],
          defaultAccountId: "acc-1",
          defaultCodexAccountId: null,
          defaultAgyAccountId: null,
          local: {
            claude: { state: "signed_in", rest: [], isDefault: false },
            codex: { state: "signed_in", rest: [], isDefault: false },
            agy: { state: "signed_in", rest: [], isDefault: false },
          },
        });
      }
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null, agy: null });
      if (url.pathname === "/api/accounts/limit-events") return Response.json({ events: [] });
      if (url.pathname === "/api/settings") return Response.json({ hostname: "workstation", serverVersion: "0.2.159" });
      return Response.json({});
    },
    socketUrl: async (p) => p,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);

  const page = await harness.mountTree(<AccountsSection />, { withRouter: true, initialEntries: ["/settings"], flushMs: 40 });
  t.after(() => page.unmount());

  await until("account ListRow", () => document.querySelectorAll("[data-account-row]").length === 1);
  const list = document.querySelector<HTMLElement>("[data-account-list]");
  assert.ok(list, "accounts list renders shared List");
  assert.equal(list.tagName, "UL");
  const box = list.closest<HTMLElement>("[data-settings-group-box]");
  assert.ok(box, "accounts list sits inside framed group box");
  assert.match(box.className, /rounded-md/);
  assert.match(box.className, /\bborder-border\b/);
  assert.match(box.className, /\bbg-card\b/);
  assert.ok(document.querySelector('[data-account-row="acc-1"] [data-list-summary]'), "account row uses ListRow summary");
  assert.ok(document.querySelector('[data-account-row="acc-1"] [data-drag-handle="acc-1"]'), "sortable handle preserved");
  assert.ok(document.querySelector('[data-account-row="acc-1"] [data-account-type="claude:oauth_token"]'), "leading type column preserved");
});
