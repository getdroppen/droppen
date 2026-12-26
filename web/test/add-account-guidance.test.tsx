// Add-account modal guidance: Recommended badge placement and shell API key /
// gateway env guidance in the local login card, Step 2, and signed-out notices.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { propsOf, until } from "./live-dom.js";
import { bootLiveTest, flush, noopSocket } from "./live-harness.js";

const { openLocalMachine, mountTree } = await bootLiveTest();
const { AddAccountModal } = await import("../src/features/settings/add-account-modal.js");
const { AccountsSection } = await import("../src/features/settings/accounts-section.js");
const { LocalLoginHint, localLoginHint } = await import("../src/features/accounts/account-picker.js");
const { StartNotices } = await import("../src/features/sessions/start-notices.js");
const { addEnvSearch } = await import("../src/features/settings/agents/agents-tabs.js");
const { validateSettingsSearch } = await import("../src/app/router.js");
const { zhCN } = await import("../src/i18n/zh-CN.js");
const { zhTW } = await import("../src/i18n/zh-TW.js");
const { ja } = await import("../src/i18n/ja.js");
const { default: i18n } = await import("./i18n-all.js");

type Transport = import("../src/lib/transport/index.js").Transport;

const LOCAL_CLAUDE = "00000000-0000-4000-8000-000000000001";
const AUTH_REST = {
  scope: "all",
  class: "auth",
  untilAt: null,
  reason: "Not logged in",
  observedAt: "2026-10-19T05:11:15Z",
  sessionId: null,
  source: "claude:result",
};

function makeTransport(accounts: unknown[], localState: "signed_in" | "signed_out" = "signed_in"): Transport {
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/settings") {
        return Response.json({ hostname: "dev-mac", serverVersion: "0.2.162" });
      }
      if (url.pathname === "/api/accounts") {
        return Response.json({
          accounts,
          defaultAccountId: null,
          defaultCodexAccountId: null,
          defaultAgyAccountId: null,
          local: {
            claude: { state: localState, rest: localState === "signed_out" ? [AUTH_REST] : [], isDefault: false },
            codex: { state: "signed_in", rest: [], isDefault: false },
            agy: { state: "unknown", rest: [], isDefault: false },
          },
        });
      }
      if (url.pathname === "/api/accounts/start") {
        return Response.json({ accountId: null, reason: "no_account", model: null, placed: false });
      }
      if (url.pathname === "/api/stats/quota") {
        return Response.json({
          accounts: accounts.map((a) => ({
            id: (a as { id: string }).id,
            kind: (a as { kind: string }).kind,
            provider: (a as { provider: string }).provider,
            windows: [],
            updatedAt: null,
            error: localState === "signed_out" && (a as { kind: string }).kind === "local" ? "not_logged_in" : null,
          })),
          claude: null,
          codex: null,
          agy: null,
        });
      }
      if (url.pathname === "/api/accounts/limit-events") {
        return Response.json({ events: [] });
      }
      return Response.json({ error: "not_found" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: noopSocket,
  };
}

