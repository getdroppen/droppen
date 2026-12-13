import { Component, lazy, Suspense, useState, type ComponentType, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

const FAILED_CSS_RE = /^Unable to preload CSS for (.+)$/;
const failedCssByLoader = new WeakMap<() => Promise<unknown>, Set<string>>();
const inFlightCss = new Map<string, Promise<void>>();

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

function canonicalStylesheetKey(href: string): string {
  try {
    return new URL(href, currentOrigin() ?? "http://localhost/").href;
  } catch {
    return href;
  }
}

function sameStylesheetHref(link: HTMLLinkElement, href: string): boolean {
  const attr = link.getAttribute("href");
  if (attr === href || link.href === href) return true;
  if (!attr) return false;
  return canonicalStylesheetKey(attr) === canonicalStylesheetKey(href);
}

/**
 * Re-insert a stylesheet `<link>` whose initial preload failed.
 *
 * Vite's `__vitePreload` caches every attempted stylesheet URL in a private
 * `seen` map before the request completes, so a later `import()` skips the
 * stylesheet even after the network recovers. Removing the failed `<link>`
 * and appending a fresh one restores the stylesheet before the chunk loads.
 * Concurrent callers for the same href share one in-flight reload promise so
 * no caller detaches another's still-loading `<link>` (a detached link never
 * fires `load` or `error` in Chromium or WebKit).
 */
export function reloadStylesheet(href: string): Promise<void> {
  if (typeof document === "undefined" || !document.head) return Promise.resolve();
  const key = canonicalStylesheetKey(href);
  const active = inFlightCss.get(key);
  if (active) return active;

  // Always remove matching `<link>` elements before re-inserting: Chromium and
  // WebKit still attach a non-null empty `CSSStyleSheet` to a failed stylesheet
  // link, so checking `existing.sheet` would skip retrying it.
  for (const existing of document.head.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')) {
    if (!sameStylesheetHref(existing, href)) continue;
    existing.remove();
  }
  const link = document.createElement("link");
  link.rel = "stylesheet";
  link.crossOrigin = "";
  link.href = href;
  const cspNonceMeta = document.querySelector<HTMLMetaElement>("meta[property=csp-nonce]");
  const cspNonce = cspNonceMeta?.nonce || cspNonceMeta?.getAttribute("nonce");
  if (cspNonce) link.setAttribute("nonce", cspNonce);

  let settled = false;
  let pending!: Promise<void>;
  pending = new Promise<void>((resolve, reject) => {
    const settle = (fn: () => void) => {
      settled = true;
      if (inFlightCss.get(key) === pending) inFlightCss.delete(key);
      fn();
    };
    link.addEventListener("load", () => settle(resolve), { once: true });
    link.addEventListener("error", () => settle(() => reject(new Error(`Unable to preload CSS for ${href}`))), {
      once: true,
    });
    document.head.appendChild(link);
  });
  if (!settled) inFlightCss.set(key, pending);
  return pending;
}

function wrapLoadWithCssRecovery<P extends object>(
  load: () => Promise<{ default: ComponentType<P> }>,
): () => Promise<{ default: ComponentType<P> }> {
  return async () => {
    const pending = failedCssByLoader.get(load);
    if (pending && pending.size > 0) {
      for (const href of [...pending]) {
        await reloadStylesheet(href);
        pending.delete(href);
      }
    }
    try {
      return await load();
    } catch (error) {
      const href = failedStylesheetHref(error);
      if (href) {
        let set = failedCssByLoader.get(load);
        if (!set) {
          set = new Set();
          failedCssByLoader.set(load, set);
        }
        set.add(href);
      }
      throw error;
    }
  };
}

/**
 * Retryable `React.lazy` wrapper with an error boundary and reload fallback.
 *
 * A rejected `React.lazy` remembers its failure, so retrying creates a fresh
 * `lazy` instance instead of requiring a full page reload, and reloads any
 * stylesheet whose initial Vite preload failed.
 */
export function LazyChunk<P extends object>({
  load,
  fallback = null,
  errorLabel,
  props,
}: {
  load: () => Promise<{ default: ComponentType<P> }>;
  fallback?: ReactNode;
  errorLabel: string;
  props: P;
}) {
  const [attempt, setAttempt] = useState(0);
  const [Inner, setInner] = useState(() => lazy(wrapLoadWithCssRecovery(load)));
  return (
    <ChunkLoadBoundary
      key={attempt}
      errorLabel={errorLabel}
      onRetry={() => {
        setInner(() => lazy(wrapLoadWithCssRecovery(load)));
        setAttempt((n) => n + 1);
      }}
    >
      <Suspense fallback={fallback}>
        <Inner {...props} />
      </Suspense>
    </ChunkLoadBoundary>
  );
}

/**
 * Error boundary + `Suspense` wrapper for lazy-loaded screens so chunk load
 * failures stay isolated with retry and reload controls instead of bubbling to
 * the root app error boundary.
 */
export function LazyBoundary({
  children,
  fallback = null,
  errorLabel,
}: {
  children: ReactNode;
  fallback?: ReactNode;
  errorLabel: string;
}) {
  const [attempt, setAttempt] = useState(0);
  return (
    <ChunkLoadBoundary
      key={attempt}
      errorLabel={errorLabel}
      onRetry={(error) => {
        const href = failedStylesheetHref(error);
        if (href) void reloadStylesheet(href).catch(() => undefined);
        setAttempt((n) => n + 1);
      }}
    >
      <Suspense fallback={fallback}>{children}</Suspense>
    </ChunkLoadBoundary>
  );
}

class ChunkLoadBoundary extends Component<
  { children: ReactNode; errorLabel: string; onRetry: (error: unknown) => void },
  { failed: boolean; error: unknown }
> {
  override state: { failed: boolean; error: unknown } = { failed: false, error: null };

  static getDerivedStateFromError(error: unknown): { failed: boolean; error: unknown } {
    return { failed: true, error };
  }

  override render() {
    if (!this.state.failed) return this.props.children;
    return <ChunkLoadError label={this.props.errorLabel} onRetry={() => this.props.onRetry(this.state.error)} />;
  }
}

function ChunkLoadError({ label, onRetry }: { label: string; onRetry: () => void }) {
  const { t } = useTranslation();
  const button = "rounded border border-border px-2 py-0.5 hover:bg-hover";
  return (
    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 font-mono text-xs text-muted">
      <span>{label}</span>
      <div className="flex gap-2">
        <button type="button" className={button} onClick={onRetry}>
          {t("retry")}
        </button>
        <button type="button" className={button} onClick={() => location.reload()}>
          {t("reload")}
        </button>
      </div>
    </div>
  );
}
