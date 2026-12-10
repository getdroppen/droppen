// The rules that decide which login a run gets, now that both CLIs have
// accounts, and the rules that decide whether a pasted env block is one. Each
// has a way of going wrong that no type catches — a Claude default quietly
// deciding what a Codex session runs under, a picker offering the other CLI's
// logins, a block the server will reject after the secret was typed — so they
// live in pure functions and are pinned here.
import assert from "node:assert/strict";
import test from "node:test";
import { ENV_MAX_BYTES, ENV_MAX_VARS, parseEnvBlock } from "../src/features/accounts/env-block.js";
import {
  accountEnvKeys,
  accountKindLabel,
  accountProvider,
  accountsForProvider,
  accountUsageState,
  classifyLocalAccountSupport,
  defaultAccountIdFor,
  isLegacyServerVersion,
  legacyStartAccountFor,
  modelFamily,
  startAccountFor,
  supportsLocalAccounts,
  type Account,
  type AccountList,
} from "../src/features/accounts/use-accounts.js";

function account(over: Partial<Account> & Pick<Account, "id">): Account {
  return {
    label: over.id,
    kind: "oauth_token",
    provider: "claude",
    usageEnabled: false,
    rest: [],
    createdAt: "2024-05-01T12:00:00.000Z",
    updatedAt: "2024-05-01T12:00:00.000Z",
    ...over,
  };
}

