// Account last-run model continuity when a Claude account's model list cannot
// be read (`source: "fallback"`), across NewSessionView (desktop + mobile),
// ChatHome, and ScheduleEditor.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { propsOf, until } from "./live-dom.js";
import { bootLiveTest, flush, noopSocket } from "./live-harness.js";

const { first, openLocalMachine, createRoot, QueryClient, QueryClientProvider, router, MachineProvider, LOCAL, container } =
  await bootLiveTest({ queryBody: true });
const { createGlobalFeedStore, GlobalFeedContext } = await import("../src/app/global-feed.js");
const { NewSessionView } = await import("../src/features/sessions/new-session-view.js");
const { ChatHome } = await import("../src/features/chat/chat-home.js");
const { ScheduleEditor } = await import("../src/features/schedule/editor/schedule-editor.js");
const { newForm } = await import("../src/features/schedule/editor/editor-model.js");
const { MODEL_FALLBACK } = await import("../src/features/sessions/composer-controls.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];
type StartSessionSchedule = import("../src/features/schedule/approval-model.js").StartSessionSchedule;
type GlobalFeedStore = import("../src/app/global-feed.js").GlobalFeedStore;
type MachineKey = import("../src/lib/machines/key.js").MachineKey;

const LOCAL_ID = "00000000-0000-4000-8000-000000000000";
const GATEWAY_A_ID = "11111111-1111-4111-8111-111111111111";
const GATEWAY_B_ID = "22222222-2222-4222-8222-222222222222";

function setViewportWide(wide: boolean) {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: query.includes("768px") ? wide : false,
      media: query,
      onchange: null,
      addEventListener() {},
      removeEventListener() {},
      addListener() {},
      removeListener() {},
      dispatchEvent: () => false,
    }),
  });
}

function makeAccount(id: string, label: string, kind: "local" | "env" | "oauth_token") {
  return {
    id,
    label,
    kind,
    provider: "claude",
    usageEnabled: kind !== "env",
    rotation: kind !== "env",
    rest: [],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-01T00:00:00Z",
  };
}

function makeSession(
  id: string,
  accountId: string | null,
  updatedAt: string,
  source: "claude" | "codex" = "claude",
): SessionSummary {
  return {
    id,
    source,
    accountId,
    title: `session ${id}`,
    cwd: "/home/demo/app",
    gitBranch: null,
    repoKey: null,
    filePath: `/tmp/${id}.jsonl`,
    sizeBytes: 128,
    createdAt: updatedAt,
    updatedAt,
    attentionAt: null,
    unread: false,
    unreadCount: 0,
    status: "idle",
    activity: "idle",
    scope: "owned",
    resident: null as never,
  };
}

