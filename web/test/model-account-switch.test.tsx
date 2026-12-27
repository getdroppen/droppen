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

const { first, openLocalMachine, mountTree, registry, MachineProvider, LOCAL } = await bootLiveTest({ queryBody: true });
const { constantStore } = await import("../src/lib/machines/store.js");
const { SwitchingTransport } = await import("../src/lib/transport/switching.js");
const { offlineTransport } = await import("../src/lib/transport/offline.js");
const { invalidateMachine } = await import("../src/lib/machines/query.js");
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
  initialPrefs: { defaults: Record<string, { model?: string; effort?: string }>; sessions: Record<string, unknown> } = { defaults: {}, sessions: {} },
  acpAgents: unknown[] = [],
): Transport {
  let savedPrefs = initialPrefs;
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
        const key = url.searchParams.get("acpAgent") ?? url.searchParams.get("accountId") ?? "__local__";
        return Response.json(modelMap[key] ?? { models: MODEL_FALLBACK.claude, source: "fallback" });
      }
      if (url.pathname === "/api/composer-prefs") {
        return Response.json(savedPrefs);
      }
      if (url.pathname.startsWith("/api/composer-prefs/") && request.method === "PUT") {
        const src = url.pathname.split("/")[3] ?? "claude";
        savedPrefs = { ...savedPrefs, defaults: { ...savedPrefs.defaults, [src]: { ...savedPrefs.defaults[src], ...(body as object) } } };
        return Response.json(savedPrefs);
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
        return Response.json({ agents: acpAgents });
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
  source: "cache",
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
  source: "cache",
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

test("NewSessionView: gateway as the only account defaults to Claude Code's own default, omits model on send, and hides warning until a fallback model is picked", async (t) => {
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

  await until("defaults to Claude Code's own default", () => modelTrigger()?.textContent.trim() === "Claude Code's own default");
  assert.equal(fallbackHint(), undefined, "no fallback warning when Claude Code's own default is active");
  assert.equal(changeNotice(), undefined, "no model-changed notice on initial load");

  propsOf(sendButton()!).onClick!();
  await until("session created", () => sent.some((s) => s.path === "/api/sessions/new"));
  const body = sent.find((s) => s.path === "/api/sessions/new")!.body!;
  assert.equal("model" in body, false, "omits --model when using Claude Code's own default");
  assert.equal(body.accountId, undefined, "auto/default start rule omits accountId");

  // Picking a fallback alias from the list shows the yellow fallback hint again.
  pickModelViaFiber("opus");
  await until("fallback hint shown after picking opus", () => !!fallbackHint());
  assert.match(fallbackHint()!.textContent, /Model list unavailable: check the model before you send/);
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

  // With form.model still empty (following account default), switching to ENV_NAMED_ID selects glm-5 (`account_sets`).
  pickAccountViaFiber(ENV_NAMED_ID);
  await until("ScheduleEditor account_sets notice", () => changeNotice()?.getAttribute("data-model-change") === "account_sets");

  // In ScheduleEditor: switch back to Local login -> fallback gateway, then explicitly pick `opus` -> replaces carried model.
  pickAccountViaFiber(LOCAL_ID);
  await until("ScheduleEditor restored claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  pickAccountViaFiber(GATEWAY_ID);
  await until("ScheduleEditor fallback carried claude-opus-5-6", () => !!fallbackHint() && modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  pickModelViaFiber("opus");
  await until("ScheduleEditor switched to opus (latest)", () => modelTrigger()?.textContent.trim() === "opus (latest)");
  assert.equal(changeNotice(), undefined);
  editor.root.unmount();

  // LegacyScheduleSection hides the fallback hint on Claude Code's own default
  // and shows it once a fallback model is selected.
  openLocalMachine(makeDevice([], [makeAccount(GATEWAY_ID, "my gateway", "env")], { [GATEWAY_ID]: FALLBACK_LIST }, GATEWAY_ID));
  const legacy = await mountTree(<ScheduleSection />, { initialEntries: ["/settings"], queryOptions: { retry: false } });
  t.after(() => legacy.root.unmount());
  await until("add scheduled task button", () => !!first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent)));
  propsOf(first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent))!).onClick!();
  await until("LegacyScheduleSection default label", () =>
    !!first((n) => n.nodeName === "BUTTON" && n.textContent.trim() === "Claude Code's own default"),
  );
  assert.equal(fallbackHint(), undefined, "no fallback hint when Claude Code's own default is selected");
  // Pick a fallback alias via the ModelSelect fiber on the trigger button.
  const triggerBtn = first((n) => n.nodeName === "BUTTON" && n.textContent.trim() === "Claude Code's own default");
  assert.ok(triggerBtn, "found LegacyScheduleSection model trigger");
  const fiberKey = Object.keys(triggerBtn).find((k) => k.startsWith("__reactFiber$"));
  assert.ok(fiberKey, "rendered by React");
  let fiber = (triggerBtn as unknown as Record<string, { type?: { name?: string }; return?: unknown; memoizedProps?: Record<string, unknown> }>)[fiberKey];
  while (fiber && fiber.type?.name !== "ModelSelect") fiber = fiber.return as typeof fiber;
  assert.ok(fiber, "found LegacyScheduleSection ModelSelect fiber");
  await React.act(async () => {
    (fiber!.memoizedProps!.onChange as (v: string) => void)("opus");
  });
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

function pickModelViaFiber(modelId: string) {
  const trigger = modelTrigger();
  assert.ok(trigger, "model picker trigger exists");
  const key = Object.keys(trigger).find((k) => k.startsWith("__reactFiber$"));
  assert.ok(key, "rendered by React");
  let fiber = (trigger as unknown as Record<string, { type?: { name?: string }; return?: unknown; memoizedProps?: Record<string, unknown> }>)[key];
  while (fiber && fiber.type?.name !== "ModelSelect") fiber = fiber.return as typeof fiber;
  assert.ok(fiber, "ModelSelect fiber found");
  const onChange = fiber.memoizedProps?.onChange as ((id: string) => void) | undefined;
  assert.ok(onChange, "onChange prop present");
  onChange(modelId);
}

test("on a fallback gateway, explicitly picking the original tier alias switches display and sent model to that alias", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  let savedPrefs: { defaults: Record<string, { model?: string; effort?: string }>; sessions: Record<string, unknown> } = {
    defaults: { claude: { model: "opus" } },
    sessions: {},
  };
  openLocalMachine({
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : ((await request.json().catch(() => null)) as Record<string, unknown> | null);
      sent.push({ method: request.method, path: url.pathname, body });
      if (url.pathname === "/api/accounts") {
        return Response.json({
          accounts: [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(GATEWAY_ID, "my gateway", "env")],
          defaultAccountId: LOCAL_ID,
          defaultCodexAccountId: null,
        });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json({ accountId: LOCAL_ID, reason: "default", model: null, placed: true });
      }
      if (url.pathname === "/api/models") {
        const acc = url.searchParams.get("accountId") ?? "__local__";
        return Response.json(acc === GATEWAY_ID ? FALLBACK_LIST : PROBED_OPUS);
      }
      if (url.pathname === "/api/composer-prefs") return Response.json(savedPrefs);
      if (url.pathname === "/api/composer-prefs/claude" && request.method === "PUT") {
        savedPrefs = { ...savedPrefs, defaults: { ...savedPrefs.defaults, claude: { ...savedPrefs.defaults.claude, ...(body as object) } } };
        return Response.json(savedPrefs);
      }
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter" });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/demo/app"] });
      if (url.pathname === "/api/sessions/gone-cwds") return Response.json({ gone: [] });
      if (url.pathname === "/api/sessions/new" && request.method === "POST") return Response.json({ id: "new-m1" });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [] });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  });

  const { root } = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "pick alias" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => root.unmount());

  await until("initial model claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  pickAccountViaFiber(GATEWAY_ID);
  await until("fallback hint appears", () => !!fallbackHint());
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");

  // Explicitly choose `opus` (`opus (latest)`) from the fallback list: must replace carried `claude-opus-5-6`.
  pickModelViaFiber("opus");
  await until("model switched to opus (latest)", () => modelTrigger()?.textContent.trim() === "opus (latest)");
  assert.equal(changeNotice(), undefined);

  propsOf(sendButton()!).onClick!();
  await until("session created", () => sent.some((s) => s.path === "/api/sessions/new"));
  assert.equal(sent.find((s) => s.path === "/api/sessions/new")!.body!.model, "opus");
});

