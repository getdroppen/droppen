/*
 * `/join#J1-…`: the link in the QR code a device of the account shows for a
 * phone to join (`lib/e2e/join-code.ts`, `features/cloud/join-page.tsx`).
 *
 * What follows the `#` lets whoever holds it ask to join the account, so it
 * is taken off the address before anything else on the page runs
 * (`main.tsx` imports this among the first): the router, the service worker,
 * the history and whatever is shared from this page see `/join` alone. It is
 * kept here, in this page's memory, until the join ends ({@link forgetJoin}) —
 * never in storage, a log or a request. A reload, or the page opened again,
 * has none, and says to scan the code again.
 *
 * Nothing in this module imports anything, so it runs before any other.
 */

/** The page a join code's link opens. */
export const JOIN_PATH = "/join";

/** Whether `pathname` is that page. */
export function isJoinPath(pathname: string): boolean {
  return pathname.replace(/\/+$/, "") === JOIN_PATH;
}

type Address = Pick<Location, "pathname" | "search" | "hash">;
type Past = Pick<History, "state" | "replaceState">;

let held: string | null = null;
const listeners = new Set<() => void>();

/** Take what follows the `#` off a join link's address, at once, and keep it. */
export function captureJoin(address: Address = location, past: Past = history): void {
  if (!isJoinPath(address.pathname) || address.hash.length < 2) return;
  const code = address.hash.slice(1);
  past.replaceState(past.state, "", address.pathname + address.search);
  held = code;
  for (const told of [...listeners]) told();
}

/** What the link this page was opened with carried, until {@link forgetJoin} (`null`: nothing). */
export function pendingJoin(): string | null {
  return held;
}

/** The join is over, or given up: this page forgets the code. */
export function forgetJoin(): void {
  held = null;
}

/** Told when another code comes to this page as it is open: a link to the same path only changes what follows the `#`. */
export function onJoin(fn: () => void): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

/** {@link captureJoin}, of this page. */
function capture(): void {
  try {
    captureJoin();
  } catch {
    // No history to rewrite (a sandboxed frame): nothing is kept either.
  }
}

if (typeof window !== "undefined") {
  capture();
  window.addEventListener("hashchange", capture);
}