const PROBED_OPUS = {
  models: [
    { id: "opus", label: "claude-opus-5-6", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
    { id: "sonnet", label: "claude-sonnet-5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
  ],
  source: "cache",
};

const FALLBACK_LIST = {
  models: MODEL_FALLBACK.claude,
  source: "fallback",
};

interface Sent {
  method: string;
  path: string;
  query: string;
  body: Record<string, unknown> | null;
}

interface DeviceOptions {
  accounts: ReturnType<typeof makeAccount>[];
  modelMap: Record<string, { models: unknown[]; source: string }>;
  defaultStartId?: string | null;
  sessions?: SessionSummary[];
  bulkPrefs?: {
    defaults: Record<string, { model?: string; effort?: string; permission?: string }>;
    sessions: Record<string, { model?: string; effort?: string; permission?: string }>;
  };
  /** Server-side per-session prefs (e.g. freshly created rows not yet in stale bulk cache). */
  serverSessionPrefs?: Record<string, { model?: string; effort?: string; permission?: string }>;
  /** Optional hook to delay or fail `GET /api/composer-prefs/{source}/{id}`. */
  onSinglePrefs?: (source: string, id: string) => Promise<Response | null>;
  /** Optional hook to delay or fail `GET /api/models`. */
  onModels?: (accountId: string | null) => Promise<Response | null>;
  /** Called when `POST /api/sessions/new` succeeds so tests can push to feed store. */
  onSessionCreated?: (id: string, body: Record<string, unknown>) => void;
}

function makeDevice(sent: Sent[], opts: DeviceOptions): Transport {
  let seq = 0;
  const sessions = [...(opts.sessions ?? [])];
  const bulkPrefs = {
    defaults: { ...(opts.bulkPrefs?.defaults ?? {}) },
    sessions: { ...(opts.bulkPrefs?.sessions ?? {}) },
  };
  const serverSessionPrefs: Record<string, { model?: string; effort?: string; permission?: string }> = {
    ...bulkPrefs.sessions,
    ...(opts.serverSessionPrefs ?? {}),
  };
  const defaultStartId = opts.defaultStartId === undefined ? (opts.accounts[0]?.id ?? null) : opts.defaultStartId;

  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : ((await request.json().catch(() => null)) as Record<string, unknown> | null);
      sent.push({ method: request.method, path: url.pathname, query: url.search, body });

      if (url.pathname === "/api/accounts") {
        return Response.json({ accounts: opts.accounts, defaultAccountId: defaultStartId, defaultCodexAccountId: null });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json(
          defaultStartId
            ? { accountId: defaultStartId, reason: "default", model: null, placed: true }
            : { accountId: null, reason: "no_account", model: null, placed: false },
        );
      }
      if (url.pathname === "/api/models") {
        const accountId = url.searchParams.get("accountId");
        if (opts.onModels) {
          const custom = await opts.onModels(accountId);
          if (custom) return custom;
        }
        const key = url.searchParams.get("acpAgent") ?? accountId ?? "__local__";
        return Response.json(opts.modelMap[key] ?? FALLBACK_LIST);
      }
      if (url.pathname === "/api/sessions") {
        const sourceFilter = url.searchParams.get("source");
        const filtered = sourceFilter ? sessions.filter((s) => s.source === sourceFilter) : sessions;
        return Response.json({ sessions: filtered, total: filtered.length });
      }
      if (url.pathname === "/api/composer-prefs" && request.method === "GET") {
        return Response.json(bulkPrefs);
      }
      const singleMatch = /^\/api\/composer-prefs\/([^/]+)\/([^/]+)$/.exec(url.pathname);
      if (singleMatch && request.method === "GET") {
        const [, src, id] = singleMatch;
        if (opts.onSinglePrefs) {
          const custom = await opts.onSinglePrefs(src!, id!);
          if (custom) return custom;
        }
        return Response.json(serverSessionPrefs[`${src}/${id}`] ?? {});
      }
      if (url.pathname.startsWith("/api/composer-prefs/") && request.method === "PUT") {
        const src = url.pathname.split("/")[3] ?? "claude";
        bulkPrefs.defaults[src] = { ...bulkPrefs.defaults[src], ...(body as object) };
        return Response.json(bulkPrefs);
      }
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter" });
      }
      if (url.pathname === "/api/stats/quota") {
        return Response.json({ accounts: [], claude: null, codex: null });
      }
      if (url.pathname === "/api/sessions/recent-cwds") {
        return Response.json({ cwds: ["/home/demo/app"] });
      }
      if (url.pathname === "/api/sessions/gone-cwds") {
        return Response.json({ cwds: [] });
      }
      if (url.pathname === "/api/sessions/new" && request.method === "POST") {
        const id = `created-${++seq}`;
        const model = typeof body?.model === "string" ? body.model : undefined;
        const effort = typeof body?.effort === "string" ? body.effort : undefined;
        const permission = typeof body?.permission === "string" ? body.permission : undefined;
        const accountId = typeof body?.accountId === "string" ? body.accountId : null;
        const row = makeSession(id, accountId, `2026-12-26T12:0${seq}:00Z`);
        sessions.unshift(row);
        // Server writes per-session composer-prefs (never `defaults`).
        const entry = { ...(model ? { model } : {}), ...(effort ? { effort } : {}), ...(permission ? { permission } : {}) };
        serverSessionPrefs[`claude/${id}`] = entry;
        bulkPrefs.sessions[`claude/${id}`] = entry;
        opts.onSessionCreated?.(id, body ?? {});
        return Response.json({ id });
      }
      if (url.pathname === "/api/chats/new" && request.method === "POST") {
        return Response.json({ kind: "claude", id: `chat-${++seq}` });
      }
      if (url.pathname === "/api/chats") {
        return Response.json({ chats: [] });
      }
      if (url.pathname === "/api/chat-provider") {
        return Response.json({ baseUrl: "", hasKey: false, model: "" });
      }
      if (url.pathname === "/api/schedules" && request.method === "POST") {
        return Response.json({ id: `sched-${++seq}` });
      }
      if (url.pathname === "/api/scheduled-tasks") {
        return Response.json({ tasks: [] });
      }
      if (url.pathname === "/api/acp/agents") {
        return Response.json({ agents: [] });
      }
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
}

const modelTrigger = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "model");
const effortTrigger = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "effort");
const accountChip = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "account");
const fallbackHint = () => first((n) => n.hasAttribute("data-model-fallback-hint"));
const changeNotice = () => first((n) => n.hasAttribute("data-model-change"));
const sendButton = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("data-variant") === "primary");
const textarea = () => first((n) => n.nodeName === "TEXTAREA");