test("picking a model under automatic rotation that moves the session to another account does not show a model-changed notice", async (t) => {
  localStorage.clear();
  const sent: Sent[] = [];
  let savedPrefs: { defaults: Record<string, { model?: string; effort?: string }>; sessions: Record<string, unknown> } = {
    defaults: { claude: { model: "opus" } },
    sessions: {},
  };
  openLocalMachine({
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : ((await request.json().catch(() => null)) as Record<string, unknown> | null);
      sent.push({ method: request.method, path: url.pathname, body });
      if (url.pathname === "/api/accounts") {
        return Response.json({
          accounts: [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(TEAM_OAUTH_ID, "team oauth", "oauth_token")],
          defaultAccountId: null,
          defaultCodexAccountId: null,
        });
      }
      if (url.pathname === "/api/accounts/start") {
        // Opus routes to LOCAL_ID; sonnet routes to TEAM_OAUTH_ID.
        const model = url.searchParams.get("model");
        const target = model === "sonnet" ? TEAM_OAUTH_ID : LOCAL_ID;
        return Response.json({ accountId: target, reason: "auto", model: null, placed: true });
      }
      if (url.pathname === "/api/models") {
        const acc = url.searchParams.get("accountId") ?? "__local__";
        return Response.json(acc === TEAM_OAUTH_ID ? TEAM_SONNET_ONLY : PROBED_OPUS);
      }
      if (url.pathname === "/api/composer-prefs") return Response.json(savedPrefs);
      if (url.pathname === "/api/composer-prefs/claude" && request.method === "PUT") {
        savedPrefs = { ...savedPrefs, defaults: { ...savedPrefs.defaults, claude: { ...savedPrefs.defaults.claude, ...(body as object) } } };
        return Response.json(savedPrefs);
      }
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter" });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/demo/app"] });
      if (url.pathname === "/api/sessions/gone-cwds") return Response.json({ gone: [] });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [] });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  });

  const { root } = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "auto rotate" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => root.unmount());

  await until("initial model claude-opus-5-6 on Local login", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  // User picks `sonnet`, causing automatic rotation to place the session on TEAM_OAUTH_ID.
  pickModelViaFiber("sonnet");
  await until("routed to team oauth with claude-sonnet-5", () => modelTrigger()?.textContent.trim() === "claude-sonnet-5" && /team oauth/.test(accountChip()?.textContent ?? ""));
  await flush(40);
  assert.equal(changeNotice(), undefined, "user-initiated model pick must not trigger an account-switch model-changed notice");
});

