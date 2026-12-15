// A new instant chat, a new scheduled task and the default in Settings, when
// the local login is signed out — mounted for real into a real DOM (jsdom),
// the device answering through a recording transport. Chats
// and tasks start with no account named, so they run on the server's start
// rule (`accounts::rotation::start_for`): the default; the local login when
// somebody chose it; else the local login unless it is signed out, when a free
// account in the auto-rotation pool takes its place — never one out of the
// pool. The pages show the server's own answer (`GET /api/accounts/start`), or
// the same rule read off the list when the server has none, so what these
// screens show — the account, its models — is the login the run will use.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { propsOf, until, type FakeNode } from "./live-dom.js";
import { bootLiveTest, flush, noopSocket } from "./live-harness.js";

const { container, all, first, LOCAL, openLocalMachine, mountTree } = await bootLiveTest();
const { ChatHome } = await import("../src/features/chat/chat-home.js");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");
const { AccountsSection } = await import("../src/features/settings/accounts-section.js");
const { AddAccountModal } = await import("../src/features/settings/add-account-modal.js");
const { AccountRows } = await import("../src/features/accounts/account-picker.js");
const { ClaudeQuotaOverview } = await import("../src/features/accounts/quota-bits.js");
const { ComposerQuota } = await import("../src/features/sessions/composer-controls.js");
const { StatsView } = await import("../src/features/stats/stats-view.js");
const { writeAccountOrder } = await import("../src/features/accounts/account-order.js");
type Transport = import("../src/lib/transport/index.js").Transport;

interface Sent {
  method: string;
  path: string;
  query: string;
  body: unknown;
}

const WORK = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const SPARE = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

function account(id: string, label: string, rest: unknown[] = []) {
  return {
    id, label, kind: "oauth_token", provider: "claude", usageEnabled: false, rotation: true, rest,
    createdAt: "2026-10-01T00:00:00Z", updatedAt: "2026-10-01T00:00:00Z",
  };
}
const AUTH_REST = {
  scope: "all", class: "auth", untilAt: null, reason: "Failed to authenticate: OAuth session expired and could not be refreshed",
  observedAt: "2026-10-19T05:11:15Z", sessionId: "s-1", source: "claude:result",
};
const RESTING = { ...AUTH_REST, class: "session", untilAt: "2099-01-01T00:00:00Z", reason: "session limit" };
const local = (state: string) => ({
  claude: { state, rest: state === "signed_out" ? [AUTH_REST] : [], isDefault: false },
  codex: { state: "unknown", rest: [], isDefault: false },
});
const list = (accounts: unknown[], state: string, defaultAccountId: string | null = null) => ({
  accounts, defaultAccountId, defaultCodexAccountId: null, local: local(state),
});

/**
 * The device. `start` is its answer to `GET /api/accounts/start`; without one
 * the route is missing, as on a server too old to have it, and the page reads
 * the rule off the list instead.
 */
function device(sent: Sent[], accounts: unknown, start?: unknown, extra: Record<string, unknown> = {}): Transport {
  const answers: Record<string, unknown> = {
    "/api/accounts": accounts,
    ...(start === undefined ? {} : { "/api/accounts/start": start }),
    "/api/stats/quota": { accounts: [], claude: null, codex: null },
    "/api/models": { models: [{ id: "fable", label: null, efforts: ["low", "high"], defaultEffort: "high" }], source: "cache" },
    "/api/composer-prefs": { defaults: {}, sessions: {} },
    ...extra,
    "/api/chat-provider": { baseUrl: "", hasKey: false, model: "" },
    "/api/scheduled-tasks": { tasks: [] },
    "/api/sessions/recent-cwds": { cwds: ["/home/demo/app"] },
  };
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : await request.json().catch(() => null);
      sent.push({ method: request.method, path: url.pathname, query: url.search, body });
      if (url.pathname === "/api/chats/new" && request.method === "POST") return Response.json({ kind: "claude", id: "chat-1" });
      if (url.pathname === "/api/accounts/default" && request.method === "PUT") return Response.json(accounts);
      const listed = answers[url.pathname];
      // An answer may depend on what is asked, as the server's does — and may
      // take its time (a promise).
      let answer: unknown;
      try {
        answer = typeof listed === "function" ? await (listed as (query: URLSearchParams) => unknown)(url.searchParams) : listed;
      } catch (error) {
        return Response.json({ error: String(error) }, { status: 500 });
      }
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
}

function reset(sent: Sent[], accounts: unknown, start?: unknown, extra: Record<string, unknown> = {}) {
  // The new-chat form keeps its draft in this browser: one a test left unsent is not the next one's.
  localStorage.clear();
  openLocalMachine(device(sent, accounts, start, extra));
}

async function mount(node: React.ReactNode, queryOptions: Record<string, unknown> = { retry: false }) {
  return mountTree(node, { initialEntries: ["/chat"], queryOptions });
}

const text = () => (container as FakeNode).textContent;
const accountChip = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "account");
const notice = () => first((n) => n.hasAttribute("data-local-signed-out"));
// The wait for the server's start answer, shown as its own line above the
// composer (the send button itself is the composer's icon button).
const choosingAccount = () => first((n) => n.hasAttribute("data-choosing-account"));
const modelQueries = (sent: Sent[]) => sent.filter((s) => s.path === "/api/models").map((s) => new URLSearchParams(s.query).get("accountId"));

test("an instant chat does not start on a signed-out local login: it shows, and lists models for, the first usable account", async (t) => {
  const sent: Sent[] = [];
  // `work` is resting on everything; `spare` is the one a chat can run on.
  reset(sent, list([account(WORK, "work", [RESTING]), account(SPARE, "spare")], "signed_out"));
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the account list", () => /spare/.test(accountChip()?.textContent ?? ""));
  await until("the account's models", () => modelQueries(sent).includes(SPARE));
  assert.equal(notice(), undefined, "nothing to warn about: it does not run on the local login");

  propsOf(first((n) => n.nodeName === "TEXTAREA")).onChange!({ target: { value: "hello" } });
  await flush();
  propsOf(first((n) => n.getAttribute("data-variant") === "primary")).onClick!();
  await until("the start", () => sent.some((s) => s.path === "/api/chats/new"));
  const body = sent.find((s) => s.path === "/api/chats/new")?.body as Record<string, unknown>;
  assert.equal("accountId" in body, false, "untouched, the chat names no account: the server applies the same rule");
  assert.deepEqual(errors, []);
});

test("with no accounts for a provider, an instant chat warns and links to Settings", async (t) => {
  const sent: Sent[] = [];
  reset(sent, list([], "signed_out"), { accountId: null, reason: "no_account", model: null, placed: false });
  const { root } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the no-accounts warning", () => !!first((n) => n.getAttribute("data-no-accounts") === "claude"));
  const warned = first((n) => n.getAttribute("data-no-accounts") === "claude")!;
  assert.match(warned.textContent, /No Claude Code accounts added yet — add an account \(including local login\) to start sessions/);
  const settingsLink = first((n) => n.nodeName === "A" && /Settings/.test(n.textContent));
  assert.equal(settingsLink?.getAttribute("href"), "/settings?section=accounts&provider=claude");
  assert.equal(accountChip(), undefined, "no picker with nothing to pick");

  // Switching to the unconfigured API instant-chat tab links directly to the Instant chat section.
  const apiTab = first((n) => n.nodeName === "BUTTON" && n.getAttribute("role") === "tab" && n.textContent.trim() === "api");
  assert.ok(apiTab, "api backend tab exists");
  propsOf(apiTab).onClick?.({});
  await until("unconfigured api provider link", () => !!first((n) => n.nodeName === "A" && /set base URL and key in settings/.test(n.textContent)));
  const apiLink = first((n) => n.nodeName === "A" && /set base URL and key in settings/.test(n.textContent));
  assert.equal(apiLink?.getAttribute("href"), "/settings?section=accounts&provider=chat");
});

