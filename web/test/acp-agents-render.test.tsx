// Settings › Agents & accounts unified single page, driven in a real DOM
// against a recording device: all provider sections on one sheet with section
// headers and sticky quick-jump anchors; deep-link scrolling and heading/card
// focus (including legacy `tab=` addresses); ACP agents as cards with red
// failure signals; the details dialog (`&agent=<id>`), check refusals,
// limited-device redaction, and empty-state presets.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { after, afterEach } from "node:test";
import { installJsdom } from "./jsdom.js";

const { window, document } = installJsdom();
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
const scrolled: Array<{ id: string | null; card: string | null; options: unknown }> = [];
window.HTMLElement.prototype.scrollIntoView = function (options?: unknown) {
  scrolled.push({
    id: this.id || null,
    card: this.getAttribute("data-acp-card"),
    options: options ?? null,
  });
};
after(() => {
  (window as unknown as { close(): void }).close();
  setTimeout(() => process.exit(), 50);
});

const { act } = await import("react");
const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({ lng: "en", resources: {}, keySeparator: false, nsSeparator: false, interpolation: { escapeValue: false } });
const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { AgentsSection } = await import("../src/features/settings/agents/agents-section.js");
const {
  ACCOUNT_ORDER_NAME,
  readAccountOrder,
  writeAccountOrder,
} = await import("../src/features/accounts/account-order.js");
const { machineStorageKey } = await import("../src/lib/machines/storage.js");
const { accountsKey } = await import("../src/features/accounts/use-accounts.js");
type Transport = import("../src/lib/transport/index.js").Transport;

interface Sent {
  method: string;
  path: string;
  body: unknown;
}

const READY = { checkedAt: new Date(Date.now() - 2 * 60_000).toISOString(), state: "ready", resolvedPath: "/usr/bin/bub", protocolVersion: 1 };
const NOT_FOUND = {
  checkedAt: new Date(Date.now() - 5 * 60_000).toISOString(),
  state: "not_found",
  error: "lab-agent: no such executable\nPATH=/usr/local/bin:/usr/bin",
};
/** A check as the list carries it: how it ended, not why. */
const listed = ({ error: _error, ...check }: { error?: string } & Record<string, unknown>) => check;
const PRESETS = [
  { id: "bub", name: "Bub", command: "bub", args: ["acp"], onPath: false },
  { id: "opencode", name: "OpenCode", command: "opencode", args: ["acp"], onPath: true, homepage: "https://opencode.ai/docs/acp/" },
];
const agent = (id: string, name: string, lastCheck?: unknown) => ({
  id, name, command: id, args: ["--acp"], envNames: ["API_TOKEN"], ...(lastCheck ? { lastCheck } : {}),
});

type DeviceState = {
  agents: unknown[];
  accounts?: unknown[];
  remove?: number;
  /** What a check run now answers, or that it is refused. */
  check?: unknown;
  checkRefused?: boolean;
  /** Each agent's last check in full, or that this device may not read it. */
  full?: Record<string, unknown>;
  fullRefused?: boolean;
  /** Optional gates that delay cold-start responses until a test resolves them. */
  waitAccounts?: Promise<void>;
  waitAcp?: Promise<void>;
};

const accountFixture = (
  id: string,
  label: string,
  provider: "claude" | "codex" | "agy",
  kind: "oauth_token" | "env" | "native_login" | "local",
  extra: Record<string, unknown> = {},
) => ({
  id,
  label,
  provider,
  kind,
  email: kind === "oauth_token" ? `${id}@example.com` : undefined,
  envKeys: kind === "env" ? [provider === "codex" ? "OPENAI_API_KEY" : "ANTHROPIC_API_KEY"] : undefined,
  usageEnabled: kind === "oauth_token" || kind === "local" || kind === "native_login",
  rotation: provider !== "codex" && kind !== "env",
  rest: [],
  createdAt: "2026-10-01T00:00:00Z",
  updatedAt: "2026-10-01T00:00:00Z",
  ...extra,
});

