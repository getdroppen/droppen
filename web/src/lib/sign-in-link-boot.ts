/*
 * `/signin#t=…`: the link in the mail a person asks for to sign in with
 * (docs/hub-api/http.md "A link sent by e-mail", `features/cloud/sign-in-link.tsx`).
 *
 * What follows the `#` signs whoever holds it in to the account, once, so it
 * is taken off the address before anything else on the page runs (`main.tsx`
 * imports this among the first): the router, the service worker's messages,
 * the history and whatever is shared from this page see `/signin` alone. It
 * is kept here, in this page's memory, until it is used or given up
 * ({@link forgetSignInLink}) — never in storage, a log or any request but the
 * two that look at it and use it.
 *
 * It goes back on an address in two cases only ({@link signInLinkFragment},
 * {@link restoreSignInLink}): this page sends the browser on to the app's own
 * host, or reloads because its code did not come. The page that opens then
 * takes it off again, first thing.
 *
 * Nothing in this module imports anything, so it runs before any other.
 */

/** The page a sign-in link opens. */
const PATH = "/signin";

type Address = Pick<Location, "pathname" | "search" | "hash">;
type Past = Pick<History, "state" | "replaceState">;

/** Set in this history entry's state while its page holds a link: a reload, which holds none, says to open it again. */
const OPENED = "signInLink";

let held: string | null = null;
const listeners = new Set<() => void>();

/**
 * What `t` is in a link's fragment (`t=…`, with or without the `#`), or
 * `null` when it names none. Whatever is not one comes back as it is: the
 * page says such a link does not work.
 */
export function tokenIn(fragment: string): string | null {
  for (const part of fragment.replace(/^#/, "").split("&")) {
    if (!part.startsWith("t=")) continue;
    const raw = part.slice(2);
    try {
      return decodeURIComponent(raw).trim();
    } catch {
      return raw.trim();
    }
  }
  return null;
}

const bare = (address: Address) => address.pathname + address.search;

/** Take a sign-in link's token off the address, at once, and keep it. */
export function captureSignInLink(address: Address = location, past: Past = history): void {
  if (address.pathname.replace(/\/+$/, "") !== PATH) return;
  const token = tokenIn(address.hash);
  if (token === null) return;
  past.replaceState(past.state, "", bare(address));
  held = token;
  for (const told of [...listeners]) told();
}

/** The token of the link this page was opened with, until {@link forgetSignInLink} (`null`: none). */
export function pendingSignInLink(): string | null {
  return held;
}

/** The link is used, or given up: this page forgets it. */
export function forgetSignInLink(past: Past = history): void {
  held = null;
  markSignInLink(false, past);
}

/** Note on this history entry that its page holds a link, or no more: the fact, never the link. */
export function markSignInLink(opened: boolean, past: Past = history): void {
  const { [OPENED]: had, ...rest } = (past.state ?? {}) as Record<string, unknown>;
  if ((had === true) === opened) return;
  past.replaceState(opened ? { ...rest, [OPENED]: true } : rest, "");
}

/** Whether this very page held a link before it was reloaded, and holds none now. */
export function lostSignInLink(past: Past = history): boolean {
  return held === null && (past.state as Record<string, unknown> | null)?.[OPENED] === true;
}

/** `#t=…` for the address the browser is sent on to, when this page holds a link; else `""`. */
export function signInLinkFragment(): string {
  return held === null ? "" : `#t=${encodeURIComponent(held)}`;
}

/** Put the link back on the address, for the reload that follows to take it off again (`main.tsx`: the page's own code did not come). */
export function restoreSignInLink(address: Address = location, past: Past = history): void {
  if (held !== null) past.replaceState(past.state, "", bare(address) + signInLinkFragment());
}

/** Told when another link comes to this page as it is open: one to the same path only changes what follows the `#`. */
export function onSignInLink(fn: () => void): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

if (typeof window !== "undefined") {
  const capture = () => {
    try {
      captureSignInLink();
    } catch {
      // No history to rewrite (a sandboxed frame): nothing is kept either.
    }
  };
  capture();
  window.addEventListener("hashchange", capture);
}
