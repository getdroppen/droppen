import { useTranslation } from "react-i18next";
import { SquaresFourIcon, UserCircleIcon } from "@phosphor-icons/react";
import { goPublic } from "@/features/landing/route";
import { hubShell } from "@/features/machines/shells";
import { ACCOUNT_PATH, askedPlace, askRemoval, DEVICES_PATH, isAccountPath } from "./devices-route";

/**
 * Go to 「我的设备」 — scrolled to the element `anchor` names (the relay
 * picker: `relays`) — from wherever the page is. The device in view goes out
 * of view (`HubShell.select(null)`).
 */
export function openMyDevices(anchor?: string): void {
  if (anchor) askedPlace.set({ anchor });
  hubShell()?.select(null);
  // From the account's settings (no device in view there either): over to the list.
  if (typeof location !== "undefined" && isAccountPath(location.pathname)) goPublic(DEVICES_PATH);
}

/**
 * Go to the account's settings (`/account`) from wherever the page is: the
 * device in view goes out of view, as for 「我的设备」. From the app the
 * address is replaced (as 「设备」 replaces it), from 「我的设备」 a new entry
 * (back returns to the list).
 */
export function openAccount(): void {
  const shell = hubShell();
  const inApp = (shell?.focus.get() ?? null) !== null;
  shell?.select(null);
  goPublic(ACCOUNT_PATH, { replace: inApp });
}

/** Over to the account's settings, with the removal of the passkey whose credential hash is `credHash` open (a join with it was refused). */
export function removePasskeyThere(credHash: string): void {
  askRemoval(credHash);
  openAccount();
}

/** The bar's way to the account's settings: 「账户」. */
export function AccountButton() {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      data-testid="account-settings"
      onClick={() => openAccount()}
      className="flex h-5 items-center gap-1 rounded-sm px-1.5 text-muted hover:bg-hover hover:text-fg"
      title={t("account settings")}
    >
      <UserCircleIcon className="size-3" />
      <span className="max-sm:hidden">{t("my account")}</span>
    </button>
  );
}

/** The bar's way to 「我的设备」: one entry, 「设备」. */
export function DevicesButton() {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      data-testid="my-devices"
      onClick={() => openMyDevices()}
      className="flex h-5 items-center gap-1 rounded-sm px-1.5 text-muted hover:bg-hover hover:text-fg"
      title={t("my devices")}
    >
      <SquaresFourIcon className="size-3" />
      <span className="max-sm:hidden">{t("devices")}</span>
    </button>
  );
}