/** The device: its agent list, and how it answers a removal and a check. */
function device(sent: Sent[], state: DeviceState): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" || request.method === "DELETE" ? null : await request.json().catch(() => null);
      sent.push({ method: request.method, path: url.pathname, body });
      if (url.pathname === "/api/acp/agents" && request.method === "GET") {
        if (state.waitAcp) await state.waitAcp;
        return Response.json({ agents: state.agents, presets: PRESETS });
      }
      if (url.pathname === "/api/mcp-servers" && request.method === "GET") {
        return Response.json({ servers: [] });
      }
      const id = /^\/api\/acp\/agents\/([^/]+)/.exec(url.pathname)?.[1];
      if (id && url.pathname.endsWith("/check") && request.method === "GET") {
        if (state.fullRefused) return Response.json({ error: "limited_device", message: "this device cannot manage the account" }, { status: 403 });
        const full = state.full?.[id];
        return full ? Response.json(full) : Response.json({ error: "this ACP agent has not been checked" }, { status: 404 });
      }
      if (id && url.pathname.endsWith("/check")) {
        return state.checkRefused
          ? Response.json({ error: "limited_device", message: "this device cannot manage the account" }, { status: 403 })
          : Response.json(state.check ?? READY);
      }
      if (id && request.method === "PUT") {
        const saved = { ...agent(id, (body as { name?: string }).name ?? id), command: (body as { command?: string }).command ?? id };
        state.agents = [...state.agents, saved];
        return Response.json(saved);
      }
      if (id && request.method === "DELETE") {
        return state.remove === 409
          ? Response.json({ error: "Lab agent is running a turn; stop it, or let it finish, then remove the agent" }, { status: 409 })
          : Response.json({ accepted: true });
      }
      if (url.pathname === "/api/accounts" && request.method === "POST") {
        const b = body as { label: string; provider: "claude" | "codex" | "agy"; kind: "oauth_token" | "env" | "native_login" | "local" };
        if (b.kind === "local") {
          const dup = (state.accounts ?? []).find(
            (a) => (a as { provider?: string; kind?: string }).provider === b.provider && (a as { kind?: string }).kind === "local",
          ) as { label: string } | undefined;
          if (dup) {
            return Response.json({ error: "duplicate_account", existingLabel: dup.label }, { status: 409 });
          }
        }
        const created = accountFixture(`created-${Date.now()}`, b.label, b.provider, b.kind);
        state.accounts = [...(state.accounts ?? []), created];
        return Response.json(created, { status: 201 });
      }
      if (url.pathname === "/api/accounts") {
        if (state.waitAccounts) await state.waitAccounts;
        return Response.json({
          accounts: state.accounts ?? [],
          defaultAccountId: null,
          defaultCodexAccountId: null,
          local: {
            claude: { state: "signed_in", rest: [], isDefault: false },
            codex: { state: "signed_in", rest: [], isDefault: false },
          },
        });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json({ accountId: null, reason: "no_account", model: null, placed: false });
      }
      if (url.pathname === "/api/accounts/default" && request.method === "PUT") {
        const b = body as { accountId: string | null; provider: "claude" | "codex" };
        return Response.json({
          accounts: state.accounts ?? [],
          defaultAccountId: b.provider === "claude" ? b.accountId : null,
          defaultCodexAccountId: b.provider === "codex" ? b.accountId : null,
          local: {
            claude: { state: "signed_in", rest: [], isDefault: false },
            codex: { state: "signed_in", rest: [], isDefault: false },
          },
        });
      }
      if (url.pathname === "/api/accounts/limit-events") return Response.json({ events: [] });
      if (url.pathname === "/api/chat-provider") return Response.json({ baseUrl: "", hasKey: false, model: "" });
      return Response.json({ error: "not here" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
}

let root: ReturnType<typeof createRoot> | null = null;
const container = document.body.appendChild(document.createElement("div"));
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  scrolled.length = 0;
  localStorage.clear();
});

async function mount(sent: Sent[], state: DeviceState, address: string) {
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, device(sent, state), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  const rootRoute = router.createRootRoute({ component: () => <router.Outlet /> });
  const settings = router.createRoute({ getParentRoute: () => rootRoute, path: "settings", component: () => <AgentsSection /> });
  const routes = router.createRouter({
    routeTree: rootRoute.addChildren([settings]),
    history: router.createMemoryHistory({ initialEntries: [address] }),
  });
  await routes.load();
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const renderTree = (key = 0) => (
    <React.Fragment key={key}>
      <QueryClientProvider client={queries}>
        <MachineProvider machine={LOCAL}>
          <router.RouterProvider router={routes} />
        </MachineProvider>
      </QueryClientProvider>
    </React.Fragment>
  );
  let gen = 0;
  root = createRoot(container);
  await act(async () => root!.render(renderTree(gen)));
  await settle();
  // TanStack Router commits search transitions in a React transition that jsdom
  // does not automatically redraw on RouterProvider; redraw over the same router
  // and query cache when asserting post-navigation DOM updates (same pattern as
  // new-session-render.test.tsx).
  const syncRouter = async () => {
    await settle();
    await act(async () => {
      await routes.load();
      root!.render(renderTree(++gen));
    });
    await settle();
  };
  return { routes, syncRouter, queries };
}

const settle = (ms = 30) => act(async () => new Promise((resolve) => setTimeout(resolve, ms)));
async function until(what: string, check: () => boolean) {
  for (let i = 0; i < 100; i++) {
    if (check()) return;
    await settle(20);
  }
  assert.fail(`timed out waiting for ${what}`);
}
const $ = (selector: string) => document.querySelector<HTMLElement>(selector);
const byText = (selector: string, text: string) => [...document.querySelectorAll<HTMLElement>(selector)].find((el) => el.textContent?.trim() === text) ?? null;
const click = (el: HTMLElement | null) =>
  act(async () => {
    assert.ok(el, "the control is on the page");
    el.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  });

