// Model continuity and visible warnings when switching accounts across
// NewSessionView, ChatHome, ScheduleEditor, and LegacyScheduleSection.
//
// Proves:
// 1. Switching to an account whose model list is unavailable (fallback) keeps
//    the visible model verbatim without collapsing to a tier alias or writing
//    to composer-prefs, and sends the exact model displayed on screen.
// 2. Switching away to a fallback account and back restores the original
//    account's display and sent model.
// 3. When a gateway account is the only account, the default model stays
//    unchanged while the visible fallback warning and clickable popover detail
//    are shown.
// 4. When switching accounts genuinely changes the model, a visible notice
//    names old -> new and distinguishes `account_sets` from `not_in_list`.
// 5. ChatHome, ScheduleEditor, and LegacyScheduleSection follow the same rules,
//    and all 4 locales have translations for every new string.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { propsOf, until, type FakeNode } from "./live-dom.js";
import { bootLiveTest, flush, noopSocket } from "./live-harness.js";

const { first, openLocalMachine, mountTree } = await bootLiveTest({ queryBody: true });
const { default: i18n } = await import("./i18n-all.js");
const { I18nextProvider } = await import("react-i18next");
const { NewSessionView } = await import("../src/features/sessions/new-session-view.js");
const { ChatHome } = await import("../src/features/chat/chat-home.js");
const { ScheduleEditor } = await import("../src/features/schedule/editor/schedule-editor.js");
const { newForm } = await import("../src/features/schedule/editor/editor-model.js");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");
const { MODEL_FALLBACK, ModelChangeNotice, ModelSourceHint } = await import("../src/features/sessions/composer-controls.js");
type Transport = import("../src/lib/transport/index.js").Transport;

const LOCAL_ID = "00000000-0000-4000-8000-000000000000";
const GATEWAY_ID = "11111111-1111-4111-8111-111111111111";
const ENV_NAMED_ID = "22222222-2222-4222-8222-222222222222";
const TEAM_OAUTH_ID = "33333333-3333-4333-8333-333333333333";

function makeAccount(id: string, label: string, kind: "local" | "env" | "oauth_token", rotation = kind !== "env") {
  return {
    id,
    label,
    kind,
    provider: "claude",
    usageEnabled: kind !== "env",
    rotation,
    rest: [],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-01T00:00:00Z",
  };
}

interface Sent {
  method: string;
  path: string;
  body: Record<string, unknown> | null;
}

