import type { ReactNode } from "react";
import { XIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";

export type NoticeSignal = "offline" | "failed" | "warn";

const SIGNAL_CLASS = {
  warn: "text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)]",
  danger: "text-danger shadow-[inset_2px_0_0_var(--color-danger)]",
} as const;

/**
 * A line over a composer that something is in the way, with its state edge:
 * red for what stops the send, amber for what it should know (`local`: the
 * local login is signed out).
 *
 * Shared by the surfaces that start a conversation — the new-session view and
 * the instant-chat home — so their warnings read the same.
 */
export function Notice({
  signal,
  local = false,
  "data-no-accounts": noAccounts,
  children,
}: {
  signal: NoticeSignal;
  local?: boolean;
  "data-no-accounts"?: string;
  children: ReactNode;
}) {
  return (
    <div
      data-signal={signal}
      data-local-signed-out={local ? "" : undefined}
      data-no-accounts={noAccounts}
      className={cn(
        "mb-1.5 px-2.5 py-1 font-mono text-2xs whitespace-pre-wrap",
        signal === "warn" ? SIGNAL_CLASS.warn : SIGNAL_CLASS.danger,
      )}
    >
      {children}
    </div>
  );
}

/**
 * Dismissible panel-header notice bar sharing [`Notice`]'s [`NoticeSignal`]
 * union and signal tokens (amber for warnings such as archive cleanup side
 * effects, red for failures/offline).
 */
export function NoticeBar({
  signal,
  message,
  copyValue,
  role,
  onDismiss,
}: {
  signal: NoticeSignal;
  message: string;
  copyValue?: string;
  role?: "status" | "alert";
  onDismiss: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div
      role={role}
      data-signal={signal}
      data-audit-row="notice-bar"
      className={cn(
        "flex shrink-0 items-start gap-1.5 border-b border-border px-2.5 py-1 font-mono text-2xs",
        signal === "warn" ? SIGNAL_CLASS.warn : SIGNAL_CLASS.danger,
      )}
    >
      <span className="min-w-0 flex-1 break-words">
        {message}
        {copyValue && (
          <span data-copy-fallback="" className="mt-0.5 block break-all text-fg select-all">
            {copyValue}
          </span>
        )}
      </span>
      <button
        type="button"
        aria-label={t("dismiss")}
        onClick={onDismiss}
        data-signal={signal}
        className={cn(
          "flex size-4 shrink-0 items-center justify-center",
          signal === "warn" ? "hover:bg-warn/15" : "hover:bg-danger/15",
        )}
      >
        <XIcon className="size-3" />
      </button>
    </div>
  );
}
