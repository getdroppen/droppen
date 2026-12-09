import { Component, lazy, Suspense, useState, type ComponentType, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

/**
 * Retryable `React.lazy` wrapper with an error boundary and reload fallback.
 *
 * A rejected `React.lazy` remembers its failure, so retrying creates a fresh
 * `lazy` instance instead of requiring a full page reload.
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
  const [Inner, setInner] = useState(() => lazy(load));
  return (
    <ChunkLoadBoundary
      key={attempt}
      errorLabel={errorLabel}
      onRetry={() => {
        setInner(() => lazy(load));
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
    <ChunkLoadBoundary key={attempt} errorLabel={errorLabel} onRetry={() => setAttempt((n) => n + 1)}>
      <Suspense fallback={fallback}>{children}</Suspense>
    </ChunkLoadBoundary>
  );
}

class ChunkLoadBoundary extends Component<{ children: ReactNode; errorLabel: string; onRetry: () => void }, { failed: boolean }> {
  override state = { failed: false };

  static getDerivedStateFromError(): { failed: boolean } {
    return { failed: true };
  }

  override render() {
    if (!this.state.failed) return this.props.children;
    return <ChunkLoadError label={this.props.errorLabel} onRetry={this.props.onRetry} />;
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