test("fallback alias resolution suppresses notice; unmapped account_env alias uses not_in_list; ACP agent switch suppresses notice", async (t) => {
  localStorage.clear();
  openLocalMachine(
    makeDevice(
      [],
      [makeAccount(GATEWAY_ID, "my gateway", "env"), makeAccount(LOCAL_ID, "Local login", "local")],
      { [GATEWAY_ID]: FALLBACK_LIST, [LOCAL_ID]: PROBED_OPUS },
      GATEWAY_ID,
    ),
  );

  const l1 = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "l1 check" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => l1.root.unmount());

  await until("solo gateway own default", () => modelTrigger()?.textContent.trim() === "Claude Code's own default");
  pickModelViaFiber("opus");
  await until("opus (latest) picked", () => modelTrigger()?.textContent.trim() === "opus (latest)" && !!fallbackHint());
  pickAccountViaFiber(LOCAL_ID);
  await until("resolved to claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6" && !fallbackHint());
  await flush(30);
  assert.equal(changeNotice(), undefined, "same alias resolving from (latest) to concrete label is not a model change");
  l1.root.unmount();

  // Saved model is `claude-opus-5-6`; switching to account_env with ANTHROPIC_MODEL=glm-5 where opus is unmapped `opus (latest)` must report `not_in_list`, never `account_sets`.
  localStorage.clear();
  openLocalMachine(
    makeDevice(
      [],
      [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(ENV_NAMED_ID, "named gateway", "env")],
      { [LOCAL_ID]: PROBED_OPUS, [ENV_NAMED_ID]: ENV_NAMED_LIST },
      LOCAL_ID,
      { defaults: { claude: { model: "claude-opus-5-6" } }, sessions: {} },
    ),
  );
  const m3 = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "m3 check" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => m3.root.unmount());
  await until("m3 initial claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  pickAccountViaFiber(ENV_NAMED_ID);
  await until("m3 resolves to unmapped opus (latest)", () => modelTrigger()?.textContent.trim() === "opus (latest)");
  await until("m3 notice uses not_in_list", () => changeNotice()?.getAttribute("data-model-change") === "not_in_list");
  assert.match(changeNotice()!.textContent, /claude-opus-5-6 is not in this account's list/);
  m3.root.unmount();

  // Switching between two ACP agents must not show an account-switch model-changed notice.
  localStorage.clear();
  const acpAgents = [
    { id: "alpha", name: "Alpha", command: "alpha", args: [], available: true, status: { kind: "ok", checkedAt: "2026-10-18T00:00:00Z" } },
    { id: "beta", name: "Beta", command: "beta", args: [], available: true, status: { kind: "ok", checkedAt: "2026-10-18T00:00:00Z" } },
  ];
  openLocalMachine(
    makeDevice(
      [],
      [],
      {
        alpha: { models: [{ id: "alpha-m1", label: "Alpha M1", efforts: [], defaultEffort: null }], source: "cache" },
        beta: { models: [{ id: "beta-m1", label: "Beta M1", efforts: [], defaultEffort: null }], source: "cache" },
      },
      null,
      { defaults: {}, sessions: {} },
      acpAgents,
    ),
  );
  const l2 = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "l2 check", source: "acp", acpAgent: "alpha" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => l2.root.unmount());
  await until("alpha model", () => modelTrigger()?.textContent.trim() === "Alpha M1");
  const agentBtn = first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "agent");
  assert.ok(agentBtn, "agent selector exists");
  const fiberKey = Object.keys(agentBtn).find((k) => k.startsWith("__reactFiber$"))!;
  let fiber = (agentBtn as unknown as Record<string, { type?: { name?: string }; return?: unknown; memoizedProps?: Record<string, unknown> }>)[fiberKey];
  while (fiber && fiber.type?.name !== "AgentSelect") fiber = fiber.return as typeof fiber;
  assert.ok(fiber, "AgentSelect fiber found");
  (fiber.memoizedProps!.onChange as (v: string) => void)("acp:beta");
  await until("beta model", () => modelTrigger()?.textContent.trim() === "Beta M1");
  await flush(30);
  assert.equal(changeNotice(), undefined, "switching ACP agents must not emit a model-changed notice");
});