function pickAccountViaFiber(accountId: string | null) {
  const chip = accountChip();
  assert.ok(chip, "account picker trigger exists");
  const key = Object.keys(chip).find((k) => k.startsWith("__reactFiber$"));
  assert.ok(key, "rendered by React");
  let fiber = (chip as unknown as Record<string, { type?: { name?: string }; return?: unknown; memoizedProps?: Record<string, unknown> }>)[key];
  while (fiber && fiber.type?.name !== "AccountPicker") fiber = fiber.return as typeof fiber;
  assert.ok(fiber, "AccountPicker fiber found");
  const onSelect = fiber.memoizedProps?.onSelect as ((id: string | null) => void) | undefined;
  assert.ok(onSelect, "onSelect prop present");
  onSelect(accountId);
}

async function mountWithFeed(
  node: React.ReactNode,
  opts: {
    initialEntries?: string[];
    queryClient?: InstanceType<typeof QueryClient>;
    feedStore?: GlobalFeedStore;
    machine?: MachineKey;
  } = {},
) {
  const queryClient = opts.queryClient ?? new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const machine = opts.machine ?? LOCAL;
  const feedStore = opts.feedStore ?? createGlobalFeedStore(machine);
  const errors: unknown[] = [];
  const root = createRoot(container as never, {
    onUncaughtError: (error) => void errors.push(error),
    onCaughtError: (error) => void errors.push(error),
  });
  const render = async (next: React.ReactNode) => {
    const routes = router.createRouter({
      routeTree: router.createRootRoute({ component: () => <>{next}</> }),
      history: router.createMemoryHistory({ initialEntries: opts.initialEntries ?? ["/sessions/new"] }),
    });
    await routes.load();
    root.render(
      <QueryClientProvider client={queryClient}>
        <MachineProvider machine={machine}>
          <GlobalFeedContext.Provider value={feedStore}>
            <router.RouterProvider router={routes} />
          </GlobalFeedContext.Provider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await flush();
  };
  await render(node);
  return { root, queryClient, feedStore, errors, render };
}

async function runThreeStepRepro(t: test.TestContext, wide: boolean) {
  setViewportWide(wide);
  localStorage.clear();
  const sent: Sent[] = [];
  const feedStore = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions: [] });

  openLocalMachine(
    makeDevice(sent, {
      accounts: [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(GATEWAY_A_ID, "my gateway", "env")],
      modelMap: { [LOCAL_ID]: PROBED_OPUS, [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: LOCAL_ID,
      onSessionCreated: (id, body) => {
        const accountId = typeof body.accountId === "string" ? body.accountId : null;
        const current = feedStore.getSnapshot().sessions ?? [];
        feedStore.publish({ sessions: [makeSession(id, accountId, "2026-12-26T12:01:00Z"), ...current] });
      },
    }),
  );

  // Step 1 & 2: open new session on Local login -> switch to fallback gateway -> send.
  const createdIds: string[] = [];
  const view1 = await mountWithFeed(
    <NewSessionView
      prefill={{ cwd: "/home/demo/app", text: "first turn on gateway" }}
      onCreated={(_source, id) => createdIds.push(id)}
    />,
    { feedStore },
  );
  t.after(() => view1.root.unmount());

  await until("step 1 initial local model", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");

  pickAccountViaFiber(GATEWAY_A_ID);
  await until("step 2 fallback hint appears", () => !!fallbackHint());
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");

  propsOf(sendButton()!).onClick!();
  await until("step 2 session created and discovered", () => createdIds.length === 1);
  const firstPost = sent.filter((s) => s.path === "/api/sessions/new")[0]!;
  assert.equal(firstPost.body?.model, "claude-opus-5-6");
  assert.equal(firstPost.body?.accountId, GATEWAY_A_ID);

  // Unmount first NewSessionView (destroys in-memory carryRef), keeping same QueryClient
  // whose 5-minute bulk `composer-prefs` cache does NOT carry the new session's `model`.
  view1.root.unmount();
  await flush();

  // Step 3: click "new session" again on the same device (draft kept gateway account).
  const sentBeforeStep3 = sent.length;
  const view2 = await mountWithFeed(
    <NewSessionView
      prefill={{ cwd: "/home/demo/app", text: "second turn on gateway" }}
      onCreated={(_source, id) => createdIds.push(id)}
    />,
    { queryClient: view1.queryClient, feedStore },
  );
  t.after(() => view2.root.unmount());

  await until("step 3 keeps claude-opus-5-6 on second new session", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.ok(fallbackHint(), "fallback hint stays visible");
  assert.equal(changeNotice(), undefined, "no model-changed notice");
  assert.equal(
    sent.some((s) => s.method === "PUT" && s.path.startsWith("/api/composer-prefs")),
    false,
    "never writes to composer-prefs",
  );
  assert.ok(
    sent.some((s) => s.method === "GET" && s.path === `/api/composer-prefs/claude/${createdIds[0]}`),
    "supplements stale bulk cache via single-session prefs endpoint",
  );

  assert.equal(
    sent.slice(sentBeforeStep3).some((s) => s.method === "GET" && s.path === "/api/models" && !s.query.includes("accountId=")),
    false,
    "does not query local login models once the gateway's own last-run model is known",
  );

  propsOf(sendButton()!).onClick!();
  await until("step 3 second session sent", () => sent.filter((s) => s.path === "/api/sessions/new").length === 2);
  const secondPost = sent.filter((s) => s.path === "/api/sessions/new")[1]!;
  assert.equal(secondPost.body?.model, modelTrigger()?.textContent.trim());
  assert.equal(secondPost.body?.model, "claude-opus-5-6");
  assert.equal(secondPost.body?.accountId, GATEWAY_A_ID);

  view2.root.unmount();
  await flush();

  // Step 3b: full page refresh — brand new QueryClient AND brand new empty GlobalFeedStore.
  const freshFeed = createGlobalFeedStore(LOCAL);
  const view3 = await mountWithFeed(
    <NewSessionView
      prefill={{ cwd: "/home/demo/app", text: "after refresh on gateway" }}
      onCreated={() => {}}
    />,
    { feedStore: freshFeed },
  );
  t.after(() => view3.root.unmount());

  await until("after refresh keeps claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.ok(fallbackHint(), "fallback hint visible after refresh");
  assert.equal(changeNotice(), undefined, "no model-changed notice after refresh");

  propsOf(sendButton()!).onClick!();
  await until("after refresh session sent", () => sent.filter((s) => s.path === "/api/sessions/new").length === 3);
  const thirdPost = sent.filter((s) => s.path === "/api/sessions/new")[2]!;
  assert.equal(thirdPost.body?.model, "claude-opus-5-6");
  assert.equal(thirdPost.body?.accountId, GATEWAY_A_ID);
  assert.deepEqual([...view1.errors, ...view2.errors, ...view3.errors], []);
}

test("NewSessionView (desktop): 3-step repro + refresh keeps gateway's last-run model instead of fable", async (t) => {
  await runThreeStepRepro(t, true);
});

test("NewSessionView (mobile): 3-step repro + refresh keeps gateway's last-run model instead of fable", async (t) => {
  await runThreeStepRepro(t, false);
});

test("NewSessionView: never-run gateway uses local login's first non-fallback model (matching pre-opened screen after adding gateway) and blocks sending while loading", async (t) => {
  setViewportWide(true);
  localStorage.clear();

  // 1) Pre-opened screen (0 accounts -> reads local login's list -> gateway added later).
  const sentPre: Sent[] = [];
  let preAccounts: ReturnType<typeof makeAccount>[] = [];
  const preFeed = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions: [] });
  openLocalMachine({
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : ((await request.json().catch(() => null)) as Record<string, unknown> | null);
      sentPre.push({ method: request.method, path: url.pathname, query: url.search, body });
      if (url.pathname === "/api/accounts") {
        return Response.json({ accounts: preAccounts, defaultAccountId: preAccounts[0]?.id ?? null, defaultCodexAccountId: null });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json(
          preAccounts[0]
            ? { accountId: preAccounts[0].id, reason: "default", model: null, placed: true }
            : { accountId: null, reason: "no_account", model: null, placed: false },
        );
      }
      if (url.pathname === "/api/models") {
        const accountId = url.searchParams.get("accountId");
        return Response.json(accountId === GATEWAY_A_ID ? FALLBACK_LIST : PROBED_OPUS);
      }
      if (url.pathname === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter" });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/demo/app"] });
      if (url.pathname === "/api/sessions/gone-cwds") return Response.json({ cwds: [] });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [] });
      if (url.pathname === "/api/sessions/new" && request.method === "POST") return Response.json({ id: "pre-1" });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  });
  const preView = await mountWithFeed(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "from pre-opened phone" }} onCreated={() => {}} />,
    { feedStore: preFeed },
  );
  t.after(() => preView.root.unmount());
  await until("pre-opened screen reads local claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");

  // Gateway account is added; refresh accounts cache.
  preAccounts = [makeAccount(GATEWAY_A_ID, "fresh gateway", "env")];
  await preView.queryClient.invalidateQueries();
  await until("pre-opened screen carries claude-opus-5-6 onto fallback gateway", () => !!fallbackHint());
  const preModelText = modelTrigger()?.textContent.trim();
  assert.equal(preModelText, "claude-opus-5-6");
  preView.root.unmount();
  await flush();

  // 2) Freshly opened screen on a machine with only the never-run gateway account,
  // while local login's `/api/models` (without accountId) is slow then resolves to PROBED_OPUS.
  localStorage.clear();
  const sentFresh: Sent[] = [];
  let resolveLocalModels: ((res: Response) => void) | null = null;
  openLocalMachine(
    makeDevice(sentFresh, {
      accounts: [makeAccount(GATEWAY_A_ID, "fresh gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST, __local__: PROBED_OPUS },
      defaultStartId: GATEWAY_A_ID,
      sessions: [],
      onModels: (accountId) =>
        accountId === null
          ? new Promise<Response>((resolve) => {
              resolveLocalModels = resolve;
            })
          : Promise.resolve(null),
    }),
  );

  const freshFeed = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions: [] });
  const freshView = await mountWithFeed(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "from fresh desktop" }} onCreated={() => {}} />,
    { feedStore: freshFeed },
  );
  t.after(() => freshView.root.unmount());

  await until("local models queried for never-run gateway", () => resolveLocalModels !== null);
  await flush();
  assert.notEqual(modelTrigger()?.textContent.trim(), "fable (latest)", "must not flash fable while local model list is loading");
  assert.equal(sendButton()?.hasAttribute("disabled"), true, "cannot send before local model list resolves");

  resolveLocalModels!(Response.json(PROBED_OPUS));
  await until("fresh screen resolves claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.equal(modelTrigger()?.textContent.trim(), preModelText, "freshly opened screen matches pre-opened screen");
  assert.ok(fallbackHint(), "fallback hint shown");
  assert.equal(changeNotice(), undefined);
  assert.equal(effortTrigger()?.textContent.includes("medium"), true, "effort ladder carried from local list");

  propsOf(sendButton()!).onClick!();
  await until("session sent with concrete local model id", () => sentFresh.some((s) => s.path === "/api/sessions/new"));
  assert.equal(sentFresh.find((s) => s.path === "/api/sessions/new")!.body?.model, "claude-opus-5-6");
});