test("a stored local account participates in automatic rotation just like any regular account", async (t) => {
  const sent: Sent[] = [];
  const LOCAL_ACC = "00000000-0000-4000-8000-000000000000";
  const localAcc = { ...account(LOCAL_ACC, "Local login"), kind: "local", usageEnabled: true };
  reset(sent, list([localAcc, account(WORK, "work")], "signed_in"));
  const { root } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the account chip", () => /Local login/.test(accountChip()?.textContent ?? ""));
  assert.match(accountChip()!.textContent, /^auto · Local login$/);
  assert.equal(notice(), undefined);
  await until("the models", () => modelQueries(sent).includes(LOCAL_ACC));
});

test("a scheduled task's form warns when the resolved local account is signed out or when 0 accounts exist", async (t) => {
  const sent: Sent[] = [];
  const LOCAL_ACC = "00000000-0000-4000-8000-000000000000";
  const localAcc = { ...account(LOCAL_ACC, "Local login", [AUTH_REST]), kind: "local", usageEnabled: true };
  reset(sent, list([localAcc], "signed_out", LOCAL_ACC));
  const { root, errors } = await mount(<ScheduleSection />);
  t.after(() => root.unmount());
  await until("the section", () => !!first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent)));
  propsOf(first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent))).onClick!();
  await until("the note", () => !!notice());
  assert.match(notice()!.textContent, /claude login on this device is signed out: run `claude` in a terminal on this device, then `\/login`/);
  await until("the account's models", () => modelQueries(sent).includes(LOCAL_ACC));
  assert.deepEqual(errors, []);
});

test("a scheduled task with a configured default says nothing: the default is the user's own choice", async (t) => {
  const sent: Sent[] = [];
  reset(sent, list([account(WORK, "work"), account(SPARE, "spare")], "signed_out", WORK));
  const { root } = await mount(<ScheduleSection />);
  t.after(() => root.unmount());
  await until("the section", () => !!first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent)));
  propsOf(first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent))).onClick!();
  await until("the default's models", () => modelQueries(sent).includes(WORK));
  assert.equal(notice(), undefined);
  assert.doesNotMatch(text(), /signed out/);
});

/** An env block behind a gateway: out of the auto-rotation pool, as every env account is unless somebody puts it in. */
function gateway(id: string, label: string) {
  return { ...account(id, label), kind: "env", rotation: false, envKeys: ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"] };
}
const GATEWAY = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";

/** A component's own props, found up the fiber tree from one of its DOM nodes. */
function componentProps(node: FakeNode | undefined, name: string): Record<string, (...args: unknown[]) => unknown> {
  assert.ok(node, "the element is on the page");
  const key = Object.keys(node).find((k) => k.startsWith("__reactFiber$"));
  assert.ok(key, "rendered by React");
  let fiber = (node as unknown as Record<string, { type?: { name?: string }; return?: unknown; memoizedProps?: unknown }>)[key];
  while (fiber && fiber.type?.name !== name) fiber = fiber.return as typeof fiber;
  assert.ok(fiber, `inside ${name}`);
  return fiber.memoizedProps as Record<string, (...args: unknown[]) => unknown>;
}

async function startChat(sent: Sent[]): Promise<Record<string, unknown>> {
  propsOf(first((n) => n.nodeName === "TEXTAREA")).onChange!({ target: { value: "hello" } });
  await flush();
  propsOf(first((n) => n.getAttribute("data-variant") === "primary")).onClick!();
  await until("the start", () => sent.some((s) => s.path === "/api/chats/new"));
  return sent.find((s) => s.path === "/api/chats/new")?.body as Record<string, unknown>;
}

test("an account out of the auto-rotation pool never wins automatic rotation while a pool account exists", async (t) => {
  const sent: Sent[] = [];
  // First in the list, an env block behind a gateway; the one pool account is resting.
  reset(sent, list([gateway(GATEWAY, "gateway"), account(WORK, "work", [RESTING])], "signed_out"), {
    accountId: WORK,
    reason: "auto",
    model: null,
    placed: true,
  });
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the account chip", () => /work/.test(accountChip()?.textContent ?? ""));
  assert.match(accountChip()!.textContent, /^auto · work$/, "stays inside the rotation pool, never spilling onto the gateway");
  await until("the models", () => modelQueries(sent).includes(WORK));
  const body = await startChat(sent);
  assert.equal("accountId" in body, false, "untouched: the server's rule decides");
  assert.deepEqual(errors, []);
});

/** A model list, as `GET /api/models` answers for one login. */
const models = (...ids: string[]) => ({
  models: ids.map((id) => ({ id, label: null, efforts: ["low", "high"], defaultEffort: "high" })),
  source: "cache",
});
/** D, the default, was probed: its list leads with opus. E was not: the static list, fable first. */
const D_MODELS = models("opus[1m]", "fable", "sonnet");
const E_MODELS = models("fable", "opus", "sonnet", "haiku");
const listFor = (query: URLSearchParams) => (query.get("accountId") === WORK ? D_MODELS : E_MODELS);
const startQueries = (sent: Sent[]) => sent.filter((s) => s.path === "/api/accounts/start").map((s) => new URLSearchParams(s.query));

test("nothing stored: the chat shows and sends the login and model the server chose together", async (t) => {
  const sent: Sent[] = [];
  // D (`work`) is the default and rests on opus, its list's head; E (`spare`)
  // leads with fable. Asked one at a time they would chase each other (opus →
  // E, fable → D); the server answers with a pair that lands on itself.
  reset(sent, list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK), (query: URLSearchParams) =>
    query.get("chooseModel") === "true"
      ? { accountId: WORK, reason: "default", model: "fable", placed: true }
      : { accountId: SPARE, reason: "rotated", model: null, placed: true },
  { "/api/models": listFor });
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the pair", () => /work/.test(accountChip()?.textContent ?? "") && modelQueries(sent).includes(WORK));
  assert.ok(startQueries(sent).every((q) => q.get("chooseModel") === "true" && !q.has("model")), "nothing stored: the server chooses");

  const body = await startChat(sent);
  assert.equal(body.model, "fable", "the model of the pair, not D's head (which would land on E)");
  assert.equal("accountId" in body, false, "and no account: sent with fable, the server places it on D");
  assert.deepEqual(errors, []);
});

test("a stored model is the model; the chat shows where the server places it", async (t) => {
  const sent: Sent[] = [];
  reset(
    sent,
    list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK),
    (query: URLSearchParams) =>
      query.get("model") === "opus"
        ? { accountId: SPARE, reason: "rotated", model: null, placed: true }
        : { accountId: WORK, reason: "default", model: null, placed: true },
    { "/api/models": listFor, "/api/composer-prefs": { defaults: { claude: { model: "opus" } }, sessions: {} } },
  );
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the placement", () => /spare/.test(accountChip()?.textContent ?? "") && modelQueries(sent).includes(SPARE));
  const asked = startQueries(sent).at(-1)!;
  assert.equal(asked.get("model"), "opus");
  assert.equal(asked.has("chooseModel"), false);
  const body = await startChat(sent);
  assert.equal(body.model, "opus", "the stored model, as the shown login lists it");
  assert.equal("accountId" in body, false);
  assert.deepEqual(errors, []);
});