test("unified page renders page header, default bar, sortable accounts list, shared limit log, ACP, and Instant chat", async () => {
  const sent: Sent[] = [];
  await mount(
    sent,
    {
      agents: [agent("bub", "Bub", READY), agent("lab-agent", "Lab agent", listed(NOT_FOUND)), agent("new", "New one")],
      accounts: [
        accountFixture("acc-1", "Work Claude", "claude", "oauth_token"),
        accountFixture("acc-2", "Codex Prod", "codex", "env"),
      ],
    },
    "/settings?section=accounts",
  );
  await until("the cards and rows", () => document.querySelectorAll("[data-acp-card]").length === 3 && document.querySelectorAll("[data-account-row]").length === 2);
  assert.equal(document.querySelectorAll('[role="tablist"], [role="tab"]').length, 0, "no legacy tab strip");
  assert.deepEqual(
    [...document.querySelectorAll<HTMLElement>("[data-provider-section]")].map((el) => el.getAttribute("data-provider-section")),
    ["accounts", "acp", "chat"],
    "unified accounts section sits above ACP and Instant chat",
  );
  assert.deepEqual(sent.filter((request) => request.path.startsWith("/api/mcp-servers")), [], "accounts never requests MCP");
  assert.equal($("[data-agents-header] [data-accounts-count]")?.textContent?.trim(), "2 accounts");
  assert.equal($('[data-agents-header] [data-signal="failed"]')?.textContent, "1 cannot run", "page header summarizes ACP failure signal");
  assert.equal(document.querySelectorAll('[data-variant="primary"]').length, 1, "sole primary + add button at rest");
  assert.deepEqual(
    [...document.querySelectorAll<HTMLElement>("[data-default-row]")].map((el) => el.getAttribute("data-default-row")),
    ["claude", "codex", "agy"],
    "compact default bar has one row per CLI",
  );
  assert.deepEqual(
    [...document.querySelectorAll<HTMLElement>("[data-account-type]")].map((el) => el.getAttribute("data-account-type")),
    ["claude:oauth_token", "codex:env"],
    "leading type column shows both Claude OAuth and Codex env in one unified list",
  );
  assert.equal(document.querySelectorAll("[data-limit-log]").length, 1, "one shared CLI limit log");
  assert.equal($("[data-limit-log] [data-label]")?.textContent?.trim(), "Claude Code, Codex & Antigravity", "shared limit log carries an explicit scope label");
  assert.equal(scrolled.length, 0, "opening without a target stays at the top");

  assert.match($('[data-acp-card="bub"]')!.textContent!, /Bub.*bub --acp.*API_TOKEN.*ready to run.*checked 2 min ago/);
  const failing = $('[data-acp-card="lab-agent"] [data-signal="failed"]');
  assert.equal(failing?.textContent, "command not found");
  assert.match($('[data-acp-card="new"]')!.textContent!, /not checked yet/);
  assert.ok($("[data-add-card]"), "the grid ends with the add card");
  assert.equal($('[data-provider-header="acp"] [data-signal="failed"]')?.textContent, "1 cannot run", "explicit red signal on the ACP section header");
  assert.equal(localStorage.getItem("rh.settings.agents-tab"), null, "last-tab storage is gone");
});

test("deep links with provider= and legacy tab= highlight CLI rows or scroll to ACP and Instant chat", async () => {
  const sent: Sent[] = [];
  const sampleAccounts = [
    accountFixture("acc-1", "Work Claude", "claude", "oauth_token"),
    accountFixture("acc-2", "Codex Prod", "codex", "env"),
  ];
  await mount(sent, { agents: [], accounts: sampleAccounts }, "/settings?section=accounts&provider=codex");
  await until("codex default row highlighted", () => $('[data-default-row="codex"]')?.getAttribute("data-deep-highlight") === "true");
  assert.equal(document.activeElement?.id, "default-row-codex", "Codex default row receives focus");
  assert.equal($('[data-account-row="acc-2"]')?.getAttribute("data-deep-highlight"), "true", "first Codex account is highlighted too");

  await act(async () => root?.unmount());
  root = null;
  scrolled.length = 0;

  await mount(sent, { agents: [], accounts: sampleAccounts }, "/settings?section=accounts&tab=codex");
  await until("legacy tab=codex highlighted", () => $('[data-default-row="codex"]')?.getAttribute("data-deep-highlight") === "true");
  assert.equal(document.activeElement?.id, "default-row-codex", "legacy tab param still focuses and highlights Codex");

  await act(async () => root?.unmount());
  root = null;
  scrolled.length = 0;

  await mount(sent, { agents: [] }, "/settings?section=accounts&provider=chat");
  await until("provider=chat scrolled", () => scrolled.some((s) => s.id === "provider-chat"));
  assert.equal(document.activeElement?.id, "provider-heading-chat", "provider=chat focuses Instant chat heading");
});

test("cold-start deep link re-aligns target section after above-fold async data finishes loading", async () => {
  let releaseAccounts!: () => void;
  let releaseAcp!: () => void;
  const waitAccounts = new Promise<void>((resolve) => {
    releaseAccounts = resolve;
  });
  const waitAcp = new Promise<void>((resolve) => {
    releaseAcp = resolve;
  });
  const sent: Sent[] = [];
  await mount(
    sent,
    { agents: [agent("bub", "Bub", READY)], waitAccounts, waitAcp },
    "/settings?section=accounts&provider=chat",
  );
  await until("initial scroll to chat", () => scrolled.some((s) => s.id === "provider-chat"));
  assert.equal(document.activeElement?.id, "provider-heading-chat");

  // Clear initial scroll calls and resolve above-fold accounts + ACP data.
  scrolled.length = 0;
  await act(async () => {
    releaseAccounts();
    await new Promise((r) => setTimeout(r, 40));
  });
  await until("re-aligned after accounts loaded", () => scrolled.some((s) => s.id === "provider-chat"));

  scrolled.length = 0;
  await act(async () => {
    releaseAcp();
    await new Promise((r) => setTimeout(r, 40));
  });
  await until("re-aligned after ACP loaded", () => scrolled.some((s) => s.id === "provider-chat"));
  assert.equal(document.activeElement?.id, "provider-heading-chat", "focus remains on Instant chat heading");
});