test("NewSessionView: never-run gateway whose local login list is also fallback (or fails) falls back to fable (latest) with hint", async (t) => {
  setViewportWide(true);
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeDevice(sent, {
      accounts: [makeAccount(GATEWAY_A_ID, "fresh gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST, __local__: FALLBACK_LIST },
      defaultStartId: GATEWAY_A_ID,
      sessions: [],
    }),
  );

  const feedStore = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions: [] });
  const view1 = await mountWithFeed(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "first ever run" }} onCreated={() => {}} />,
    { feedStore },
  );
  t.after(() => view1.root.unmount());

  await until("fallback default fable (latest)", () => modelTrigger()?.textContent.trim() === "fable (latest)");
  assert.ok(fallbackHint(), "fallback warning shown");
  assert.equal(changeNotice(), undefined);

  propsOf(sendButton()!).onClick!();
  await until("session sent", () => sent.some((s) => s.path === "/api/sessions/new"));
  assert.equal(sent.find((s) => s.path === "/api/sessions/new")!.body?.model, "fable");
  view1.root.unmount();
  await flush();

  // Also verify failed local `/api/models` falls back cleanly and unblocks send.
  const sentErr: Sent[] = [];
  openLocalMachine(
    makeDevice(sentErr, {
      accounts: [makeAccount(GATEWAY_A_ID, "fresh gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: GATEWAY_A_ID,
      sessions: [],
      onModels: async (accountId) => (accountId === null ? Response.json({ error: "probe failed" }, { status: 500 }) : null),
    }),
  );
  const view2 = await mountWithFeed(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "local models error" }} onCreated={() => {}} />,
    { feedStore },
  );
  t.after(() => view2.root.unmount());

  await until("falls back to fable (latest) when local models fail", () => modelTrigger()?.textContent.trim() === "fable (latest)");
  assert.equal(sendButton()?.hasAttribute("disabled"), false);
  propsOf(sendButton()!).onClick!();
  await until("session sent after local models error", () => sentErr.some((s) => s.path === "/api/sessions/new"));
  assert.equal(sentErr.find((s) => s.path === "/api/sessions/new")!.body?.model, "fable");
});