test("the pair holds while the shown login's list is still loading", async (t) => {
  const sent: Sent[] = [];
  let release: () => void = () => undefined;
  const held = new Promise<void>((resolve) => (release = resolve));
  reset(
    sent,
    list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK),
    { accountId: WORK, reason: "default", model: "fable", placed: true },
    // D's list does not come until released: the composer has only the static guess.
    { "/api/models": async (query: URLSearchParams) => (query.get("accountId") === WORK ? (await held, D_MODELS) : E_MODELS) },
  );
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => {
    release();
    root.unmount();
  });
  await until("the pair", () => /work/.test(accountChip()?.textContent ?? ""));
  const body = await startChat(sent);
  assert.equal(body.model, "fable", "the server's model, whatever the list on screen leads with meanwhile");
  assert.equal("accountId" in body, false);
  assert.deepEqual(errors, []);
});

test("a chat left to the server waits for the server's answer before it can be sent", async (t) => {
  const sent: Sent[] = [];
  let answer: (value: unknown) => void = () => undefined;
  const late = new Promise((resolve) => (answer = resolve));
  reset(sent, list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK), () => late, { "/api/models": listFor });
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => {
    answer({ accountId: WORK, reason: "default", model: null, placed: true });
    root.unmount();
  });
  await until("the composer", () => !!first((n) => n.nodeName === "TEXTAREA"));
  propsOf(first((n) => n.nodeName === "TEXTAREA")).onChange!({ target: { value: "hello" } });
  await flush();
  const send = () => first((n) => n.getAttribute("data-variant") === "primary");
  assert.equal(propsOf(send()).disabled as unknown, true, "no answer yet: nothing to show, so nothing to send");

  answer({ accountId: SPARE, reason: "rotated", model: "sonnet", placed: true });
  await until("the answer", () => /spare/.test(accountChip()?.textContent ?? ""));
  await until("send", () => propsOf(send()).disabled !== true);
  propsOf(send()).onClick!();
  await until("the start", () => sent.some((s) => s.path === "/api/chats/new"));
  const body = sent.find((s) => s.path === "/api/chats/new")?.body as Record<string, unknown>;
  assert.equal(body.model, "sonnet");
  assert.deepEqual(errors, []);
});

test("a start answer that fails (after the query's retry) enables the chat's send, to the server's own rule", async (t) => {
  const sent: Sent[] = [];
  let asked = 0;
  reset(sent, list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK), () => {
    asked++;
    throw new Error("the device could not answer");
  });
  const { root, errors } = await mount(<ChatHome />, { retry: 1, retryDelay: 5 });
  t.after(() => root.unmount());
  await until("the composer", () => !!first((n) => n.nodeName === "TEXTAREA"));
  propsOf(first((n) => n.nodeName === "TEXTAREA")).onChange!({ target: { value: "hello" } });
  const send = () => first((n) => n.getAttribute("data-variant") === "primary");
  await until("send enabled", () => propsOf(send()).disabled !== true);
  assert.ok(asked >= 2, "asked, and asked again, before giving up");
  const body = await startChat(sent);
  assert.equal("accountId" in body, false, "no answer to name a login from: the server places it at the spawn");
  assert.deepEqual(errors, []);
});

test("the chat goes out on the answer asked again at the press, shown first", async (t) => {
  const sent: Sent[] = [];
  let moved = false;
  reset(
    sent,
    list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK),
    () => (moved ? { accountId: SPARE, reason: "rotated", model: "sonnet", placed: true } : { accountId: WORK, reason: "default", model: null, placed: true }),
    { "/api/models": listFor },
  );
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the first answer", () => /work/.test(accountChip()?.textContent ?? ""));
  moved = true;
  const body = await startChat(sent);
  assert.match(accountChip()?.textContent ?? "", /spare/, "the fresh answer is on screen");
  assert.equal(body.model, "sonnet");
  assert.equal("accountId" in body, false);
  assert.deepEqual(errors, []);
});

test("a pair no model-less start reaches is sent with its login named", async (t) => {
  const sent: Sent[] = [];
  reset(sent, list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK),
    { accountId: SPARE, reason: "rotated", model: "fable", placed: false }, { "/api/models": listFor });
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the pair", () => /spare/.test(accountChip()?.textContent ?? ""));
  const body = await startChat(sent);
  assert.equal(body.model, "fable");
  assert.equal(body.accountId, SPARE, "named, so it lands where it is shown");
  assert.equal(body.accountFrom, "start", "as the start rule's choice, which the server checks again");
  assert.deepEqual(errors, []);
});

test("a signed-out local account picked by hand sends its UUID and shows the sign-in hint", async (t) => {
  const sent: Sent[] = [];
  const LOCAL_ACC = "00000000-0000-4000-8000-000000000000";
  const localAcc = { ...account(LOCAL_ACC, "Local login", [AUTH_REST]), kind: "local", usageEnabled: true };
  reset(sent, list([localAcc, account(WORK, "work"), account(SPARE, "spare")], "signed_out"));
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the stand-in", () => /work/.test(accountChip()?.textContent ?? ""));
  assert.equal(notice(), undefined);

  componentProps(accountChip(), "AccountPicker").onSelect!(LOCAL_ACC);
  await until("the warning", () => !!notice());
  assert.match(accountChip()!.textContent, /^Local login \(signed out\)$/);
  assert.match(notice()!.textContent, /signed out: run `claude` in a terminal on this device, then `\/login`/);
  const body = await startChat(sent);
  assert.equal(body.accountId, LOCAL_ACC, "the stored local account UUID, as picked");
  assert.deepEqual(errors, []);
});

const defaultSelect = (provider: "claude" | "codex" | "agy" = "claude") =>
  first((n) => n.id === `default-select-${provider}`);
const defaultSelectProps = (provider: "claude" | "codex" | "agy" = "claude") =>
  componentProps(defaultSelect(provider), "SelectFieldView") as {
    value: string;
    options: Array<{ value: string; label: string }>;
    onValueChange: (value: string) => void;
  };
const noticeFor = (provider?: "claude" | "codex") =>
  provider
    ? first((n) => n.getAttribute("data-local-signed-out") === provider)
    : notice();

