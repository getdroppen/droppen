/**
 * Stale-chunk detection and reload-loop protection for lazy-loaded views.
 *
 * When a dynamic `import()` fails on a long-lived page, the browser does not
 * directly say whether the network dropped or the server moved to a newer
 * build that removed the old hashed chunk. Probing with `cache: "no-store"`
 * separates the two:
 *
 * - **stale** (app updated): online, and probing the failed asset yields 404,
 *   200 `text/html` (SPA fallback), or the service worker's 502 integrity
 *   refusal **and** a `no-store` probe of `/` confirms the server is not
 *   already serving this page's current entry script — or (when the browser
 *   omits the asset URL, as WebKit does) probing `/` returns an HTML shell
 *   naming a different entry script hash or the service worker has already
 *   observed a frontend version drift.
 * - **network**: offline, fetch rejected, non-stale 5xx / transient error, or
 *   the server is already serving this page's current entry script (meaning
 *   the current build's own asset is missing or broken on the server).
 */

export type ChunkFailureKind = "stale" | "network";

const FAILED_CSS_RE = /^Unable to preload CSS for (.+)$/;
const ASSET_URL_RE = /(?:https?:\/\/[^\s'"`)]+)?(\/assets\/[^\s'"`)]+\.(?:m?js|css)(?:\?[^\s'"`)]*)?)/i;
const ENTRY_SCRIPT_RE =
  /<script\b[^>]*\btype=["']?module["']?[^>]*\bsrc=["']([^"']+)["']|<script\b[^>]*\bsrc=["']([^"']+)["'][^>]*\btype=["']?module["']?/gi;
const SW_INTEGRITY_MARKER = "its bytes are not the ones this build lists";

/** Session-storage key preventing repeated auto-navigation on the same build + target. */
export const STALE_NAV_STORAGE_KEY = "droppen.stale-view-nav";

let frontendVersionDrifted = false;
let lastAutoNavAttempt: { build: string; target: string } | null = null;

/** Mark that a newer service worker was observed for this page's origin. */
export function markFrontendVersionDrifted(): void {
  frontendVersionDrifted = true;
}

/** Whether the service worker has already observed a newer frontend build. */
export function isFrontendVersionDrifted(): boolean {
  return frontendVersionDrifted;
}

function currentOrigin(): string | null {
  if (typeof location === "undefined") return null;
  return /^https?:$/.test(location.protocol) ? location.origin : null;
}

/**
 * Extract the stylesheet href from a Vite CSS preload failure so retry can
 * replace the failed `<link>` instead of being skipped by Vite's `seen` map.
 */
export function failedStylesheetHref(error: unknown): string | null {
  if (!(error instanceof Error)) return null;
  const href = FAILED_CSS_RE.exec(error.message.trim())?.[1]?.trim();
  if (!href) return null;
  try {
    const origin = currentOrigin();
    const resolved = new URL(href, origin ?? "http://localhost/");
    if (origin !== null ? resolved.origin !== origin : resolved.origin !== "http://localhost") return null;
    if (!resolved.pathname.endsWith(".css")) return null;
    return href;
  } catch {
    return null;
  }
}

/**
 * Extract a same-origin `/assets/*` URL from a failed dynamic `import()` error,
 * or `null` when the browser omits the URL (for example WebKit's constant
 * `"Importing a module script failed."`).
 */
export function extractFailedAssetUrl(error: unknown): string | null {
  const cssHref = failedStylesheetHref(error);
  if (cssHref) return cssHref;
  const message = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  if (!message) return null;
  const match = ASSET_URL_RE.exec(message);
  if (!match) return null;
  const raw = match[0];
  try {
    const origin = currentOrigin();
    const resolved = new URL(raw, origin ?? "http://localhost/");
    if (origin !== null ? resolved.origin !== origin : resolved.origin !== "http://localhost") return null;
    if (!resolved.pathname.startsWith("/assets/")) return null;
    return `${resolved.pathname}${resolved.search}`;
  } catch {
    return null;
  }
}

/** Pathname of this page's module entry script (`/assets/index-*.js`), if present. */
export function currentEntryScriptSrc(doc: Document | undefined = typeof document !== "undefined" ? document : undefined): string | null {
  if (!doc) return null;
  const origin = currentOrigin() ?? "http://localhost/";
  for (const script of doc.querySelectorAll<HTMLScriptElement>('script[type="module"][src]')) {
    const attr = script.getAttribute("src");
    if (!attr) continue;
    try {
      const resolved = new URL(attr, origin);
      if (resolved.pathname.startsWith("/assets/") && resolved.pathname.endsWith(".js")) {
        return resolved.pathname;
      }
    } catch {
      continue;
    }
  }
  return null;
}

/** Parse the first `/assets/*.js` module entry script path from an HTML shell. */
export function extractEntryScriptFromHtml(html: string): string | null {
  ENTRY_SCRIPT_RE.lastIndex = 0;
  for (const match of html.matchAll(ENTRY_SCRIPT_RE)) {
    const src = match[1] ?? match[2];
    if (!src) continue;
    try {
      const resolved = new URL(src, "http://localhost/");
      if (resolved.pathname.startsWith("/assets/") && resolved.pathname.endsWith(".js")) {
        return resolved.pathname;
      }
    } catch {
      continue;
    }
  }
  return null;
}

function isHtmlContentType(res: Response): boolean {
  return /\btext\/html\b/i.test(res.headers.get("content-type") ?? "");
}

async function isSwIntegrityRefusal(res: Response): Promise<boolean> {
  if (res.status !== 502) return false;
  if (res.statusText === "Integrity check failed") return true;
  try {
    return (await res.text()).includes(SW_INTEGRITY_MARKER);
  } catch {
    return false;
  }
}

export interface ClassifyChunkDeps {
  fetchImpl?: typeof fetch;
  onLine?: () => boolean;
  doc?: Document;
}

/**
 * Probe the origin with `cache: "no-store"` to classify a chunk load failure
 * as either a stale build (`"stale"`) or a transient network/server error
 * (`"network"`).
 */
export async function classifyChunkLoadError(error: unknown, deps: ClassifyChunkDeps = {}): Promise<ChunkFailureKind> {
  const onLine = deps.onLine ?? (() => (typeof navigator === "undefined" ? true : navigator.onLine !== false));
  if (!onLine()) return "network";

  const fetchImpl = deps.fetchImpl ?? (typeof fetch === "function" ? fetch : undefined);
  if (!fetchImpl) return "network";

  const cssHref = failedStylesheetHref(error);
  const assetUrl = cssHref ? null : extractFailedAssetUrl(error);

  if (assetUrl) {
    try {
      const res = await fetchImpl(assetUrl, { cache: "no-store" });
      const assetLooksStale =
        res.status === 404 || (res.status === 200 && isHtmlContentType(res)) || (await isSwIntegrityRefusal(res));
      if (!assetLooksStale) return "network";

      // Confirm via a `no-store` shell probe that the server actually moved on
      // from this page's entry script. If the page is already on the server's
      // latest build, a missing or HTML-fallback chunk is a server fault rather
      // than a stale tab — offer Retry + Reload instead of auto-reloading again.
      const currentEntry = currentEntryScriptSrc(deps.doc);
      if (!currentEntry) return "stale";
      const shellRes = await fetchImpl("/", { cache: "no-store", headers: { accept: "text/html" } });
      if (!shellRes.ok) return "network";
      const serverEntry = extractEntryScriptFromHtml(await shellRes.text());
      if (serverEntry && serverEntry === currentEntry) return "network";
      return "stale";
    } catch {
      return "network";
    }
  }

  // WebKit omits the chunk URL from `import()` errors, and CSS preload errors
  // avoid issuing a second stylesheet fetch before the user clicks retry.
  // Probe the HTML shell with `cache: "no-store"` to compare the entry script
  // hash and verify online reachability.
  try {
    const res = await fetchImpl("/", { cache: "no-store", headers: { accept: "text/html" } });
    if (!res.ok) return "network";
    const html = await res.text();
    const currentEntry = currentEntryScriptSrc(deps.doc);
    const serverEntry = extractEntryScriptFromHtml(html);
    if (currentEntry && serverEntry && currentEntry !== serverEntry) return "stale";
    if (frontendVersionDrifted) return "stale";
    return "network";
  } catch {
    return "network";
  }
}

/** Identifier for the frontend build currently executing in this tab. */
export function currentBuildId(doc?: Document): string {
  return currentEntryScriptSrc(doc) ?? "unknown";
}

/** Origin-relative path + query + hash of the current target route. */
export function currentTargetHref(): string {
  if (typeof location === "undefined") return "/";
  return `${location.pathname}${location.search}${location.hash}`;
}

function defaultSessionStorage(): Storage | null {
  try {
    return typeof sessionStorage !== "undefined" ? sessionStorage : null;
  } catch {
    return null;
  }
}

/**
 * Whether an automatic navigation for `(build, target)` is permitted.
 *
 * Returns `false` if storage is unavailable (fail-safe: never risk a reload
 * loop without a persisted guard) or if this exact `(build, target)` already
 * triggered an automatic navigation once.
 */
export function canAutoNavigateOnStale(
  build: string,
  target: string,
  storage: Storage | null = defaultSessionStorage(),
): boolean {
  if (lastAutoNavAttempt && lastAutoNavAttempt.build === build && lastAutoNavAttempt.target === target) {
    return false;
  }
  if (!storage) return false;
  try {
    const raw = storage.getItem(STALE_NAV_STORAGE_KEY);
    if (!raw) return true;
    const parsed = JSON.parse(raw) as Partial<{ build: unknown; target: unknown }> | null;
    if (parsed && parsed.build === build && parsed.target === target) return false;
    return true;
  } catch {
    return false;
  }
}

/**
 * Persist the `(build, target)` guard before navigating. Returns `false` if
 * writing fails so the caller falls back to the update card instead of looping.
 */
export function recordStaleAutoNavigation(
  build: string,
  target: string,
  storage: Storage | null = defaultSessionStorage(),
): boolean {
  if (!storage) return false;
  try {
    storage.setItem(STALE_NAV_STORAGE_KEY, JSON.stringify({ build, target, at: Date.now() }));
    lastAutoNavAttempt = { build, target };
    return true;
  } catch {
    return false;
  }
}

/** Reset module-level drift and reload-loop state between unit tests. */
export function resetStaleChunkStateForTests(): void {
  frontendVersionDrifted = false;
  lastAutoNavAttempt = null;
}