test("cold-start deep link cancels re-alignment on keyboard scroll, scrollbar drag, or scrollTop drift", async () => {
  const cases: Array<{ label: string; trigger: (scrollRoot: HTMLElement) => void }> = [
    {
      label: "keyboard PageDown",
      trigger: () => window.dispatchEvent(new window.KeyboardEvent("keydown", { key: "PageDown", bubbles: true })),
    },
    {
      label: "keyboard ArrowDown",
      trigger: () => window.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })),
    },
    {
      label: "keyboard Space",
      trigger: () => window.dispatchEvent(new window.KeyboardEvent("keydown", { key: " ", bubbles: true })),
    },
    {
      label: "scrollbar pointerdown",
      trigger: (scrollRoot) => scrollRoot.dispatchEvent(new window.Event("pointerdown", { bubbles: true })),
    },
    {
      label: "scrollTop drift",
      trigger: (scrollRoot) => {
        scrollRoot.scrollTop = 180;
        scrollRoot.dispatchEvent(new window.Event("scroll"));
      },
    },
  ];

  for (const { label, trigger } of cases) {
    let releaseAccounts!: () => void;
    let releaseAcp!: () => void;
    const waitAccounts = new Promise<void>((resolve) => {
      releaseAccounts = resolve;
    });
    const waitAcp = new Promise<void>((resolve) => {
      releaseAcp = resolve;
    });
    const sent: Sent[] = [];
    await mount(
      sent,
      { agents: [agent("bub", "Bub", READY)], waitAccounts, waitAcp },
      "/settings?section=accounts&provider=chat",
    );
    await until(`${label}: initial scroll`, () => scrolled.some((s) => s.id === "provider-chat"));
    const scrollRoot = $("[data-settings-page]") as HTMLElement;
    assert.ok(scrollRoot, `${label}: settings page scroll container exists`);

    scrolled.length = 0;
    await act(async () => {
      trigger(scrollRoot);
    });
    await act(async () => {
      releaseAccounts();
      releaseAcp();
      await new Promise((r) => setTimeout(r, 40));
    });
    await until(`${label}: async ACP settled`, () => document.querySelectorAll("[data-acp-card]").length === 1);
    assert.equal(scrolled.length, 0, `${label}: cancels cold-start re-alignment`);

    await act(async () => root?.unmount());
    root = null;
    scrolled.length = 0;
  }
});

test("keyboard reordering on drag handle and ⋯ menu move up/down update list order, announce via live region, and persist to localStorage", async () => {
  const sent: Sent[] = [];
  const sampleAccounts = [
    accountFixture("acc-1", "First Claude", "claude", "oauth_token"),
    accountFixture("acc-2", "Second Env", "claude", "env"),
    accountFixture("acc-3", "Third Codex", "codex", "env"),
  ];
  await mount(sent, { agents: [], accounts: sampleAccounts }, "/settings?section=accounts");
  await until("three unified rows", () => document.querySelectorAll("[data-account-row]").length === 3);

  const rowIds = () => [...document.querySelectorAll<HTMLElement>("[data-account-row]")].map((r) => r.getAttribute("data-account-row"));
  assert.deepEqual(rowIds(), ["acc-1", "acc-2", "acc-3"]);

  // 0. Pressing ArrowUp/ArrowDown WITHOUT Space/Enter grab does NOT reorder or write localStorage (L1).
  const firstHandle = $('[data-drag-handle="acc-1"]')!;
  assert.equal(firstHandle.getAttribute("aria-roledescription"), "sortable");
  await act(async () => {
    firstHandle.focus();
    firstHandle.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
    firstHandle.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true, cancelable: true }));
  });
  assert.deepEqual(rowIds(), ["acc-1", "acc-2", "acc-3"], "ungrabbed arrow keys never reorder rows");
  assert.deepEqual(readAccountOrder(LOCAL), [], "ungrabbed arrow keys never write localStorage");
  assert.equal($("[data-reorder-status]")?.textContent ?? "", "", "ungrabbed arrow keys do not emit reorder announcement");

  // 1. Space grab → ArrowDown → Space drop on first handle.
  await act(async () => {
    firstHandle.focus();
    firstHandle.dispatchEvent(new window.KeyboardEvent("keydown", { key: " ", bubbles: true, cancelable: true }));
  });
  assert.equal($('[data-account-row="acc-1"]')?.getAttribute("data-keyboard-grabbed"), "true");
  assert.match($("[data-reorder-status]")?.textContent ?? "", /Grabbed First Claude, position 1 of 3/);

  await act(async () => {
    $('[data-drag-handle="acc-1"]')!.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
  });
  assert.deepEqual(rowIds(), ["acc-2", "acc-1", "acc-3"]);
  assert.match($("[data-reorder-status]")?.textContent ?? "", /Moved First Claude to position 2 of 3/);
  assert.equal(document.activeElement?.getAttribute("data-drag-handle"), "acc-1", "focus stays on moved handle");

  await act(async () => {
    $('[data-drag-handle="acc-1"]')!.dispatchEvent(new window.KeyboardEvent("keydown", { key: " ", bubbles: true, cancelable: true }));
  });
  assert.equal($('[data-account-row="acc-1"]')?.getAttribute("data-keyboard-grabbed"), null);
  assert.match($("[data-reorder-status]")?.textContent ?? "", /Dropped First Claude at position 2 of 3/);
  assert.deepEqual(readAccountOrder(LOCAL), ["acc-2", "acc-1", "acc-3"], "order persisted to localStorage");

  // 2. Escape during keyboard grab restores original order and announces cancellation.
  await act(async () => {
    $('[data-drag-handle="acc-1"]')!.dispatchEvent(new window.KeyboardEvent("keydown", { key: " ", bubbles: true, cancelable: true }));
  });
  await act(async () => {
    $('[data-drag-handle="acc-1"]')!.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
  });
  assert.deepEqual(rowIds(), ["acc-2", "acc-3", "acc-1"]);
  await act(async () => {
    $('[data-drag-handle="acc-1"]')!.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  });
  assert.deepEqual(rowIds(), ["acc-2", "acc-1", "acc-3"], "Escape restores pre-grab order");
  assert.match($("[data-reorder-status]")?.textContent ?? "", /Reordering cancelled/);

  // 3. Enter grab → ArrowUp → Enter drop on third handle.
  await act(async () => {
    const h3 = $('[data-drag-handle="acc-3"]')!;
    h3.focus();
    h3.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  });
  assert.match($("[data-reorder-status]")?.textContent ?? "", /Grabbed Third Codex, position 3 of 3/);
  await act(async () => {
    $('[data-drag-handle="acc-3"]')!.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true, cancelable: true }));
  });
  assert.deepEqual(rowIds(), ["acc-2", "acc-3", "acc-1"]);
  await act(async () => {
    $('[data-drag-handle="acc-3"]')!.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  });
  assert.match($("[data-reorder-status]")?.textContent ?? "", /Dropped Third Codex at position 2 of 3/);

  // 4. ⋯ menu move up / move down works via UI popup.
  await click($('[data-testid="actions-account-acc-1"]'));
  await until("menu open", () => !!$('[data-testid="move-up-acc-1"]'));
  await click($('[data-testid="move-up-acc-1"]'));
  await until("moved via menu", () => rowIds().join(",") === "acc-2,acc-1,acc-3");
  assert.deepEqual(readAccountOrder(LOCAL), ["acc-2", "acc-1", "acc-3"]);
});

