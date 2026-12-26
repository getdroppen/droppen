import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { BrandMark } from "@/components/brand-mark";
import { PrefsControls } from "@/components/prefs-controls";
import { useSearch } from "@tanstack/react-router";
import { CircleNotchIcon } from "@phosphor-icons/react";
import { ApiError } from "@/api/errors";
import { INLINE_COMMAND_TOKEN, renderInlineCommands } from "./inline-code";
import { sanitizePrefillUser } from "./login-search";
import { login, pageDroppenCommand, safeNext } from "@/lib/auth";
import { cn } from "@/lib/cn";
import { useKeyboardFocusMode } from "@/lib/keyboard-focus";

/**
 * The server's one answer to every refused login — wrong name, wrong password,
 * or an account locked out after too many tries. It does not distinguish, and
 * neither does this page.
 */
const INVALID_CREDENTIALS = "invalid credentials";

/** The one screen this app draws for somebody it does not know yet. */
export function LoginView() {
  const { next, user } = useSearch({ from: "/login" });
  return <LoginPage next={next} initialUser={user} />;
}

/** The login form itself; see {@link LoginView}. */
export function LoginPage({ next, initialUser }: { next?: string; initialUser?: string }) {
  const { t } = useTranslation();
  const prefillUser = sanitizePrefillUser(initialUser);
  const hasPrefill = prefillUser !== undefined;
  const installHintId = useId();
  const [username, setUsername] = useState(prefillUser ?? "");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const kbFocus = useKeyboardFocusMode();

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await login(username.trim(), password);
      // A full document load rather than a router navigation: everything that
      // matters here — the global feed socket, every query, the download ticket
      // prewarm — starts at boot, and a fresh boot is the simplest way to have
      // all of it start with the token instead of around it. Replacing the
      // location also drops any `?user=` parameter from the address bar and
      // browser history.
      location.replace(safeNext(next));
    } catch (err) {
      const code = err instanceof ApiError ? err.code : null;
      setError(
        code === INVALID_CREDENTIALS
          ? t("wrong username or password")
          : err instanceof Error
            ? err.message
            : String(err),
      );
      setBusy(false);
    }
  };

  const field = cn(
    "h-8 w-full rounded-sm border border-border-field bg-bg px-2.5 font-mono text-xs text-fg placeholder:text-faint hover:border-border-strong max-md:h-11",
    kbFocus ? "focus:border-border-strong" : "outline-none focus:border-fg",
  );

  return (
    <div className="flex h-full w-full items-center justify-center p-6">
      <form onSubmit={submit} className="flex w-full max-w-72 flex-col gap-3">
        <div className="mb-3 flex items-center justify-between gap-2.5">
          <div className="flex items-center gap-2.5">
            <BrandMark size={20} title="Droppen" />
            <span className="font-mono text-sm font-medium text-fg">Droppen</span>
          </div>
          <PrefsControls />
        </div>
        <div className="flex items-center gap-2 border-b border-border pb-2">
          <h1 data-label="" className="text-xs font-medium text-muted">{t("sign in")}</h1>
        </div>
        <label className="flex flex-col gap-1">
          <span className="text-2xs text-faint">{t("username")}</span>
          <input
            value={username}
            onChange={(e) => setUsername(e.target.value)}
            data-testid="login-username"
            autoComplete="username"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            // The page exists to be typed into, and it is the only thing on it.
            autoFocus={!hasPrefill}
            className={field}
          />
        </label>
        <div className="flex flex-col gap-1">
          <label className="flex flex-col gap-1">
            <span className="text-2xs text-faint">{t("password")}</span>
            <input
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              data-testid="login-password"
              autoComplete="current-password"
              autoFocus={hasPrefill}
              aria-describedby={hasPrefill ? installHintId : undefined}
              className={field}
            />
          </label>
          {hasPrefill && (
            <p id={installHintId} data-testid="login-install-hint" className="text-2xs text-muted">
              {t("Use the password you set, or were given, in the terminal during install.")}
            </p>
          )}
        </div>
        {error && <div data-signal="failed" className="font-mono text-2xs break-words text-danger">{error}</div>}
        <button
          type="submit"
          disabled={busy || username.trim() === "" || password === ""}
          data-testid="login-submit"
          data-variant="primary"
          className="flex h-9 items-center justify-center gap-1.5 rounded-sm bg-fg text-xs font-medium text-bg hover:bg-fg/85 disabled:opacity-40 max-md:h-11 max-md:text-sm"
        >
          {busy && <CircleNotchIcon className="size-3.5 animate-spin" />}
          {busy ? t("signing in…") : t("sign in")}
        </button>
        {!hasPrefill && (
          <p className="text-2xs leading-relaxed text-faint" data-testid="login-account-hint">
            {renderInlineCommands(
              t("Accounts are created on the server with `{{command}} user add <name>`.", {
                command: INLINE_COMMAND_TOKEN,
              }),
              pageDroppenCommand(),
            )}
          </p>
        )}
      </form>
    </div>
  );
}