test("NewSessionView: gateway whose last session ran claude-haiku-4-5 keeps haiku with no effort picker", async (t) => {
  setViewportWide(true);
  localStorage.clear();
  const sent: Sent[] = [];
  const sessions = [makeSession("s-haiku", GATEWAY_A_ID, "2026-12-26T12:00:00Z")];
  openLocalMachine(
    makeDevice(sent, {
      accounts: [makeAccount(GATEWAY_A_ID, "my gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: GATEWAY_A_ID,
      sessions,
      bulkPrefs: { defaults: {}, sessions: { "claude/s-haiku": { model: "claude-haiku-4-5" } } },
    }),
  );

  const feedStore = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions });
  const { root } = await mountWithFeed(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "quick task" }} onCreated={() => {}} />,
    { feedStore },
  );
  t.after(() => root.unmount());

  await until("haiku model restored", () => modelTrigger()?.textContent.trim() === "claude-haiku-4-5");
  assert.equal(effortTrigger(), undefined, "no effort picker for haiku");
  assert.ok(fallbackHint());

  propsOf(sendButton()!).onClick!();
  await until("session sent", () => sent.some((s) => s.path === "/api/sessions/new"));
  const body = sent.find((s) => s.path === "/api/sessions/new")!.body!;
  assert.equal(body.model, "claude-haiku-4-5");
  assert.equal("effort" in body, false, "no effort sent for haiku");
});

