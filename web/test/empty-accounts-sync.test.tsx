// Zero-accounts banner synchronization across NewSessionView, ChatHome,
// ScheduleEditor, LegacyScheduleSection, and Settings AddAccountModal.
//
// Proves:
// 1. While visible with 0 accounts, polls GET /api/accounts every 5 s so an
//    account added elsewhere clears the banner, reveals the picker, and
//    enables send together (<= 10 s).
// 2. Banner and send button share the same `noAccounts` condition.
// 3. Zero extra GET /api/accounts polls once an account exists or while hidden.
// 4. Adding an account via AddAccountModal updates the cache immediately so
//    returning to NewSessionView clears the banner without waiting on a poll.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { propsOf, until, type FakeNode } from "./live-dom.js";
import { bootLiveTest, flush, noopSocket } from "./live-harness.js";

const { container, first, LOCAL, openLocalMachine, mountTree } = await bootLiveTest({ queryBody: true });
const { NewSessionView } = await import("../src/features/sessions/new-session-view.js");
const { ChatHome } = await import("../src/features/chat/chat-home.js");
const { ScheduleSection } = await import("../src/features/settings/schedule-section.js");
const { ScheduleEditor } = await import("../src/features/schedule/editor/schedule-editor.js");
const { newForm } = await import("../src/features/schedule/editor/editor-model.js");
const { AddAccountModal } = await import("../src/features/settings/add-account-modal.js");
const { EMPTY_ACCOUNTS_POLL_MS } = await import("../src/features/accounts/use-accounts.js");
const { PaneVisibilityProvider } = await import("../src/lib/pane-visibility.js");
type Transport = import("../src/lib/transport/index.js").Transport;

const LOCAL_ID = "00000000-0000-4000-8000-000000000000";

function makeLocalAccount() {
  return {
    id: LOCAL_ID,
    label: "Local login",
    kind: "local",
    provider: "claude",
    usageEnabled: true,
    rotation: true,
    rest: [],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-01T00:00:00Z",
  };
}

interface ServerState {
  accounts: ReturnType<typeof makeLocalAccount>[];
  accountGets: number;
  holdNextAccountGet: (() => void) | null;
}

function makeTransport(state: ServerState): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/accounts" && request.method === "GET") {
        state.accountGets++;
        if (state.holdNextAccountGet) {
          const gate = new Promise<void>((resolve) => {
            state.holdNextAccountGet = resolve;
          });
          await gate;
        }
        return Response.json({
          accounts: state.accounts,
          defaultAccountId: null,
          defaultCodexAccountId: null,
        });
      }
      if (url.pathname === "/api/accounts" && request.method === "POST") {
        const added = makeLocalAccount();
        state.accounts = [added];
        return Response.json(added);
      }
      if (url.pathname === "/api/accounts/start") {
        const firstAcc = state.accounts[0];
        return Response.json(
          firstAcc
            ? { accountId: firstAcc.id, reason: "auto", model: null, placed: true }
            : { accountId: null, reason: "no_account", model: null, placed: false },
        );
      }
      if (url.pathname === "/api/models") {
        return Response.json({
          models: [{ id: "opus", label: "claude-opus-5-6", efforts: ["low", "medium", "high"], defaultEffort: "medium" }],
          source: "cache",
        });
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
        return Response.json({ gone: [] });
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

const banner = () => first((n) => n.getAttribute("data-no-accounts") === "claude");
const accountChip = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("aria-label") === "account");
const sendButton = () => first((n) => n.nodeName === "BUTTON" && n.getAttribute("data-variant") === "primary");
const textarea = () => first((n) => n.nodeName === "TEXTAREA");

test("NewSessionView: banner and send button share noAccounts, polling discovers an account added elsewhere within <= 10s, and stops once present", async (t) => {
  localStorage.clear();
  const state: ServerState = { accounts: [], accountGets: 0, holdNextAccountGet: null };
  openLocalMachine(makeTransport(state));

  t.mock.timers.enable({ apis: ["setInterval"] });

  const { root } = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "run tests" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => root.unmount());

  await until("no-accounts banner", () => !!banner());
  assert.equal(accountChip(), undefined, "no account picker while 0 accounts");
  assert.equal(sendButton()?.hasAttribute("disabled"), true, "send is disabled whenever no-accounts banner is shown");

  // Account added on another device (desktop): next 5s poll discovers it.
  state.accounts = [makeLocalAccount()];
  assert.ok(EMPTY_ACCOUNTS_POLL_MS <= 10_000, "poll cadence discovers new accounts within 10s");
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS);

  await until("banner cleared and picker visible", () => !banner() && !!accountChip());
  assert.equal(sendButton()?.hasAttribute("disabled"), false, "send enables together with banner clearing");

  // Once an account exists, no further /api/accounts polls happen.
  const getsAfterDiscovery = state.accountGets;
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS * 4);
  await flush(30);
  assert.equal(state.accountGets, getsAfterDiscovery, "zero extra GET /api/accounts polls once an account exists");
});