function makeDevice(
  sent: Sent[],
  accounts: ReturnType<typeof makeAccount>[],
  modelMap: Record<string, { models: unknown[]; source: string }>,
  defaultStartId: string | null = accounts[0]?.id ?? null,
): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : ((await request.json().catch(() => null)) as Record<string, unknown> | null);
      sent.push({ method: request.method, path: url.pathname, body });
      if (url.pathname === "/api/accounts") {
        return Response.json({ accounts, defaultAccountId: defaultStartId, defaultCodexAccountId: null });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json(
          defaultStartId
            ? { accountId: defaultStartId, reason: "default", model: null, placed: true }
            : { accountId: null, reason: "no_account", model: null, placed: false },
        );
      }
      if (url.pathname === "/api/models") {
        const acc = url.searchParams.get("accountId") ?? "__local__";
        return Response.json(modelMap[acc] ?? { models: MODEL_FALLBACK.claude, source: "fallback" });
      }
      if (url.pathname === "/api/composer-prefs") {
        return Response.json({ defaults: {}, sessions: {} });
      }
      if (url.pathname.startsWith("/api/composer-prefs/") && request.method === "PUT") {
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
        return Response.json({ gone: [] });
      }
      if (url.pathname === "/api/sessions/new" && request.method === "POST") {
        return Response.json({ id: "new-1" });
      }
      if (url.pathname === "/api/chats/new" && request.method === "POST") {
        return Response.json({ kind: "claude", id: "chat-1" });
      }
      if (url.pathname === "/api/chat-provider") {
        return Response.json({ baseUrl: "", hasKey: false, model: "" });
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

const PROBED_OPUS = {
  models: [
    { id: "opus", label: "claude-opus-5-6", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
    { id: "sonnet", label: "claude-sonnet-5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
  ],
  source: "probe",
};

const FALLBACK_LIST = {
  models: MODEL_FALLBACK.claude,
  source: "fallback",
};

const ENV_NAMED_LIST = {
  models: [
    { id: "glm-5", label: "glm-5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
    ...MODEL_FALLBACK.claude,
  ],
  source: "account_env",
};

const TEAM_SONNET_ONLY = {
  models: [
    { id: "sonnet", label: "claude-sonnet-5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "medium" },
    { id: "haiku", label: "claude-haiku-4-5", efforts: [], defaultEffort: null },
  ],
  source: "probe",
};

test("NewSessionView: switching to fallback gateway preserves visible model, never writes composer-prefs, shows visible hint + popover, and sends the displayed model", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeDevice(
      sent,
      [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(GATEWAY_ID, "my gateway", "env")],
      { [LOCAL_ID]: PROBED_OPUS, [GATEWAY_ID]: FALLBACK_LIST },
      LOCAL_ID,
    ),
  );

  const { root } = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "build feature" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => root.unmount());

  await until("initial model claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  assert.equal(fallbackHint(), undefined, "no fallback warning on probed account");
  assert.equal(changeNotice(), undefined, "no change notice on initial load");

  // Switch to gateway account whose model list is unavailable (fallback).
  pickAccountViaFiber(GATEWAY_ID);
  await until("fallback hint appears", () => !!fallbackHint());

  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6", "keeps claude-opus-5-6 verbatim instead of fable (latest) or opus (latest)");
  assert.match(fallbackHint()!.textContent, /Model list unavailable: check the model before you send/);
  assert.equal(changeNotice(), undefined, "no model-changed notice because model did not change");
  assert.equal(
    sent.some((s) => s.method === "PUT" && s.path.startsWith("/api/composer-prefs")),
    false,
    "never writes carried model to composer-prefs",
  );

  // Clicking the fallback hint opens the popover with the full explanation.
  propsOf(fallbackHint()!).onClick?.({});
  await until("popover full explanation", () => !!first((n) => /does not publish a model list/.test(n.textContent)));

  // Pressing send sends the exact model displayed on screen.
  propsOf(sendButton()!).onClick!();
  await until("session created", () => sent.some((s) => s.path === "/api/sessions/new"));
  const body = sent.find((s) => s.path === "/api/sessions/new")!.body!;
  assert.equal(body.model, modelTrigger()?.textContent.trim(), "sent model equals the model written on screen");
  assert.equal(body.model, "claude-opus-5-6");
  assert.equal(body.accountId, GATEWAY_ID);
});

test("NewSessionView: switching to fallback gateway and back restores original account display and sent model", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeDevice(
      sent,
      [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(GATEWAY_ID, "my gateway", "env")],
      { [LOCAL_ID]: PROBED_OPUS, [GATEWAY_ID]: FALLBACK_LIST },
      LOCAL_ID,
    ),
  );

  const { root } = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "round trip" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => root.unmount());

  await until("initial model claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");

  // Switch to gateway -> stays claude-opus-5-6 with fallback hint.
  pickAccountViaFiber(GATEWAY_ID);
  await until("fallback hint appears", () => !!fallbackHint());
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");

  // Switch back to Local login -> fallback hint clears, original alias `opus` (displayed as `claude-opus-5-6`) is restored.
  pickAccountViaFiber(LOCAL_ID);
  await until("fallback hint cleared", () => !fallbackHint());
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");
  assert.equal(changeNotice(), undefined);
  assert.equal(sent.some((s) => s.method === "PUT" && s.path.startsWith("/api/composer-prefs")), false);

  propsOf(sendButton()!).onClick!();
  await until("session created", () => sent.some((s) => s.path === "/api/sessions/new"));
  const body = sent.find((s) => s.path === "/api/sessions/new")!.body!;
  assert.equal(body.model, "opus", "restores original account's model id when switching back");
  assert.equal(body.accountId, LOCAL_ID);
});

test("NewSessionView: gateway as the only account keeps existing fallback default while showing visible warning", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeDevice(sent, [makeAccount(GATEWAY_ID, "my gateway", "env")], { [GATEWAY_ID]: FALLBACK_LIST }, GATEWAY_ID),
  );

  const { root } = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "solo gateway" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => root.unmount());

  await until("fallback hint shown for solo gateway", () => !!fallbackHint());
  assert.equal(modelTrigger()?.textContent.trim(), "fable (latest)", "default stays unchanged for solo fallback gateway");
  assert.match(fallbackHint()!.textContent, /Model list unavailable: check the model before you send/);
  assert.equal(changeNotice(), undefined, "no model-changed notice on initial load");
});

