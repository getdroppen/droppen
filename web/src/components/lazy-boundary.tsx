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
const failedModulePreloadsByLoader = new WeakMap<() => Promise<unknown>, Set<string>>();
const allFailedModulePreloads = new Set<string>();
const inFlightCss = new Map<string, Promise<void>>();
const chunkLoadFailures = new WeakSet<object>();
const MODULE_PRELOAD_REFRESH_TIMEOUT_MS = 1500;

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

function currentModulePreloadHrefs(): Set<string> {
  const out = new Set<string>();
  if (typeof document === "undefined" || !document.head) return out;
  const origin = currentOrigin();
  for (const link of document.head.querySelectorAll<HTMLLinkElement>('link[rel="modulepreload"]')) {
    const href = link.href || link.getAttribute("href");
    if (!href) continue;
    try {
      const url = new URL(href, origin ?? "http://localhost/");
      if (origin && url.origin !== origin) continue;
      if (!url.pathname.startsWith("/assets/")) continue;
      out.add(url.href);
    } catch {
      // ignore malformed href
    }
  }
  return out;
}

async function reloadModulePreloads(
  hrefs: Iterable<string>,
  timeoutMs: number = MODULE_PRELOAD_REFRESH_TIMEOUT_MS,
): Promise<void> {
  if (typeof fetch !== "function") return;
  const list = [...hrefs];
  if (list.length === 0) return;
  // WebKit caches a failed `<link rel="modulepreload">` in its cross-document
  // MemoryCache so both dynamic `import()` retries and `location.reload()` keep
  // failing until a `cache: "reload"` fetch repopulates the entry. Bounded by
  // `timeoutMs` so a stalled connection never hangs Retry or Reload.
  await Promise.race([
    Promise.allSettled(list.map((href) => fetch(href, { cache: "reload" }))),
    new Promise<void>((resolve) => setTimeout(resolve, timeoutMs)),
  ]);
}

async function reloadAfterNetworkFailure(): Promise<void> {
  if (allFailedModulePreloads.size > 0) {
    await reloadModulePreloads(allFailedModulePreloads);
  }
  location.reload();
}