const claudeOauth = account({ id: "c-oauth" });
const claudeEnv = account({ id: "c-env", kind: "env", envKeys: ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"] });
const codexEnv = account({ id: "x-env", kind: "env", provider: "codex", envKeys: ["OPENAI_API_KEY"] });

function list(over: Partial<AccountList> = {}): AccountList {
  return {
    defaultAccountId: null,
    defaultCodexAccountId: null,
    accounts: [claudeOauth, claudeEnv, codexEnv],
    ...over,
  };
}

test("each CLI follows its own default", () => {
  const data = list({ defaultAccountId: "c-env", defaultCodexAccountId: "x-env" });
  assert.equal(defaultAccountIdFor(data, "claude"), "c-env");
  assert.equal(defaultAccountIdFor(data, "codex"), "x-env");
});

test("one CLI's default never decides what the other runs under", () => {
  // The bug this pins: a Claude default leaking into a Codex spawn, which the
  // server would then refuse or — worse — honour with the wrong credential.
  const data = list({ defaultAccountId: "c-env" });
  assert.equal(defaultAccountIdFor(data, "codex"), null);
  assert.equal(defaultAccountIdFor(list({ defaultCodexAccountId: "x-env" }), "claude"), null);
});

test("a default naming the other CLI's account is no default", () => {
  assert.equal(defaultAccountIdFor(list({ defaultCodexAccountId: "c-env" }), "codex"), null);
  assert.equal(defaultAccountIdFor(list({ defaultAccountId: "x-env" }), "claude"), null);
});

test("a default that has since been deleted is no default", () => {
  assert.equal(defaultAccountIdFor(list({ defaultAccountId: "gone" }), "claude"), null);
  assert.equal(defaultAccountIdFor(list({ defaultCodexAccountId: "gone" }), "codex"), null);
});

test("no list yet means no default, not a guess", () => {
  assert.equal(defaultAccountIdFor(undefined, "claude"), null);
  assert.equal(defaultAccountIdFor(undefined, "codex"), null);
});

test("a picker only ever offers the CLI's own accounts", () => {
  assert.deepEqual(
    accountsForProvider(list().accounts, "claude").map((a) => a.id),
    ["c-oauth", "c-env"],
  );
  assert.deepEqual(
    accountsForProvider(list().accounts, "codex").map((a) => a.id),
    ["x-env"],
  );
});

test("accounts from a server that predates providers are Claude accounts", () => {
  // A new web build can reach an older server for one refresh; every account it
  // knows about is a Claude one, and none of them may vanish from the page.
  const legacy = { ...account({ id: "old" }), provider: undefined } as unknown as Account;
  assert.equal(accountProvider(legacy), "claude");
  assert.equal(accountsForProvider([legacy], "claude").length, 1);
  assert.equal(accountsForProvider([legacy], "codex").length, 0);
  assert.equal(defaultAccountIdFor({ ...list({ defaultAccountId: "old" }), accounts: [legacy] }, "claude"), "old");
});

test("a row names the kind, and an env row names the variables it sets", () => {
  assert.equal(accountKindLabel("oauth_token"), "OAuth");
  assert.equal(accountKindLabel("native_login"), "login");
  assert.equal(accountKindLabel("local"), "local");
  assert.equal(accountKindLabel("env"), "env");
  assert.deepEqual(accountEnvKeys(claudeEnv), ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"]);
  // An OAuth account has no block, and must not render an empty list.
  assert.deepEqual(accountEnvKeys(claudeOauth), []);
});

test("accountUsageState treats local accounts as direct device logins (never login_needed)", () => {
  assert.equal(accountUsageState("oauth_token", true, undefined), "ready");
  assert.equal(accountUsageState("oauth_token", false, undefined), "login_needed");
  assert.equal(accountUsageState("local", false, undefined), "ready");
  assert.equal(accountUsageState("local", true, "not_logged_in"), "login_expired");
  assert.equal(accountUsageState("local", true, "probe_failed"), "unavailable");
  assert.equal(accountUsageState("env", false, undefined), "not_applicable");
});

// ---------------------------------------------------------------------------
// The env block
// ---------------------------------------------------------------------------

test("a block is read the way a shell would read it", () => {
  const block = parseEnvBlock(
    [
      "# a comment",
      "",
      "export ANTHROPIC_AUTH_TOKEN=sk-abc",
      '  ANTHROPIC_BASE_URL="https://relay.example.com"  ',
      "ANTHROPIC_MODEL='opus'",
      "EMPTY=",
      "ODD=a=b=c",
    ].join("\n"),
    "claude",
  );
  assert.equal(block.issue, null);
  assert.deepEqual(
    block.vars.map((v) => [v.key, v.value, v.line]),
    [
      ["ANTHROPIC_AUTH_TOKEN", "sk-abc", 3],
      // Quotes come off, and the line numbers count the comment and the blank
      // so they match what the textarea shows.
      ["ANTHROPIC_BASE_URL", "https://relay.example.com", 4],
      ["ANTHROPIC_MODEL", "opus", 5],
      ["EMPTY", "", 6],
      // Only the first `=` splits: a value may contain as many more as it likes.
      ["ODD", "a=b=c", 7],
    ],
  );
});

test("a line that is not KEY=VALUE is named by its line number", () => {
  assert.deepEqual(parseEnvBlock("A=1\njust some words\n", "claude").issue, { code: "syntax", line: 2 });
  assert.deepEqual(parseEnvBlock("A=1\nlower case=1", "claude").issue, { code: "syntax", line: 2 });
  assert.deepEqual(parseEnvBlock("A=1\n9LIVES=1", "claude").issue, { code: "syntax", line: 2 });
  assert.deepEqual(parseEnvBlock("=nokey", "claude").issue, { code: "syntax", line: 1 });
});

test("spaces around the `=` are trimmed, exactly as the server trims them", () => {
  const block = parseEnvBlock('FOO = bar\nBAZ= "q"', "claude");
  assert.equal(block.issue, null);
  assert.deepEqual(
    block.vars.map((v) => [v.key, v.value]),
    [
      ["FOO", "bar"],
      ["BAZ", "q"],
    ],
  );
});

test("OPENAI_BASE_URL is judged only where the server judges it", () => {
  // Claude never interpolates it into anything, so the server takes it as it is.
  assert.equal(parseEnvBlock("ANTHROPIC_API_KEY=k\nOPENAI_BASE_URL=not-a-url", "claude").issue, null);
});

test("a variable set twice is refused, at the line that repeats it", () => {
  assert.deepEqual(parseEnvBlock("A=1\n# note\nA=2", "claude").issue, {
    code: "duplicate",
    line: 3,
    key: "A",
  });
});

test("the variables that would move a CLI's home are refused", () => {
  for (const key of ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "HOME", "PATH"]) {
    assert.deepEqual(parseEnvBlock(`A=1\n${key}=/tmp`, "claude").issue, { code: "denied", line: 2, key });
  }
});

test("an empty block is not a credential", () => {
  assert.deepEqual(parseEnvBlock("", "claude").issue, { code: "empty" });
  assert.deepEqual(parseEnvBlock("\n\n# only a comment\n", "claude").issue, { code: "empty" });
});

test("a block has a size and a count the server will also enforce", () => {
  const many = Array.from({ length: ENV_MAX_VARS + 1 }, (_, i) => `K${i}=v`).join("\n");
  assert.deepEqual(parseEnvBlock(many, "claude").issue, { code: "too_many" });
  assert.deepEqual(parseEnvBlock(`A=${"x".repeat(ENV_MAX_BYTES)}`, "claude").issue, { code: "too_large" });
});

test("codex needs the key its provider is built from", () => {
  assert.deepEqual(parseEnvBlock("SOMETHING=1", "codex").issue, { code: "codex_key_missing" });
  assert.equal(parseEnvBlock("OPENAI_API_KEY=sk-1", "codex").issue, null);
  assert.equal(parseEnvBlock("CODEX_API_KEY=sk-1", "codex").issue, null);
  // Claude asks for no particular name: a relay may want any of several.
  assert.equal(parseEnvBlock("SOMETHING=1", "claude").issue, null);
});

test("a codex base url that is not a url would break the provider silently", () => {
  assert.deepEqual(parseEnvBlock("OPENAI_API_KEY=sk-1\nOPENAI_BASE_URL=api.openai.com", "codex").issue, {
    code: "bad_url",
    line: 2,
    key: "OPENAI_BASE_URL",
  });
  assert.equal(parseEnvBlock("OPENAI_API_KEY=sk-1\nOPENAI_BASE_URL=https://api.openai.com/v1", "codex").issue, null);
  // Empty is "leave it alone", not a broken URL.
  assert.equal(parseEnvBlock("OPENAI_API_KEY=sk-1\nOPENAI_BASE_URL=", "codex").issue, null);
});

test("an ANTHROPIC_BASE_URL ending in /v1 is warned about, not refused", () => {
  // The CLI builds `<base>/v1/messages`, so a base that already ends in `/v1`
  // reaches `/v1/v1/messages` and 404s — reported by the CLI as a problem with
  // the model that was asked for, which is where the hours go.
  const block = parseEnvBlock(
    "ANTHROPIC_AUTH_TOKEN=sk-1\nANTHROPIC_BASE_URL=https://glm.example.com/v1",
    "claude",
  );
  assert.equal(block.issue, null, "the block is still savable: it may be what they meant");
  assert.deepEqual(block.warning, { code: "base_url_v1", line: 2, key: "ANTHROPIC_BASE_URL" });
  // A trailing slash is the same URL, and the same mistake.
  assert.deepEqual(parseEnvBlock("ANTHROPIC_BASE_URL=https://h/v1/", "claude").warning, {
    code: "base_url_v1",
    line: 1,
    key: "ANTHROPIC_BASE_URL",
  });
});

test("only a whole trailing /v1 on claude's own base url is a warning", () => {
  const clean = [
    "ANTHROPIC_BASE_URL=https://glm.example.com",
    "ANTHROPIC_BASE_URL=https://h/api/v1beta",
    // A different mistake, and one this advice would not fix.
    "ANTHROPIC_BASE_URL=https://h/v1/messages",
    "ANTHROPIC_BASE_URL=",
  ];
  for (const line of clean) {
    assert.equal(parseEnvBlock(line, "claude").warning, null, line);
  }
  // OpenAI-compatible endpoints are reached at `<base>/v1/chat/completions`
  // with the `/v1` in the base, so the same tail there is right, not wrong.
  assert.equal(
    parseEnvBlock("OPENAI_API_KEY=sk-1\nOPENAI_BASE_URL=https://api.openai.com/v1", "codex").warning,
    null,
  );
});

test("a warning survives a block that also has a real problem", () => {
  // Fix the syntax error and the base url is still wrong; saying so only after
  // the first fix would be two round trips through the same box.
  const block = parseEnvBlock("ANTHROPIC_BASE_URL=https://h/v1\nnot a line", "claude");
  assert.deepEqual(block.issue, { code: "syntax", line: 2 });
  assert.equal(block.warning?.code, "base_url_v1");
});

// Where a start that names no account goes, as the list alone can tell — the
// server's `start_choice` without the readings only it has. The rule exists so
// that a lapsed local login does not take every chat and scheduled task down
// with it; what it must never do is bill an account nobody put in the pool.
/** Where the list says a start goes, and why — without the model and placement only the server fills in. */
function startOf(...args: Parameters<typeof startAccountFor>) {
  const { accountId, reason, model, placed } = startAccountFor(...args);
  assert.equal(model, null, "the list alone never chooses a model");
  return { accountId, reason, placed };
}

test("startAccountFor picks uniformly across stored accounts (including local) with no special local-first fallback", () => {
  const AUTH = { scope: "all", class: "auth", untilAt: null, reason: "", observedAt: "2026-10-19T05:11:15Z" };
  const later = "2099-01-01T00:00:00Z";
  const localAcc = account({ id: "local-1", kind: "local", rotation: true });
  const gateway = account({ id: "gateway", kind: "env", rotation: false });
  const resting = account({ id: "resting", rotation: true, rest: [{ ...AUTH, class: "session", untilAt: later }] as never });
  const opusOut = account({ id: "opus-out", rotation: true, rest: [{ ...AUTH, scope: "opus", class: "weekly", untilAt: later }] as never });
  const over = account({ id: "over", rotation: true, rest: [{ ...AUTH, class: "session", untilAt: "2000-01-01T00:00:00Z" }] as never });
  const spare = account({ id: "spare", rotation: true });
  const makeList = (accounts: Account[], overList: Partial<AccountList> = {}): AccountList => ({
    defaultAccountId: null,
    defaultCodexAccountId: null,
    defaultAgyAccountId: null,
    accounts,
    ...overList,
  });

  // 0 accounts for provider -> no_account
  assert.deepEqual(startOf(makeList([]), "claude"), { accountId: null, reason: "no_account", placed: false });

  // Automatic rotation skips out-of-pool gateway and resting accounts, honors model-scoped rests
  assert.deepEqual(startOf(makeList([gateway, resting, opusOut, spare]), "claude", "claude-sonnet-4-5"), {
    accountId: "opus-out",
    reason: "auto",
    placed: true,
  });
  assert.equal(startOf(makeList([gateway, resting, opusOut, spare]), "claude", "opus").accountId, "spare");
  assert.equal(startOf(makeList([gateway, resting, opusOut, spare]), "claude", null).accountId, "spare");
  assert.equal(startOf(makeList([over]), "claude").accountId, "over", "an expired rest is no rest");

  // Local account participates in automatic rotation just like any other pool account
  assert.deepEqual(startOf(makeList([gateway, localAcc, spare]), "claude"), {
    accountId: "local-1",
    reason: "auto",
    placed: true,
  });

  // All pool accounts resting: stay inside the pool rather than spilling onto out-of-pool gateway
  assert.deepEqual(startOf(makeList([gateway, resting]), "claude"), {
    accountId: "resting",
    reason: "auto",
    placed: true,
  });

  // Configured default is honored directly (even out-of-pool), or rotated off a rest if in pool
  assert.deepEqual(startOf(makeList([gateway, spare], { defaultAccountId: "gateway" }), "claude"), {
    accountId: "gateway",
    reason: "default",
    placed: true,
  });
  assert.deepEqual(startOf(makeList([localAcc, spare], { defaultAccountId: "local-1" }), "claude"), {
    accountId: "local-1",
    reason: "default",
    placed: true,
  });
  assert.deepEqual(startOf(makeList([resting, spare], { defaultAccountId: "resting" }), "claude"), {
    accountId: "spare",
    reason: "rotated",
    placed: true,
  });

  // Codex has no rotation pool: picks first usable account (local or env)
  const codexLocal = account({ id: "codex-local", provider: "codex", kind: "local", rotation: false });
  const codexKey = account({ id: "codex-key", provider: "codex", kind: "env", rotation: false });
  assert.deepEqual(startOf(makeList([codexLocal, codexKey]), "codex"), {
    accountId: "codex-local",
    reason: "auto",
    placed: true,
  });
  assert.deepEqual(startOf(makeList([codexLocal, codexKey], { defaultCodexAccountId: "codex-key" }), "codex"), {
    accountId: "codex-key",
    reason: "default",
    placed: true,
  });

  assert.equal(modelFamily("claude-opus-4-1"), "opus");
  assert.equal(modelFamily("Fable"), "fable");
  assert.equal(modelFamily("gpt-5"), null);
  assert.equal(modelFamily(null), null);
});

test("isLegacyServerVersion and supportsLocalAccounts distinguish <= v0.2.155 from flattened servers", () => {
  assert.equal(isLegacyServerVersion("0.2.155"), true);
  assert.equal(isLegacyServerVersion("0.2.155+gd3235408"), true);
  assert.equal(isLegacyServerVersion("v0.2.154"), true);
  assert.equal(isLegacyServerVersion("0.2.120+gabc"), true);
  assert.equal(isLegacyServerVersion("0.2.156"), false);
  assert.equal(isLegacyServerVersion("0.2.156+g1234567"), false);
  assert.equal(isLegacyServerVersion("0.3.0"), false);
  assert.equal(isLegacyServerVersion("0.2.153+preview"), null);
  assert.equal(isLegacyServerVersion(undefined), null);

  const localAcc = account({ id: "local-1", kind: "local", rotation: true });
  const oauthAcc = account({ id: "oauth-1", kind: "oauth_token", rotation: true });
  const emptyList: AccountList = {
    accounts: [],
    defaultAccountId: null,
    defaultCodexAccountId: null,
    local: {
      claude: { state: "signed_in", rest: [], isDefault: false },
      codex: { state: "signed_in", rest: [], isDefault: false },
      agy: { state: "unknown", rest: [], isDefault: false },
    },
  };

  // Definite new server signals beat dev/preview server versions
  assert.equal(
    supportsLocalAccounts({ list: { ...emptyList, accounts: [localAcc] }, serverVersion: "0.2.155+gdev" }),
    true,
  );
  assert.equal(
    supportsLocalAccounts({
      list: emptyList,
      start: { accountId: null, reason: "no_account", model: null, placed: false },
      serverVersion: "0.2.155+gdev",
    }),
    true,
    "a fresh flattened server with 0 accounts returns reason=no_account and is recognized as flattened",
  );
  assert.equal(
    supportsLocalAccounts({
      list: { ...emptyList, accounts: [oauthAcc] },
      start: { accountId: "oauth-1", reason: "auto", model: null, placed: true },
    }),
    true,
  );

  // Definite legacy server protocol signals
  for (const reason of ["local", "local_chosen", "fallback", "local_signed_out"] as const) {
    assert.equal(
      supportsLocalAccounts({
        list: emptyList,
        start: { accountId: null, reason, model: null, placed: true },
      }),
      false,
      `legacy start reason ${reason} identifies a <= v0.2.155 server`,
    );
  }
  assert.equal(supportsLocalAccounts({ list: emptyList, startNotFound: true }), false);
  assert.equal(
    supportsLocalAccounts({
      list: {
        ...emptyList,
        local: {
          ...emptyList.local!,
          claude: { state: "signed_in", rest: [], isDefault: true },
        },
      },
    }),
    false,
    "isDefault=true with defaultAccountId=null is only possible on a legacy server",
  );
  assert.equal(
    supportsLocalAccounts({
      list: {
        ...emptyList,
        local: {
          claude: { state: "signed_in", rest: [] },
          codex: { state: "unknown", rest: [] },
        },
      },
    }),
    false,
    "missing boolean isDefault marks a pre-start-rule legacy server",
  );

  // Version check catches cloud-connected v0.2.155 even when start returned "default" or was not queried
  assert.equal(
    supportsLocalAccounts({
      list: { ...emptyList, accounts: [oauthAcc], defaultAccountId: "oauth-1" },
      start: { accountId: "oauth-1", reason: "default", model: null, placed: true },
      serverVersion: "0.2.155+gd3235408",
    }),
    false,
  );
  assert.equal(
    supportsLocalAccounts({
      list: { ...emptyList, accounts: [oauthAcc], defaultAccountId: "oauth-1" },
      start: { accountId: "oauth-1", reason: "default", model: null, placed: true },
      serverVersion: "0.2.156+gabcdef0",
    }),
    true,
  );

  // Multi-provider start probes resolve 0.2.155+g<rev> dev/main builds even when one provider has a pinned default
  assert.equal(
    classifyLocalAccountSupport({
      list: { ...emptyList, accounts: [oauthAcc], defaultAccountId: "oauth-1" },
      starts: [
        { accountId: "oauth-1", reason: "default", model: null, placed: true },
        { accountId: null, reason: "no_account", model: null, placed: false },
        { accountId: null, reason: "no_account", model: null, placed: false },
      ],
      serverVersion: "0.2.155+gabc1234",
    }),
    "flattened",
  );
  assert.equal(
    classifyLocalAccountSupport({
      list: { ...emptyList, accounts: [oauthAcc], defaultAccountId: "oauth-1" },
      starts: [
        { accountId: "oauth-1", reason: "default", model: null, placed: true },
        { accountId: null, reason: "local", model: null, placed: true },
      ],
      serverVersion: "0.2.155+gd3235408",
    }),
    "legacy",
  );
  assert.equal(
    classifyLocalAccountSupport({
      list: emptyList,
    }),
    "unknown",
  );

  // Legacy client-side start fallback matches v0.2.155 behavior
  assert.deepEqual(legacyStartAccountFor(emptyList, "claude"), {
    accountId: null,
    reason: "local",
    model: null,
    placed: true,
  });
  assert.deepEqual(
    legacyStartAccountFor(
      {
        ...emptyList,
        accounts: [oauthAcc],
        local: {
          ...emptyList.local!,
          claude: { state: "signed_out", rest: [], isDefault: false },
        },
      },
      "claude",
    ),
    { accountId: "oauth-1", reason: "fallback", model: null, placed: true },
  );
});
