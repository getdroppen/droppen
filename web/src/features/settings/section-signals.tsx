import { useTranslation } from "react-i18next";
import type { TabSignal } from "./agents/agents-tabs";

/** Explicit status signals: red "cannot run" and/or amber "need you" when present. */
export function SectionSignals({ signal }: { signal: TabSignal }) {
  const { t } = useTranslation();
  if (signal.danger === 0 && signal.warn === 0) return null;
  return (
    <div data-section-signals="" className="flex flex-wrap items-center gap-x-3 gap-y-1">
      {signal.danger > 0 && (
        <span
          data-signal="failed"
          className="inline-flex items-center gap-1.5 font-mono text-2xs tabular-nums text-danger"
        >
          <span aria-hidden="true" className="size-[7px] shrink-0 bg-danger" />
          {t("{{n}} cannot run", { n: signal.danger })}
        </span>
      )}
      {signal.warn > 0 && (
        <span
          data-signal="warn"
          className="inline-flex items-center gap-1.5 font-mono text-2xs tabular-nums text-warn-fg"
        >
          <span aria-hidden="true" className="size-[7px] shrink-0 bg-warn" />
          {signal.warn === 1 ? t("1 needs you") : t("{{n}} need you", { n: signal.warn })}
        </span>
      )}
    </div>
  );
}