test("cold-start provider deep link does not steal focus when the user already tabbed away before accounts resolve", async () => {
  let releaseAccounts!: () => void;
  const waitAccounts = new Promise<void>((resolve) => {
    releaseAccounts = resolve;
  });
  const sent: Sent[] = [];
  await mount(
    sent,
    {
      agents: [],
      accounts: [accountFixture("codex-1", "Codex One", "codex", "env")],
      waitAccounts,
    },
    "/settings?section=accounts&provider=codex",
  );
  await until("fallback heading focused while accounts load", () => document.activeElement?.id === "provider-heading-accounts");

  // User tabs onto `+ add` before accounts finish loading.
  const addBtn = $("[data-add-entry]")!;
  await act(async () => {
    addBtn.focus();
  });
  assert.equal(document.activeElement, addBtn);

  await act(async () => {
    releaseAccounts();
    await new Promise((r) => setTimeout(r, 40));
  });
  await until("codex default row mounted", () => !!$('[data-default-row="codex"]'));
  assert.equal(document.activeElement, addBtn, "focus stays where the user tabbed instead of jumping to default-row-codex");
});

test("cross-tab storage sync preserves newly created account order from another tab and merges local reorders", async () => {
  const sent: Sent[] = [];
  const state: DeviceState = {
    agents: [],
    accounts: [
      accountFixture("acc-1", "Alpha", "claude", "oauth_token"),
      accountFixture("acc-2", "Beta", "claude", "env"),
    ],
  };
  const { queries } = await mount(sent, state, "/settings?section=accounts");
  await until("two initial rows", () => document.querySelectorAll("[data-account-row]").length === 2);

  const rowIds = () => [...document.querySelectorAll<HTMLElement>("[data-account-row]")].map((r) => r.getAttribute("data-account-row"));
  assert.deepEqual(rowIds(), ["acc-1", "acc-2"]);

  // Tab B creates `acc-new` and puts it first, writing localStorage and firing `storage` in Tab A
  // while Tab A still holds stale `[acc-1, acc-2]`.
  const storageKey = machineStorageKey(LOCAL, ACCOUNT_ORDER_NAME);
  localStorage.setItem(storageKey, JSON.stringify(["acc-new", "acc-1", "acc-2"]));
  await act(async () => {
    window.dispatchEvent(new window.StorageEvent("storage", { key: storageKey }));
    await new Promise((r) => setTimeout(r, 30));
  });
  assert.deepEqual(
    readAccountOrder(LOCAL),
    ["acc-new", "acc-1", "acc-2"],
    "stale cache must not prune a cross-tab newly created account id on storage event",
  );

  // Tab A reorders `acc-2` above `acc-1` before fetching `acc-new`: write must merge against latest localStorage.
  await click($('[data-testid="actions-account-acc-2"]'));
  await until("menu open for acc-2", () => !!$('[data-testid="move-up-acc-2"]'));
  await click($('[data-testid="move-up-acc-2"]'));
  await until("acc-2 moved ahead of acc-1", () => rowIds().join(",") === "acc-2,acc-1");
  assert.deepEqual(
    readAccountOrder(LOCAL),
    ["acc-new", "acc-2", "acc-1"],
    "local reorder merges with latest localStorage and keeps cross-tab acc-new at slot 0",
  );

  // Once Tab A refreshes accounts and receives `acc-new`, it renders first.
  state.accounts = [...state.accounts!, accountFixture("acc-new", "Cross-Tab New", "codex", "env")];
  await act(async () => {
    await queries.invalidateQueries({ queryKey: accountsKey(LOCAL) });
  });
  await until("three rows including acc-new", () => document.querySelectorAll("[data-account-row]").length === 3);
  assert.deepEqual(rowIds(), ["acc-new", "acc-2", "acc-1"]);

  // Genuine deletion of `acc-2` DOES prune `acc-2` once the settled server list drops it.
  state.accounts = state.accounts.filter((a) => (a as { id: string }).id !== "acc-2");
  await act(async () => {
    await queries.invalidateQueries({ queryKey: accountsKey(LOCAL) });
  });
  await until("two rows after acc-2 removed", () => document.querySelectorAll("[data-account-row]").length === 2);
  assert.deepEqual(readAccountOrder(LOCAL), ["acc-new", "acc-1"]);
  // Cleanup helper reference check (ensures writeAccountOrder import stays covered).
  writeAccountOrder(LOCAL, ["acc-new", "acc-1"]);
});