test("settings: streamlined default select has only automatic rotation + stored accounts (including local) and never hardcoded local fallback", async (t) => {
  const sent: Sent[] = [];
  const LOCAL_ACC = "00000000-0000-4000-8000-000000000000";
  const localAcc = { ...account(LOCAL_ACC, "Local login"), kind: "local", usageEnabled: true };
  reset(sent, list([localAcc, gateway(GATEWAY, "gateway"), account(WORK, "work")], "signed_in"));
  const { root, errors } = await mount(<AccountsSection />);
  t.after(() => root.unmount());
  await until("the default select", () => !!defaultSelect("claude"));
  const select = defaultSelectProps("claude");
  assert.deepEqual(
    select.options.map((o) => o.value),
    ["__automatic__", LOCAL_ACC, GATEWAY, WORK],
    "only automatic rotation + stored Claude accounts (including local), no __local__ sentinel",
  );
  assert.equal(select.options[0]?.label, "automatic rotation");
  assert.equal(select.value, "__automatic__", "no default set: automatic rotation");
  assert.equal(
    select.options.some((o) => /fallback/i.test(o.label) || o.value === "__local__"),
    false,
    "legacy local-priority fallback and hardcoded __local__ option are removed",
  );

  // Providers with 0 accounts show guidance + add account button instead of a dead select
  const codexNoAccounts = first((n) => n.getAttribute("data-no-accounts") === "codex");
  assert.ok(codexNoAccounts, "Codex default row shows 0-account guidance");
  assert.match(codexNoAccounts.textContent, /No accounts yet — add an account \(including local login\) to start sessions/);
  assert.equal(defaultSelect("codex"), undefined);

  select.onValueChange(LOCAL_ACC);
  await until("picking local account sends its UUID", () => sent.some((s) => s.path === "/api/accounts/default"));
  assert.deepEqual(sent.filter((s) => s.path === "/api/accounts/default").at(-1)?.body, { accountId: LOCAL_ACC, provider: "claude" });
  defaultSelectProps("claude").onValueChange("__automatic__");
  await until("picking automatic sends automatic: true", () => sent.filter((s) => s.path === "/api/accounts/default").length === 2);
  assert.deepEqual(sent.filter((s) => s.path === "/api/accounts/default").at(-1)?.body, { accountId: null, provider: "claude", automatic: true });
  assert.deepEqual(errors, []);
});

test("settings: an env account offers edit, an OAuth one re-auth", async (t) => {
  const sent: Sent[] = [];
  // A gateway (env) beside an OAuth account: only the first has fields to edit.
  reset(sent, list([gateway(GATEWAY, "gateway"), account(WORK, "work")], "unknown"));
  const { root, errors } = await mount(<AccountsSection />);
  t.after(() => root.unmount());
  const edit = () =>
    first((n) => n.nodeName === "BUTTON" && n.getAttribute("title") === "edit this account's environment variables");
  await until("the edit button", () => !!edit());
  assert.match(edit()!.textContent, /^edit$/, "an env account is edited, not re-authorized");
  const reauth = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("title") === "replace this account's credential, keeping its sessions");
  assert.match(reauth()!.textContent, /^re-auth$/, "an OAuth account has a credential to replace");
  assert.deepEqual(errors, []);
});

test("settings: unified row interactions — leading type column, rotation switch, menu delete confirm, clear rest, and limit log", async (t) => {
  const sent: Sent[] = [];
  const data = list([account(WORK, "work", [RESTING]), gateway(GATEWAY, "gateway")], "signed_out");
  reset(sent, data, undefined, {
    "/api/accounts/limit-events": {
      events: [
        {
          id: 1,
          accountId: WORK,
          source: "claude:result",
          model: "claude-opus-4-1",
          scope: "all",
          class: "session",
          untilAt: RESTING.untilAt,
          observedAt: RESTING.observedAt,
          sessionId: "s-1",
          raw: "session limit hit",
        },
      ],
    },
  });
  const { root, errors } = await mount(<AccountsSection />);
  t.after(() => root.unmount());
  const workRow = () => first((n) => n.getAttribute("data-account-row") === WORK);
  await until("account rows", () => !!workRow());

  // Leading type column names provider + credential kind explicitly.
  const workType = workRow()!.querySelector("[data-account-type]");
  assert.equal(workType?.getAttribute("data-account-type"), "claude:oauth_token");
  assert.match(workType?.textContent ?? "", /Claude Code.*OAuth/);
  const gwRow = first((n) => n.getAttribute("data-account-row") === GATEWAY);
  assert.equal(gwRow?.querySelector("[data-account-type]")?.getAttribute("data-account-type"), "claude:env");

  // Auto-rotation switch sends PATCH /api/accounts/{id} with toggled boolean.
  const rotSwitch = workRow()!.querySelector('[role="switch"]');
  assert.equal(rotSwitch?.getAttribute("aria-checked"), "true");
  propsOf(rotSwitch as never).onClick!();
  await until("rotation patch", () => sent.some((s) => s.method === "PATCH" && s.path === `/api/accounts/${WORK}`));
  assert.deepEqual(sent.find((s) => s.method === "PATCH" && s.path === `/api/accounts/${WORK}`)?.body, { rotation: false });

  // Clearing an active rest sends DELETE /api/accounts/{id}/rest.
  const clearRestBtn = [...workRow()!.querySelectorAll("button")].find((b) => b.textContent === "clear");
  assert.ok(clearRestBtn, "rest chip offers clear");
  propsOf(clearRestBtn as never).onClick!();
  await until("rest clear", () => sent.some((s) => s.method === "DELETE" && s.path === `/api/accounts/${WORK}/rest`));

  // RowMenu contains set-default, advanced settings (Claude), move-up, move-down, and delete account; choosing delete opens inline confirmation.
  const menuTrigger = workRow()!.querySelector(`[data-testid="actions-account-${WORK}"]`);
  assert.ok(menuTrigger, "row renders ⋯ menu trigger");
  const menuItems = (componentProps(menuTrigger as never, "RowMenu").items as Array<{ id: string; onSelect: () => void }>);
  assert.deepEqual(
    menuItems.map((i) => i.id),
    [`set-default-${WORK}`, `advanced-${WORK}`, `move-up-${WORK}`, `move-down-${WORK}`, `remove-${WORK}`],
  );
  menuItems.find((i) => i.id === `remove-${WORK}`)!.onSelect();
  await until("confirm prompt", () => /remove this account\?/.test(workRow()!.textContent));
  assert.ok(workRow()!.querySelector(`#delete-confirm-${WORK}`), "confirmation strip mounts inline");
  const cancelBtn = [...workRow()!.querySelectorAll("button")].find((b) => b.textContent === "cancel");
  assert.ok(cancelBtn);
  propsOf(cancelBtn as never).onClick!();
  await until("confirm dismissed", () => !/remove this account\?/.test(workRow()!.textContent));

  // Expanding the limit log renders recorded CLI messages.
  const logBtn = first((n) => n.nodeName === "BUTTON" && n.hasAttribute("aria-expanded") && /limit log/.test(n.textContent));
  assert.ok(logBtn);
  propsOf(logBtn).onClick!();
  await until("limit event rendered", () => /session limit hit/.test(text()));
  assert.deepEqual(errors, []);
});

test("settings: + add button and two-step modal stay available when fetching accounts fails", async (t) => {
  const sent: Sent[] = [];
  reset(sent, () => {
    throw new Error("accounts unavailable");
  });
  const { root, errors } = await mount(<AccountsSection />);
  t.after(() => root.unmount());
  const addBtn = () => first((n) => n.hasAttribute("data-add-entry"));
  await until("add button shown despite fetch failure", () => !!addBtn());
  propsOf(addBtn()).onClick!();
  await until("step 1 modal opens", () => !!document.querySelector('[data-add-modal-step="pick"]'));
  assert.deepEqual(errors, []);
});

test("AccountRows orders accounts by this browser's saved localStorage order", async (t) => {
  const sent: Sent[] = [];
  const data = list([account(WORK, "work"), account(SPARE, "spare"), gateway(GATEWAY, "gateway")], "signed_in");
  reset(sent, data);
  writeAccountOrder(LOCAL, [GATEWAY, SPARE, WORK]);
  t.after(() => localStorage.clear());

  const { root, errors } = await mount(
    <AccountRows accounts={data.accounts as never} value={WORK} provider="claude" onSelect={() => {}} />,
  );
  t.after(() => root.unmount());
  await until("ordered picker buttons", () => all().filter((n) => n.nodeName === "BUTTON").length === 3);
  const labels = all()
    .filter((n) => n.nodeName === "BUTTON")
    .map((b) => b.querySelector("span > span")?.textContent?.trim());
  assert.deepEqual(labels, ["gateway", "spare", "work"], "AccountRows obeys the shared browser-local order");
  assert.deepEqual(errors, []);
});

