/**
 * droppen.app's 「我的设备」 (docs/local-aggregator.md §3.7): the one page for
 * every device of the account, at `/devices` (`devices-route.ts`), reached
 * from the bar's 「设备」 and shown whenever no device is in view.
 *
 * One page, top to bottom (`devices.tsx`'s `DevicesPanel`): what the plan
 * uses (the transfer this period, the cloud storage, the devices and those
 * that run AI), this device's own settings (direct connections, the relay),
 * then every device the chain names — browsers, phones and the devices that
 * run AI — as one list, each with badges for what it is, whether it is up,
 * and its actions in a 「⋯」 menu; a device that runs AI also says how many of
 * its sessions need you, with the way into it. Removed devices are folded at
 * the bottom.
 *
 * Nothing here dials a device: everything is read off what the page already
 * follows of each (its info, its index and status copies). The page around
 * it — the account (by its e-mail), its alerts and notices
 * (`AccountNotices`: a key rotation due, the upgrade, …), the title's unread
 * count, the way back to the device the app last showed — is drawn here.
 */
import { type ReactNode, useEffect } from "react";
import { useTranslation } from "react-i18next";
import { ArrowLeftIcon, UserCircleIcon } from "@phosphor-icons/react";
import { cn } from "@/lib/cn";
import type { CloudAccount } from "@/lib/hub/account";
import type { HubLink } from "@/lib/hub/link";
import { useStore } from "@/lib/machines/store";
import { useDeviceSessions } from "@/features/machines/device-sessions";
import { unreadAcross } from "@/features/machines/needs-you";
import { UnreadSignals } from "@/features/machines/unread-signals";
import { askedPlace } from "./devices-route";
import { openAccount, removePasskeyThere } from "./devices-nav";
import { AccountAlerts } from "./account-alerts";
import { DevicesPanel, useAccountVersion } from "./devices";
import { hubShell, useShellMachines } from "@/features/machines/shells";
import { useMe } from "./plan";
import { SignOutChoice } from "./sign-out-dialog";
import { CloudPage, quiet } from "./ui";

export { AccountButton, DevicesButton, openAccount, openMyDevices, removePasskeyThere } from "./devices-nav";

export interface MyDevicesProps {
  account: CloudAccount;
  link: HubLink;
}

export function MyDevicesScreen({ account, link }: MyDevicesProps) {
  useAccountVersion(account);
  useAskedPlace();
  return (
    <MyDevicesFrame account={account} link={link}>
      <DevicesPanel account={account} link={link} />
    </MyDevicesFrame>
  );
}

/** A part of the page a way in asked for, brought into view. */
function useAskedPlace(): void {
  const asked = useStore(askedPlace);
  useEffect(() => {
    if (!asked) return;
    askedPlace.set(null);
    scrollTo(asked.anchor);
  }, [asked]);
}

/** Bring the element `id` into view once it is drawn (the relay picker draws once it has the relays). */
function scrollTo(id: string): void {
  const until = Date.now() + 2_000;
  const look = () => {
    const el = document.getElementById(id);
    if (el) el.scrollIntoView({ block: "center" });
    else if (Date.now() < until) requestAnimationFrame(look);
  };
  requestAnimationFrame(look);
}

/** The account as a person knows it: its e-mail address once `/v1/me` says it, its id until then (and as the tooltip). */
export function AccountName({ account, link }: { account: CloudAccount; link: HubLink }) {
  const me = useMe(account, link);
  const email = me?.view?.email.address || null;
  return (
    <span data-testid="account-name" title={account.account} className="truncate font-mono text-xs text-faint max-md:hidden">
      {email ?? account.account}
    </span>
  );
}

/** The page around the list: the bar's account and way back, the account's alerts and notices. */
function MyDevicesFrame({ account, link, children }: { account: CloudAccount; link: HubLink; children: ReactNode }) {
  const { t } = useTranslation();
  // The tab and the badge: only devices that are up (`unreadAcross`), read off their copies.
  const lists = useDeviceSessions();
  const machines = useShellMachines();
  const shell = hubShell();
  const back = shell?.lastShown ?? null;
  const backName = back ? (machines.find((m) => m.key === back)?.name ?? back) : null;
  return (
    <CloudPage
      aside={
        <>
          <AccountName account={account} link={link} />
          {back && backName && (
            <button
              type="button"
              data-testid="my-devices-back"
              className={cn(quiet, "h-7 min-w-0 px-2")}
              title={t("back to {{name}}", { name: backName })}
              aria-label={t("back to {{name}}", { name: backName })}
              onClick={() => shell?.select(back)}
            >
              <ArrowLeftIcon className="size-3.5 shrink-0" />
              <span className="max-w-40 truncate max-sm:hidden">{backName}</span>
            </button>
          )}
          <button
            type="button"
            data-testid="my-devices-account"
            className={cn(quiet, "h-7 px-2")}
            title={t("account settings")}
            aria-label={t("account settings")}
            onClick={() => openAccount()}
          >
            <UserCircleIcon className="size-3.5 shrink-0" />
            <span className="max-sm:hidden">{t("my account")}</span>
          </button>
          <SignOutChoice account={account}>
            {(ask) => (
              <button type="button" data-testid="my-devices-sign-out" className={cn(quiet, "h-7 px-2")} onClick={ask}>
                {t("sign out")}
              </button>
            )}
          </SignOutChoice>
        </>
      }
    >
      <UnreadSignals unread={unreadAcross(lists)} />
      <AccountAlerts account={account} link={link} where="devices" onRemovePasskey={removePasskeyThere} onReview={() => openAccount()} />
      {children}
    </CloudPage>
  );
}
