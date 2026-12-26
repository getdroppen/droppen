// Fallback Claude account model continuity when the server puts an account's
// last-run model first on `GET /api/models` (`source: "fallback"`) and the web
// client updates the cached fallback list on session/chat send.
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
const { MODEL_FALLBACK } = await import("../src/features/sessions/composer-controls.js");
const { promoteFallbackModelList } = await import("../src/features/sessions/use-create-conversation.js");
const { mq } = await import("../src/lib/machines/query.js");
type Transport = import("../src/lib/transport/index.js").Transport;
type ModelList = import("../src/api/schema.js").components["schemas"]["ModelList"];
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];
type GlobalFeedStore = import("../src/app/global-feed.js").GlobalFeedStore;
type MachineKey = import("../src/lib/machines/key.js").MachineKey;

const LOCAL_ID = "00000000-0000-4000-8000-000000000000";
const GATEWAY_A_ID = "11111111-1111-4111-8111-111111111111";
const GATEWAY_ENV_ID = "22222222-2222-4222-8222-222222222222";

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

function makeSession(id: string, accountId: string | null, updatedAt: string): SessionSummary {
  return {
    id,
    source: "claude",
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

const PROBED_OPUS: ModelList = {
  models: [
    { id: "opus", label: "claude-opus-5-6", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
    { id: "sonnet", label: "claude-sonnet-5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
  ],
  source: "cache",
};

const ENV_MODELS: ModelList = {
  models: [
    { id: "glm-5", label: "glm-5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
    ...MODEL_FALLBACK.claude,
  ],
  source: "account_env",
};

const FALLBACK_LIST: ModelList = {
  models: MODEL_FALLBACK.claude,
  source: "fallback",
};

interface Sent {
  method: string;
  path: string;
  query: string;
  body: Record<string, unknown> | null;
}

function makeDevice(
  sent: Sent[],
  opts: {
    accounts: ReturnType<typeof makeAccount>[];
    modelMap: Record<string, ModelList>;
    defaultStartId: string | null;
    onSessionCreated?: (id: string, body: Record<string, unknown>) => void;
    onChatCreated?: (id: string, body: Record<string, unknown>) => void;
  },
): Transport {
  const lastModelByAccount = new Map<string, string>();
  let seq = 0;

  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : ((await request.json().catch(() => null)) as Record<string, unknown> | null);
      sent.push({ method: request.method, path: url.pathname, query: url.search, body });

      if (url.pathname === "/api/accounts") {
        return Response.json({
          accounts: opts.accounts,
          defaultAccountId: opts.defaultStartId,
          defaultCodexAccountId: null,
        });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json({
          accountId: opts.defaultStartId,
          reason: "default",
          model: null,
          placed: true,
        });
      }
      if (url.pathname === "/api/models") {
        const accountId = url.searchParams.get("accountId");
        const base = (accountId ? opts.modelMap[accountId] : opts.modelMap.__local__) ?? FALLBACK_LIST;
        // Mirror the server rule: when a named account resolves to fallback,
        // promote the last model this account ran to index 0.
        if (accountId && base.source === "fallback") {
          const remembered = lastModelByAccount.get(accountId);
          if (remembered) {
            return Response.json(promoteFallbackModelList(base, remembered) ?? base);
          }
        }
        return Response.json(base);
      }
      if (url.pathname === "/api/composer-prefs") {
        return Response.json({ defaults: {}, sessions: {} });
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
      if (url.pathname === "/api/acp/agents") {
        return Response.json({ agents: [] });
      }
      if (url.pathname === "/api/chats") {
        return Response.json({ chats: [] });
      }
      if (url.pathname === "/api/chat-provider") {
        return Response.json({ baseUrl: "", hasKey: false, model: "" });
      }
      if (url.pathname === "/api/sessions/new" && request.method === "POST") {
        const id = `created-${++seq}`;
        const accountId = typeof body?.accountId === "string" ? body.accountId : opts.defaultStartId;
        const model = typeof body?.model === "string" ? body.model : null;
        if (accountId && model) lastModelByAccount.set(accountId, model);
        opts.onSessionCreated?.(id, body ?? {});
        return Response.json({ id });
      }
      if (url.pathname === "/api/chats/new" && request.method === "POST") {
        const id = `chat-${++seq}`;
        const accountId = typeof body?.accountId === "string" ? body.accountId : opts.defaultStartId;
        const model = typeof body?.model === "string" ? body.model : null;
        if (accountId && model) lastModelByAccount.set(accountId, model);
        opts.onChatCreated?.(id, body ?? {});
        return Response.json({ kind: "claude", id });
      }
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
}

const modelTrigger = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "model");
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
  const routes = router.createRouter({
    routeTree: router.createRootRoute({ component: () => <>{node}</> }),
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
  return { root, queryClient, feedStore, errors };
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

  const shownStep2 = modelTrigger()?.textContent.trim();
  propsOf(sendButton()!).onClick!();
  await until("step 2 session created", () => createdIds.length === 1);
  const firstPost = sent.filter((s) => s.path === "/api/sessions/new")[0]!;
  assert.equal(firstPost.body?.model, shownStep2);
  assert.equal(firstPost.body?.model, "claude-opus-5-6");
  assert.equal(firstPost.body?.accountId, GATEWAY_A_ID);

  // Displayed model on the still-mounted page must not jump after send.
  await flush(30);
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6", "displayed model stays stable after send");

  view1.root.unmount();
  await flush();

  // Step 3: click "new session" again within the 5-minute QueryClient cache window.
  // The cached fallback list already has claude-opus-5-6 promoted to index 0, so no extra request is needed.
  const modelsCallsBeforeStep3 = sent.filter((s) => s.path === "/api/models").length;
  const view2 = await mountWithFeed(
    <NewSessionView
      prefill={{ cwd: "/home/demo/app", text: "second turn on gateway" }}
      onCreated={(_source, id) => createdIds.push(id)}
    />,
    { queryClient: view1.queryClient, feedStore },
  );
  t.after(() => view2.root.unmount());

  await until("step 3 keeps claude-opus-5-6 from cached fallback list", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.ok(fallbackHint(), "fallback hint stays visible");
  assert.equal(changeNotice(), undefined, "no model-changed notice");
  assert.equal(sent.filter((s) => s.path === "/api/models").length, modelsCallsBeforeStep3, "no extra /api/models request inside 5-min cache");

  const shownStep3 = modelTrigger()?.textContent.trim();
  propsOf(sendButton()!).onClick!();
  await until("step 3 second session sent", () => sent.filter((s) => s.path === "/api/sessions/new").length === 2);
  const secondPost = sent.filter((s) => s.path === "/api/sessions/new")[1]!;
  assert.equal(secondPost.body?.model, shownStep3);
  assert.equal(secondPost.body?.model, "claude-opus-5-6");
  assert.equal(secondPost.body?.accountId, GATEWAY_A_ID);

  // Still mounted right after sending: displayed model must not jump.
  await flush(30);
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6", "displayed model does not jump after step 3 send");

  view2.root.unmount();
  await flush();

  // Step 3b: full page refresh — brand new QueryClient fetches server's promoted fallback list.
  const view3 = await mountWithFeed(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "after refresh on gateway" }} onCreated={() => {}} />,
    { feedStore: createGlobalFeedStore(LOCAL) },
  );
  t.after(() => view3.root.unmount());

  await until("after refresh keeps claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.ok(fallbackHint(), "fallback hint visible after refresh");
  assert.equal(changeNotice(), undefined, "no model-changed notice after refresh");

  const shownStep3b = modelTrigger()?.textContent.trim();
  propsOf(sendButton()!).onClick!();
  await until("after refresh session sent", () => sent.filter((s) => s.path === "/api/sessions/new").length === 3);
  const thirdPost = sent.filter((s) => s.path === "/api/sessions/new")[2]!;
  assert.equal(thirdPost.body?.model, shownStep3b);
  assert.equal(thirdPost.body?.model, "claude-opus-5-6");
  assert.equal(thirdPost.body?.accountId, GATEWAY_A_ID);
  assert.deepEqual([...view1.errors, ...view2.errors, ...view3.errors], []);
}

test("promoteFallbackModelList: matches server fallback promotion rules and leaves non-fallback lists untouched", () => {
  // Concrete model prepended with label=null and claude effort ladder.
  const concrete = promoteFallbackModelList(FALLBACK_LIST, "claude-opus-5-6")!;
  assert.equal(concrete.source, "fallback");
  assert.deepEqual(
    concrete.models.map((m) => m.id),
    ["claude-opus-5-6", "fable", "opus", "sonnet", "haiku"],
  );
  assert.equal(concrete.models[0]!.label, null);
  assert.deepEqual(concrete.models[0]!.efforts, ["low", "medium", "high", "xhigh", "max"]);
  assert.equal(concrete.models[0]!.defaultEffort, "medium");

  // Haiku concrete model gets empty effort ladder and null defaultEffort.
  const haiku = promoteFallbackModelList(FALLBACK_LIST, "claude-haiku-4-5")!;
  assert.deepEqual(haiku.models[0]!.efforts, []);
  assert.equal(haiku.models[0]!.defaultEffort, null);

  // Existing alias moves to index 0 without duplication; already at index 0 returns same object.
  const alias = promoteFallbackModelList(FALLBACK_LIST, "opus")!;
  assert.deepEqual(
    alias.models.map((m) => m.id),
    ["opus", "fable", "sonnet", "haiku"],
  );
  assert.equal(promoteFallbackModelList(alias, "opus"), alias);

  // Non-fallback lists (`cache`, `account_env`) and unsendable ids are untouched (same reference).
  assert.equal(promoteFallbackModelList(PROBED_OPUS, "claude-haiku-4-5"), PROBED_OPUS);
  assert.equal(promoteFallbackModelList(ENV_MODELS, "claude-opus-5-6"), ENV_MODELS);
  assert.equal(promoteFallbackModelList(FALLBACK_LIST, "--dangerously-skip-permissions"), FALLBACK_LIST);
  assert.equal(promoteFallbackModelList(FALLBACK_LIST, "<synthetic>"), FALLBACK_LIST);
});

test("NewSessionView (desktop): 3-step repro + refresh keeps gateway's last-run model and never jumps after send", async (t) => {
  await runThreeStepRepro(t, true);
});

test("NewSessionView (mobile): 3-step repro + refresh keeps gateway's last-run model and never jumps after send", async (t) => {
  await runThreeStepRepro(t, false);
});

test("ChatHome: sending on fallback gateway promotes cached list, survives reopen within 5-min cache, and never jumps after send", async (t) => {
  setViewportWide(true);
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeDevice(sent, {
      accounts: [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(GATEWAY_A_ID, "my gateway", "env")],
      modelMap: { [LOCAL_ID]: PROBED_OPUS, [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: LOCAL_ID,
    }),
  );

  const view1 = await mountWithFeed(<ChatHome />, { initialEntries: ["/chat"] });
  t.after(() => view1.root.unmount());

  await until("ChatHome starts on local claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  pickAccountViaFiber(GATEWAY_A_ID);
  await until("ChatHome switches to fallback gateway carrying claude-opus-5-6", () => !!fallbackHint());
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");

  propsOf(textarea()!).onChange!({ target: { value: "hello chat" } });
  await flush();

  const shownBeforeSend = modelTrigger()?.textContent.trim();
  propsOf(sendButton()!).onClick!();
  await until("chat created", () => sent.some((s) => s.path === "/api/chats/new"));
  const post = sent.find((s) => s.path === "/api/chats/new")!;
  assert.equal(post.body?.model, shownBeforeSend);
  assert.equal(post.body?.model, "claude-opus-5-6");

  // Displayed model must not jump after sending while still mounted.
  await flush(30);
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6", "ChatHome model stays stable after send");

  // Cached fallback list for the gateway now leads with claude-opus-5-6.
  const cached = view1.queryClient.getQueryData<ModelList>(mq(LOCAL, "models", "claude", GATEWAY_A_ID));
  assert.equal(cached?.source, "fallback");
  assert.equal(cached?.models[0]?.id, "claude-opus-5-6");
  view1.root.unmount();
  await flush();

  // Reopening ChatHome within the 5-minute cache window with Gateway A as default starts on claude-opus-5-6.
  openLocalMachine(
    makeDevice(sent, {
      accounts: [makeAccount(GATEWAY_A_ID, "my gateway", "env")],
      modelMap: { [GATEWAY_A_ID]: FALLBACK_LIST },
      defaultStartId: GATEWAY_A_ID,
    }),
  );
  const view2 = await mountWithFeed(<ChatHome />, { initialEntries: ["/chat"], queryClient: view1.queryClient });
  t.after(() => view2.root.unmount());
  await until("reopened ChatHome starts on claude-opus-5-6 from cache", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
});

test("NewSessionView: sending on accounts with real model lists (cache or account_env) never modifies their cached list", async (t) => {
  setViewportWide(true);
  for (const [accountId, kind, list, expectedModel] of [
    [LOCAL_ID, "local", PROBED_OPUS, "claude-opus-5-6"],
    [GATEWAY_ENV_ID, "env", ENV_MODELS, "glm-5"],
  ] as const) {
    localStorage.clear();
    const sent: Sent[] = [];
    openLocalMachine(
      makeDevice(sent, {
        accounts: [makeAccount(accountId, "real account", kind)],
        modelMap: { [accountId]: list },
        defaultStartId: accountId,
      }),
    );
    const view = await mountWithFeed(<NewSessionView prefill={{ cwd: "/home/demo/app", text: "real list" }} onCreated={() => {}} />);

    await until("real list model shown", () => modelTrigger()?.textContent.trim() === expectedModel);
    const before = view.queryClient.getQueryData<ModelList>(mq(LOCAL, "models", "claude", accountId));
    assert.ok(before, "models query cached before send");

    propsOf(sendButton()!).onClick!();
    await until("session sent", () => sent.some((s) => s.path === "/api/sessions/new"));
    await flush(30);

    const after = view.queryClient.getQueryData<ModelList>(mq(LOCAL, "models", "claude", accountId));
    assert.equal(after, before, `cached ${list.source} list reference must not be modified on send`);
    assert.deepEqual(after, list);
    view.root.unmount();
    await flush();
  }
});
