/*
 * The line over the composer after a message whose turn failed: the error, and
 * for one that failed on the login, the way to go on with another account.
 */
import { useTranslation } from "react-i18next";
import { MachineLink } from "@/app/machine-route";
import { ContinueOnAccountButton, type OpenSession } from "@/features/sessions/continue-on-account";
import { agentsSearch } from "@/features/settings/agents/agents-tabs";

export function FailedMessage({
  id,
  error,
  onOpenSession,
  addAccount,
}: {
  id: string;
  error: string;
  /** Set where a stored account can take the session over. */
  onOpenSession: OpenSession | undefined;
  /** No account is stored yet: offer the way to add one. */
  addAccount: boolean;
}) {
  const { t } = useTranslation();
  return (
    <div
      data-signal="failed"
      className="border-t border-border px-4 py-1 font-mono text-2xs whitespace-pre-wrap text-danger shadow-[inset_2px_0_0_var(--color-danger)]"
      title="last message failed"
    >
      {t("send failed:")} {error}
      {onOpenSession && <ContinueOnAccountButton id={id} onOpenSession={onOpenSession} />}
      {addAccount && (
        <span data-add-account="">
          {" — "}
          {t("or add an account")}
          {" · "}
          <MachineLink to="/settings" search={agentsSearch("claude")} className="underline hover:text-fg">
            {t("Settings")}
          </MachineLink>
        </span>
      )}
    </div>
  );
}
