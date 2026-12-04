import { Component, lazy, Suspense, useState, type ComponentProps, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Spinner } from "@/components/ui/spinner";

type CloudPluginFrameProps = ComponentProps<(typeof import("./cloud-frame"))["CloudPluginFrame"]>;

const defaultLoad = () => import("./cloud-frame").then((m) => ({ default: m.CloudPluginFrame }));

/**
 * Retryable lazy wrapper for `CloudPluginFrame` (`plugins/cloud-frame.tsx`).
 *
 * Keeps cloud plugin iframe machinery out of the local boot bundle while
 * recovering cleanly from transient chunk load failures: a rejected `React.lazy`
 * remembers its failure, so retrying creates a fresh `lazy` instance instead of
 * requiring a full page reload.
 */
export function LazyCloudPluginFrame({
  load = defaultLoad,
  ...props
}: CloudPluginFrameProps & {
  /** @internal Test hook to inject a custom chunk loader. */
  load?: typeof defaultLoad;
}) {
  const [attempt, setAttempt] = useState(0);
  const [Frame, setFrame] = useState(() => lazy(load));
  return (
    <FrameLoadBoundary
      key={attempt}
      onRetry={() => {
        setFrame(() => lazy(load));
        setAttempt((n) => n + 1);
      }}
    >
      <Suspense fallback={<Spinner className="flex-1" />}>
        <Frame {...props} />
      </Suspense>
    </FrameLoadBoundary>
  );
}

class FrameLoadBoundary extends Component<{ children: ReactNode; onRetry: () => void }, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError(): { failed: boolean } {
    return { failed: true };
  }

  render() {
    if (!this.state.failed) return this.props.children;
    return <FrameLoadError onRetry={this.props.onRetry} />;
  }
}

function FrameLoadError({ onRetry }: { onRetry: () => void }) {
  const { t } = useTranslation();
  const button = "rounded border border-border px-2 py-0.5 hover:bg-hover";
  return (
    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 font-mono text-xs text-muted">
      <span>{t("failed to load plugin")}</span>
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