test("settings: local account row renders in unified list with local kind, rotation switch, no re-auth button, signed-out hint, and safe delete confirmation", async (t) => {
  const sent: Sent[] = [];
  const LOCAL_ACC = "00000000-0000-4000-8000-000000000000";
  const localAcc = { ...account(LOCAL_ACC, "Local login", [AUTH_REST]), kind: "local", usageEnabled: true, rotation: true };
  reset(sent, list([localAcc, account(WORK, "work")], "signed_out", LOCAL_ACC));
  const { root, errors } = await mount(<AccountsSection />);
  t.after(() => root.unmount());
  const localRow = () => first((n) => n.getAttribute("data-account-row") === LOCAL_ACC);
  await until("the local account row", () => !!localRow());

  // Default select points at the stored local account UUID
  assert.equal(defaultSelectProps("claude").value, LOCAL_ACC);

  // Leading type column names Claude Code · local
  const typeEl = localRow()!.querySelector("[data-account-type]");
  assert.equal(typeEl?.getAttribute("data-account-type"), "claude:local");
  assert.match(typeEl?.textContent ?? "", /Claude Code.*local/);

  // Signed-out local account shows the CLI re-login hint inline (never the /usage wizard button)
  assert.match(noticeFor("claude")!.textContent, /run `claude` in a terminal on this device, then `\/login`/);
  assert.equal(
    [...localRow()!.querySelectorAll("button")].some((b) => /re-auth|edit|enable usage|log in to usage/i.test(b.textContent ?? "")),
    false,
    "local account row omits re-auth/edit/usage-wizard buttons",
  );

  // Local account participates in auto-rotation toggle
  const rotSwitch = localRow()!.querySelector('[role="switch"]');
  assert.equal(rotSwitch?.getAttribute("aria-checked"), "true");
  propsOf(rotSwitch as never).onClick!();
  await until("rotation patch on local account", () => sent.some((s) => s.method === "PATCH" && s.path === `/api/accounts/${LOCAL_ACC}`));
  assert.deepEqual(sent.find((s) => s.method === "PATCH" && s.path === `/api/accounts/${LOCAL_ACC}`)?.body, { rotation: false });

  // Delete confirmation explicitly reassures that local CLI credentials on this device are untouched
  const menuTrigger = localRow()!.querySelector(`[data-testid="actions-account-${LOCAL_ACC}"]`);
  const menuItems = (componentProps(menuTrigger as never, "RowMenu").items as Array<{ id: string; onSelect: () => void }>);
  menuItems.find((i) => i.id === `remove-${LOCAL_ACC}`)!.onSelect();
  await until("local delete confirm prompt", () => /will not be touched/.test(localRow()!.textContent));
  assert.match(
    localRow()!.textContent,
    /Remove this local login from Droppen\? Your local CLI credentials on this device will not be touched\./,
  );
  assert.deepEqual(errors, []);
});

test("settings: local account row preserves items-center vertical alignment alongside OAuth and native_login rows", async (t) => {
  const sent: Sent[] = [];
  const LOCAL_ACC = "00000000-0000-4000-8000-000000000000";
  const localAcc = { ...account(LOCAL_ACC, "Local login"), kind: "local", usageEnabled: true, rotation: true };
  reset(sent, list([localAcc, account(WORK, "work")], "signed_in"));
  const { root, errors } = await mount(<AccountsSection />);
  t.after(() => root.unmount());
  await until("local row", () => !!first((n) => n.getAttribute("data-account-row") === LOCAL_ACC));
  const row = first((n) => n.getAttribute("data-account-row") === LOCAL_ACC)!;
  const gridClass = row.querySelector("[data-account-type]")?.parentElement?.getAttribute("class") ?? "";
  assert.match(gridClass, /\bitems-center\b/, "local row grid vertically centers columns");
  assert.doesNotMatch(gridClass, /\bitems-start\b/);
  assert.deepEqual(errors, []);
});

/** The props of the nearest component above `node` that takes `prop`. */
function propsWith(node: FakeNode | undefined, prop: string): Record<string, (...args: unknown[]) => unknown> {
  assert.ok(node, "the element is on the page");
  const key = Object.keys(node).find((k) => k.startsWith("__reactFiber$"));
  assert.ok(key, "rendered by React");
  let fiber = (node as unknown as Record<string, { return?: unknown; memoizedProps?: Record<string, unknown> }>)[key];
  while (fiber && !(fiber.memoizedProps && prop in fiber.memoizedProps)) fiber = fiber.return as typeof fiber;
  assert.ok(fiber, `something above takes ${prop}`);
  return fiber.memoizedProps as Record<string, (...args: unknown[]) => unknown>;
}

test("switching the chat's backend while it waits for its answer drops the chat: it never goes to the other CLI", async (t) => {
  const sent: Sent[] = [];
  let release: () => void = () => undefined;
  let asked = 0;
  const held = new Promise<void>((resolve) => (release = resolve));
  reset(sent, list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK), async () => {
    // The first answer comes at once; the one asked again at the press waits.
    if (++asked > 1) await held;
    return { accountId: WORK, reason: "default", model: null, placed: true };
  });
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => {
    release();
    root.unmount();
  });
  await until("the answer", () => /work/.test(accountChip()?.textContent ?? ""));
  propsOf(first((n) => n.nodeName === "TEXTAREA")).onChange!({ target: { value: "for claude" } });
  await flush();
  const send = () => first((n) => n.getAttribute("data-variant") === "primary");
  propsOf(send()).onClick!();
  await until("the hold", () => /choosing account/.test(choosingAccount()?.textContent ?? ""));

  propsWith(first((n) => n.nodeName === "BUTTON" && n.textContent === "codex"), "onValueChange").onValueChange!("codex");
  await flush();
  release();
  await flush(150);
  assert.equal(sent.some((s) => s.path === "/api/chats/new"), false, "pressed for claude, never sent as codex");
  assert.deepEqual(errors, []);
});

test("an answer that will not settle is asked again a few times at most: then the chat goes out for the server to place", async (t) => {
  const sent: Sent[] = [];
  let asked = 0;
  reset(
    sent,
    list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK),
    // Every time it is asked, the rule names the other account: it never settles.
    () => (++asked % 2 ? { accountId: WORK, reason: "default", model: null, placed: false } : { accountId: SPARE, reason: "rotated", model: null, placed: false }),
    { "/api/models": listFor },
  );
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("an answer", () => /work|spare/.test(accountChip()?.textContent ?? ""));
  const before = asked;
  const body = await startChat(sent);
  assert.ok(asked - before <= 3, `asked again at most three times (${asked - before})`);
  assert.equal("accountId" in body, false, "no account named: the server places it");
  assert.equal("accountFrom" in body, false);
  assert.deepEqual(errors, []);
});

