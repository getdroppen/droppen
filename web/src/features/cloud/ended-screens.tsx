import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { CloudAccount } from "@/lib/hub/account";
import { SIGN_IN_PATH } from "@/features/landing/route";
import { ClearFailures } from "./auth-screen";
import { signOut } from "./sign-out";
import { Centered, Panel, primary, quiet } from "./ui";

/*
 * What `cloud-app.tsx` shows once this device is out of its account: removed
 * from it, the account itself deleted, or refused by the hub on its word
 * alone (the keys stay then) — one still waiting to be added among those.
 */

/** A page that says one thing about this device or its account, and the way on. */
export function StatusScreen({
  title,
  children,
  primaryLabel,
  onPrimary,
  secondary,
}: {
  title: string;
  children: ReactNode;
  primaryLabel: string;
  onPrimary: () => void;
  secondary?: ReactNode;
}) {
  const action = (
    <button type="button" data-variant="primary" className={primary} onClick={onPrimary}>
      {primaryLabel}
    </button>
  );
  return (
    <Centered>
      <Panel title={title}>
        {children}
        {secondary ? (
          <div className="flex gap-2">
            {action}
            {secondary}
          </div>
        ) : (
          action
        )}
      </Panel>
    </Centered>
  );
}

/** The sign-in page. The session was cleared already if it was this page's (`ownsKeptSession`): one kept now is another sign-in's, and stays. */
export function goSignIn() {
  location.replace(SIGN_IN_PATH);
}

/** Exported so the screen can be previewed on its own. */
export function RemovedScreen({ failures }: { failures?: string[] }) {
  const { t } = useTranslation();
  return (
    <StatusScreen
      title={t("this device was removed from the account")}
      primaryLabel={t("sign in again")}
      onPrimary={goSignIn}
    >
      <p data-testid="device-removed" data-signal="removed" className="font-mono text-xs text-danger">
        {t("this device was removed from the account")}
      </p>
      <p className="text-xs leading-5 text-muted">
        {t("Its keys and its offline copies are gone from this browser. To use it again, sign in and add it as a new device from one that is still in the account.")}
      </p>
      <ClearFailures failures={failures} />
    </StatusScreen>
  );
}

/**
 * The hub says this device's account was deleted (from another device of it,
 * or by the hub's operator): this browser forgot its keys and copies for it.
 * Exported so the screen can be previewed on its own.
 */
export function AccountDeletedScreen({ failures }: { failures?: string[] }) {
  const { t } = useTranslation();
  return (
    <StatusScreen
      title={t("this account was deleted")}
      primaryLabel={t("sign in")}
      onPrimary={goSignIn}
    >
      <p data-testid="account-gone" data-signal="removed" className="font-mono text-xs text-danger">
        {t("this account was deleted")}
      </p>
      <p className="text-xs leading-5 text-muted">
        {t("It no longer exists at Droppen, so this browser forgot its keys and its offline copies. To use Droppen again, sign in to another account or make a new one.")}
      </p>
      <ClearFailures failures={failures} />
    </StatusScreen>
  );
}

/** Whether `account`'s device was never in its chain, as far as this browser can tell: it was still waiting to be added. */
const neverAdded = (account: CloudAccount | undefined) => !!account && (account.chain ? account.standing === "absent" : account.pinned === false);

/**
 * The hub refuses this device, but the chain this browser could check does
 * not show it removed (the hub's word alone): nothing is wiped. One that was
 * still waiting to be added is told what happened in its own words: the hub
 * signs those out when the account's password is set, changed or removed. Signing in
 * again with the password reads the chain, which decides. Its sign-out ends
 * `account`'s sign-in in this browser, as any sign-out does.
 * Exported so the screen can be previewed on its own.
 */
export function RefusedScreen({ reason, account }: { reason: "removed" | "denied"; account?: CloudAccount }) {
  const { t } = useTranslation();
  const waiting = neverAdded(account);
  return (
    <StatusScreen
      title={waiting ? t("this device was signed out") : reason === "removed" ? t("the hub says this device was removed") : t("the hub refuses this device")}
      primaryLabel={t("sign in again")}
      onPrimary={goSignIn}
      secondary={
        <button type="button" data-testid="refused-sign-out" className={quiet} onClick={() => void signOut(account)}>
          {t("sign out")}
        </button>
      }
    >
      <p data-testid="device-refused" data-signal="failed" className="font-mono text-xs text-danger">
        {waiting ? t("signed out before it was added to the account") : reason === "removed" ? t("refused: removed, says the hub") : t("refused: no session for this device")}
      </p>
      <p data-testid="refused-why" className="text-xs leading-5 text-muted">
        {waiting
          ? t("This happens when the account's password is set, changed or removed on another device, when that device turns this one away, or when this one waited too long. Nothing is lost. Sign in again here, with the new password if there is one, then add this device from the other one.")
          : t("The account's device chain, as this browser could check it, does not show this device removed, so its keys stay here. Sign in again: the chain is read then, and decides. If it is removed there, its keys are wiped; if the hub keeps refusing it anyway, add it again from another device.")}
      </p>
    </StatusScreen>
  );
}
