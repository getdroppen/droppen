/**
 * The one message the service worker posts to the page: a request to navigate
 * inside the running SPA when a notification is tapped.
 *
 * The URL is attacker-influenceable in principle — it originates in a push
 * payload — so only a same-origin, absolute *path* is ever handed to the router.
 * Anything else (an absolute URL to another origin, a `javascript:` URI, a
 * scheme-relative `//host`, or a non-string) yields `null` and is ignored.
 */
export function internalNavPath(data: unknown): string | null {
  if (typeof data !== "object" || data === null) return null;
  const message = data as Record<string, unknown>;
  const url = message["url"];
  if (message["type"] !== "nav" || typeof url !== "string") return null;
  // A leading single slash is a same-origin path; "//host" is scheme-relative
  // and would leave the origin, so it must be rejected — and so must what a
  // URL parser reads as one: "/\host", or a tab or line break the parser drops.
  if (!url.startsWith("/") || url.startsWith("//") || /[\\\u0000-\u001f\u007f]/.test(url)) return null;
  return sameOriginPath(url) ? url : null;
}

/** Whether `path`, resolved as a browser would against this origin, stays on it (the service worker's rule for `openWindow`, `public/sw.js`). */
function sameOriginPath(path: string): boolean {
  const base = "https://droppen.invalid";
  try {
    return new URL(path, base).origin === base;
  } catch {
    return false;
  }
}

/**
 * The window event {@link followNotification} raises with the address a
 * tapped notification led to. Routing to the page already on screen changes
 * nothing, so a session view listens for this to know the reader came back.
 */
export const ARRIVE_EVENT = "rh:arrive";

/**
 * Go where the service worker's message says a tapped notification points,
 * inside the running app; any other message does nothing. It goes to the
 * router as an `href`: a whole address, with its query and fragment.
 */
export function followNotification(router: { navigate: (options: { href: string }) => unknown }, data: unknown): void {
  const href = internalNavPath(data);
  if (href === null) return;
  void router.navigate({ href });
  // The reader is arriving at that page — which may be the one already on
  // screen, where navigating changes nothing (see `useReportSeen`).
  window.dispatchEvent(new CustomEvent(ARRIVE_EVENT, { detail: href }));
}

/** Whether an arrival event's path is this session's own page. */
export function arrivesAt(path: unknown, source: string, id: string): boolean {
  if (typeof path !== "string") return false;
  const bare = path.split(/[?#]/, 1)[0]!.replace(/\/+$/, "");
  return bare === `/sessions/${source}/${id}`;
}