test("NewSessionView: entering an equivalent custom model id does not swallow the next account-switch model-change notice", async (t) => {
  localStorage.clear();
  openLocalMachine(
    makeDevice(
      [],
      [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(ENV_NAMED_ID, "named gateway", "env")],
      { [LOCAL_ID]: PROBED_OPUS, [ENV_NAMED_ID]: ENV_NAMED_LIST },
      LOCAL_ID,
    ),
  );
  const view = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "custom noop" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => view.root.unmount());

  await until("NewSessionView initial claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  // Pin Account A explicitly (so `/api/accounts/start` is not re-queried on custom input),
  // then enter an equivalent custom id (`claude-opus-5-6`) that resolves to the exact same item.
  pickAccountViaFiber(LOCAL_ID);
  await flush(30);
  pickModelViaFiber("claude-opus-5-6");
  await flush(40);
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");

  pickAccountViaFiber(ENV_NAMED_ID);
  await until("NewSessionView switched to opus (latest)", () => modelTrigger()?.textContent.trim() === "opus (latest)");
  await flush(40);
  assert.equal(changeNotice()?.getAttribute("data-model-change"), "not_in_list");
  assert.match(changeNotice()!.textContent, /Model changed from claude-opus-5-6 to opus \(latest\)/);
});