test("NewSessionView: zero extra polls while hidden, and refreshes immediately when shown again", async (t) => {
  localStorage.clear();
  const state: ServerState = { accounts: [], accountGets: 0, holdNextAccountGet: null };
  openLocalMachine(makeTransport(state));

  t.mock.timers.enable({ apis: ["setInterval"] });

  let setVisible!: (v: boolean) => void;
  function Harness() {
    const [visible, setV] = React.useState(true);
    setVisible = setV;
    return (
      <PaneVisibilityProvider visible={visible}>
        <NewSessionView prefill={{ cwd: "/home/demo/app", text: "hello" }} onCreated={() => {}} />
      </PaneVisibilityProvider>
    );
  }

  const { root } = await mountTree(<Harness />, { initialEntries: ["/sessions/new"], queryOptions: { retry: false } });
  t.after(() => root.unmount());

  await until("no-accounts banner", () => !!banner());

  // Hide the pane: advancing 20s must fire zero extra requests.
  setVisible(false);
  await flush(30);
  const getsWhileHidden = state.accountGets;
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS * 4);
  await flush(30);
  assert.equal(state.accountGets, getsWhileHidden, "zero polls while pane is hidden");

  // Account added while hidden; becoming visible refreshes immediately without waiting for the next interval.
  state.accounts = [makeLocalAccount()];
  setVisible(true);
  await until("banner cleared on becoming visible", () => !banner() && !!accountChip());
  assert.equal(sendButton()?.hasAttribute("disabled"), false);
});

test("ChatHome: banner disables send, polling discovers a new account, and stops once present", async (t) => {
  localStorage.clear();
  const state: ServerState = { accounts: [], accountGets: 0, holdNextAccountGet: null };
  openLocalMachine(makeTransport(state));

  t.mock.timers.enable({ apis: ["setInterval"] });

  const { root } = await mountTree(<ChatHome />, { initialEntries: ["/chat"], queryOptions: { retry: false } });
  t.after(() => root.unmount());

  await until("no-accounts banner in ChatHome", () => !!banner());
  propsOf(textarea()).onChange!({ target: { value: "hello chat" } });
  await flush(30);
  assert.equal(sendButton()?.hasAttribute("disabled"), true, "ChatHome send is disabled while no-accounts banner is shown");

  state.accounts = [makeLocalAccount()];
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS);

  await until("ChatHome banner cleared and picker shown", () => !banner() && !!accountChip());
  await until("ChatHome send enabled", () => sendButton()?.hasAttribute("disabled") === false);

  const getsAfter = state.accountGets;
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS * 4);
  await flush(30);
  assert.equal(state.accountGets, getsAfter, "ChatHome stops polling once an account exists");
});

test("ScheduleSection: zero-accounts banner clears on 5s poll and stops polling once an account exists", async (t) => {
  localStorage.clear();
  const state: ServerState = { accounts: [], accountGets: 0, holdNextAccountGet: null };
  openLocalMachine(makeTransport(state));

  t.mock.timers.enable({ apis: ["setInterval"] });

  const { root } = await mountTree(<ScheduleSection />, { initialEntries: ["/settings"], queryOptions: { retry: false } });
  t.after(() => root.unmount());

  await until("add scheduled task button", () => !!first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent)));
  propsOf(first((n) => n.nodeName === "BUTTON" && /add scheduled task/.test(n.textContent))).onClick!();
  await until("schedule no-accounts banner", () => !!banner());

  state.accounts = [makeLocalAccount()];
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS);

  await until("schedule banner cleared", () => !banner());

  const getsAfter = state.accountGets;
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS * 4);
  await flush(30);
  assert.equal(state.accountGets, getsAfter, "ScheduleSection stops polling once an account exists");
});

test("ScheduleEditor: zero-accounts banner clears on 5s poll and stops polling once an account exists", async (t) => {
  localStorage.clear();
  const state: ServerState = { accounts: [], accountGets: 0, holdNextAccountGet: null };
  openLocalMachine(makeTransport(state));

  t.mock.timers.enable({ apis: ["setInterval"] });

  const { root } = await mountTree(
    <ScheduleEditor
      title="New scheduled task"
      initial={{
        form: { ...newForm({ source: "claude", acpAgent: null }), prompt: "nightly check" },
        cwd: "/home/demo/app",
      }}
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
  t.after(() => root.unmount());

  await until("schedule editor no-accounts banner", () => !!banner());

  state.accounts = [makeLocalAccount()];
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS);

  await until("schedule editor banner cleared and picker shown", () => !banner() && !!accountChip());

  const getsAfter = state.accountGets;
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS * 4);
  await flush(30);
  assert.equal(state.accountGets, getsAfter, "ScheduleEditor stops polling once an account exists");
});