test("the last re-ask is awaited before a chat that will not settle goes out unplaced", async (t) => {
  const sent: Sent[] = [];
  let asked = 0;
  let sentBeforeLastAnswer = false;
  reset(
    sent,
    list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK),
    async () => {
      const n = ++asked;
      // Slow enough that the page renders while each is being asked.
      await flush(60);
      if (sent.some((s) => s.path === "/api/chats/new")) sentBeforeLastAnswer = true;
      return n % 2 ? { accountId: WORK, reason: "default", model: null, placed: false } : { accountId: SPARE, reason: "rotated", model: null, placed: false };
    },
    { "/api/models": listFor },
  );
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => root.unmount());
  await until("the composer", () => !!first((n) => n.nodeName === "TEXTAREA"));
  propsOf(first((n) => n.nodeName === "TEXTAREA")).onChange!({ target: { value: "hello" } });
  const sendButton = () => first((n) => n.getAttribute("data-variant") === "primary");
  // Sendable once the server's first answer is in.
  await until("the first answer", () => propsOf(sendButton()).disabled !== true);
  const before = asked;
  propsOf(sendButton()).onClick!();
  for (let i = 0; i < 100 && !sent.some((s) => s.path === "/api/chats/new"); i++) await flush(30);
  const body = sent.find((s) => s.path === "/api/chats/new")?.body as Record<string, unknown>;
  assert.ok(body, "it went out");
  assert.equal(asked - before, 3, "asked again three times");
  assert.equal(sentBeforeLastAnswer, false, "and not before the third answer came back");
  assert.equal("accountId" in body, false, "unplaced: the server places it");
  assert.deepEqual(errors, []);
});

test("emptying the chat's box while it is held calls it off; what was pressed is what goes out", async (t) => {
  const sent: Sent[] = [];
  let release: () => void = () => undefined;
  let gate = new Promise<void>((resolve) => (release = resolve));
  let asked = 0;
  reset(sent, list([account(WORK, "work"), account(SPARE, "spare")], "unknown", WORK), async () => {
    if (++asked > 1) await gate;
    return { accountId: WORK, reason: "default", model: null, placed: true };
  });
  const { root, errors } = await mount(<ChatHome />);
  t.after(() => {
    release();
    root.unmount();
  });
  await until("the answer", () => /work/.test(accountChip()?.textContent ?? ""));
  const box = () => first((n) => n.nodeName === "TEXTAREA");
  const send = () => first((n) => n.getAttribute("data-variant") === "primary");
  propsOf(box()).onChange!({ target: { value: "first" } });
  await flush();
  propsOf(send()).onClick!();
  await until("the hold", () => /choosing account/.test(choosingAccount()?.textContent ?? ""));
  propsOf(box()).onChange!({ target: { value: "" } });
  await flush();
  propsOf(box()).onChange!({ target: { value: "y" } });
  release();
  await flush(150);
  assert.equal(sent.some((s) => s.path === "/api/chats/new"), false, "emptied: called off");

  // Pressed again, then edited while held: what was pressed goes out.
  gate = new Promise<void>((resolve) => (release = resolve));
  propsOf(box()).onChange!({ target: { value: "as pressed" } });
  await flush();
  propsOf(send()).onClick!();
  await until("the hold", () => /choosing account/.test(choosingAccount()?.textContent ?? ""));
  propsOf(box()).onChange!({ target: { value: "as pressed, then more" } });
  await flush();
  release();
  await until("the start", () => sent.some((s) => s.path === "/api/chats/new"));
  assert.equal((sent.find((s) => s.path === "/api/chats/new")?.body as Record<string, unknown>).text, "as pressed");
  await flush();
  assert.equal(propsOf(box()).value as unknown, "as pressed, then more", "what was typed after the press stays in the box");
  assert.deepEqual(errors, []);
});

test("settings: account rows vertically center every grid column without top-rail drift", async (t) => {
  const sent: Sent[] = [];
  const agy = { ...account(SPARE, "agy-work"), provider: "agy", kind: "native_login", usageEnabled: true, rotation: true };
  reset(sent, list([account(WORK, "work", [RESTING]), agy], "signed_in"));
  const { root, errors } = await mount(<AccountsSection />);
  t.after(() => root.unmount());
  const workRow = () => first((n) => n.getAttribute("data-account-row") === WORK);
  await until("account rows", () => !!workRow());

  for (const id of [WORK, SPARE]) {
    const row = first((n) => n.getAttribute("data-account-row") === id)!;
    const grid = row.querySelector("[data-account-type]")?.parentElement;
    assert.ok(grid, `${id}: row grid exists`);
    const gridClass = grid.getAttribute("class") ?? "";
    assert.match(gridClass, /\bitems-center\b/, `${id}: row grid vertically centers columns`);
    assert.doesNotMatch(gridClass, /\bitems-start\b/, `${id}: row grid does not pin columns to top`);
    const handleWrap = row.querySelector("[data-drag-handle]")?.parentElement;
    assert.ok(handleWrap, `${id}: drag handle wrapper exists`);
    assert.doesNotMatch(handleWrap.getAttribute("class") ?? "", /self-start|mt-0\.5/, `${id}: drag handle has no top-rail offset`);
    const typeEl = row.querySelector("[data-account-type]");
    assert.doesNotMatch(typeEl?.getAttribute("class") ?? "", /self-start/, `${id}: type column follows grid centering`);
    assert.ok(row.querySelector("[data-account-main]"), `${id}: main info column marked for layout checks`);
  }
  assert.deepEqual(errors, []);
});