test("AddAccountModal puts Recommended on Claude Code local login (not account login) and mentions env for shell keys", async (t) => {
  openLocalMachine(makeTransport([]));
  const { root, errors } = await mountTree(<AddAccountModal open onOpenChange={() => {}} />, {
    initialEntries: ["/settings?section=accounts"],
  });
  t.after(() => root.unmount());

  await until("pick step rendered", () => !!document.querySelector('[data-add-modal-step="pick"]'));

  const claudeLocal = document.querySelector<HTMLButtonElement>('[data-add-type="claude-local"]');
  const claudeOauth = document.querySelector<HTMLButtonElement>('[data-add-type="claude-oauth"]');
  const codexLocal = document.querySelector<HTMLButtonElement>('[data-add-type="codex-local"]');
  assert.ok(claudeLocal, "claude-local card exists");
  assert.ok(claudeOauth, "claude-oauth card exists");
  assert.ok(codexLocal, "codex-local card exists");

  assert.match(claudeLocal.textContent ?? "", /Recommended/, "Recommended badge is on claude-local");
  assert.doesNotMatch(claudeOauth.textContent ?? "", /Recommended/, "Recommended badge is no longer on claude-oauth");
  assert.match(claudeLocal.textContent ?? "", /API key or gateway in your shell\? Use env instead\./);
  assert.match(codexLocal.textContent ?? "", /API key or custom endpoint in your shell\? Use env instead\./);

  // Clicking claude-local opens Step 2 with a direct switch button to claude-env.
  propsOf(claudeLocal as never).onClick!();
  await until("claude-local step 2", () => !!document.querySelector('[data-add-modal-step="claude-local"]'));
  assert.match(
    document.querySelector('[data-add-modal-step="claude-local"]')?.textContent ?? "",
    /Droppen doesn't take keys from your shell settings/,
  );
  const switchBtn = document.querySelector<HTMLButtonElement>('[data-switch-to-env="claude"]');
  assert.ok(switchBtn, "Step 2 offers a direct button to switch to Claude Code · env");
  assert.match(switchBtn.textContent ?? "", /Claude Code · env/);
  assert.match(switchBtn.className, /pointer-coarse:min-h-11/, "touch target uses pointer-coarse");

  propsOf(switchBtn as never).onClick!();
  await until("switched directly to claude-env", () => !!document.querySelector('[data-add-modal-step="claude-env"]'));
  assert.ok(document.querySelector('[data-add-modal-step="claude-env"] textarea'), "env textarea is ready");

  // Returning to pick and choosing codex-local offers switch to codex-env.
  const backBtn = document.querySelector<HTMLButtonElement>("[data-add-back]");
  assert.ok(backBtn, "back button returns to pick step");
  propsOf(backBtn as never).onClick!();
  await until("back on pick step", () => !!document.querySelector('[data-add-modal-step="pick"]'));
  const codexLocalAgain = document.querySelector<HTMLButtonElement>('[data-add-type="codex-local"]');
  propsOf(codexLocalAgain as never).onClick!();
  await until("codex-local step 2", () => !!document.querySelector('[data-add-modal-step="codex-local"]'));
  const codexSwitch = document.querySelector<HTMLButtonElement>('[data-switch-to-env="codex"]');
  assert.ok(codexSwitch, "Step 2 offers a direct button to switch to Codex · env");
  propsOf(codexSwitch as never).onClick!();
  await until("switched directly to codex-env", () => !!document.querySelector('[data-add-modal-step="codex-env"]'));
  assert.deepEqual(errors, []);
});

test("when claude-local is already added, added replaces Recommended and claude-oauth still has no Recommended badge", async (t) => {
  const existingLocal = {
    id: LOCAL_CLAUDE,
    label: "Local login",
    kind: "local",
    provider: "claude",
    usageEnabled: true,
    rotation: true,
    rest: [],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-01T00:00:00Z",
  };
  openLocalMachine(makeTransport([existingLocal]));
  const { root, errors } = await mountTree(<AddAccountModal open onOpenChange={() => {}} />, {
    initialEntries: ["/settings?section=accounts"],
  });
  t.after(() => root.unmount());

  await until("pick step with existing local", () => !!document.querySelector('[data-add-type="claude-local"][data-already-added="true"]'));
  const claudeLocal = document.querySelector<HTMLButtonElement>('[data-add-type="claude-local"]');
  const claudeOauth = document.querySelector<HTMLButtonElement>('[data-add-type="claude-oauth"]');
  assert.match(claudeLocal?.textContent ?? "", /added/);
  assert.doesNotMatch(claudeLocal?.textContent ?? "", /Recommended/);
  assert.doesNotMatch(claudeOauth?.textContent ?? "", /Recommended/);
  assert.deepEqual(errors, []);
});

test("signed-out local account row in Settings opens the Claude Code · env form directly when clicked", async (t) => {
  const signedOutLocal = {
    id: LOCAL_CLAUDE,
    label: "Local login",
    kind: "local",
    provider: "claude",
    usageEnabled: false,
    rotation: true,
    rest: [AUTH_REST],
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-01T00:00:00Z",
  };
  openLocalMachine(makeTransport([signedOutLocal], "signed_out"));
  const { root, errors } = await mountTree(<AccountsSection />, {
    initialEntries: ["/settings?section=accounts"],
  });
  t.after(() => root.unmount());

  await until("signed-out env link visible", () => !!document.querySelector('[data-add-env-link="claude"]'));
  const notice = document.querySelector('[data-local-signed-out="claude"]');
  assert.ok(notice, "signed-out local notice rendered");
  assert.match(notice.textContent ?? "", /API key or gateway in your shell\?/);
  assert.match(notice.textContent ?? "", /Add a Claude Code · env account/);

  const addEnvBtn = document.querySelector<HTMLButtonElement>('[data-add-env-link="claude"]');
  assert.ok(addEnvBtn);
  propsOf(addEnvBtn as never).onClick!();
  await until("add modal opened directly on claude-env", () => !!document.querySelector('[data-add-modal-step="claude-env"]'));
  await flush(20);
  assert.ok(document.querySelector('[data-add-modal-step="claude-env"] textarea'), "env textarea is visible immediately");
  assert.deepEqual(errors, []);
});

