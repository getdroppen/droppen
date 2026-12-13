import { ArrowsClockwiseIcon } from "@phosphor-icons/react";
import {
  Component,
  createContext,
  lazy,
  Suspense,
  useContext,
  useEffect,
  useState,
  type ComponentType,
  type ReactNode,
} from "react";
import { useTranslation } from "react-i18next";
import {
  canAutoNavigateOnStale,
  classifyChunkLoadError,
  currentBuildId,
  currentTargetHref,
  failedStylesheetHref,
  recordStaleAutoNavigation,
  type ChunkFailureKind,
} from "@/lib/stale-chunk";
import { clearRecentDirtyUnmounts, hasUnsavedState } from "@/lib/unsaved-state";

export { failedStylesheetHref };

export type LazyViewScope = "route" | "pane";

const LazyViewScopeContext = createContext<LazyViewScope>("route");

/**
 * Mark a subtree as a split-pane or embedded-screen view (`"pane"`) so stale
 * lazy views rendered inside it show the update card instead of navigating the
 * whole tab.
 */
export function LazyViewScopeProvider({ scope, children }: { scope: LazyViewScope; children: ReactNode }) {
  return <LazyViewScopeContext.Provider value={scope}>{children}</LazyViewScopeContext.Provider>;
}

const failedCssByLoader = new WeakMap<() => Promise<unknown>, Set<string>>();
const inFlightCss = new Map<string, Promise<void>>();
const chunkLoadFailures = new WeakSet<object>();

function tagChunkLoadFailure(error: unknown): Error {
  const err = error instanceof Error ? error : new Error(String(error));
  chunkLoadFailures.add(err);
  return err;
}

function isChunkLoadFailure(error: unknown): boolean {
  return typeof error === "object" && error !== null && chunkLoadFailures.has(error);
}

function currentOrigin(): string | null {
  if (typeof location === "undefined") return null;
  return /^https?:$/.test(location.protocol) ? location.origin : null;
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
        try {
          await reloadStylesheet(href);
          pending.delete(href);
        } catch (error) {
          throw tagChunkLoadFailure(error);
        }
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
      throw tagChunkLoadFailure(error);
    }
  };
}

export interface LazyViewOptions {
  fallback?: ReactNode;
  /** Label shown when a non-stale network or server failure prevents loading. */
  errorLabel?: string;
  /**
   * Whether a stale chunk at top-level route scope may automatically navigate
   * via `location.assign(targetHref)` when no unsaved state is registered.
   * Defaults to `true`.
   */
  autoReload?: boolean;
  /** Override navigation in tests (defaults to `location.assign`). */
  navigate?: (href: string) => void;
  /** Override stale-chunk classifier in tests. */
  classifyError?: (error: unknown) => Promise<ChunkFailureKind>;
}

export type LazyViewComponent<P extends object> = ((props: P) => ReactNode) & {
  displayName?: string;
  preload: () => Promise<void>;
};

interface LazyViewLoader<P extends object> {
  getResolved: () => ComponentType<P> | null;
  loadFresh: () => Promise<{ default: ComponentType<P> }>;
  options?: LazyViewOptions;
}

function LazyViewHost<P extends object>({ loader, props }: { loader: LazyViewLoader<P>; props: P }) {
  const [attempt, setAttempt] = useState(0);
  const [Inner, setInner] = useState(() => lazy(loader.loadFresh));

  const Ready = loader.getResolved();
  if (Ready) return <Ready {...props} />;

  return (
    <ChunkLoadBoundary
      key={attempt}
      errorLabel={loader.options?.errorLabel}
      autoReload={loader.options?.autoReload ?? true}
      fallback={loader.options?.fallback ?? null}
      onlyChunkErrors
      navigate={loader.options?.navigate}
      classifyError={loader.options?.classifyError}
      onRetry={() => {
        setInner(() => lazy(loader.loadFresh));
        setAttempt((n) => n + 1);
      }}
    >
      <Suspense fallback={loader.options?.fallback ?? null}>
        <Inner {...props} />
      </Suspense>
    </ChunkLoadBoundary>
  );
}

/**
 * Unified lazy view boundary for routes, split panes, and cloud screens.
 *
 * Replaces bare `lazyRouteComponent` (which reloaded blindly via `sessionStorage`
 * and deadlocked WebKit on a second deploy) and top-level `React.lazy` (which
 * cached rejections forever). Supports hover `.preload()`, rebuilds its
 * `React.lazy` loader on retry, recovers failed Vite CSS preloads, probes with
 * `cache: "no-store"` to separate stale deployments from offline/5xx errors,
 * and auto-navigates only on top-level routes with zero registered unsaved state.
 */