test("ScheduleEditor: entering an equivalent custom model id does not swallow the next account-switch model-change notice", async (t) => {
  localStorage.clear();
  openLocalMachine(
    makeDevice(
      [],
      [makeAccount(LOCAL_ID, "Local login", "local"), makeAccount(ENV_NAMED_ID, "named gateway", "env")],
      { [LOCAL_ID]: PROBED_OPUS, [ENV_NAMED_ID]: ENV_NAMED_LIST },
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

  await until("ScheduleEditor initial claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  pickAccountViaFiber(LOCAL_ID);
  await flush(30);
  pickModelViaFiber("claude-opus-5-5");
  await flush(40);
  assert.equal(modelTrigger()?.textContent.trim(), "claude-opus-5-6");

  pickAccountViaFiber(ENV_NAMED_ID);
  await until("ScheduleEditor switched to opus (latest)", () => modelTrigger()?.textContent.trim() === "opus (latest)");
  await flush(40);
  assert.equal(changeNotice()?.getAttribute("data-model-change"), "not_in_list");
  assert.match(changeNotice()!.textContent, /Model changed from claude-opus-5-6 to opus \(latest\)/);
});

test("NewSessionView and ChatHome: adding the first gateway account when none existed must not say the model changed from fable (latest)", async (t) => {
  localStorage.clear();
  let accounts: ReturnType<typeof makeAccount>[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/accounts") {
        return Response.json({ accounts, defaultAccountId: accounts[0]?.id ?? null, defaultCodexAccountId: null });
      }
      if (url.pathname === "/api/accounts/start") {
        const firstAcc = accounts[0];
        return Response.json(
          firstAcc
            ? { accountId: firstAcc.id, reason: "auto", model: null, placed: true }
            : { accountId: null, reason: "no_account", model: null, placed: false },
        );
      }
      if (url.pathname === "/api/models") {
        const acc = url.searchParams.get("accountId");
        return Response.json(acc === ENV_NAMED_ID ? ENV_NAMED_LIST : FALLBACK_LIST);
      }
      if (url.pathname === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter" });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/demo/app"] });
      if (url.pathname === "/api/sessions/gone-cwds") return Response.json({ gone: [] });
      if (url.pathname === "/api/chat-provider") return Response.json({ baseUrl: "", hasKey: false, model: "" });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [] });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
  openLocalMachine(transport);

  // 1. NewSessionView: 0 accounts -> gateway added -> refreshed.
  const ns = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "first gateway" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => ns.root.unmount());
  await until("no-accounts banner on NewSessionView", () => !!first((n) => n.getAttribute("data-no-accounts") === "claude"));
  await flush(80);

  accounts = [makeAccount(ENV_NAMED_ID, "my gateway", "env")];
  await invalidateMachine(ns.queryClient, LOCAL);
  await until("NewSessionView shows gateway model glm-5", () => modelTrigger()?.textContent.trim() === "glm-5");
  await flush(60);
  assert.equal(changeNotice(), undefined, "NewSessionView: first account appearing must not report model changed from fable (latest)");
  ns.root.unmount();

  // 2. ChatHome: 0 accounts -> gateway added -> refreshed.
  accounts = [];
  const ch = await mountTree(<ChatHome />, { initialEntries: ["/chat"], queryOptions: { retry: false } });
  t.after(() => ch.root.unmount());
  await until("no-accounts banner on ChatHome", () => !!first((n) => n.getAttribute("data-no-accounts") === "claude"));
  await flush(80);

  accounts = [makeAccount(ENV_NAMED_ID, "my gateway", "env")];
  await invalidateMachine(ch.queryClient, LOCAL);
  await until("ChatHome shows gateway model glm-5", () => modelTrigger()?.textContent.trim() === "glm-5");
  await flush(60);
  assert.equal(changeNotice(), undefined, "ChatHome: first account appearing must not report model changed from fable (latest)");
});

