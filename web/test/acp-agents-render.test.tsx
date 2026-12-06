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
const { AgentsJumpBar, AgentsSection } = await import("../src/features/settings/agents/agents-section.js");
const { NO_SIGNAL } = await import("../src/features/settings/agents/agents-tabs.js");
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
      if (url.pathname === "/api/accounts") {
        if (state.waitAccounts) await state.waitAccounts;
        return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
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
  return { routes, syncRouter };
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

test("all providers render on one sheet with section headers, signals, and no legacy tab strip or stored tab", async () => {
  const sent: Sent[] = [];
  await mount(
    sent,
    { agents: [agent("bub", "Bub", READY), agent("lab-agent", "Lab agent", listed(NOT_FOUND)), agent("new", "New one")] },
    "/settings?section=accounts",
  );
  await until("the cards", () => document.querySelectorAll("[data-acp-card]").length === 3);
  assert.equal(document.querySelectorAll('[role="tablist"], [role="tab"]').length, 0, "no legacy tab strip");
  assert.deepEqual(
    [...document.querySelectorAll<HTMLElement>("[data-provider-section]")].map((el) => el.getAttribute("data-provider-section")),
    ["claude", "codex", "acp", "chat"],
    "all four provider sections (including Instant chat) render on one page",
  );
  assert.deepEqual(
    [...document.querySelectorAll<HTMLElement>("[data-provider-jump]")].map((el) => el.getAttribute("data-provider-jump")),
    ["claude", "codex", "acp", "chat"],
    "sticky jump bar covers all four providers",
  );
  assert.ok($("[data-sheet]")?.parentElement?.className.includes("scroll-pt-9"), "scroll container reserves padding for sticky jump bar");
  assert.equal(document.querySelectorAll("[data-limit-log]").length, 1, "one shared CLI limit log");
  assert.equal($("[data-limit-log] [data-label]")?.textContent?.trim(), "Claude Code & Codex", "shared limit log carries an explicit scope label");
  assert.equal(
    document.querySelector('[data-provider-section="claude"] [data-accounts-section] [data-label]')?.nextElementSibling,
    null,
    "embedded ACCOUNTS sub-label does not duplicate the section header count",
  );
  assert.equal(scrolled.length, 0, "opening without a target stays at the top");
  assert.equal($('[data-provider-jump="claude"]')?.getAttribute("aria-current"), "location");

  assert.match($('[data-acp-card="bub"]')!.textContent!, /Bub.*bub --acp.*API_TOKEN.*ready to run.*checked 2 min ago/);
  const failing = $('[data-acp-card="lab-agent"] [data-signal="failed"]');
  assert.equal(failing?.textContent, "command not found");
  assert.match($('[data-acp-card="new"]')!.textContent!, /not checked yet/);
  assert.ok($("[data-add-card]"), "the grid ends with the add card");

  assert.equal($('[data-provider-header="acp"] [data-signal="failed"]')?.textContent, "1 cannot run", "explicit red signal on the ACP section header");
  assert.equal($('[data-provider-jump="acp"] [data-signal="failed"]')?.textContent, "1", "compact red count on the sticky jump bar");
  assert.equal(localStorage.getItem("rh.settings.agents-tab"), null, "last-tab storage is gone");
});

test("deep links with provider= and legacy tab= scroll and focus the target provider section", async () => {
  const sent: Sent[] = [];
  await mount(sent, { agents: [] }, "/settings?section=accounts&provider=codex");
  await until("codex section scrolled", () => scrolled.some((s) => s.id === "provider-codex"));
  assert.equal(document.activeElement?.id, "provider-heading-codex", "provider heading receives focus");
  assert.equal($('[data-provider-jump="codex"]')?.getAttribute("aria-current"), "location");

  await act(async () => root?.unmount());
  root = null;
  scrolled.length = 0;

  await mount(sent, { agents: [] }, "/settings?section=accounts&tab=codex");
  await until("legacy tab=codex scrolled", () => scrolled.some((s) => s.id === "provider-codex"));
  assert.equal(document.activeElement?.id, "provider-heading-codex", "legacy tab param still focuses the section heading");
  assert.equal($('[data-provider-jump="codex"]')?.getAttribute("aria-current"), "location");

  await act(async () => root?.unmount());
  root = null;
  scrolled.length = 0;

  await mount(sent, { agents: [] }, "/settings?section=accounts&provider=chat");
  await until("provider=chat scrolled", () => scrolled.some((s) => s.id === "provider-chat"));
  assert.equal(document.activeElement?.id, "provider-heading-chat", "provider=chat focuses Instant chat heading");
  assert.equal($('[data-provider-jump="chat"]')?.getAttribute("aria-current"), "location");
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
    const scrollRoot = $("[data-sheet]")?.parentElement as HTMLElement;
    assert.ok(scrollRoot, `${label}: sheet scroll container exists`);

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

test("AgentsJumpBar scrolls the active anchor into view horizontally when the bar overflows", async () => {
  const signals = { claude: NO_SIGNAL, codex: NO_SIGNAL, acp: NO_SIGNAL, chat: NO_SIGNAL };
  root = createRoot(container);
  await act(async () => {
    root!.render(<AgentsJumpBar active="claude" onJump={() => {}} signals={signals} />);
  });
  const nav = $("[data-provider-nav]") as HTMLElement;
  const chatAnchor = $('[data-provider-jump="chat"]') as HTMLElement;
  const claudeAnchor = $('[data-provider-jump="claude"]') as HTMLElement;
  assert.ok(nav && chatAnchor && claudeAnchor);

  const navScrollCalls: Array<{ left?: number }> = [];
  Object.defineProperty(nav, "scrollWidth", { configurable: true, value: 440 });
  Object.defineProperty(nav, "clientWidth", { configurable: true, value: 320 });
  nav.scrollLeft = 0;
  nav.scrollTo = ((opts: { left?: number }) => {
    navScrollCalls.push(opts);
    if (typeof opts.left === "number") nav.scrollLeft = opts.left;
  }) as typeof nav.scrollTo;
  nav.getBoundingClientRect = () => ({ left: 0, right: 320, top: 0, bottom: 36, width: 320, height: 36, x: 0, y: 0, toJSON() {} });
  chatAnchor.getBoundingClientRect = () => ({ left: 330, right: 420, top: 0, bottom: 36, width: 90, height: 36, x: 330, y: 0, toJSON() {} });
  claudeAnchor.getBoundingClientRect = () => ({ left: -80, right: 10, top: 0, bottom: 36, width: 90, height: 36, x: -80, y: 0, toJSON() {} });

  scrolled.length = 0;
  await act(async () => {
    root!.render(<AgentsJumpBar active="chat" onJump={() => {}} signals={signals} />);
  });
  assert.equal(scrolled.length, 0, "does not invoke vertical scrollIntoView on the page");
  assert.equal(navScrollCalls.length, 1);
  assert.equal(navScrollCalls[0]?.left, 112, "scrolls nav right so active chat anchor sits 12px inside the right edge");

  await act(async () => {
    root!.render(<AgentsJumpBar active="claude" onJump={() => {}} signals={signals} />);
  });
  assert.equal(navScrollCalls.length, 2);
  assert.equal(navScrollCalls[1]?.left, 20, "scrolls nav left when active anchor is clipped on the left");
});

test("clicking a jump-bar anchor scrolls and focuses the target section and updates the address", async () => {
  const sent: Sent[] = [];
  const { routes } = await mount(sent, { agents: [agent("bub", "Bub", READY)] }, "/settings?section=accounts");
  await until("the cards", () => document.querySelectorAll("[data-acp-card]").length === 1);
  assert.equal(scrolled.length, 0);

  await click($('[data-provider-jump="acp"]'));
  assert.ok(scrolled.some((s) => s.id === "provider-acp"), "jump link scrolls the ACP section into view");
  assert.equal(document.activeElement?.id, "provider-heading-acp", "jump link moves focus to the ACP heading");
  assert.equal($('[data-provider-jump="acp"]')?.getAttribute("aria-current"), "location");
  const params = new URLSearchParams(routes.state.location.searchStr);
  assert.equal(params.get("provider"), "acp");
  assert.equal(params.get("tab"), null);
});

test("opening add-account forms across Claude Code and Codex keeps at most one primary button", async () => {
  const sent: Sent[] = [];
  await mount(sent, { agents: [] }, "/settings?section=accounts");
  await until("both add buttons", () => !!$('[data-add-account="claude"]') && !!$('[data-add-account="codex"]'));
  assert.equal(document.querySelectorAll('[data-variant="primary"]').length, 0, "at rest neither add button is primary");

  await click($('[data-add-account="claude"]'));
  assert.equal(document.querySelectorAll('[data-variant="primary"]').length, 1, "opening Claude form shows one primary action");
  await click($('[data-add-account="codex"]'));
  assert.equal(document.querySelectorAll('[data-variant="primary"]').length, 1, "opening Codex form closes Claude form to keep V10");
  assert.ok($('[data-add-account="claude"]'), "Claude add button returns when Codex form takes over");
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