export function lazyView<
  TMod extends object,
  TKey extends keyof TMod = "default" & keyof TMod,
>(
  importer: () => Promise<TMod>,
  exportName?: TKey,
  options?: LazyViewOptions,
): LazyViewComponent<TMod[TKey] extends ComponentType<infer P> ? (P extends object ? P : Record<string, never>) : Record<string, never>> {
  type Props = TMod[TKey] extends ComponentType<infer P> ? (P extends object ? P : Record<string, never>) : Record<string, never>;
  const key = (exportName ?? ("default" as TKey));

  let resolved: ComponentType<Props> | null = null;
  let inFlight: Promise<{ default: ComponentType<Props> }> | null = null;

  const baseLoad = async (): Promise<{ default: ComponentType<Props> }> => {
    const mod = await importer();
    const Comp = mod[key] as ComponentType<Props> | undefined;
    if (!Comp) throw new Error(`Lazy view export "${String(key)}" is missing`);
    return { default: Comp };
  };
  const recoveredLoad = wrapLoadWithCssRecovery(baseLoad);

  const loadFresh = (): Promise<{ default: ComponentType<Props> }> => {
    if (resolved) return Promise.resolve({ default: resolved });
    if (inFlight) return inFlight;
    const pending = recoveredLoad()
      .then((mod) => {
        resolved = mod.default;
        clearRecentDirtyUnmounts();
        return mod;
      })
      .finally(() => {
        if (inFlight === pending) inFlight = null;
      });
    inFlight = pending;
    return pending;
  };

  const loader: LazyViewLoader<Props> = {
    getResolved: () => resolved,
    loadFresh,
    options,
  };

  const BoundView: LazyViewComponent<Props> = Object.assign(
    (props: Props) => <LazyViewHost loader={loader} props={props} />,
    {
      displayName: `LazyView(${String(key)})`,
      preload: (): Promise<void> => {
        if (resolved) return Promise.resolve();
        // Hover preload only warms the module; failures never navigate or stick.
        return loadFresh().then(
          () => undefined,
          () => undefined,
        );
      },
    },
  );

  return BoundView;
}

/**
 * Retryable `React.lazy` wrapper with stale-chunk awareness, CSS preload
 * recovery, and an error boundary for sub-pane or embedded chunks (never
 * triggers automatic whole-page navigation).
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
      autoReload={false}
      fallback={fallback}
      onlyChunkErrors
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
 * failures stay isolated with stale-chunk detection and recovery controls.
 */
