// The local login page: prefilling the username after install (`/login?user=`),
// focusing the password input, explaining which password to use, rendering the
// CLI hint as monospace `<code>` without raw backticks, and handling untrusted
// query values as plain text.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

class FakeRequest {
  url: string;
  method: string;
  headers: Headers;
  constructor(url: string, init: { method?: string; headers?: HeadersInit } = {}) {
    this.url = url;
    this.method = init.method ?? "GET";
    this.headers = new Headers(init.headers);
  }
}
(globalThis as unknown as { Request: unknown }).Request = FakeRequest;
let statusAnswer: Record<string, unknown> = {
  authRequired: true,
  setupRequired: false,
  authOff: false,
  user: null,
  desktopApp: false,
  droppenPath: "~/.local/share/remote-hand/bin/droppen",
};
(globalThis as unknown as { fetch: unknown }).fetch = async (req: FakeRequest) => {
  if (req.url !== "/api/auth/status") throw new Error(`unexpected request: ${req.url}`);
  return new Response(JSON.stringify(statusAnswer), { status: 200, headers: { "content-type": "application/json" } });
};

const { default: i18n } = await import("./i18n-all.js");
const { authRedirect, authStatus, forgetAuthStatus, LOGIN_PATH, SETUP_PATH } = await import("../src/lib/auth.js");
const { INLINE_COMMAND_TOKEN, renderInlineCommands } = await import("../src/features/auth/inline-code.js");
const { authRedirectRoute, MAX_PREFILL_USER, sanitizePrefillUser, validateLoginSearch } = await import(
  "../src/features/auth/login-search.js"
);
const { LoginPage } = await import("../src/features/auth/login-view.js");

async function inLanguage<T>(lng: string, fn: () => T): Promise<T> {
  await i18n.changeLanguage(lng);
  try {
    return fn();
  } finally {
    await i18n.changeLanguage("en");
  }
}

await i18n.changeLanguage("en");
forgetAuthStatus();
await authStatus();

test("plain /login keeps empty inputs, focuses username, hides install hint, and renders the CLI command as <code> without backticks", async () => {
  const html = renderToStaticMarkup(<LoginPage />);
  const userInput = /<input[^>]*data-testid="login-username"[^>]*>/.exec(html)?.[0] ?? "";
  const passInput = /<input[^>]*data-testid="login-password"[^>]*>/.exec(html)?.[0] ?? "";
  assert.match(userInput, /value=""/);
  assert.match(userInput, /autofocus=""/i);
  assert.doesNotMatch(passInput, /autofocus=""/i);
  assert.doesNotMatch(html, /data-testid="login-install-hint"/);
  assert.match(html, /data-testid="login-account-hint"/);
  assert.match(html, /<code[^>]*>~\/\.local\/share\/remote-hand\/bin\/droppen user add &lt;name&gt;<\/code>/);
  assert.doesNotMatch(html, /`/, "no raw backticks on screen");

  for (const [lng, snippet] of [
    ["zh-CN", "账号在服务端创建："],
    ["zh-TW", "帳號在伺服器端建立："],
    ["ja", "アカウントはサーバー側で作成します："],
  ] as const) {
    const localized = await inLanguage(lng, () => renderToStaticMarkup(<LoginPage />));
    assert.ok(localized.includes(snippet), lng);
    assert.match(localized, /<code[^>]*>~\/\.local\/share\/remote-hand\/bin\/droppen user add &lt;/, lng);
    assert.doesNotMatch(localized, /`/, `${lng}: no raw backticks`);
  }
});