test("NewSessionView: slow single-session prefs blocks sending wrong model until resolved; failed prefs falls back and unblocks send", async (t) => {
  setViewportWide(true);
  localStorage.clear();
  const sent: Sent[] = [];
  const sessions = [makeSession("s-slow", GATEWAY_A_ID, "2026-12-26T12:00:00Z")];
  let resolvePrefs: ((res: Response) => void) | null = null;
  openLocalMachine(
    makeDevice(sent, {
      accounts: [makeAccount(GATEWAY_A_ID, "my gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: GATEWAY_A_ID,
      sessions,
      bulkPrefs: { defaults: {}, sessions: {} },
      onSinglePrefs: (_src, id) =>
        id === "s-slow"
          ? new Promise<Response>((resolve) => {
              resolvePrefs = resolve;
            })
          : Promise.resolve(null),
    }),
  );

  const feedStore = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions });
  const slowView = await mountWithFeed(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "wait for model" }} onCreated={() => {}} />,
    { feedStore },
  );
  t.after(() => slowView.root.unmount());

  await until("single prefs requested", () => resolvePrefs !== null);
  await flush();
  assert.notEqual(modelTrigger()?.textContent.trim(), "fable (latest)", "must not display fable while lookup is pending");
  assert.equal(sendButton()?.hasAttribute("disabled"), true, "cannot send before model lookup settles");

  // Resolve slow prefs with the account's last-run model.
  resolvePrefs!(Response.json({ model: "claude-opus-5-6", effort: "medium" }));
  await until("resolved model shown", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.equal(sendButton()?.hasAttribute("disabled"), false, "send enabled once lookup settles");

  propsOf(sendButton()!).onClick!();
  await until("session sent with resolved model", () => sent.some((s) => s.path === "/api/sessions/new"));
  assert.equal(sent.find((s) => s.path === "/api/sessions/new")!.body?.model, "claude-opus-5-6");
  slowView.root.unmount();
  await flush();

  // Failed single-session prefs must fall back to fable (latest) and allow sending.
  const sentFail: Sent[] = [];
  openLocalMachine(
    makeDevice(sentFail, {
      accounts: [makeAccount(GATEWAY_A_ID, "my gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: GATEWAY_A_ID,
      sessions,
      bulkPrefs: { defaults: {}, sessions: {} },
      onSinglePrefs: async () => Response.json({ error: "boom" }, { status: 500 }),
    }),
  );
  const failView = await mountWithFeed(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "send after error" }} onCreated={() => {}} />,
    { feedStore },
  );
  t.after(() => failView.root.unmount());

  await until("falls back to fable (latest) on error", () => modelTrigger()?.textContent.trim() === "fable (latest)");
  assert.equal(sendButton()?.hasAttribute("disabled"), false, "send not stuck after prefs failure");
  propsOf(sendButton()!).onClick!();
  await until("session sent after error fallback", () => sentFail.some((s) => s.path === "/api/sessions/new"));
  assert.equal(sentFail.find((s) => s.path === "/api/sessions/new")!.body?.model, "fable");
});