export function LazyBoundary({
  children,
  fallback = null,
  errorLabel,
}: {
  children: ReactNode;
  fallback?: ReactNode;
  errorLabel?: string;
}) {
  const [attempt, setAttempt] = useState(0);
  return (
    <ChunkLoadBoundary
      key={attempt}
      errorLabel={errorLabel}
      autoReload={false}
      fallback={fallback}
      onlyChunkErrors={false}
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

interface ChunkLoadBoundaryProps {
  children: ReactNode;
  errorLabel?: string;
  autoReload: boolean;
  fallback: ReactNode;
  onlyChunkErrors: boolean;
  navigate?: (href: string) => void;
  classifyError?: (error: unknown) => Promise<ChunkFailureKind>;
  onRetry: (error: unknown) => void;
}

interface ChunkLoadBoundaryState {
  failed: boolean;
  error: unknown;
}

class ChunkLoadBoundary extends Component<ChunkLoadBoundaryProps, ChunkLoadBoundaryState> {
  override state: ChunkLoadBoundaryState = { failed: false, error: null };

  static getDerivedStateFromError(error: unknown): ChunkLoadBoundaryState {
    return { failed: true, error };
  }

  override render() {
    if (!this.state.failed) return this.props.children;
    // Non-chunk render errors belong to RoutedViewBoundary / PaneErrorBoundary / AppErrorBoundary.
    if (this.props.onlyChunkErrors && !isChunkLoadFailure(this.state.error)) {
      throw this.state.error;
    }
    return (
      <ChunkLoadFailureView
        error={this.state.error}
        errorLabel={this.props.errorLabel}
        autoReload={this.props.autoReload}
        fallback={this.props.fallback}
        navigate={this.props.navigate}
        classifyError={this.props.classifyError}
        onRetry={() => this.props.onRetry(this.state.error)}
      />
    );
  }
}

function defaultNavigate(href: string): void {
  location.assign(href);
}

function ChunkLoadFailureView({
  error,
  errorLabel,
  autoReload,
  fallback,
  navigate = defaultNavigate,
  classifyError = classifyChunkLoadError,
  onRetry,
}: {
  error: unknown;
  errorLabel?: string;
  autoReload: boolean;
  fallback: ReactNode;
  navigate?: (href: string) => void;
  classifyError?: (error: unknown) => Promise<ChunkFailureKind>;
  onRetry: () => void;
}) {
  const scope = useContext(LazyViewScopeContext);
  const [phase, setPhase] = useState<"probing" | "stale" | "network" | "navigating">("probing");

  useEffect(() => {
    let cancelled = false;
    void classifyError(error).then((kind) => {
      if (cancelled) return;
      if (kind === "stale") {
        if (autoReload && scope === "route" && !hasUnsavedState({ includeRecentUnmount: true })) {
          const build = currentBuildId();
          const target = currentTargetHref();
          if (canAutoNavigateOnStale(build, target) && recordStaleAutoNavigation(build, target)) {
            setPhase("navigating");
            navigate(typeof location !== "undefined" ? location.href : target);
            return;
          }
        }
        setPhase("stale");
        return;
      }
      setPhase("network");
    });
    return () => {
      cancelled = true;
    };
  }, [error, autoReload, scope, navigate, classifyError]);

  if (phase === "probing" || phase === "navigating") {
    return fallback ? <>{fallback}</> : <div className="flex min-h-0 flex-1" />;
  }
  if (phase === "stale") {
    return <StaleViewCard onReload={() => location.reload()} />;
  }
  return <ChunkErrorCard label={errorLabel} onRetry={onRetry} onReload={() => location.reload()} />;
}

/** Card shown when a lazy view chunk is stale and the page has unsaved state (or is in a split pane / reload-loop guarded). */
export function StaleViewCard({ onReload }: { onReload: () => void }) {
  const { t } = useTranslation();
  return (
    <div
      role="status"
      data-stale-chunk=""
      className="flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center p-4"
    >
      <div
        data-signal="warn"
        className="flex w-full max-w-md flex-col gap-3 border border-border border-l-2 border-l-warn bg-panel p-4 text-left"
      >
        <div className="flex items-center gap-2">
          <ArrowsClockwiseIcon aria-hidden="true" className="size-3.5 shrink-0 text-warn-fg" />
          <span className="font-mono text-xs font-medium text-fg">{t("App updated")}</span>
        </div>
        <p className="text-xs leading-5 text-muted">
          {t("A newer version of Droppen is ready. Reload the page to open this view.")}
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            data-variant="primary"
            onClick={onReload}
            className="inline-flex h-7 items-center justify-center bg-fg px-3 text-xs font-medium text-bg hover:bg-fg/85"
          >
            {t("Reload to open")}
          </button>
        </div>
      </div>
    </div>
  );
}

/** Card shown when a lazy view fails due to an offline link or server error (retryable). */
export function ChunkErrorCard({
  label,
  onRetry,
  onReload,
}: {
  label?: string;
  onRetry: () => void;
  onReload: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div
      role="alert"
      data-chunk-error=""
      className="flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center p-4"
    >
      <div
        data-signal="failed"
        className="flex w-full max-w-md flex-col gap-3 border border-border border-l-2 border-l-danger bg-panel p-4 text-left"
      >
        <div className="font-mono text-xs font-medium text-danger">{label ?? t("Failed to load view")}</div>
        <p className="text-xs leading-5 text-muted">
          {t("Check your connection and try again, or reload the page.")}
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            data-variant="primary"
            onClick={onRetry}
            className="inline-flex h-7 items-center justify-center bg-fg px-3 text-xs font-medium text-bg hover:bg-fg/85"
          >
            {t("retry")}
          </button>
          <button
            type="button"
            onClick={onReload}
            className="inline-flex h-7 items-center justify-center border border-border-strong bg-bg px-3 text-xs font-medium text-fg hover:bg-hover"
          >
            {t("reload")}
          </button>
        </div>
      </div>
    </div>
  );
}