test("Adding an account in Settings updates the cache immediately so returning to NewSessionView clears the banner right away", async (t) => {
  localStorage.clear();
  const state: ServerState = { accounts: [], accountGets: 0, holdNextAccountGet: null };
  openLocalMachine(makeTransport(state));

  let setPage!: (p: "new" | "settings") => void;
  let addedId: string | null = null;
  function Flow() {
    const [page, setP] = React.useState<"new" | "settings">("new");
    setPage = setP;
    if (page === "new") {
      return <NewSessionView prefill={{ cwd: "/home/demo/app", text: "hi" }} onCreated={() => {}} />;
    }
    return <AddAccountModal open onOpenChange={() => {}} initialStep="claude-local" onAdded={(id) => { addedId = id; }} />;
  }

  const { root } = await mountTree(<Flow />, { initialEntries: ["/sessions/new"], queryOptions: { retry: false } });
  t.after(() => root.unmount());

  await until("initial no-accounts banner", () => !!banner());
  setPage("settings");
  await until("add account button", () => !!first((n) => n.nodeName === "BUTTON" && /add account/i.test(n.textContent)));

  // Hold the background GET /api/accounts refetch triggered by invalidateQueries
  // so we prove the banner disappears synchronously from the POST response alone.
  state.holdNextAccountGet = () => {};
  const addBtn = first((n) => n.nodeName === "BUTTON" && /add account/i.test(n.textContent)) as FakeNode;
  propsOf(addBtn).onClick!();

  await until("POST /api/accounts completed", () => addedId === LOCAL_ID);

  // Return to NewSessionView while the background refetch is still held: banner must be gone immediately.
  setPage("new");
  await flush(20);
  assert.equal(banner(), undefined, "banner is gone immediately on returning to NewSessionView");
  assert.ok(accountChip(), "account picker is visible immediately");
  assert.equal(sendButton()?.hasAttribute("disabled"), false, "send button is enabled immediately");
  state.holdNextAccountGet?.();
  state.holdNextAccountGet = null;
});

test("slow GET /api/accounts (> 5s) is not aborted by the next 5s poll tick and clears the banner when it resolves", async (t) => {
  localStorage.clear();
  let getCount = 0;
  let releaseSlow: (() => void) | null = null;
  let accounts: ReturnType<typeof makeLocalAccount>[] = [];

  openLocalMachine({
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/accounts" && request.method === "GET") {
        getCount++;
        if (getCount === 2) {
          await new Promise<void>((resolve) => {
            releaseSlow = resolve;
          });
        }
        return Response.json({ accounts, defaultAccountId: null, defaultCodexAccountId: null });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json(
          accounts[0]
            ? { accountId: accounts[0].id, reason: "auto", model: null, placed: true }
            : { accountId: null, reason: "no_account", model: null, placed: false },
        );
      }
      if (url.pathname === "/api/models") {
        return Response.json({
          models: [{ id: "opus", label: "claude-opus-5-6", efforts: ["low", "medium", "high"], defaultEffort: "medium" }],
          source: "cache",
        });
      }
      if (url.pathname === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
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

  t.mock.timers.enable({ apis: ["setInterval"] });

  const { root } = await mountTree(
    <NewSessionView prefill={{ cwd: "/home/demo/app", text: "slow link" }} onCreated={() => {}} />,
    { initialEntries: ["/sessions/new"], queryOptions: { retry: false } },
  );
  t.after(() => root.unmount());

  await until("no-accounts banner", () => !!banner());

  // First 5s poll starts a slow GET /api/accounts that takes > 15s (3 more ticks pass while it is in flight).
  accounts = [makeLocalAccount()];
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS);
  await until("slow poll started", () => releaseSlow !== null);
  const inFlightCount = getCount;
  t.mock.timers.tick(EMPTY_ACCOUNTS_POLL_MS * 3);
  await flush(30);
  assert.equal(getCount, inFlightCount, "overlapping 5s ticks do not cancel or stack over the in-flight fetch");

  // Once the slow response arrives, the banner clears and send enables.
  releaseSlow!();
  await until("banner cleared by slow response", () => !banner() && !!accountChip());
  assert.equal(sendButton()?.hasAttribute("disabled"), false);
});
