/*
 * What stands in the way of a session on the agent and login picked, above the
 * composer: no account yet, a login signed out, an agent that does not start.
 */
import { useTranslation } from "react-i18next";
import { MachineLink } from "@/app/machine-route";
import { Notice } from "@/components/notice";
import { LocalLoginHint } from "@/features/accounts/account-picker";
import { agentsSearch, agoKey } from "@/features/settings/agents/agents-tabs";
import { PROVIDER_NAME } from "@/lib/provider-name";
import type { SessionSource } from "./new-session-flow";
import type { FailingAgent } from "./use-agent-choices";

export function StartNotices({
  source,
  noAccounts,
  localSignedOut,
  others,
  failing,
}: {
  source: SessionSource;
  noAccounts: boolean;
  localSignedOut: boolean;
  /** There is another account to pick instead. */
  others: boolean;
  failing: FailingAgent | null;
}) {
  const { t } = useTranslation();
  return (
    <>
      {noAccounts && source !== "acp" && (
        <Notice signal="warn" data-no-accounts={source}>
          {t("No {{provider}} accounts added yet — add an account (including local login) to start sessions.", {
            provider: PROVIDER_NAME[source],
          })}
          {" · "}
          <MachineLink to="/settings" search={agentsSearch(source)} className="underline hover:text-fg">
            {t("Settings")}
          </MachineLink>
        </Notice>
      )}
      {localSignedOut && source !== "acp" && (
        <Notice signal="warn" local>
          <LocalLoginHint provider={source} />
          {others && (
            <>
              {" — "}
              {t("or pick an account below")}
            </>
          )}
        </Notice>
      )}
      {failing && (
        <Notice signal="failed">
          <span data-acp-failing={failing.id}>
            {t("{{name}} cannot start: {{why}} (checked {{ago}})", {
              name: failing.name,
              why: failing.why,
              ago: t(agoKey(failing.checkedAt).key, { n: agoKey(failing.checkedAt).n }),
            })}
          </span>
          {" · "}
          <MachineLink to="/settings" search={agentsSearch("acp", failing.id)} className="underline hover:text-fg">
            {t("agents & accounts")}
          </MachineLink>
        </Notice>
      )}
    </>
  );
}