test("NewSessionView: switching accounts that genuinely changes the model shows visible notice distinguishing account_sets vs not_in_list", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeDevice(
      sent,
      [
        makeAccount(LOCAL_ID, "Local login", "local"),
        makeAccount(ENV_NAMED_ID, "named gateway", "env"),
        makeAccount(TEAM_OAUTH_ID, "team oauth", "oauth_token"),
      ],
      {
        [LOCAL_ID]: PROBED_OPUS,
        [ENV_NAMED_ID]: ENV_NAMED_LIST,
        [TEAM_OAUTH_ID]: TEAM_SONNET_ONLY,
      },
      LOCAL_ID,
    ),
  );

  const { root } = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "check change" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => root.unmount());

  await until("initial model claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");

  // 1. Switch to env account that sets ANTHROPIC_MODEL=glm-5 -> reason: account_sets.
  pickAccountViaFiber(ENV_NAMED_ID);
  await until("account_sets notice", () => changeNotice()?.getAttribute("data-model-change") === "account_sets");
  assert.equal(modelTrigger()?.textContent.trim(), "glm-5");
  assert.match(changeNotice()!.textContent, /Model changed from claude-opus-5-6 to glm-5 — this account sets glm-5\./);

  // Switch back to Local login -> returns to claude-opus-5-6 and clears notice.
  pickAccountViaFiber(LOCAL_ID);
  await until("returned to claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6" && !changeNotice());

  // 2. Switch to another OAuth account whose list does not include opus -> reason: not_in_list.
  pickAccountViaFiber(TEAM_OAUTH_ID);
  await until("not_in_list notice", () => changeNotice()?.getAttribute("data-model-change") === "not_in_list");
  assert.equal(modelTrigger()?.textContent.trim(), "claude-sonnet-5");
  assert.match(
    changeNotice()!.textContent,
    /Model changed from claude-opus-5-6 to claude-sonnet-5 — claude-opus-5-6 is not in this account's list\./,
  );

  // Dismiss button clears the notice.
  const dismiss = first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "dismiss") as FakeNode;
  propsOf(dismiss).onClick!();
  await until("notice dismissed", () => !changeNotice());
});

test("ChatHome: switching to fallback gateway keeps displayed model and sends it; switching to named gateway announces change", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeDevice(
      sent,
      [
        makeAccount(LOCAL_ID, "Local login", "local"),
        makeAccount(GATEWAY_ID, "my gateway", "env"),
        makeAccount(ENV_NAMED_ID, "named gateway", "env"),
      ],
      {
        [LOCAL_ID]: PROBED_OPUS,
        [GATEWAY_ID]: FALLBACK_LIST,
        [ENV_NAMED_ID]: ENV_NAMED_LIST,
      },
      LOCAL_ID,
    ),
  );

  const { root } = await mountTree(<ChatHome />, { initialEntries: ["/chat"], queryOptions: { retry: false } });
  t.after(() => root.unmount());

  await until("ChatHome initial model", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");

  // Switch to fallback gateway -> keeps claude-opus-5-6 with visible fallback hint.
  pickAccountViaFiber(GATEWAY_ID);
  await until("ChatHome fallback hint", () => !!fallbackHint());
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");

  // Send message -> sends exact model written on screen.
  propsOf(textarea()!).onChange!({ target: { value: "hello gateway" } });
  await flush(30);
  propsOf(sendButton()!).onClick!();
  await until("chat created", () => sent.some((s) => s.path === "/api/chats/new"));
  assert.equal(sent.find((s) => s.path === "/api/chats/new")!.body!.model, "claude-opus-5-6");

  // Switch to named env gateway -> announces account_sets.
  pickAccountViaFiber(ENV_NAMED_ID);
  await until("ChatHome account_sets notice", () => changeNotice()?.getAttribute("data-model-change") === "account_sets");
  assert.match(changeNotice()!.textContent, /Model changed from claude-opus-5-6 to glm-5 — this account sets glm-5\./);
});

