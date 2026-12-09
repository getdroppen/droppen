import type { ComponentProps } from "react";
import { useTranslation } from "react-i18next";
import { LazyChunk } from "@/components/lazy-boundary";
import { Spinner } from "@/components/ui/spinner";

type CloudPluginFrameProps = ComponentProps<(typeof import("./cloud-frame"))["CloudPluginFrame"]>;

const defaultLoad = () => import("./cloud-frame").then((m) => ({ default: m.CloudPluginFrame }));

/**
 * Retryable lazy wrapper for `CloudPluginFrame` (`plugins/cloud-frame.tsx`).
 *
 * Keeps cloud plugin iframe machinery out of the local boot bundle while
 * recovering cleanly from transient chunk load failures.
 */
export function LazyCloudPluginFrame({
  load = defaultLoad,
  ...props
}: CloudPluginFrameProps & {
  /** @internal Test hook to inject a custom chunk loader. */
  load?: typeof defaultLoad;
}) {
  const { t } = useTranslation();
  return <LazyChunk load={load} fallback={<Spinner className="flex-1" />} errorLabel={t("failed to load plugin")} props={props} />;
}