test("NewSessionView: refreshing while temporarily on offline copy before live reconnect does not emit a false model-changed notice", async (t) => {
  localStorage.clear();
  const live = makeDevice(
    [],
    [makeAccount(ENV_NAMED_ID, "my gateway", "env")],
    { [ENV_NAMED_ID]: ENV_NAMED_LIST },
    ENV_NAMED_ID,
  );
  const offline = offlineTransport(
    {
      whenLoaded: async () => undefined,
      rows: () => [],
      row: () => undefined,
      // Stale copy captured before the newly added gateway account synced.
      status: { state: { asOf: 1, settings: null, accounts: { accounts: [], defaultAccountId: null }, quota: null, cli: null, mkEpoch: null } },
      session: async () => null,
      sessionNow: () => null,
      sessionProgress: () => null,
      onSessionProgress: () => () => undefined,
      touch: () => undefined,
      onChange: () => () => undefined,
    },
    { user: "cloud:browser", messages: { readOnly: "offline", noCopy: "no copy", unavailable: "offline" }, machineOnline: () => false },
  );
  const switching = new SwitchingTransport({ live, offline }, "offline");
  openLocalMachine(switching);

  const view = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "refresh after add" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => view.root.unmount());
  await flush(120);

  switching.setMode("live");
  await invalidateMachine(view.queryClient, LOCAL);
  await until("live gateway model glm-5 shown", () => modelTrigger()?.textContent.trim() === "glm-5");
  await flush(60);
  assert.equal(changeNotice(), undefined, "offline copy -> live must not emit a false model-changed notice");
});

test("NewSessionView: delayed composer-prefs resolving to a different start account does not emit a false model-changed notice", async (t) => {
  localStorage.clear();
  let releasePrefs!: () => void;
  const prefsGate = new Promise<void>((resolve) => {
    releasePrefs = resolve;
  });
  openLocalMachine({
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/accounts") {
        return Response.json({
          accounts: [makeAccount(GATEWAY_ID, "my gateway", "env"), makeAccount(TEAM_OAUTH_ID, "team oauth", "oauth_token")],
          defaultAccountId: null,
          defaultCodexAccountId: null,
        });
      }
      if (url.pathname === "/api/accounts/start") {
        const target = url.searchParams.get("model") === "sonnet" ? TEAM_OAUTH_ID : GATEWAY_ID;
        return Response.json({ accountId: target, reason: "auto", model: null, placed: true });
      }
      if (url.pathname === "/api/models") {
        const acc = url.searchParams.get("accountId") ?? "__local__";
        return Response.json(acc === TEAM_OAUTH_ID ? TEAM_SONNET_ONLY : FALLBACK_LIST);
      }
      if (url.pathname === "/api/composer-prefs") {
        await prefsGate;
        return Response.json({ defaults: { claude: { model: "sonnet" } }, sessions: {} });
      }
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter" });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/demo/app"] });
      if (url.pathname === "/api/sessions/gone-cwds") return Response.json({ gone: [] });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [] });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  });

  const view = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "slow prefs" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => {
    releasePrefs();
    view.root.unmount();
  });

  await flush(100);
  releasePrefs();
  await until("settled on claude-sonnet-5 after prefs arrived", () => modelTrigger()?.textContent.trim() === "claude-sonnet-5");
  await flush(60);
  assert.equal(changeNotice(), undefined, "slow composer-prefs must not trigger a false model-changed notice");
});