test("older server omitting Claude rotation field renders no Codex tooltip on Claude rows", async () => {
  const sent: Sent[] = [];
  const oldClaude = accountFixture("old-claude", "Legacy Claude", "claude", "oauth_token", { rotation: undefined });
  const codexAcc = accountFixture("codex-1", "Codex Key", "codex", "env", { rotation: false });
  await mount(sent, { agents: [], accounts: [oldClaude, codexAcc] }, "/settings?section=accounts");
  await until("two rows mounted", () => document.querySelectorAll("[data-account-row]").length === 2);

  const claudeRot = $('[data-account-row="old-claude"] [data-account-rotation]')!;
  assert.equal(claudeRot.textContent?.trim(), "", "legacy Claude row without rotation renders blank alignment cell");
  assert.equal(claudeRot.querySelector('[title*="Codex"]'), null, "legacy Claude row never displays Codex tooltip");
  assert.equal(claudeRot.querySelector('[aria-label*="Codex"]'), null, "legacy Claude row never sets Codex aria-label");

  const codexRot = $('[data-account-row="codex-1"] [data-account-rotation]')!;
  assert.equal(codexRot.textContent?.trim(), "—", "Codex row keeps muted dash placeholder");
  assert.ok(codexRot.querySelector('[title="Codex does not support auto-rotation"]'), "Codex row keeps Codex tooltip");
});