test("/login?user=<name> prefills username, focuses password, shows the terminal-password hint in every language, and hides the account-creation footer", async () => {
  const html = renderToStaticMarkup(<LoginPage initialUser="alex" />);
  const userInput = /<input[^>]*data-testid="login-username"[^>]*>/.exec(html)?.[0] ?? "";
  const passInput = /<input[^>]*data-testid="login-password"[^>]*>/.exec(html)?.[0] ?? "";
  const submitBtn = /<button[^>]*data-testid="login-submit"[^>]*>/.exec(html)?.[0] ?? "";
  assert.match(userInput, /value="alex"/);
  assert.doesNotMatch(userInput, /autofocus=""/i);
  assert.match(passInput, /autofocus=""/i);
  assert.match(passInput, /aria-describedby="/);
  assert.match(submitBtn, /disabled=""/, "prefill never auto-submits or enables submit with an empty password");
  assert.match(html, /data-testid="login-install-hint"/);
  assert.match(html, /Use the password you set, or were given, in the terminal during install\./);
  assert.doesNotMatch(html, /data-testid="login-account-hint"/, "account-creation hint is hidden when prefilled after install");
  assert.doesNotMatch(html, /`/);

  for (const [lng, expected] of [
    ["zh-CN", "请使用安装时在终端里设置或生成的密码。"],
    ["zh-TW", "請使用安裝時在終端機設定或產生的密碼。"],
    ["ja", "インストール時にターミナルで設定または発行されたパスワードを使ってください。"],
  ] as const) {
    const localized = await inLanguage(lng, () => renderToStaticMarkup(<LoginPage initialUser="alex" />));
    assert.ok(localized.includes(expected), `${lng}: ${localized}`);
    assert.doesNotMatch(localized, /data-testid="login-account-hint"/, lng);
  }
});

test("untrusted ?user= values are sanitized as plain text: angle brackets escaped, control chars stripped, overlong values bounded", () => {
  assert.equal(sanitizePrefillUser(undefined), undefined);
  assert.equal(sanitizePrefillUser(""), undefined);
  assert.equal(sanitizePrefillUser("   \t\r\n  "), undefined);
  assert.equal(sanitizePrefillUser("\u0000\u001b\u007f"), undefined);
  assert.equal(sanitizePrefillUser(12345), "12345");
  assert.equal(sanitizePrefillUser(true), "true");
  assert.equal(sanitizePrefillUser({ bad: true }), undefined);
  assert.equal(sanitizePrefillUser("  alex\r\n\x00\x1b[31m  "), "alex[31m");

  const overlong = sanitizePrefillUser("a".repeat(500));
  assert.equal(overlong?.length, MAX_PREFILL_USER);

  const payload = "<script>alert(1)</script>";
  assert.deepEqual(validateLoginSearch({ user: payload, next: "/sessions" }), {
    user: payload,
    next: "/sessions",
  });
  const html = renderToStaticMarkup(<LoginPage initialUser={payload} />);
  assert.doesNotMatch(html, /<script>/, "angle brackets never become HTML tags");
  assert.match(html, /value="&lt;script&gt;alert\(1\)&lt;\/script&gt;"/);

  // Whitespace-only or control-only values fall back to the plain login screen.
  const blank = renderToStaticMarkup(<LoginPage initialUser={" \n\t "} />);
  assert.doesNotMatch(blank, /data-testid="login-install-hint"/);
  assert.match(blank, /data-testid="login-account-hint"/);
});

test("renderInlineCommands preserves a literal backtick inside the substituted command path", () => {
  const rendered = renderToStaticMarkup(
    <p>
      {renderInlineCommands(
        `Run \`${INLINE_COMMAND_TOKEN} user add <name>\` now.`,
        "'/tmp/a`b/droppen'",
      )}
    </p>,
  );
  assert.match(rendered, /<code[^>]*>&#x27;\/tmp\/a`b\/droppen&#x27; user add &lt;name&gt;<\/code>/);
});

test("authRedirectRoute uses replace: true when leaving /login or /setup or entering /setup, keeping Back free of redirect loops and ?user=", () => {
  // 1. Signed-in user opening /login?user=alex -> replace with `/` (no ?user= left in history).
  const signedInLogin = authRedirect(
    { authRequired: true, setupRequired: false, authOff: false, user: "alex" },
    LOGIN_PATH,
    "/login?user=alex",
  );
  assert.deepEqual(signedInLogin, { to: "/" });
  assert.deepEqual(authRedirectRoute(signedInLogin!), { to: "/", replace: true });

  // 2. Signed-in user (or auth off) opening /setup -> replace with `/` (Back does not bounce into /setup).
  const signedInSetup = authRedirect(
    { authRequired: true, setupRequired: false, authOff: false, user: "alex" },
    SETUP_PATH,
    "/setup",
  );
  assert.deepEqual(signedInSetup, { to: "/" });
  assert.deepEqual(authRedirectRoute(signedInSetup!), { to: "/", replace: true });

  // 3. Fresh device with no accounts (`needsSetup`) opening `/` or `/login` -> replace with `/setup`.
  const freshRoot = authRedirect(
    { authRequired: true, setupRequired: true, authOff: false, user: null },
    "/",
    "/",
  );
  assert.deepEqual(freshRoot, { to: SETUP_PATH });
  assert.deepEqual(authRedirectRoute(freshRoot!), { to: SETUP_PATH, replace: true });

  // 4. Signed-out user opening a protected page -> normal redirect to `/login?next=...` (unchanged).
  const toLogin = authRedirect(
    { authRequired: true, setupRequired: false, authOff: false, user: null },
    "/files",
    "/files?path=%2Ftmp",
  );
  assert.deepEqual(toLogin, { to: LOGIN_PATH, next: "/files?path=%2Ftmp" });
  assert.deepEqual(authRedirectRoute(toLogin!), { to: LOGIN_PATH, search: { next: "/files?path=%2Ftmp" } });
});