test("ChatHome: switching machines does not emit a false model-changed notice across machines", async (t) => {
  localStorage.clear();
  const MACHINE_A = "m-machine-a";
  const MACHINE_B = "m-machine-b";
  for (const [key, acc, models] of [
    [MACHINE_A, makeAccount(LOCAL_ID, "Local login", "local"), { [LOCAL_ID]: PROBED_OPUS }],
    [MACHINE_B, makeAccount(TEAM_OAUTH_ID, "team oauth", "oauth_token"), { [TEAM_OAUTH_ID]: TEAM_SONNET_ONLY }],
  ] as const) {
    registry.openMachine(key, makeDevice([], [acc], models as Record<string, { models: unknown[]; source: string }>, acc.id), {
      info: constantStore({ key, name: key, state: "online" as const, since: 0, canManage: true, live: "live" as const }),
      ensureLive: () => undefined,
      hold: () => () => undefined,
      dispose: () => undefined,
    });
  }
  registry.setShell("cloud", MACHINE_A);

  let switchMachine!: (next: string) => void;
  function Harness() {
    const [machine, setMachine] = React.useState(MACHINE_A);
    switchMachine = setMachine;
    return (
      <MachineProvider machine={machine}>
        <ChatHome />
      </MachineProvider>
    );
  }
  const view = await mountTree(<Harness />, { initialEntries: ["/chat"], queryOptions: { retry: false } });
  t.after(() => {
    view.root.unmount();
    registry.setShell("local", LOCAL);
    registry.closeMachine(MACHINE_A);
    registry.closeMachine(MACHINE_B);
  });

  await until("machine A model claude-opus-5-6", () => modelTrigger()?.textContent.trim() === "claude-opus-5-6");
  switchMachine(MACHINE_B);
  await until("machine B model claude-sonnet-5", () => modelTrigger()?.textContent.trim() === "claude-sonnet-5");
  await flush(60);
  assert.equal(changeNotice(), undefined, "switching machines must not emit a model-changed notice");
});