test("two-step + add modal supports back navigation, Escape close, Codex env creation, and ACP handoff", async () => {
  const sent: Sent[] = [];
  await mount(sent, { agents: [], accounts: [] }, "/settings?section=accounts");
  await until("add button", () => !!$("[data-add-entry]"));

  // Step 1: lists all 8 provider × kind choices (Claude 3, Antigravity 2 without env, Codex 2, ACP).
  await click($("[data-add-entry]"));
  await until("step 1 visible", () => !!$('[data-add-modal-step="pick"]'));
  assert.deepEqual(
    [...document.querySelectorAll<HTMLElement>("[data-add-type]")].map((b) => b.getAttribute("data-add-type")),
    ["claude-local", "claude-oauth", "claude-env", "agy-local", "agy-native", "codex-local", "codex-env", "acp"],
  );
  assert.equal($('[data-add-type="agy-env"]'), null, "Antigravity does not expose env in the modal");

  // Step 2 (Claude local): pre-fills default label, takes no password/env input, submits kind: "local", then disables duplicate in Step 1.
  await click($('[data-add-type="claude-local"]'));
  await until("claude-local step 2", () => !!$('[data-add-modal-step="claude-local"]'));
  const localLabel = $('[data-add-modal-step="claude-local"] input') as HTMLInputElement;
  assert.equal(localLabel.value, "Local login", "pre-filled default label");
  assert.equal($('[data-add-modal-step="claude-local"] input[type="password"]'), null, "no password field for local login");
  assert.equal($('[data-add-modal-step="claude-local"] textarea'), null, "no env textarea for local login");
  await click(byText('[data-add-modal-step="claude-local"] button', "add account"));
  await until("local account created", () =>
    sent.some((s) => s.method === "POST" && s.path === "/api/accounts" && (s.body as { kind?: string })?.kind === "local"),
  );
  const localPost = sent.find((s) => s.method === "POST" && s.path === "/api/accounts" && (s.body as { kind?: string })?.kind === "local");
  assert.deepEqual(localPost?.body, { label: "Local login", provider: "claude", kind: "local" });
  await until("modal closed after local create", () => !$("[data-add-modal-step]"));

  // Reopen Step 1: Claude local login is now disabled and marked already added; Antigravity & Codex local remain enabled.
  await click($("[data-add-entry]"));
  await until("step 1 visible again", () => !!$('[data-add-modal-step="pick"]'));
  const claudeLocalBtn = $('[data-add-type="claude-local"]') as HTMLButtonElement;
  assert.equal(claudeLocalBtn.disabled, true, "duplicate local login is disabled");
  assert.equal(claudeLocalBtn.getAttribute("data-already-added"), "true");
  assert.match(claudeLocalBtn.textContent ?? "", /Already added as Local login/);
  assert.equal(($('[data-add-type="agy-local"]') as HTMLButtonElement).disabled, false);
  assert.equal(($('[data-add-type="codex-local"]') as HTMLButtonElement).disabled, false);

  // Step 2 (Claude OAuth): offers wizard & paste, back button returns to Step 1 and restores focus.
  await click($('[data-add-type="claude-oauth"]'));
  await until("claude-oauth step 2", () => !!$('[data-add-modal-step="claude-oauth"]'));
  assert.ok($('[data-oauth-method="wizard"]'));
  assert.ok($('[data-oauth-method="paste"]'));
  await click($("[data-add-back]"));
  await until("back at step 1", () => !!$('[data-add-modal-step="pick"]'));
  assert.equal(document.activeElement?.getAttribute("data-add-type"), "claude-oauth", "focus returns to chosen type");

  // Step 2 (Codex env): submits POST /api/accounts and closes modal.
  await click($('[data-add-type="codex-env"]'));
  await until("codex-env step 2", () => !!$('[data-add-modal-step="codex-env"]'));
  const labelInput = $('[data-add-modal-step="codex-env"] input') as HTMLInputElement;
  const envBox = $('[data-add-modal-step="codex-env"] textarea') as HTMLTextAreaElement;
  assert.ok(labelInput && envBox);
  await act(async () => {
    const setVal = (el: HTMLInputElement | HTMLTextAreaElement, val: string) => {
      const proto = el instanceof window.HTMLTextAreaElement ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value")!.set!.call(el, val);
      el.dispatchEvent(new window.Event("input", { bubbles: true }));
    };
    setVal(labelInput, "Codex CI Key");
    setVal(envBox, "OPENAI_API_KEY=sk-1");
  });
  await click(byText('[data-add-modal-step="codex-env"] button', "add account"));
  await until("codex env account created", () =>
    sent.some((s) => s.method === "POST" && s.path === "/api/accounts" && (s.body as { kind?: string })?.kind === "env"),
  );
  const post = sent.find((s) => s.method === "POST" && s.path === "/api/accounts" && (s.body as { kind?: string })?.kind === "env");
  assert.deepEqual(post?.body, {
    label: "Codex CI Key",
    provider: "codex",
    kind: "env",
    env: "OPENAI_API_KEY=sk-1",
  });
  await until("modal closed after create", () => !$("[data-add-modal-step]"));

  // Reopen and pick ACP agent: hands off directly to ACP's AgentDialog preset picker with focus on the first preset, and returns to `+ add` on close.
  await click($("[data-add-entry]"));
  await until("step 1 reopened", () => !!$('[data-add-modal-step="pick"]'));
  await click($('[data-add-type="acp"]'));
  await until("ACP preset picker opened", () => !!$('[data-acp-choice="opencode"]'));
  assert.equal($("[data-add-modal-step]"), null, "AddAccountModal closed during handoff");
  const firstPreset = document.querySelector<HTMLElement>('[role="dialog"] [data-acp-choice]');
  assert.ok(firstPreset, "ACP preset picker renders presets");
  assert.equal(document.activeElement, firstPreset, "focus lands on the first preset inside ACP AgentDialog");

  // Escape closes the dialog cleanly and returns focus to the `+ add` button.
  await act(async () => {
    document.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  });
  await until("ACP dialog closed on Escape", () => !$('[data-acp-choice="opencode"]'));
  assert.equal(document.activeElement, $("[data-add-entry]"), "focus returns to + add button after closing AgentDialog");
});

test("deep-linking an ACP agent scrolls to its card, opens details, and clears agent param on close", async () => {
  const sent: Sent[] = [];
  const state = { agents: [agent("bub", "Bub", READY), agent("lab-agent", "Lab agent", listed(NOT_FOUND))], full: { "lab-agent": NOT_FOUND } };
  const { routes, syncRouter } = await mount(sent, state, "/settings?section=accounts&tab=acp&agent=lab-agent");
  await until("the details", () => !!$('[data-acp-details="lab-agent"]'));
  assert.ok(scrolled.some((s) => s.id === "provider-acp"), "scrolls to ACP section");
  assert.ok(scrolled.some((s) => s.card === "lab-agent"), "scrolls to the named agent card");

  const closeBtn = document.querySelector<HTMLElement>('[role="dialog"] button[aria-label="close"]');
  assert.ok(closeBtn, "details dialog renders a close button");
  await click(closeBtn);
  await until("agent param cleared", () => new URLSearchParams(routes.state.location.searchStr).get("agent") === null);
  assert.equal(new URLSearchParams(routes.state.location.searchStr).get("provider"), "acp");
  await syncRouter();
  assert.equal($('[data-acp-details="lab-agent"]'), null, "details dialog unmounts after address clears");
});

test("the details the address names show the check's error, and a running turn refuses the removal", async () => {
  const sent: Sent[] = [];
  const state = { agents: [agent("lab-agent", "Lab agent", listed(NOT_FOUND))], full: { "lab-agent": NOT_FOUND }, remove: 409 };
  const { routes } = await mount(sent, state, "/settings?section=accounts&tab=acp&agent=lab-agent");
  await until("the details", () => !!$('[data-acp-details="lab-agent"]'));
  await until("the error", () => !!$('[data-acp-details] pre[data-signal="failed"]'));
  assert.match($('[data-acp-details] pre[data-signal="failed"]')!.textContent!, /no such executable[\s\S]*PATH=/);
  assert.ok(sent.some((s) => s.method === "GET" && s.path === "/api/acp/agents/lab-agent/check"), "read from the check's own route");

  await click(byText("[data-acp-details] button", "delete…"));
  assert.match($("[data-acp-remove-confirm]")!.textContent!, /Delete Lab agent\? Its 0 sessions stay readable/);
  await click(byText("[data-acp-remove-confirm] button", "delete"));
  await until("the refusal", () => /running a turn/.test($("[data-acp-details]")?.textContent ?? ""));
  assert.ok(sent.some((s) => s.method === "DELETE" && s.path === "/api/acp/agents/lab-agent"));
  assert.ok($("[data-acp-details]"), "the dialog stays, saying why");

  await click(byText("[data-acp-remove-confirm] button", "cancel"));
  await click(byText("[data-acp-details] button", "check again"));
  await until("the check", () => sent.some((s) => s.method === "POST" && s.path === "/api/acp/agents/lab-agent/check"));
  assert.equal(new URLSearchParams(routes.state.location.searchStr).get("agent"), "lab-agent");
});