test("AddAccountModal invalidates accounts on 409 duplicate_account and shows the duplicate message once", async (t) => {
  const sent: Sent[] = [];
  const LOCAL_ACC = "00000000-0000-4000-8000-000000000000";
  let addedInAnotherTab = false;
  openLocalMachine({
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      const body = request.method === "GET" ? null : await request.json().catch(() => null);
      sent.push({ method: request.method, path: url.pathname, query: url.search, body });
      if (url.pathname === "/api/accounts" && request.method === "GET") {
        const rows = addedInAnotherTab
          ? [{ ...account(LOCAL_ACC, "My Local Claude"), kind: "local", usageEnabled: true }]
          : [];
        return Response.json(list(rows, "signed_in"));
      }
      if (url.pathname === "/api/accounts/start" && request.method === "GET") {
        return Response.json({ accountId: null, reason: "no_account", model: null, placed: false });
      }
      if (url.pathname === "/api/accounts" && request.method === "POST") {
        addedInAnotherTab = true;
        return Response.json({ error: "duplicate_account", existingLabel: "My Local Claude" }, { status: 409 });
      }
      return Response.json({ error: "not here" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  });
  const { root, errors } = await mount(<AddAccountModal open onOpenChange={() => {}} initialStep="claude-local" />);
  t.after(() => root.unmount());
  await until("local step 2", () => !!document.querySelector('[data-add-modal-step="claude-local"]'));
  const stepEl = document.querySelector('[data-add-modal-step="claude-local"]')!;
  const submitBtn = stepEl.querySelector<HTMLButtonElement>('button[data-variant="primary"]');
  assert.ok(submitBtn, "submit button visible");
  propsOf(submitBtn as never).onClick!();
  await until("duplicate error shown", () => /Local login is already added as My Local Claude/.test(stepEl.textContent ?? ""));
  await until("accounts cache invalidated and refetched", () => sent.filter((s) => s.method === "GET" && s.path === "/api/accounts").length >= 2);
  await flush(30);
  const matches = (stepEl.textContent ?? "").match(/Local login is already added as My Local Claude/g) ?? [];
  assert.equal(matches.length, 1, "duplicate message appears once (not duplicated between warn and error banners)");
  assert.deepEqual(errors, []);
});

test("H1 legacy <= v0.2.155 server: local-only mode shows no 0-account banner, preserves local default selection, and disables local add cards with update prompt", async (t) => {
  const sent: Sent[] = [];
  const legacyList = {
    accounts: [],
    defaultAccountId: null,
    defaultCodexAccountId: null,
    local: {
      claude: { state: "signed_in", rest: [], isDefault: true },
      codex: { state: "signed_in", rest: [], isDefault: false },
      agy: { state: "unknown", rest: [], isDefault: false },
    },
  };
  reset(
    sent,
    legacyList,
    { accountId: null, reason: "local_chosen", model: null, placed: true },
    { "/api/settings": { hostname: "old-mac", serverVersion: "0.2.155+gd3235408" } },
  );

  // 1. Settings: no 0-account banner, default select shows local login (__local__), and AddAccountModal disables local cards
  const settingsMount = await mount(<AccountsSection />);
  t.after(() => settingsMount.root.unmount());
  await until("legacy default select", () => !!defaultSelect("claude"));
  assert.equal(first((n) => n.hasAttribute("data-no-accounts")), undefined, "legacy server never shows 0-account warning");
  assert.equal(defaultSelectProps("claude").value, "__local__", "legacy local.isDefault=true renders local login, not automatic rotation");
  assert.equal(defaultSelectProps("codex").value, "__local__", "legacy codex with 0 accounts renders local login");

  const addBtn = first((n) => n.hasAttribute("data-add-entry"));
  assert.ok(addBtn);
  propsOf(addBtn).onClick!();
  await until("add modal pick step", () => !!document.querySelector('[data-add-modal-step="pick"]'));
  for (const id of ["claude-local", "agy-local", "codex-local"]) {
    const btn = document.querySelector<HTMLButtonElement>(`[data-add-type="${id}"]`);
    assert.ok(btn, `${id} card exists`);
    assert.equal(btn.disabled, true, `${id} card is disabled on <= v0.2.155`);
    assert.equal(btn.getAttribute("data-requires-update"), "true", `${id} card marked requires-update`);
    assert.match(btn.textContent ?? "", /Update Droppen on this device first/);
  }
  const oauthBtn = document.querySelector<HTMLButtonElement>('[data-add-type="claude-oauth"]');
  assert.equal(oauthBtn?.disabled, false, "non-local cards remain enabled on legacy servers");
  settingsMount.root.unmount();

  // 2. ChatHome on legacy server with 0 accounts: no 0-account warning
  const chatMount = await mount(<ChatHome />);
  t.after(() => chatMount.root.unmount());
  await until("chat start settled", () => sent.some((s) => s.path === "/api/accounts/start"));
  await flush(30);
  assert.equal(first((n) => n.hasAttribute("data-no-accounts")), undefined, "legacy ChatHome shows no 0-account warning");
  chatMount.root.unmount();

  // 3. Legacy server with stored accounts + local chosen as default: Settings shows __local__ (not __automatic__)
  const sent2: Sent[] = [];
  reset(
    sent2,
    { ...legacyList, accounts: [account(WORK, "work")] },
    { accountId: null, reason: "local_chosen", model: null, placed: true },
    { "/api/settings": { hostname: "old-mac", serverVersion: "0.2.155+gd3235408" } },
  );
  const settingsWithAccounts = await mount(<AccountsSection />);
  t.after(() => settingsWithAccounts.root.unmount());
  await until("legacy default select with accounts", () => !!defaultSelect("claude"));
  assert.equal(defaultSelectProps("claude").value, "__local__");
  assert.deepEqual(
    defaultSelectProps("claude").options.map((o) => o.value),
    ["__automatic__", "__local__", WORK],
  );
  assert.equal(
    defaultSelectProps("claude").options[0]?.label,
    "automatic (local, pool fallback)",
    "N3: legacy server automatic option keeps legacy local-first fallback wording",
  );
  assert.deepEqual(settingsMount.errors, []);
});

test("N1: 0.2.155+g<rev> dev/main build with 0 accounts and start=no_account is detected as flattened in Settings, AddAccountModal, and StatsView", async (t) => {
  const sent: Sent[] = [];
  reset(
    sent,
    list([], "signed_in"),
    { accountId: null, reason: "no_account", model: null, placed: false },
    { "/api/settings": { hostname: "dev-mac", serverVersion: "0.2.155+gabc1234" } },
  );

  const settingsMount = await mount(<AccountsSection />);
  t.after(() => settingsMount.root.unmount());
  await until("flattened 0-account guidance on dev build", () => !!first((n) => n.getAttribute("data-no-accounts") === "claude"));
  assert.equal(defaultSelect("claude"), undefined, "0.2.155+g<rev> flattened server shows 0-account guidance, not legacy local select");

  const addBtn = first((n) => n.hasAttribute("data-add-entry"));
  assert.ok(addBtn);
  propsOf(addBtn).onClick!();
  await until("add modal pick step", () => !!document.querySelector('[data-add-modal-step="pick"]'));
  for (const id of ["claude-local", "agy-local", "codex-local"]) {
    const btn = document.querySelector<HTMLButtonElement>(`[data-add-type="${id}"]`);
    assert.ok(btn, `${id} card exists`);
    assert.equal(btn.disabled, false, `${id} card must stay enabled on 0.2.155+g<rev> flattened server`);
    assert.equal(btn.getAttribute("data-requires-update"), null, `${id} must not show requires-update`);
    assert.doesNotMatch(btn.textContent ?? "", /Update Droppen on this device first/);
  }
  settingsMount.root.unmount();

  // Also verify multi-provider probe: Claude has pinned default (reason=default), Codex/AGY return no_account
  const sentPinned: Sent[] = [];
  reset(
    sentPinned,
    list([account(WORK, "work")], "signed_in", WORK),
    (query: URLSearchParams) =>
      query.get("provider") === "claude"
        ? { accountId: WORK, reason: "default", model: null, placed: true }
        : { accountId: null, reason: "no_account", model: null, placed: false },
    { "/api/settings": { hostname: "dev-mac", serverVersion: "0.2.155+gabc1234" } },
  );
  const pinnedMount = await mount(<AccountsSection />);
  t.after(() => pinnedMount.root.unmount());
  await until("codex 0-account guidance after multi-provider probe", () => !!first((n) => n.getAttribute("data-no-accounts") === "codex"));
  assert.deepEqual(
    defaultSelectProps("claude").options.map((o) => o.value),
    ["__automatic__", WORK],
    "pinned-default Claude + 0-account Codex still identifies 0.2.155+g<rev> as flattened",
  );
  assert.deepEqual(settingsMount.errors, []);
});

test("N2: while start probe is still pending on a 0-account device, neither 0-account banner nor legacy update-required state flashes", async (t) => {
  let releaseLegacy: (value: unknown) => void = () => undefined;
  const pendingLegacy = new Promise((resolve) => (releaseLegacy = resolve));
  const sentLegacy: Sent[] = [];
  reset(
    sentLegacy,
    list([], "signed_in"),
    () => pendingLegacy,
    { "/api/settings": { hostname: "old-mac", serverVersion: "0.2.155+gd3235408" } },
  );
  const chatMount = await mount(<ChatHome />);
  t.after(() => {
    releaseLegacy({ accountId: null, reason: "local", model: null, placed: true });
    chatMount.root.unmount();
  });
  await until("accounts loaded while start still pending", () => sentLegacy.some((s) => s.path === "/api/accounts") && sentLegacy.some((s) => s.path === "/api/accounts/start"));
  await flush(40);
  assert.equal(Boolean(first((n) => n.hasAttribute("data-no-accounts"))), false, "must not flash 0-account warning before start probe settles");

  releaseLegacy({ accountId: null, reason: "local", model: null, placed: true });
  await flush(40);
  assert.equal(Boolean(first((n) => n.hasAttribute("data-no-accounts"))), false, "stays free of 0-account warning after legacy start settles");
  chatMount.root.unmount();

  let releaseDev: (value: unknown) => void = () => undefined;
  const pendingDev = new Promise((resolve) => (releaseDev = resolve));
  const sentDev: Sent[] = [];
  reset(
    sentDev,
    list([], "signed_in"),
    () => pendingDev,
    { "/api/settings": { hostname: "dev-mac", serverVersion: "0.2.155+gabc1234" } },
  );
  const modalMount = await mount(<AddAccountModal open onOpenChange={() => {}} />);
  t.after(() => {
    releaseDev({ accountId: null, reason: "no_account", model: null, placed: false });
    modalMount.root.unmount();
  });
  await until("modal rendered while start pending", () => !!document.querySelector('[data-add-type="claude-local"]'));
  await flush(40);
  assert.equal(
    document.querySelector<HTMLButtonElement>('[data-add-type="claude-local"]')?.getAttribute("data-requires-update"),
    null,
    "must not flash requires-update on 0.2.155+g<rev> while start probe is still pending",
  );
  releaseDev({ accountId: null, reason: "no_account", model: null, placed: false });
  await flush(40);
  assert.equal(document.querySelector<HTMLButtonElement>('[data-add-type="claude-local"]')?.disabled, false);
});

test("M1: ChatHome labels configured default as 'default · work' and rotated default as 'default (rotated) · spare' (never 'auto ·')", async (t) => {
  const sent: Sent[] = [];
  reset(
    sent,
    list([account(WORK, "work"), account(SPARE, "spare")], "signed_in", WORK),
    { accountId: WORK, reason: "default", model: null, placed: true },
  );
  const m1 = await mount(<ChatHome />);
  t.after(() => m1.root.unmount());
  await until("default chip", () => /default · work/.test(accountChip()?.textContent ?? ""));
  assert.match(accountChip()!.textContent, /^default · work$/);
  assert.doesNotMatch(accountChip()!.textContent, /automatic rotation|auto ·/i);
  m1.root.unmount();

  const sent2: Sent[] = [];
  reset(
    sent2,
    list([account(WORK, "work", [RESTING]), account(SPARE, "spare")], "signed_in", WORK),
    { accountId: SPARE, reason: "rotated", model: null, placed: true },
  );
  const m2 = await mount(<ChatHome />);
  t.after(() => m2.root.unmount());
  await until("rotated default chip", () => /default \(rotated\) · spare/.test(accountChip()?.textContent ?? ""));
  assert.match(accountChip()!.textContent, /^default \(rotated\) · spare$/);
  assert.doesNotMatch(accountChip()!.textContent, /automatic rotation|auto ·/i);
});

test("M2: new server never falls back to transitional Quota.codex in StatsView or ComposerQuota when no Codex local account exists", async (t) => {
  const now = new Date().toISOString();
  const staleMirrorQuota = {
    accounts: [],
    claude: null,
    codex: {
      plan: "pro",
      blocked: false,
      updatedAt: now,
      source: "app_server",
      windows: [{ label: "5h", windowMinutes: 300, usedPercent: 25, remainingPercent: 75, resetsAt: null }],
    },
  };
  const emptyUsage = {
    since: "2026-10-01",
    generatedAt: now,
    totals: { sessions: 0, total: 0, input: 0, output: 0, cacheRead: 0, cacheWrite: 0, costUSD: 0 },
    daily: [],
    byModel: [],
    bySource: [],
    pricing: { unpricedModels: [], overridePath: "" },
  };

  // New server (>= v0.2.156): transitional data.codex MUST be ignored
  const sentNew: Sent[] = [];
  reset(
    sentNew,
    list([], "signed_in"),
    { accountId: null, reason: "no_account", model: null, placed: false },
    {
      "/api/stats/usage": emptyUsage,
      "/api/stats/quota": staleMirrorQuota,
      "/api/settings": { hostname: "new-mac", serverVersion: "0.2.156+gabcdef0" },
    },
  );
  const statsNew = await mount(<StatsView />);
  t.after(() => statsNew.root.unmount());
  await until("stats loaded", () => sentNew.some((s) => s.path === "/api/stats/quota") && sentNew.some((s) => s.path === "/api/stats/usage"));
  await flush(30);
  assert.doesNotMatch(text(), /subscription quota/i, "new server with no Codex local account must not render legacy Quota.codex card in StatsView");
  statsNew.root.unmount();

  const composerNew = await mount(<ComposerQuota source="codex" />);
  t.after(() => composerNew.root.unmount());
  await flush(30);
  assert.equal(text().trim(), "", "new server with no Codex local account must not render legacy Quota.codex gauge in ComposerQuota");
  composerNew.root.unmount();

  // Legacy server (<= v0.2.155): transitional data.codex IS rendered
  const sentLegacy: Sent[] = [];
  reset(
    sentLegacy,
    {
      accounts: [],
      defaultAccountId: null,
      defaultCodexAccountId: null,
      local: { claude: { state: "signed_in", rest: [], isDefault: true }, codex: { state: "signed_in", rest: [], isDefault: false } },
    },
    undefined,
    {
      "/api/stats/usage": emptyUsage,
      "/api/stats/quota": staleMirrorQuota,
      "/api/settings": { hostname: "old-mac", serverVersion: "0.2.155+gd3235408" },
    },
  );
  const statsLegacy = await mount(<StatsView />);
  t.after(() => statsLegacy.root.unmount());
  await until("legacy codex quota card", () => /subscription quota/i.test(text()) && /codex/i.test(text()));
  assert.match(text(), /pro/);
});

test("ClaudeQuotaOverview renders a stored local account once without duplicating a legacy local card", async (t) => {
  reset([], list([], "signed_in"));
  const now = new Date().toISOString();
  const { root, errors } = await mount(
    <ClaudeQuotaOverview
      local={{ plan: "Max 20x", updatedAt: now, windows: [{ label: "5h", windowMinutes: 300, usedPercent: 20, remainingPercent: 80, resetsAt: null }] }}
      accounts={[
        {
          id: "local-id",
          label: "Local login",
          kind: "local",
          provider: "claude",
          plan: "Max 20x",
          usageEnabled: true,
          updatedAt: now,
          windows: [{ label: "5h", windowMinutes: 300, usedPercent: 20, remainingPercent: 80, resetsAt: null }],
        },
        {
          id: WORK,
          label: "work",
          kind: "oauth_token",
          provider: "claude",
          usageEnabled: true,
          updatedAt: now,
          windows: [{ label: "5h", windowMinutes: 300, usedPercent: 40, remainingPercent: 60, resetsAt: null }],
        },
      ]}
      accountId="local-id"
    />,
  );
  t.after(() => root.unmount());
  await until("quota cards", () => all().filter((n) => n.hasAttribute("data-quota-card")).length === 2);
  const cards = all().filter((n) => n.hasAttribute("data-quota-card"));
  assert.equal(cards.length, 2, "exactly 2 cards (local + work), no duplicate legacy local card");
  assert.match(cards[0]!.textContent, /Local login · Max 20x/);
  assert.match(cards[0]!.textContent, /local/);
  assert.deepEqual(errors, []);
});