function makeModelsWithBrokenOrSlowAccounts(sent: Sent[], mode: "500" | "slow") {
  let releaseAccounts: (() => void) | null = null;
  const accountsGate = new Promise<void>((resolve) => {
    releaseAccounts = resolve;
  });
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : ((await request.json().catch(() => null)) as Record<string, unknown> | null);
      sent.push({ method: request.method, path: url.pathname, body });
      if (url.pathname === "/api/accounts") {
        if (mode === "slow") {
          await accountsGate;
        }
        return Response.json({ error: "internal error" }, { status: 500 });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json({ error: "internal error" }, { status: 500 });
      }
      if (url.pathname === "/api/models") {
        const src = url.searchParams.get("source");
        if (src === "codex") {
          return Response.json({
            models: [{ id: "gpt-6.3-astra", label: null, efforts: ["low", "medium", "high"], defaultEffort: "medium" }],
            source: "cache",
          });
        }
        if (src === "agy") {
          return Response.json({
            models: [{ id: "gemini-3-pro", label: "Gemini 3 Pro", efforts: ["low", "high"], defaultEffort: "high" }],
            permissions: [{ id: "auto", label: "Auto" }],
            defaultPermission: "auto",
            source: "cache",
          });
        }
        return Response.json(PROBED_OPUS);
      }
      if (url.pathname === "/api/composer-prefs") {
        return Response.json({ defaults: { agy: { model: "gemini-3-pro" } }, sessions: {} });
      }
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter" });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      if (url.pathname === "/api/sessions/recent-cwds") return Response.json({ cwds: ["/home/demo/app"] });
      if (url.pathname === "/api/sessions/gone-cwds") return Response.json({ gone: [] });
      if (url.pathname === "/api/sessions/new" && request.method === "POST") return Response.json({ id: "new-s1" });
      if (url.pathname === "/api/schedules" && request.method === "POST") return Response.json({ id: "sch-1" });
      if (url.pathname === "/api/schedules") return Response.json({ schedules: [] });
      if (url.pathname === "/api/acp/agents") return Response.json({ agents: [] });
      return Response.json({ error: "not found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
  return { transport, release: () => releaseAccounts?.() };
}

test("NewSessionView: /api/models still loads for codex and agy when /api/accounts returns 500 or is slow", async (t) => {
  for (const mode of ["500", "slow"] as const) {
    localStorage.clear();
    const sent: Sent[] = [];
    const { transport, release } = makeModelsWithBrokenOrSlowAccounts(sent, mode);
    t.after(release);
    openLocalMachine(transport);

    // Codex: must load gpt-6.3-astra from /api/models instead of falling back to hardcoded gpt-5.5.
    const codex = await mountTree(
      <NewSessionView prefill={{ cwd: "/home/demo/app", text: `codex ${mode}`, source: "codex" }} onCreated={() => {}} />,
      { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
    );
    t.after(() => codex.root.unmount());
    await until(`codex (${mode}) loads gpt-6.3-astra`, () => modelTrigger()?.textContent.trim() === "gpt-6.3-astra", 1_000);
    propsOf(sendButton()!).onClick!();
    await until(`codex (${mode}) session created`, () => sent.some((s) => s.path === "/api/sessions/new"));
    assert.equal(sent.find((s) => s.path === "/api/sessions/new")!.body!.model, "gpt-6.3-astra");
    codex.root.unmount();

    // Antigravity (agy): must load its dynamic catalog and send stored gemini-3-pro.
    sent.length = 0;
    const agy = await mountTree(
      <NewSessionView prefill={{ cwd: "/home/demo/app", text: `agy ${mode}`, source: "agy" }} onCreated={() => {}} />,
      { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
    );
    t.after(() => agy.root.unmount());
    await until(`agy (${mode}) loads Gemini 3 Pro`, () => modelTrigger()?.textContent.trim() === "Gemini 3 Pro", 1_000);
    propsOf(sendButton()!).onClick!();
    await until(`agy (${mode}) session created`, () => sent.some((s) => s.path === "/api/sessions/new"));
    assert.equal(sent.find((s) => s.path === "/api/sessions/new")!.body!.model, "gemini-3-pro");
    agy.root.unmount();
    release();
  }
});

test("ScheduleEditor: /api/models still loads for codex and agy when /api/accounts returns 500 or is slow", async (t) => {
  for (const mode of ["500", "slow"] as const) {
    localStorage.clear();
    const sent: Sent[] = [];
    const { transport, release } = makeModelsWithBrokenOrSlowAccounts(sent, mode);
    t.after(release);
    openLocalMachine(transport);

    // Codex schedule: saves gpt-6.3-astra rather than hardcoded gpt-5.5.
    const codexEditor = await mountTree(
      <ScheduleEditor
        title="New scheduled task"
        initial={{ form: { ...newForm({ source: "codex", acpAgent: null }), prompt: `nightly codex ${mode}` }, cwd: "/home/demo/app" }}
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
    t.after(() => codexEditor.root.unmount());
    await until(`ScheduleEditor codex (${mode}) loads gpt-6.3-astra`, () => modelTrigger()?.textContent.trim() === "gpt-6.3-astra", 1_000);
    propsOf(sendButton()!).onClick!();
    await until(`ScheduleEditor codex (${mode}) saved`, () => sent.some((s) => s.method === "POST" && s.path === "/api/schedules"));
    const codexAction = (sent.find((s) => s.method === "POST" && s.path === "/api/schedules")!.body!.action ?? {}) as Record<string, unknown>;
    assert.equal(codexAction.model, "gpt-6.3-astra");
    codexEditor.root.unmount();

    // Antigravity (agy) schedule: saves real model and permission rather than null.
    sent.length = 0;
    const agyEditor = await mountTree(
      <ScheduleEditor
        title="New scheduled task"
        initial={{ form: { ...newForm({ source: "agy", acpAgent: null }), prompt: `nightly agy ${mode}` }, cwd: "/home/demo/app" }}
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
    t.after(() => agyEditor.root.unmount());
    await until(`ScheduleEditor agy (${mode}) loads Gemini 3 Pro`, () => modelTrigger()?.textContent.trim() === "Gemini 3 Pro", 1_000);
    propsOf(sendButton()!).onClick!();
    await until(`ScheduleEditor agy (${mode}) saved`, () => sent.some((s) => s.method === "POST" && s.path === "/api/schedules"));
    const agyAction = (sent.find((s) => s.method === "POST" && s.path === "/api/schedules")!.body!.action ?? {}) as Record<string, unknown>;
    assert.equal(agyAction.model, "gemini-3-pro");
    assert.equal(agyAction.permission, "auto");
    agyEditor.root.unmount();
    release();
  }
});