test("a check the device refuses to run says why in the details", async () => {
  const sent: Sent[] = [];
  await mount(sent, { agents: [agent("lab-agent", "Lab agent", listed(NOT_FOUND))], full: { "lab-agent": NOT_FOUND }, checkRefused: true }, "/settings?section=accounts&tab=acp&agent=lab-agent");
  await until("the details", () => !!$('[data-acp-details="lab-agent"]'));
  await click(byText("[data-acp-details] button", "check again"));
  await until("the refusal", () => /a limited device cannot do this/.test($('[data-acp-details] p[data-signal="failed"]')?.textContent ?? ""));
});

test("a device that does not manage the computer is told why the error is not shown", async () => {
  const sent: Sent[] = [];
  await mount(sent, { agents: [agent("lab-agent", "Lab agent", listed(NOT_FOUND))], fullRefused: true }, "/settings?section=accounts&tab=acp&agent=lab-agent");
  await until("the details", () => !!$('[data-acp-details="lab-agent"]'));
  await until("the line", () => !!$("[data-acp-withheld]"));
  assert.equal($("[data-acp-withheld]")!.textContent, "only a full device can see why it failed");
  assert.match($("[data-acp-details]")!.textContent!, /command not found/, "how it ended is still there");
  assert.equal($('[data-acp-details] pre[data-signal="failed"]'), null, "no error well");
  assert.equal($('[data-acp-details] p[data-signal="failed"]'), null, "and no error: the refusal is expected");
});

test("a model list that leaves an agent's models out says how many, and why", async () => {
  const { ModelSourceHint } = await import("../src/features/sessions/composer-controls.js");
  root = createRoot(container);
  await act(async () => root!.render(<ModelSourceHint fallback={false} hidden={2} />));
  assert.equal($('[data-signal="warn"]')?.getAttribute("title"), "2 of the agent's models are not shown: their ids look like credentials");
  await act(async () => root!.render(<ModelSourceHint fallback={false} />));
  assert.equal($('[data-signal="warn"]'), null, "nothing left out, nothing said");
});

test("with no agent, a preset starts the add dialog filled in, which stays open on a failed check", async () => {
  const sent: Sent[] = [];
  const state = { agents: [] as unknown[], check: NOT_FOUND };
  await mount(sent, state, "/settings?section=accounts&tab=acp");
  await until("the presets", () => document.querySelectorAll("[data-acp-preset]").length === 2);
  assert.match($('[data-acp-preset="opencode"]')!.textContent!, /OpenCode.*opencode acp.*on PATH/);
  assert.match($('[data-acp-preset="bub"]')!.textContent!, /not on PATH/);

  await click($('[data-acp-preset="opencode"] button'));
  await until("the form", () => !!$('[data-acp-form="new"]'));
  const command = $('[data-acp-form] input.font-mono') as HTMLInputElement;
  assert.equal(command.value, "opencode", "the preset's command, editable");
  await click(byText('[data-acp-form] button', "add and check"));
  await until("the check", () => sent.some((s) => s.path === "/api/acp/agents/opencode/check"));
  const put = sent.find((s) => s.method === "PUT");
  assert.equal(put?.path, "/api/acp/agents/opencode", "a preset's agent keeps its id");
  assert.deepEqual(put?.body, { name: "OpenCode", command: "opencode", args: ["acp"] });
  await until("the error", () => !!$('[data-acp-check] pre[data-signal="failed"]'));
  assert.ok($("[data-acp-form]"), "a failed check keeps the dialog open, with the error");
});

test("deep-linking add=claude-env or add=codex-env opens the env form, clears add, and returns focus to the env card on back", async () => {
  for (const [provider, step] of [
    ["claude", "claude-env"],
    ["codex", "codex-env"],
  ] as const) {
    const sent: Sent[] = [];
    const { routes } = await mount(sent, { agents: [], accounts: [] }, `/settings?section=accounts&provider=${provider}&add=${step}`);
    await until(`${step} modal step opened`, () => !!$(`[data-add-modal-step="${step}"]`));
    assert.ok($(`[data-add-modal-step="${step}"] textarea`), `${step}: env textarea is ready`);
    await until(`${step}: add search param cleared`, () => new URLSearchParams(routes.state.location.searchStr).get("add") === null);

    await click($("[data-add-back]"));
    await until(`${step}: returned to pick step`, () => !!$('[data-add-modal-step="pick"]'));
    assert.equal(
      document.activeElement?.getAttribute("data-add-type"),
      step,
      `${step}: clicking back restores focus to the env card`,
    );

    await act(async () => root?.unmount());
    root = null;
    scrolled.length = 0;
  }
});
