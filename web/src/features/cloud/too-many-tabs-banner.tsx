/*
 * Banner shown when the hub refuses this tab's WebSocket with
 * `error { code: "too_many_connections" }` (followed by close 4429).
 *
 * Existing connections stay open while new ones are refused, so this page
 * keeps retrying on its normal backoff and reconnects on its own once another
 * tab (or Droppen on another device) is closed. Never hardcodes a limit count:
 * the limit is configured on the hub and may be per-device or per-account.
 */
import { useTranslation } from "react-i18next";
import { WarningIcon } from "@phosphor-icons/react";
import { Button } from "@/components/ui/button";
import type { HubLink } from "@/lib/hub/link";
import { useHubTooManyConnections } from "./context";

/** Pure banner view, testable without a live HubLink. */
export function TooManyConnectionsNotice({ onRetry }: { onRetry?: () => void }) {
  const { t } = useTranslation();
  return (
    <div
      role="alert"
      data-testid="too-many-connections-banner"
      data-signal="warn"
      className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-border bg-warn/7 px-4 py-2 shadow-[inset_2px_0_0_var(--color-warn)]"
    >
      <span className="flex min-w-[min(100%,14rem)] flex-1 items-start gap-2.5">
        <WarningIcon aria-hidden="true" className="mt-0.5 size-3.5 shrink-0 text-warn-fg" />
        <span className="min-w-0 flex-1 text-xs leading-5 text-fg">
          {t("Too many Droppen pages are open. Close another tab (or Droppen on another device) and this page will reconnect on its own.")}
        </span>
      </span>
      {onRetry && (
        <Button size="sm" variant="secondary" data-testid="too-many-connections-retry" onClick={onRetry}>
          {t("retry")}
        </Button>
      )}
    </div>
  );
}

/** Live banner wired to `link`: appears on `too_many_connections` and clears automatically on reconnect. */
export function TooManyConnectionsBanner({ link }: { link: HubLink }) {
  const tooMany = useHubTooManyConnections(link);
  if (!tooMany) return null;
  return <TooManyConnectionsNotice onRetry={() => link.wake()} />;
}