test("NewSessionView: manual pick wins; two gateways, local login, archived and other machines never leak", async (t) => {
  setViewportWide(true);
  localStorage.clear();

  // Register a second machine with a newer session on GATEWAY_A_ID — must never leak to LOCAL.
  const OTHER = "other-machine" as MachineKey;
  const otherFeed = createGlobalFeedStore(OTHER, {
    connected: true,
    failed: false,
    settings: null,
    sessions: [makeSession("s-other-machine", GATEWAY_A_ID, "2026-12-26T23:59:59Z")],
  });
  registry.openMachine(OTHER, makeDevice([], { accounts: [], modelMap: {} }), {
    info: constantStore({ key: OTHER, name: "other", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });

  // Sessions on LOCAL:
  // - Local login (accountId: null) ran claude-haiku-4-5 most recently (13:00) — must not leak to gateways!
  // - Gateway A ran claude-opus-5-6 (12:00)
  // - Gateway B ran claude-sonnet-5 (11:00)
  // - Archived session is not in active feed (and defensively marked archived if ever present)
  const localSessions = [
    makeSession("s-local-newest", null, "2026-12-26T13:00:00Z"),
    makeSession("s-gw-a", GATEWAY_A_ID, "2026-12-26T12:00:00Z"),
    makeSession("s-gw-b", GATEWAY_B_ID, "2026-12-26T11:00:00Z"),
    Object.assign(makeSession("s-gw-a-archived", GATEWAY_A_ID, "2026-12-26T14:00:00Z"), { archived: true }),
  ];
  const bulkSessions = {
    "claude/s-local-newest": { model: "claude-haiku-4-5" },
    "claude/s-gw-a": { model: "claude-opus-5-6" },
    "claude/s-gw-b": { model: "claude-sonnet-5" },
    "claude/s-gw-a-archived": { model: "glm-archived" },
    "claude/s-other-machine": { model: "glm-other-machine" },
  };
  const accounts = [
    makeAccount(GATEWAY_A_ID, "gateway A", "env"),
    makeAccount(GATEWAY_B_ID, "gateway B", "env"),
    makeAccount(LOCAL_ID, "local", "local"),
  ];
  const modelMap = { [GATEWAY_A_ID]: FALLBACK_LIST, [GATEWAY_B_ID]: FALLBACK_LIST, [LOCAL_ID]: PROBED_OPUS };

  // 1) Gateway A gets its own claude-opus-5-6 (not local's haiku, not archived, not other machine's).
  const sentA: Sent[] = [];
  openLocalMachine(
    makeDevice(sentA, {
      accounts,
      modelMap,
      defaultStartId: GATEWAY_A_ID,
      sessions: localSessions,
      bulkPrefs: { defaults: {}, sessions: bulkSessions },
    }),
  );
  const feedLocal = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions: localSessions });
  assert.ok(otherFeed.getSnapshot().sessions?.length === 1);
  const viewA = await mountWithFeed(<NewSessionView prefill={{ cwd: "/home/demo/app", text: "on A" }} onCreated={() => {}} />, {
    feedStore: feedLocal,
  });
  t.after(() => viewA.root.unmount());

  await until("gateway A restores claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");

  // Switching to gateway B restores gateway B's claude-sonnet-5 (two gateways do not mix).
  pickAccountViaFiber(GATEWAY_B_ID);
  await until("gateway B restores claude-sonnet-5", () => modelTrigger()?.textContent.trim() === "claude-sonnet-5");

  // Switching to probed local login still uses its own first listed model (guard).
  pickAccountViaFiber(LOCAL_ID);
  await until("probed local uses its own first model", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.equal(fallbackHint(), undefined);
  viewA.root.unmount();
  await flush();

  // 2) Manual user pick in composer-prefs.defaults always wins over account's last-run model.
  localStorage.clear();
  const sentManual: Sent[] = [];
  openLocalMachine(
    makeDevice(sentManual, {
      accounts,
      modelMap,
      defaultStartId: GATEWAY_A_ID,
      sessions: localSessions,
      bulkPrefs: { defaults: { claude: { model: "claude-sonnet-5" } }, sessions: bulkSessions },
    }),
  );
  const viewManual = await mountWithFeed(<NewSessionView prefill={{ cwd: "/home/demo/app", text: "manual" }} onCreated={() => {}} />, {
    feedStore: feedLocal,
  });
  t.after(() => viewManual.root.unmount());

  await until("manual default wins", () => (modelTrigger()?.textContent ?? "").includes("claude-sonnet-5"));
  propsOf(sendButton()!).onClick!();
  await until("manual session sent", () => sentManual.some((s) => s.path === "/api/sessions/new"));
  assert.equal(sentManual.find((s) => s.path === "/api/sessions/new")!.body?.model, "claude-sonnet-5");
});

test("ChatHome: fallback gateway restores account's last-run model and sends it", async (t) => {
  setViewportWide(true);
  localStorage.clear();
  const sent: Sent[] = [];
  const sessions = [makeSession("s-gw-chat", GATEWAY_A_ID, "2026-12-26T12:00:00Z")];
  openLocalMachine(
    makeDevice(sent, {
      accounts: [makeAccount(GATEWAY_A_ID, "my gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: GATEWAY_A_ID,
      sessions,
      bulkPrefs: { defaults: {}, sessions: { "claude/s-gw-chat": { model: "claude-opus-5-6" } } },
    }),
  );

  const feedStore = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions });
  const { root } = await mountWithFeed(<ChatHome />, { initialEntries: ["/chat"], feedStore });
  t.after(() => root.unmount());

  await until("ChatHome restores claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.ok(fallbackHint());
  assert.equal(changeNotice(), undefined);

  propsOf(textarea()!).onChange!({ target: { value: "hello chat" } });
  await flush();
  propsOf(sendButton()!).onClick!();
  await until("chat sent", () => sent.some((s) => s.path === "/api/chats/new"));
  assert.equal(sent.find((s) => s.path === "/api/chats/new")!.body?.model, "claude-opus-5-6");
});

test("ScheduleEditor: new task on fallback gateway restores last-run model; saved task keeps its own saved model", async (t) => {
  setViewportWide(true);
  localStorage.clear();
  const sent: Sent[] = [];
  const sessions = [makeSession("s-gw-sched", GATEWAY_A_ID, "2026-12-26T12:00:00Z")];
  openLocalMachine(
    makeDevice(sent, {
      accounts: [makeAccount(GATEWAY_A_ID, "my gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: GATEWAY_A_ID,
      sessions,
      bulkPrefs: { defaults: {}, sessions: { "claude/s-gw-sched": { model: "claude-opus-5-6" } } },
    }),
  );

  const feedStore = createGlobalFeedStore(LOCAL, { connected: true, failed: false, settings: null, sessions });

  // 1) New scheduled task starts on gateway's last-run model.
  const newView = await mountWithFeed(
    <ScheduleEditor
      title="New task"
      initial={{ form: { ...newForm({ source: "claude", acpAgent: null }), prompt: "nightly check" }, cwd: "/home/demo/app" }}
      opened={null}
      replaces={null}
      support={{ kind: "full", canNameAccount: true, canTargetSession: true, canRunAcp: true }}
      clockDiff={0}
      onLeave={() => {}}
      onReload={() => {}}
      onReplace={() => {}}
    />,
    { initialEntries: ["/settings"], feedStore },
  );
  t.after(() => newView.root.unmount());

  await until("new schedule restores claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.ok(fallbackHint());
  assert.equal(changeNotice(), undefined);
  newView.root.unmount();
  await flush();

  // 2) Existing saved schedule keeps its saved model (guard).
  const opened: StartSessionSchedule = {
    id: "sched-saved",
    name: "Saved task",
    state: "active",
    enabled: true,
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-01T00:00:00Z",
    trigger: { cron: "0 9 * * *" },
    action: {
      kind: "start_session",
      source: "claude",
      cwd: "/home/demo/app",
      prompt: "run daily",
      model: "claude-sonnet-5",
      effort: "medium",
      permission: "auto",
      account: GATEWAY_A_ID,
    },
  } as unknown as StartSessionSchedule;

  const editView = await mountWithFeed(
    <ScheduleEditor
      title="Edit task"
      initial={{
        form: {
          ...newForm({ source: "claude", acpAgent: null }),
          prompt: "run daily",
          account: GATEWAY_A_ID,
        },
        cwd: "/home/demo/app",
      }}
      opened={opened}
      replaces={null}
      support={{ kind: "full", canNameAccount: true, canTargetSession: true, canRunAcp: true }}
      clockDiff={0}
      onLeave={() => {}}
      onReload={() => {}}
      onReplace={() => {}}
    />,
    { initialEntries: ["/settings"], feedStore },
  );
  t.after(() => editView.root.unmount());

  await until("saved schedule keeps claude-sonnet-5", () => (modelTrigger()?.textContent ?? "").includes("claude-sonnet-5"));
});