test("localLoginHint and StartNotices guide shell key/gateway users to the provider env account and deep-link there", async (t) => {
  assert.match(localLoginHint("claude", i18n.t), /API key or gateway in your shell\? Add a Claude Code · env account\./);
  assert.match(localLoginHint("codex", i18n.t), /API key or custom endpoint in your shell\? Add a Codex · env account\./);
  assert.doesNotMatch(localLoginHint("agy", i18n.t), /env account/);

  assert.deepEqual(addEnvSearch("claude"), { section: "accounts", provider: "claude", add: "claude-env" });
  assert.deepEqual(addEnvSearch("codex"), { section: "accounts", provider: "codex", add: "codex-env" });
  assert.equal(validateSettingsSearch({ section: "accounts", provider: "claude", add: "claude-env" }).add, "claude-env");
  assert.equal(validateSettingsSearch({ section: "accounts", provider: "codex", add: "codex-env" }).add, "codex-env");
  assert.equal(validateSettingsSearch({ section: "accounts", add: 123 }).add, undefined);

  let added = 0;
  openLocalMachine(makeTransport([]));
  const { root, errors } = await mountTree(
    <div>
      <StartNotices source="claude" noAccounts={false} localSignedOut others failing={null} />
      <LocalLoginHint provider="codex" onAddEnv={() => void added++} />
    </div>,
    { initialEntries: ["/sessions/new"] },
  );
  t.after(() => root.unmount());

  await until("StartNotices env link", () => !!document.querySelector('[data-add-env-link="claude"]'));
  const claudeLink = document.querySelector<HTMLAnchorElement>('[data-add-env-link="claude"]');
  assert.ok(claudeLink, "StartNotices links to add Claude Code · env");
  assert.match(claudeLink.getAttribute("href") ?? "", /add=claude-env/);
  assert.match(claudeLink.className, /pointer-coarse:min-h-11/, "touch target uses pointer-coarse");
  const noticeEl = claudeLink.closest("[data-signal]") ?? claudeLink.parentElement?.parentElement;
  const hiddenDash = noticeEl?.querySelector(".max-md\\:hidden");
  assert.equal(hiddenDash?.textContent, " — ", "separator dash hides on mobile when stacked");
  const mobileSuffix = noticeEl?.querySelector(".max-md\\:block.max-md\\:first-letter\\:uppercase");
  assert.equal(mobileSuffix?.textContent, "or pick an account below", "suffix renders cleanly without a leading dash on mobile");

  const codexBtn = document.querySelector<HTMLButtonElement>('[data-add-env-link="codex"]');
  assert.ok(codexBtn, "LocalLoginHint with onAddEnv renders a direct button");
  propsOf(codexBtn as never).onClick!();
  assert.equal(added, 1);
  assert.deepEqual(errors, []);
});

test("all new add-account guidance strings are translated in zh-CN, zh-TW, and ja without ASCII sentence periods", () => {
  const keys = [
    "Use your existing Claude Code login on this device (~/.claude). API key or gateway in your shell? Use env instead.",
    "Use your existing Codex login on this device (~/.codex). API key or custom endpoint in your shell? Use env instead.",
    "API key or gateway set in your shell? Droppen doesn't take keys from your shell settings — ",
    "API key or custom endpoint set in your shell? Droppen doesn't take keys from your shell settings — ",
    "add a Claude Code · env account",
    "add a Codex · env account",
    "your own claude login on this device is signed out: run `claude` in a terminal on this device, then `/login`. API key or gateway in your shell? Add a Claude Code · env account.",
    "your own codex login on this device is signed out: run `codex login` in a terminal on this device. API key or custom endpoint in your shell? Add a Codex · env account.",
    "your own claude login on this device is signed out: run `claude` in a terminal on this device, then `/login`. API key or gateway in your shell?",
    "your own codex login on this device is signed out: run `codex login` in a terminal on this device. API key or custom endpoint in your shell?",
    "Add a Claude Code · env account",
    "Add a Codex · env account",
  ];
  for (const [lang, table] of [
    ["zh-CN", zhCN],
    ["zh-TW", zhTW],
    ["ja", ja],
  ] as const) {
    for (const key of keys) {
      const val = table[key];
      assert.ok(typeof val === "string" && val.trim().length > 0 && val !== key, `${lang} missing translation for: ${key}`);
      assert.ok(!val.includes(". "), `${lang} translation must not contain ASCII ". ": ${val}`);
    }
    const tLang = (k: string) => table[k] ?? k;
    for (const provider of ["claude", "codex"] as const) {
      const hint = localLoginHint(provider, tLang);
      assert.ok(hint.includes("。"), `${lang} ${provider} localLoginHint should use CJK full stop`);
      assert.ok(!hint.includes(". "), `${lang} ${provider} localLoginHint must not contain ASCII ". ": ${hint}`);
    }
  }
});
