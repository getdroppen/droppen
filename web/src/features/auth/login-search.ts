/**
 * Search parameters for `/login` (`app/router.tsx`, `features/auth/login-view.tsx`).
 * Kept out of `login-view.tsx` so the login view stays lazy-loaded.
 */

export const MAX_PREFILL_USER = 128;

export interface LoginSearch {
  /** Where to go once the password is accepted. */
  next?: string;
  /**
   * Account name passed by the installer (`/login?user=%22<name>%22`) so the
   * person does not have to look back at the terminal. Display and prefill
   * only: never auto-submitted, and cleared from the address bar and history on
   * login.
   */
  user?: string;
}

/**
 * Turn an untrusted `?user=` query value into plain text for the username input,
 * or `undefined` when nothing usable was passed. Control characters are stripped
 * and overlong values are bounded; angle brackets and other punctuation stay as
 * plain text (React escapes them on render).
 *
 * The installer passes `?user=` as a JSON-quoted string (`%22…%22`) so
 * TanStack Router's default `JSON.parse` search parser preserves numeric-looking
 * usernames (`1e5`, `1.0`, 18-digit numbers, `null`, `true`) verbatim as
 * strings rather than coercing them.
 */
export function sanitizePrefillUser(raw: unknown): string | undefined {
  if (typeof raw !== "string") return undefined;
  // eslint-disable-next-line no-control-regex
  const cleaned = raw.replace(/[\u0000-\u001F\u007F-\u009F]/g, "").trim();
  if (cleaned === "") return undefined;
  return cleaned.slice(0, MAX_PREFILL_USER);
}

export function validateLoginSearch(search: Record<string, unknown>): LoginSearch {
  return {
    next: typeof search.next === "string" ? search.next : undefined,
    user: sanitizePrefillUser(search.user),
  };
}
