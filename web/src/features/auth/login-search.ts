/**
 * Search parameters for `/login` (`app/router.tsx`, `features/auth/login-view.tsx`).
 * Kept out of `login-view.tsx` so the login view stays lazy-loaded.
 */

import { type AuthRedirect, LOGIN_PATH } from "@/lib/auth";

export const MAX_PREFILL_USER = 128;

export interface LoginSearch {
  /** Where to go once the password is accepted. */
  next?: string;
  /**
   * Account name passed by the installer (`/login?user=<name>`) so the person
   * does not have to look back at the terminal. Display and prefill only: never
   * auto-submitted, and cleared from the address bar and history on login.
   */
  user?: string;
}

/**
 * Turn an untrusted `?user=` query value into plain text for the username input,
 * or `undefined` when nothing usable was passed. Control characters are stripped
 * and overlong values are bounded; angle brackets and other punctuation stay as
 * plain text (React escapes them on render).
 */
export function sanitizePrefillUser(raw: unknown): string | undefined {
  let str: string | undefined;
  if (typeof raw === "string") str = raw;
  else if (typeof raw === "number" && Number.isFinite(raw)) str = String(raw);
  else if (typeof raw === "boolean") str = String(raw);
  else return undefined;
  // eslint-disable-next-line no-control-regex
  const cleaned = str.replace(/[\u0000-\u001F\u007F-\u009F]/g, "").trim();
  if (cleaned === "") return undefined;
  return cleaned.slice(0, MAX_PREFILL_USER);
}

export function validateLoginSearch(search: Record<string, unknown>): LoginSearch {
  return {
    next: typeof search.next === "string" ? search.next : undefined,
    user: sanitizePrefillUser(search.user),
  };
}

/**
 * Router redirect arguments for an {@link AuthRedirect}.
 *
 * Redirects that leave an entry page (`/login`, `/setup`) or send a fresh
 * device to `/setup` use `replace: true` so the replaced URL — including any
 * `/login?user=<name>` query parameter — does not stay in browser history or
 * create a Back-button bounce loop.
 */
export function authRedirectRoute(
  go: AuthRedirect,
): { to: typeof LOGIN_PATH; search: { next?: string } } | { to: "/" | "/setup"; replace: true } {
  if (go.to === LOGIN_PATH) {
    return { to: LOGIN_PATH, search: go.next ? { next: go.next } : {} };
  }
  return { to: go.to, replace: true };
}