test("ScheduleEditor and LegacyScheduleSection follow the same model continuity and fallback hint rules", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  openLocalMachine(
    makeDevice(
      sent,
      [
        makeAccount(LOCAL_ID, "Local login", "local"),
        makeAccount(GATEWAY_ID, "my gateway", "env"),
        makeAccount(ENV_NAMED_ID, "named gateway", "env"),
      ],
      {
        [LOCAL_ID]: PROBED_OPUS,
        [GATEWAY_ID]: FALLBACK_LIST,
        [ENV_NAMED_ID]: ENV_NAMED_LIST,
      },
      LOCAL_ID,
    ),
  );

  const editor = await mountTree(
    <ScheduleEditor
      title="New scheduled task"
      initial={{ form: { ...newForm({ source: "claude", acpAgent: null }), prompt: "nightly" }, cwd: "/home/demo/app" }}
      opened={null}
      replaces={null}
      support={{ kind: "full", canNameAccount: true, canTargetSession: true, canRunAcp: true }}
      clockDiff={0}
      onLeave={() => {}}
      onReload={() => {}}
      onReplace={() => {}}
    />,
    { initialEntries: ["/settings"], queryOptions: { retry: false } },
  );
  t.after(() => editor.root.unmount());

  await until("ScheduleEditor initial model", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  pickAccountViaFiber(GATEWAY_ID);
  await until("ScheduleEditor fallback hint", () => !!fallbackHint());
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");

  pickAccountViaFiber(ENV_NAMED_ID);
  await until("ScheduleEditor account_sets notice", () => changeNotice()?.getAttribute("data-model-change") === "account_sets");
  editor.root.unmount();

  // LegacyScheduleSection shows the fallback hint when its account's list is fallback.
  openLocalMachine(makeDevice([], [makeAccount(GATEWAY_ID, "my gateway", "env")], { [GATEWAY_ID]: FALLBACK_LIST }, GATEWAY_ID));
  const legacy = await mountTree(<ScheduleSection />, { initialEntries: ["/settings"], queryOptions: { retry: false } });
  t.after(() => legacy.root.unmount());
  await until("add scheduled task button", () => !!first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent)));
  propsOf(first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent))!).onClick!();
  await until("LegacyScheduleSection fallback hint", () => !!fallbackHint());
  assert.match(fallbackHint()!.textContent, /Model list unavailable: check the model before you send/);
});

test("all four locales translate the fallback warning and both model-change reasons", async (t) => {
  const { root } = await mountTree(
    <I18nextProvider i18n={i18n}>
      <ModelSourceHint fallback />
      <ModelChangeNotice change={{ from: "claude-opus-5-6", to: "glm-5", reason: "account_sets" }} />
      <ModelChangeNotice change={{ from: "claude-opus-5-6", to: "claude-sonnet-5", reason: "not_in_list" }} />
    </I18nextProvider>,
    { initialEntries: ["/"], queryOptions: { retry: false } },
  );
  t.after(async () => {
    await i18n.changeLanguage("en");
    root.unmount();
  });

  const expected: Record<string, { hint: RegExp; sets: RegExp; missing: RegExp }> = {
    en: {
      hint: /Model list unavailable: check the model before you send/,
      sets: /Model changed from claude-opus-5-6 to glm-5 — this account sets glm-5\./,
      missing: /Model changed from claude-opus-5-6 to claude-sonnet-5 — claude-opus-5-6 is not in this account's list\./,
    },
    "zh-CN": {
      hint: /无法读取模型列表：发送前请核对模型/,
      sets: /模型已从 claude-opus-5-6 变为 glm-5——此账号指定了 glm-5。/,
      missing: /模型已从 claude-opus-5-6 变为 claude-sonnet-5——此账号的列表里没有 claude-opus-5-6。/,
    },
    "zh-TW": {
      hint: /無法讀取模型清單：傳送前請核對模型/,
      sets: /模型已從 claude-opus-5-6 變更為 glm-5——此帳號指定了 glm-5。/,
      missing: /模型已從 claude-opus-5-6 變更為 claude-sonnet-5——此帳號的清單裡沒有 claude-opus-5-6。/,
    },
    ja: {
      hint: /モデル一覧を取得できません：送信前にモデルを確認してください/,
      sets: /モデルが claude-opus-5-6 から glm-5 に変わりました（このアカウントが glm-5 を指定しています）。/,
      missing: /モデルが claude-opus-5-6 から claude-sonnet-5 に変わりました（このアカウントの一覧に claude-opus-5-6 がありません）。/,
    },
  };

  for (const [lang, pat] of Object.entries(expected)) {
    await i18n.changeLanguage(lang);
    await flush(20);
    assert.match(fallbackHint()!.textContent, pat.hint, `${lang} fallback hint`);
    assert.match(first((n) => n.getAttribute("data-model-change") === "account_sets")!.textContent, pat.sets, `${lang} account_sets`);
    assert.match(first((n) => n.getAttribute("data-model-change") === "not_in_list")!.textContent, pat.missing, `${lang} not_in_list`);
  }
});