function wrapLoadWithCssRecovery<P extends object>(
  load: () => Promise<{ default: ComponentType<P> }>,
  { refreshPreloads = false }: { refreshPreloads?: boolean } = {},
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
    const failedPreloads = failedModulePreloadsByLoader.get(load);
    // Only refresh failed modulepreloads on an explicit user Retry from the
    // network error card (never on automatic preload -> render, and stale cards
    // expose no Retry button).
    if (refreshPreloads && failedPreloads && failedPreloads.size > 0) {
      await reloadModulePreloads(failedPreloads);
    }
    const beforePreloads = currentModulePreloadHrefs();
    try {
      const mod = await load();
      if (failedPreloads) {
        for (const href of failedPreloads) allFailedModulePreloads.delete(href);
        failedModulePreloadsByLoader.delete(load);
      }
      return mod;
    } catch (error) {
      const href = failedStylesheetHref(error);
      if (href) {
        let set = failedCssByLoader.get(load);
        if (!set) {
          set = new Set();
          failedCssByLoader.set(load, set);
        }
        set.add(href);
      } else {
        const set = failedModulePreloadsByLoader.get(load) ?? new Set<string>();
        for (const nextHref of currentModulePreloadHrefs()) {
          if (!beforePreloads.has(nextHref)) {
            set.add(nextHref);
            allFailedModulePreloads.add(nextHref);
          }
        }
        if (set.size > 0) {
          failedModulePreloadsByLoader.set(load, set);
        }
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
  loadFresh: (options?: { refreshPreloads?: boolean }) => Promise<{ default: ComponentType<P> }>;
  options?: LazyViewOptions;
}

function LazyViewHost<P extends object>({ loader, props }: { loader: LazyViewLoader<P>; props: P }) {
  // Latch the render path on mount so resolving a lazy chunk never swaps the
  // tree root from `<ChunkLoadBoundary>` to `<Ready>` on a later re-render
  // (which would unmount and remount the view and drop local state).
  const [InitialReady] = useState(() => loader.getResolved());
  const [attempt, setAttempt] = useState(0);
  const [Inner, setInner] = useState(() => (InitialReady ? null : lazy(() => loader.loadFresh())));

  if (InitialReady) return <InitialReady {...props} />;
  const LazyInner = Inner!;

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
        setInner(() => lazy(() => loader.loadFresh({ refreshPreloads: true })));
        setAttempt((n) => n + 1);
      }}
    >
      <Suspense fallback={loader.options?.fallback ?? null}>
        <LazyInner {...props} />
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
  const retryLoad = wrapLoadWithCssRecovery(baseLoad, { refreshPreloads: true });

  const loadFresh = ({ refreshPreloads = false }: { refreshPreloads?: boolean } = {}): Promise<{
    default: ComponentType<Props>;
  }> => {
    if (resolved) return Promise.resolve({ default: resolved });
    if (inFlight) return inFlight;
    const pending = (refreshPreloads ? retryLoad() : recoveredLoad())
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
      onlyChunkErrors={false}
      onRetry={() => {
        setInner(() => lazy(wrapLoadWithCssRecovery(load, { refreshPreloads: true })));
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
 * Local error boundary for screens mounted outside the main router (such as
 * `CloudApp` screens) so non-chunk render errors stay isolated in a retryable
 * card instead of crashing the whole app to `AppErrorBoundary`.
 */
export class ScreenErrorBoundary extends Component<
  { resetKey: unknown; errorLabel?: string; children: ReactNode },
  { failed: boolean; key: unknown; seen: boolean }
> {
  override state = { failed: false, key: undefined as unknown, seen: false };

  static getDerivedStateFromError(): { failed: boolean } {
    return { failed: true };
  }

  static getDerivedStateFromProps(
    props: { resetKey: unknown },
    state: { failed: boolean; key: unknown; seen: boolean },
  ) {
    if (state.seen && Object.is(state.key, props.resetKey)) return null;
    return { failed: false, key: props.resetKey, seen: true };
  }

  override render() {
    if (!this.state.failed) return this.props.children;
    return (
      <ChunkErrorCard
        kind="render"
        label={this.props.errorLabel}
        onRetry={() => this.setState({ failed: false })}
        onReload={() => location.reload()}
      />
    );
  }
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
    if (!isChunkLoadFailure(this.state.error)) {
      // Non-chunk render errors in route/pane views bubble to RoutedViewBoundary / PaneErrorBoundary / ScreenErrorBoundary.
      if (this.props.onlyChunkErrors) throw this.state.error;
      // Embedded LazyChunk boundaries (terminals, plugin frames) contain render errors locally without probing the network.
      return (
        <ChunkErrorCard
          kind="render"
          label={this.props.errorLabel}
          onRetry={() => this.props.onRetry(this.state.error)}
          onReload={() => location.reload()}
        />
      );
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

function sameDocumentUrl(href: string): boolean {
  if (typeof location === "undefined") return false;
  try {
    return new URL(href, location.href).href === location.href;
  } catch {
    return href === location.href;
  }
}

function defaultNavigate(href: string): void {
  if (typeof location === "undefined") return;
  // Assigning the current URL when it carries a `#fragment` is a same-document
  // anchor scroll per the HTML spec and never fetches the updated document;
  // force a full reload whenever already at the target URL.
  if (sameDocumentUrl(href)) {
    location.reload();
    return;
  }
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
  return <ChunkErrorCard label={errorLabel} onRetry={onRetry} onReload={() => void reloadAfterNetworkFailure()} />;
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
        className="relative flex w-full max-w-md flex-col gap-3 overflow-hidden rounded-md border border-border-card bg-card p-4 text-left shadow-card"
      >
        <span aria-hidden="true" className="pointer-events-none absolute inset-y-1.5 left-0 w-0.5 bg-warn" />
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
            className="inline-flex h-7 items-center justify-center rounded-sm bg-fg px-3 text-xs font-medium text-bg hover:bg-fg/85"
          >
            {t("Reload to open")}
          </button>
        </div>
      </div>
    </div>
  );
}

/** Card shown when a lazy view fails due to an offline/server error or an isolated render error (retryable). */
export function ChunkErrorCard({
  kind = "network",
  label,
  onRetry,
  onReload,
}: {
  kind?: "network" | "render";
  label?: string;
  onRetry: () => void;
  onReload: () => void;
}) {
  const { t } = useTranslation();
  const title = label ?? (kind === "render" ? t("This view ran into an error") : t("Failed to load view"));
  const body =
    kind === "render"
      ? t("Something went wrong while rendering this view. Try again, or reload the page.")
      : t("Check your connection and try again, or reload the page.");
  return (
    <div
      role="alert"
      data-chunk-error=""
      data-render-error={kind === "render" ? "" : undefined}
      className="flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center p-4"
    >
      <div
        data-signal="failed"
        className="relative flex w-full max-w-md flex-col gap-3 overflow-hidden rounded-md border border-border-card bg-card p-4 text-left shadow-card"
      >
        <span aria-hidden="true" className="pointer-events-none absolute inset-y-1.5 left-0 w-0.5 bg-danger" />
        <div className="font-mono text-xs font-medium text-danger">{title}</div>
        <p className="text-xs leading-5 text-muted">{body}</p>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            data-variant="primary"
            onClick={onRetry}
            className="inline-flex h-7 items-center justify-center rounded-sm bg-fg px-3 text-xs font-medium text-bg hover:bg-fg/85"
          >
            {t("retry")}
          </button>
          <button
            type="button"
            onClick={onReload}
            className="inline-flex h-7 items-center justify-center rounded-sm border border-border-strong bg-bg px-3 text-xs font-medium text-fg hover:bg-hover"
          >
            {t("reload")}
          </button>
        </div>
      </div>
    </div>
  );
}
